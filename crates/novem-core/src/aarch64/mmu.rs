// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Stage 1 address translation for the AArch64 core.
//!
//! Only the 4KB granule is modelled: U-Boot maps with `TCR_ELx.TG0 = 4K` and
//! the shipping kernel is built with 4KB pages. Anything else raises a
//! translation fault so it shows up instead of silently misbehaving.

use crate::bus::Bus;

use super::{Aarch64, Trap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
    Exec,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Translation {
    pub paddr: u64,
}

const TABLE_MASK: u64 = 0x0000_FFFF_FFFF_F000;
const PAGE_SHIFT: u32 = 12;

#[derive(Debug, Clone, Copy, Default)]
struct Entry {
    valid: bool,
    vbase: u64,
    pbase: u64,
    size: u64,
    asid: u16,
    regime: u8,
    global: bool,
    ap: u8,
    pxn: bool,
    uxn: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TlbStats {
    pub hits: u64,
    pub misses: u64,
}

const L3_ENTRIES: usize = 512;
const L2_ENTRIES: usize = 256;
const L1_ENTRIES: usize = 64;

#[derive(Debug)]
pub struct Tlb {
    l3: Vec<Entry>,
    l2: Vec<Entry>,
    l1: Vec<Entry>,
    pub stats: TlbStats,
}

impl Tlb {
    pub(crate) fn new() -> Self {
        Self {
            l3: vec![Entry::default(); L3_ENTRIES],
            l2: vec![Entry::default(); L2_ENTRIES],
            l1: vec![Entry::default(); L1_ENTRIES],
            stats: TlbStats::default(),
        }
    }

    fn slot(table: &[Entry], vaddr: u64, shift: u32) -> usize {
        ((vaddr >> shift) as usize) % table.len()
    }

    fn lookup(&self, vaddr: u64, asid: u16, regime: u8) -> Option<Entry> {
        let candidates = [(&self.l1, 30), (&self.l2, 21), (&self.l3, PAGE_SHIFT)];
        for (table, shift) in candidates {
            let entry = table[Self::slot(table, vaddr, shift)];
            if entry.valid
                && entry.regime == regime
                && (entry.global || entry.asid == asid)
                && vaddr >= entry.vbase
                && vaddr < entry.vbase.wrapping_add(entry.size)
            {
                return Some(entry);
            }
        }
        None
    }

    fn insert(&mut self, entry: Entry) {
        let (table, shift) = if entry.size >= 1 << 30 {
            (&mut self.l1, 30)
        } else if entry.size >= 1 << 21 {
            (&mut self.l2, 21)
        } else {
            (&mut self.l3, PAGE_SHIFT)
        };
        let slot = Self::slot(table, entry.vbase, shift);
        table[slot] = entry;
    }

    pub(crate) fn invalidate_all(&mut self) {
        for entry in self.l3.iter_mut().chain(&mut self.l2).chain(&mut self.l1) {
            entry.valid = false;
        }
    }

    /// Invalidates entries selected by a TLBI operand. The operand only
    /// carries VA[55:12]; the top eight bits of a kernel address are implied,
    /// so entries are matched on those 44 bits alone.
    pub(crate) fn invalidate_operand(&mut self, operand: u64) {
        const MASK: u64 = 0xFFF_FFFF_FFFF;
        let wanted = operand & MASK;
        for table in [&mut self.l3, &mut self.l2, &mut self.l1] {
            for entry in table.iter_mut() {
                if !entry.valid {
                    continue;
                }
                let first = (entry.vbase >> 12) & MASK;
                let last = ((entry.vbase.wrapping_add(entry.size - 1)) >> 12) & MASK;
                let hit = if first <= last {
                    wanted >= first && wanted <= last
                } else {
                    wanted >= first || wanted <= last
                };
                if hit {
                    entry.valid = false;
                }
            }
        }
    }

    pub(crate) fn invalidate_asid(&mut self, asid: u16) {
        for table in [&mut self.l3, &mut self.l2, &mut self.l1] {
            for entry in table.iter_mut() {
                if entry.valid && !entry.global && entry.asid == asid {
                    entry.valid = false;
                }
            }
        }
    }
}

/// Fault status codes, as they appear in ESR_ELx.ISS.
mod fsc {
    // Base codes for level 0; `level_base` adds the level.
    pub const TRANSLATION_L0: u64 = 0b000100;
    pub const ACCESS_FLAG_L0: u64 = 0b001000;
    pub const PERMISSION_L0: u64 = 0b110000;
    pub const EXTERNAL_L0: u64 = 0b010000;
}

fn level_base(base: u64, level: u8) -> u64 {
    base + u64::from(level)
}

impl Aarch64 {
    fn regime(&self, el: u8) -> usize {
        match el {
            3 => 3,
            2 => 2,
            _ => 0,
        }
    }

    fn asid(&self, ttbr: u64) -> u16 {
        if (self.id_aa64mmfr0 >> 16) & 0xFF == 2 {
            (ttbr >> 48) as u16
        } else {
            ((ttbr >> 48) & 0xFF) as u16
        }
    }

    /// True when the selected translation table base uses the 4KB granule.
    /// TG0 encodes it as 0b00, while TG1 uses its own encoding: the kernel
    /// writes 0b10 for 4KB (`TCR_TG1_4K`), 0b01 for 16KB and 0b11 for 64KB.
    fn granule_supported(&self, tcr: u64, high: bool) -> bool {
        let tg = if high {
            (tcr >> 30) & 3
        } else {
            (tcr >> 14) & 3
        };
        if high {
            matches!(tg, 0b00 | 0b10)
        } else {
            tg == 0b00
        }
    }

    /// Translates a virtual address for an access made at `el`.
    pub(crate) fn translate(
        &mut self,
        bus: &mut Bus,
        vaddr: u64,
        access: Access,
        el: u8,
    ) -> Result<Translation, Trap> {
        // EL0 has no SCTLR of its own: the EL1&0 regime is governed by
        // SCTLR_EL1, so the control register comes from the regime, not the
        // current exception level.
        let regime = self.regime(el);
        let sctlr = self.sctlr[if regime == 0 { 1 } else { regime }];
        if sctlr & 1 == 0 {
            return Ok(Translation { paddr: vaddr });
        }

        let (ttbr, tcr, asid, va_bits) = if regime == 0 {
            let tcr = self.tcr[1];
            let t0sz = tcr & 0x3F;
            let t1sz = (tcr >> 16) & 0x3F;
            let va0 = 64 - t0sz;
            let va1 = 64 - t1sz;
            let in_low = if va0 >= 64 {
                true
            } else {
                vaddr < (1u64 << va0)
            };
            // The TTBR1 range is the top 2^va1 bytes, so the bits above the
            // address size must all be set.
            let in_high = if va1 >= 64 {
                true
            } else {
                (vaddr >> va1) == ((1u64 << (64 - va1)) - 1)
            };
            if in_low {
                if tcr & (1 << 7) != 0 {
                    return Err(self.translation_fault(0, vaddr, access));
                }
                if !self.granule_supported(tcr, false) {
                    return Err(self.translation_fault(0, vaddr, access));
                }
                let ttbr = self.ttbr0[1];
                (ttbr, tcr, self.asid(ttbr), va0)
            } else if in_high {
                if tcr & (1 << 23) != 0 {
                    return Err(self.translation_fault(0, vaddr, access));
                }
                if !self.granule_supported(tcr, true) {
                    return Err(self.translation_fault(0, vaddr, access));
                }
                let ttbr = self.ttbr1[1];
                (ttbr, tcr, self.asid(ttbr), va1)
            } else {
                return Err(self.translation_fault(0, vaddr, access));
            }
        } else {
            let tcr = self.tcr[regime];
            let va_bits = 64 - (tcr & 0x3F);
            if va_bits < 64 && vaddr >= (1u64 << va_bits) {
                return Err(self.translation_fault(0, vaddr, access));
            }
            if !self.granule_supported(tcr, false) {
                return Err(self.translation_fault(0, vaddr, access));
            }
            let ttbr = self.ttbr0[regime];
            (ttbr, tcr, self.asid(ttbr), va_bits)
        };
        let _ = tcr;

        if !self.no_tlb
            && let Some(entry) = self
                .tlb
                .lookup(vaddr, asid, regime as u8)
                .filter(|entry| self.permitted(entry, access, el))
        {
            self.tlb.stats.hits += 1;
            let cached = entry.pbase.wrapping_add(vaddr - entry.vbase);
            if self.tlb_check {
                match self.walk(bus, vaddr, ttbr, va_bits, access, el, asid, regime as u8) {
                    Ok(fresh) if fresh.paddr != cached => {
                        crate::diag::trace(format_args!(
                            "stale TLB for {vaddr:#x}: cached {cached:#x} fresh {:#x} at pc={:#x}",
                            fresh.paddr, self.pc
                        ));
                    }
                    _ => {}
                }
            }
            return Ok(Translation { paddr: cached });
        }
        self.tlb.stats.misses += 1;
        self.walk(bus, vaddr, ttbr, va_bits, access, el, asid, regime as u8)
    }

    /// Walks the translation tables without consulting the TLB.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        bus: &mut Bus,
        vaddr: u64,
        ttbr: u64,
        va_bits: u64,
        access: Access,
        el: u8,
        asid: u16,
        regime: u8,
    ) -> Result<Translation, Trap> {
        let start_level = if va_bits > 39 {
            0
        } else if va_bits > 30 {
            1
        } else if va_bits > 21 {
            2
        } else {
            3
        };
        let mut table = ttbr & TABLE_MASK;
        let mut level = start_level;
        let trace = self.trace_walk == Some(vaddr);
        if trace {
            crate::diag::trace(format_args!(
                "walk va={vaddr:#x} ttbr={ttbr:#x} va_bits={va_bits} start_level={start_level}"
            ));
        }
        loop {
            let shift = PAGE_SHIFT + 9 * (3 - u32::from(level));
            let index = (vaddr >> shift) & 0x1FF;
            let desc_addr = table.wrapping_add(index * 8);
            let desc = match bus.read_u64(desc_addr) {
                Ok(desc) => desc,
                Err(_) => {
                    if std::env::var_os("NOVEM_TRACE_WALK").is_some() {
                        crate::diag::trace(format_args!(
                            "walk descriptor read failed: va={vaddr:#x} level={level} desc_addr={desc_addr:#x}"
                        ));
                    }
                    return Err(self.abort(level_base(fsc::EXTERNAL_L0, level), vaddr, access));
                }
            };
            if trace {
                crate::diag::trace(format_args!(
                    "  level={level} table={table:#x} desc_addr={desc_addr:#x} desc={desc:#x}"
                ));
            }
            if desc & 1 == 0 {
                return Err(self.translation_fault(level, vaddr, access));
            }
            let is_table = desc & 2 != 0;
            if level == 3 {
                if !is_table {
                    return Err(self.translation_fault(level, vaddr, access));
                }
                return self.finish_mapping(desc, level, vaddr, access, el, asid, regime);
            }
            if is_table {
                table = desc & TABLE_MASK;
                level += 1;
                continue;
            }
            return self.finish_mapping(desc, level, vaddr, access, el, asid, regime);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_mapping(
        &mut self,
        desc: u64,
        level: u8,
        vaddr: u64,
        access: Access,
        el: u8,
        asid: u16,
        regime: u8,
    ) -> Result<Translation, Trap> {
        let shift = PAGE_SHIFT + 9 * (3 - u32::from(level));
        let size = 1u64 << shift;
        let vbase = vaddr & !(size - 1);
        let pbase = (desc & TABLE_MASK) & !(size - 1);
        let ap = ((desc >> 6) & 3) as u8;
        let af = desc & (1 << 10) != 0;
        let global = desc & (1 << 11) == 0;
        let pxn = desc & (1 << 53) != 0;
        let uxn = desc & (1 << 54) != 0;

        if !af {
            return Err(self.abort(level_base(fsc::ACCESS_FLAG_L0, level), vaddr, access));
        }
        let entry = Entry {
            valid: true,
            vbase,
            pbase,
            size,
            asid,
            regime,
            global,
            ap,
            pxn,
            uxn,
        };
        if !self.permitted(&entry, access, el) {
            return Err(self.abort(level_base(fsc::PERMISSION_L0, level), vaddr, access));
        }
        if !self.no_tlb {
            self.tlb.insert(entry);
        }
        Ok(Translation {
            paddr: pbase.wrapping_add(vaddr - vbase),
        })
    }

    fn permitted(&self, entry: &Entry, access: Access, el: u8) -> bool {
        let unprivileged = entry.ap & 1 != 0;
        let read_only = entry.ap & 2 != 0;
        if el == 0 && !unprivileged {
            return false;
        }
        if access == Access::Write && read_only {
            return false;
        }
        if access == Access::Exec {
            let xn = if el == 0 { entry.uxn } else { entry.pxn };
            let regime = self.regime(el);
            let wxn = self.sctlr[if regime == 0 { 1 } else { regime }] & (1 << 19) != 0;
            if xn || (wxn && !read_only) {
                return false;
            }
        }
        true
    }

    fn translation_fault(&self, level: u8, vaddr: u64, access: Access) -> Trap {
        self.abort(level_base(fsc::TRANSLATION_L0, level), vaddr, access)
    }

    fn abort(&self, status: u64, vaddr: u64, access: Access) -> Trap {
        match access {
            Access::Exec => Trap::instruction_abort(status, vaddr),
            Access::Read => Trap::data_abort(status, false, vaddr),
            Access::Write => Trap::data_abort(status, true, vaddr),
        }
    }
}

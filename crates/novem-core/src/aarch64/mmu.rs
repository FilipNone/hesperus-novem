// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Stage 1 address translation for the AArch64 core.
//!
//! All three granules are modelled: U-Boot and the kernel map with 4KB
//! pages, and the camera application with 64KB pages.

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

/// Mapping sizes the TLB keeps apart, as log2 of the size: 4KB, 16KB and
/// 64KB pages, then the block sizes of the three granules.
const SIZE_SHIFTS: [u32; 7] = [12, 14, 16, 21, 25, 29, 30];
const ENTRIES: usize = 256;

#[derive(Debug)]
pub struct Tlb {
    tables: Vec<Vec<Entry>>,
    /// Bit n set when SIZE_SHIFTS[n] holds a valid entry.
    in_use: u8,
    /// The entry that answered last, tried before the tables.
    last: Entry,
    /// Bumped whenever cached translations may have changed.
    pub(crate) generation: u64,
    pub stats: TlbStats,
}

impl Tlb {
    pub(crate) fn new() -> Self {
        Self {
            tables: vec![vec![Entry::default(); ENTRIES]; SIZE_SHIFTS.len()],
            in_use: 0,
            last: Entry::default(),
            generation: 0,
            stats: TlbStats::default(),
        }
    }

    fn slot(vaddr: u64, shift: u32) -> usize {
        ((vaddr >> shift) as usize) % ENTRIES
    }

    fn matches(entry: &Entry, vaddr: u64, asid: u16, regime: u8) -> bool {
        entry.valid
            && entry.regime == regime
            && (entry.global || entry.asid == asid)
            && vaddr >= entry.vbase
            && vaddr < entry.vbase.wrapping_add(entry.size)
    }

    fn lookup(&mut self, vaddr: u64, asid: u16, regime: u8) -> Option<Entry> {
        if Self::matches(&self.last, vaddr, asid, regime) {
            return Some(self.last);
        }
        for (class, shift) in SIZE_SHIFTS.iter().enumerate() {
            if self.in_use & (1 << class) == 0 {
                continue;
            }
            let entry = self.tables[class][Self::slot(vaddr, *shift)];
            if Self::matches(&entry, vaddr, asid, regime) {
                self.last = entry;
                return Some(entry);
            }
        }
        None
    }

    fn insert(&mut self, entry: Entry) {
        let class = SIZE_SHIFTS
            .iter()
            .rposition(|shift| entry.size >= 1u64 << shift)
            .unwrap_or(0);
        let slot = Self::slot(entry.vbase, SIZE_SHIFTS[class]);
        self.tables[class][slot] = entry;
        self.in_use |= 1 << class;
        self.last = entry;
    }

    pub(crate) fn invalidate_all(&mut self) {
        for table in &mut self.tables {
            for entry in table.iter_mut() {
                entry.valid = false;
            }
        }
        self.in_use = 0;
        self.last.valid = false;
        self.generation += 1;
    }

    /// Invalidates entries selected by a TLBI operand. The operand only
    /// carries VA[55:12]; the top eight bits of a kernel address are implied,
    /// so entries are matched on those 44 bits alone.
    pub(crate) fn invalidate_operand(&mut self, operand: u64) {
        const MASK: u64 = 0xFFF_FFFF_FFFF;
        let wanted = operand & MASK;
        self.last.valid = false;
        self.generation += 1;
        for table in &mut self.tables {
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
        self.last.valid = false;
        self.generation += 1;
        for table in &mut self.tables {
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
    pub const PERMISSION_L0: u64 = 0b001100;
    /// Synchronous external abort on a translation table walk.
    pub const EXTERNAL_L0: u64 = 0b010100;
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

    /// The EL1&0 regime's current ASID. TCR_EL1.A1 picks the TTBR that
    /// holds it for both halves of the address space, and TCR_EL1.AS its
    /// width when the core has 16-bit ASIDs.
    pub(crate) fn current_asid(&self) -> u16 {
        let tcr = self.tcr[1];
        let ttbr = if tcr & (1 << 22) != 0 {
            self.ttbr1[1]
        } else {
            self.ttbr0[1]
        };
        self.asid_field(ttbr >> 48)
    }

    /// An ASID operand cut to the width in use.
    pub(crate) fn asid_field(&self, raw: u64) -> u16 {
        let wide = self.tcr[1] & (1 << 36) != 0 && (self.id_aa64mmfr0 >> 4) & 0xF == 2;
        if wide {
            raw as u16
        } else {
            (raw & 0xFF) as u16
        }
    }

    /// The page size the selected table base uses, as log2 bytes. TG0 and
    /// TG1 encode the granules differently: TG0 is 0b00 for 4KB, 0b01 for
    /// 64KB and 0b10 for 16KB; TG1 is 0b10 for 4KB, 0b01 for 16KB and 0b11
    /// for 64KB. The reserved encodings give `None`.
    fn granule_shift(&self, tcr: u64, high: bool) -> Option<u32> {
        if high {
            match (tcr >> 30) & 3 {
                0b10 => Some(12),
                0b01 => Some(14),
                0b11 => Some(16),
                _ => None,
            }
        } else {
            match (tcr >> 14) & 3 {
                0b00 => Some(12),
                0b10 => Some(14),
                0b01 => Some(16),
                _ => None,
            }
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

        let (ttbr, granule, asid, va_bits) = if regime == 0 {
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
                let Some(granule) = self.granule_shift(tcr, false) else {
                    return Err(self.translation_fault(0, vaddr, access));
                };
                let ttbr = self.ttbr0[1];
                (ttbr, granule, self.current_asid(), va0)
            } else if in_high {
                if tcr & (1 << 23) != 0 {
                    return Err(self.translation_fault(0, vaddr, access));
                }
                let Some(granule) = self.granule_shift(tcr, true) else {
                    return Err(self.translation_fault(0, vaddr, access));
                };
                let ttbr = self.ttbr1[1];
                (ttbr, granule, self.current_asid(), va1)
            } else {
                return Err(self.translation_fault(0, vaddr, access));
            }
        } else {
            let tcr = self.tcr[regime];
            let va_bits = 64 - (tcr & 0x3F);
            if va_bits < 64 && vaddr >= (1u64 << va_bits) {
                return Err(self.translation_fault(0, vaddr, access));
            }
            let Some(granule) = self.granule_shift(tcr, false) else {
                return Err(self.translation_fault(0, vaddr, access));
            };
            // EL2 and EL3 have no ASIDs.
            let ttbr = self.ttbr0[regime];
            (ttbr, granule, 0, va_bits)
        };

        if !self.no_tlb
            && let Some(entry) = self
                .tlb
                .lookup(vaddr, asid, regime as u8)
                .filter(|entry| self.permitted(entry, access, el))
        {
            self.tlb.stats.hits += 1;
            let cached = entry.pbase.wrapping_add(vaddr - entry.vbase);
            if self.tlb_check {
                match self.walk(
                    bus,
                    vaddr,
                    ttbr,
                    (va_bits, granule),
                    access,
                    el,
                    asid,
                    regime as u8,
                ) {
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
        self.walk(
            bus,
            vaddr,
            ttbr,
            (va_bits, granule),
            access,
            el,
            asid,
            regime as u8,
        )
    }

    /// Walks the translation tables without consulting the TLB.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        bus: &mut Bus,
        vaddr: u64,
        ttbr: u64,
        (va_bits, granule): (u64, u32),
        access: Access,
        el: u8,
        asid: u16,
        regime: u8,
    ) -> Result<Translation, Trap> {
        // Each level resolves granule - 3 bits; the walk starts at the level
        // that leaves no more than that above the page offset.
        let stride = granule - 3;
        let va_bits = va_bits as u32;
        let levels = va_bits.saturating_sub(granule).div_ceil(stride).clamp(1, 4);
        let start_level = (4 - levels) as u8;
        let mut table = ttbr & TABLE_MASK;
        let mut level = start_level;
        let trace = self.trace_walk == Some(vaddr);
        if trace {
            crate::diag::trace(format_args!(
                "walk va={vaddr:#x} ttbr={ttbr:#x} va_bits={va_bits} granule={granule} start_level={start_level}"
            ));
        }
        loop {
            let shift = granule + stride * (3 - u32::from(level));
            let bits = if level == start_level {
                (va_bits - shift).min(stride + 4)
            } else {
                stride
            };
            let index = (vaddr >> shift) & ((1u64 << bits) - 1);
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
                return self.finish_mapping(desc, shift, level, vaddr, access, el, asid, regime);
            }
            if is_table {
                table = desc & TABLE_MASK;
                level += 1;
                continue;
            }
            return self.finish_mapping(desc, shift, level, vaddr, access, el, asid, regime);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_mapping(
        &mut self,
        desc: u64,
        shift: u32,
        level: u8,
        vaddr: u64,
        access: Access,
        el: u8,
        asid: u16,
        regime: u8,
    ) -> Result<Translation, Trap> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aarch64::Aarch64Config;
    use crate::bus::UnmappedPolicy;
    use crate::memory::Memory;

    const AF: u64 = 1 << 10;

    fn cpu_with_tables(tcr: u64) -> (Aarch64, Bus) {
        let mut bus = Bus::new(UnmappedPolicy::Fault);
        bus.map_memory("ram", 0x4000_0000, Memory::ram(0x4_0000))
            .unwrap();
        let mut cpu = Aarch64::new(Aarch64Config::default());
        cpu.tcr[1] = tcr;
        cpu.ttbr0[1] = 0x4000_0000;
        cpu.sctlr[1] |= 1;
        (cpu, bus)
    }

    #[test]
    fn walks_64kb_granule_tables() {
        // 39-bit addresses with 64KB pages: the walk starts at level 2,
        // whose blocks are 512MB.
        let (mut cpu, mut bus) = cpu_with_tables(25 | (0b01 << 14));
        bus.write_u64(0x4000_0000, 0x4001_0000 | 0b11).unwrap();
        bus.write_u64(0x4000_0008, 0x6000_0000 | AF | 0b01).unwrap();
        bus.write_u64(0x4001_0000 + 2 * 8, 0x4050_0000 | AF | 0b11)
            .unwrap();
        let page = cpu.translate(&mut bus, 0x2_1234, Access::Read, 1).unwrap();
        assert_eq!(page.paddr, 0x4050_1234);
        let block = cpu
            .translate(&mut bus, 0x2345_6789, Access::Read, 1)
            .unwrap();
        assert_eq!(block.paddr, 0x6345_6789);
        // A second lookup in the same page comes from the TLB.
        let hits = cpu.tlb.stats.hits;
        cpu.translate(&mut bus, 0x2_FFF0, Access::Read, 1).unwrap();
        assert_eq!(cpu.tlb.stats.hits, hits + 1);
    }

    #[test]
    fn walks_4kb_granule_tables() {
        // 39-bit addresses with 4KB pages start at level 1.
        let (mut cpu, mut bus) = cpu_with_tables(25);
        bus.write_u64(0x4000_0000, 0x4000_1000 | 0b11).unwrap();
        bus.write_u64(0x4000_1000, 0x4000_2000 | 0b11).unwrap();
        bus.write_u64(0x4000_2000 + 5 * 8, 0x4123_4000 | AF | 0b11)
            .unwrap();
        let page = cpu.translate(&mut bus, 0x5ABC, Access::Read, 1).unwrap();
        assert_eq!(page.paddr, 0x4123_4ABC);
    }

    #[test]
    fn tcr_a1_takes_the_asid_from_ttbr1() {
        // 4 KB pages, A1 set, 8-bit ASIDs: user entries carry TTBR1's ASID,
        // and an ASID-wide TLBI drops them.
        let (mut cpu, mut bus) = cpu_with_tables(25 | (1 << 22));
        cpu.ttbr1[1] = 0x0102 << 48;
        bus.write_u64(0x4000_0000, 0x4000_1000 | 0b11).unwrap();
        bus.write_u64(0x4000_1000, 0x4000_2000 | 0b11).unwrap();
        let pte = |page: u64| page | AF | (1 << 11) | (0b01 << 6) | 0b11;
        bus.write_u64(0x4000_2000, pte(0x4123_4000)).unwrap();
        let first = cpu.translate(&mut bus, 0x10, Access::Write, 0).unwrap();
        assert_eq!(first.paddr, 0x4123_4010);
        assert_eq!(cpu.current_asid(), 0x02);

        bus.write_u64(0x4000_2000, pte(0x4555_5000)).unwrap();
        let asid = cpu.asid_field(0x0102);
        cpu.tlb.invalidate_asid(asid);
        let again = cpu.translate(&mut bus, 0x10, Access::Write, 0).unwrap();
        assert_eq!(again.paddr, 0x4555_5010, "the old entry is gone");
    }

    #[test]
    fn faults_report_the_architected_status_codes() {
        let (mut cpu, mut bus) = cpu_with_tables(25);
        bus.write_u64(0x4000_0000, 0x4000_1000 | 0b11).unwrap();
        bus.write_u64(0x4000_1000, 0x4000_2000 | 0b11).unwrap();
        // Read-only at EL1 (AP = 0b10), so a write is a level 3
        // permission fault: 0b001111.
        bus.write_u64(0x4000_2000, 0x4123_4000 | AF | (0b10 << 6) | 0b11)
            .unwrap();
        let status = |trap: Trap| match trap {
            Trap::Sync { esr, .. } => esr & 0x3F,
            other => panic!("{other:?}"),
        };
        let write = cpu.translate(&mut bus, 0x10, Access::Write, 1).unwrap_err();
        assert_eq!(status(write), 0b001111);
        let missing = cpu
            .translate(&mut bus, 0x1000, Access::Read, 1)
            .unwrap_err();
        assert_eq!(status(missing), 0b000111, "level 3 translation");
    }
}

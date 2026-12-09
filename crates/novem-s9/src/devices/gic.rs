// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! ARM GICv3: distributor, redistributors and the CPU interface registers.
//!
//! Register behaviour follows the GICv3 architecture and what the shipping
//! kernel's driver (`drivers/irqchip/irq-gic-v3.c`) expects: 512 interrupt
//! IDs, one redistributor frame per CPU, no LPIs and no ITS.

use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::{IccReg, IrqController, SharedIrqLines};

pub const GIC_INTIDS: usize = 512;
const FRAME_LEN: u64 = 0x2_0000;
const DIST_LEN: u64 = 0x1_0000;
const REDIST_BASE: u64 = 0x8_0000;
const SPURIOUS: u64 = 1023;

const PIDR2_GICV3: u64 = 0x30;
const IIDR: u64 = 0x0200_143B;

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Interrupt {
    pending: bool,
    active: bool,
    enabled: bool,
    group1: bool,
    /// GICD_IGRPMODR / GICR_IGRPMODR0. With the group bit clear it makes
    /// the interrupt Secure Group 1, which the secure application cores
    /// take as IRQs through ICC_IAR1, the same way the non-secure core
    /// takes its Non-secure Group 1 interrupts.
    group_modifier: bool,
    priority: u8,
    level: bool,
    edge: bool,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct CpuState {
    affinity: u64,
    private: Vec<Interrupt>,
    pmr: u8,
    bpr0: u8,
    bpr1: u8,
    ctlr: u32,
    igrpen0: bool,
    igrpen1: bool,
    sre: u32,
    ap0r: [u32; 4],
    ap1r: [u32; 4],
    stack: Vec<(u32, u8)>,
    waker: u32,
    redist_ctlr: u32,
}

impl CpuState {
    fn new(affinity: u64) -> Self {
        Self {
            affinity,
            private: vec![Interrupt::default(); 32],
            pmr: 0,
            bpr0: 0,
            bpr1: 0,
            ctlr: 0,
            igrpen0: false,
            igrpen1: false,
            sre: 0,
            ap0r: [0; 4],
            ap1r: [0; 4],
            stack: Vec::new(),
            waker: 0,
            redist_ctlr: 0,
        }
    }

    fn running_priority(&self) -> u8 {
        self.stack.iter().map(|(_, p)| *p).min().unwrap_or(0xFF)
    }
}

#[derive(Debug)]
pub struct Gic {
    name: String,
    cpus: Vec<CpuState>,
    spi: Vec<Interrupt>,
    irouter: Vec<u64>,
    dist_ctlr: u32,
    dist_typer: u32,
    any_pending: bool,
    priority_bits: u32,
    dist_len: u64,
    redist_base: u64,
    /// Lines peripherals drive, merged into the SPI state on demand.
    lines: Option<SharedIrqLines>,
    trace_icc: bool,
    trace_ppi: bool,
    /// Per CPU: the IRQ and FIQ answers, valid while nothing has changed.
    pending_cache: Vec<Option<(bool, bool)>>,
    /// Who is accessing the registers, set by the machine per slice.
    requester: Option<Requester>,
    /// How often each interrupt was acknowledged, for `describe`.
    taken: Vec<u64>,
    /// True while a non-secure access is in progress: secure interrupts'
    /// distributor bits then read as zero and ignore writes (GICv3 with
    /// GICD_CTLR.DS clear).
    non_secure: bool,
}

/// The core driving the bus and whether it runs in the secure state.
pub type Requester = std::sync::Arc<std::sync::atomic::AtomicU8>;

/// Encodes a requester value: core index in the low bits, bit 7 for secure.
pub fn requester_value(core: usize, secure: bool) -> u8 {
    (core as u8 & 0x7F) | if secure { 0x80 } else { 0 }
}

impl Gic {
    /// `affinities` holds the MPIDR affinity of every CPU the controller
    /// drives, in redistributor frame order.
    pub fn new(name: impl Into<String>, affinities: &[u64]) -> Self {
        let cpus = affinities.iter().map(|a| CpuState::new(*a)).collect();
        Self {
            name: name.into(),
            cpus,
            spi: vec![Interrupt::default(); GIC_INTIDS - 32],
            irouter: vec![0; GIC_INTIDS],
            dist_ctlr: 0,
            // ITLinesNumber 15 (512 interrupt IDs) and SecurityExtn. The
            // kernel reads IDbits from bits [23:19] and uses it to bound the
            // whole ID space, LPIs included, so report 16 bits.
            dist_typer: (15 << 19) | (1 << 10) | 15,
            any_pending: false,
            priority_bits: 8,
            dist_len: DIST_LEN,
            redist_base: REDIST_BASE,
            lines: None,
            pending_cache: vec![None; affinities.len()],
            requester: None,
            non_secure: false,
            taken: vec![0; GIC_INTIDS],
            trace_icc: std::env::var_os("NOVEM_TRACE_ICC").is_some(),
            trace_ppi: std::env::var_os("NOVEM_TRACE_PPI").is_some(),
        }
    }

    /// Connects the handle the machine uses to say who is accessing the
    /// registers.
    pub fn with_requester(mut self, requester: Requester) -> Self {
        self.requester = Some(requester);
        self
    }

    fn update_security(&mut self) {
        self.non_secure = self
            .requester
            .as_ref()
            .is_some_and(|r| r.load(std::sync::atomic::Ordering::Relaxed) & 0x80 == 0);
    }

    /// Whether the current access may see an interrupt's distributor bits.
    fn accessible(&self, interrupt: &Interrupt) -> bool {
        !self.non_secure || interrupt.group1
    }

    /// Connects the lines peripherals drive.
    pub fn with_lines(mut self, lines: SharedIrqLines) -> Self {
        self.lines = Some(lines);
        self
    }

    /// Merges line changes from peripherals into the SPIs. A rising level or
    /// an edge makes an interrupt pending; a falling level clears a
    /// level-sensitive one.
    fn sync_lines(&mut self) {
        let Some(lines) = &self.lines else {
            return;
        };
        let dirty = lines.take_dirty();
        if dirty == 0 {
            return;
        }
        for word in 0..64usize {
            if dirty & (1 << word) == 0 {
                continue;
            }
            let levels = lines.levels_word(word);
            let edges = lines.take_edges_word(word);
            for bit in 0..64usize {
                let intid = word * 64 + bit;
                if intid < 32 {
                    continue;
                }
                let Some(interrupt) = self.spi.get_mut(intid - 32) else {
                    continue;
                };
                let level = levels & (1 << bit) != 0;
                if edges & (1 << bit) != 0 {
                    interrupt.pending = true;
                }
                if level != interrupt.level {
                    interrupt.level = level;
                    if level {
                        interrupt.pending = true;
                    } else if !interrupt.edge {
                        interrupt.pending = false;
                    }
                }
            }
        }
        self.refresh();
    }

    /// A block that only answers redistributor frames, for the address the
    /// shipping U-Boot probes for its own frame.
    pub fn redistributor_only(name: impl Into<String>, affinity: u64) -> Self {
        let mut gic = Self::new(name, &[affinity]);
        gic.dist_len = 0;
        gic.redist_base = 0;
        gic
    }

    pub fn cpu_count(&self) -> usize {
        self.cpus.len()
    }

    /// Bytes of address space the block answers.
    pub const fn mapped_len() -> u64 {
        REDIST_BASE + FRAME_LEN * 4
    }

    fn invalidate(&mut self) {
        self.pending_cache.fill(None);
    }

    /// The IRQ and FIQ state for a CPU, computed once per change.
    fn pending_for(&mut self, cpu: usize) -> (bool, bool) {
        self.sync_lines();
        if let Some(Some(cached)) = self.pending_cache.get(cpu) {
            return *cached;
        }
        let answer = if self.any_pending {
            (
                self.highest_pending(cpu, true).is_some(),
                self.highest_pending(cpu, false).is_some(),
            )
        } else {
            (false, false)
        };
        if let Some(entry) = self.pending_cache.get_mut(cpu) {
            *entry = Some(answer);
        }
        answer
    }

    fn refresh(&mut self) {
        self.invalidate();
        let mut any = false;
        'outer: for cpu in &self.cpus {
            for interrupt in &cpu.private {
                if interrupt.pending && interrupt.enabled && !interrupt.active {
                    any = true;
                    break 'outer;
                }
            }
        }
        if !any {
            any = self.spi.iter().any(|i| i.pending && i.enabled && !i.active);
        }
        self.any_pending = any;
    }

    fn interrupt(&self, intid: u32) -> Option<&Interrupt> {
        if intid < 32 {
            self.cpus.first().map(|c| &c.private[intid as usize])
        } else {
            self.spi.get(intid as usize - 32)
        }
    }

    fn interrupt_mut(&mut self, cpu: usize, intid: u32) -> Option<&mut Interrupt> {
        if intid < 32 {
            self.cpus
                .get_mut(cpu)
                .map(|c| &mut c.private[intid as usize])
        } else {
            self.spi.get_mut(intid as usize - 32)
        }
    }

    fn highest_pending(&self, cpu: usize, group1: bool) -> Option<(u32, u8)> {
        let state = self.cpus.get(cpu)?;
        if group1 && !state.igrpen1 {
            return None;
        }
        if !group1 && !state.igrpen0 {
            return None;
        }
        let running = state.running_priority();
        let mut best: Option<(u32, u8)> = None;
        let mut consider = |intid: u32, interrupt: &Interrupt| {
            if interrupt.pending
                && interrupt.enabled
                && !interrupt.active
                && (interrupt.group1 || interrupt.group_modifier) == group1
                && interrupt.priority < state.pmr
                && interrupt.priority < running
                && best.is_none_or(|(_, p)| interrupt.priority < p)
            {
                best = Some((intid, interrupt.priority));
            }
        };
        for (index, interrupt) in state.private.iter().enumerate() {
            consider(index as u32, interrupt);
        }
        for (index, interrupt) in self.spi.iter().enumerate() {
            // Most lines are idle; rule them out before the routing lookup.
            if !interrupt.pending {
                continue;
            }
            let intid = 32 + index as u32;
            if affinity_of(self.irouter[intid as usize]) != state.affinity {
                continue;
            }
            consider(intid, interrupt);
        }
        best
    }

    fn acknowledge(&mut self, cpu: usize, group1: bool) -> u64 {
        let Some((intid, priority)) = self.highest_pending(cpu, group1) else {
            return SPURIOUS;
        };
        if let Some(interrupt) = self.interrupt_mut(cpu, intid) {
            interrupt.pending = false;
            interrupt.active = true;
        }
        if let Some(count) = self.taken.get_mut(intid as usize) {
            *count += 1;
        }
        let state = &mut self.cpus[cpu];
        state.stack.push((intid, priority));
        self.refresh();
        u64::from(intid)
    }

    fn eoi(&mut self, cpu: usize, intid: u32, group1: bool) {
        let drop_only = self.cpus[cpu].ctlr & (1 << 1) != 0;
        if let Some(state) = self.cpus.get_mut(cpu)
            && let Some(pos) = state.stack.iter().rposition(|(id, _)| *id == intid)
        {
            state.stack.remove(pos);
        }
        if !drop_only {
            self.deactivate(cpu, intid);
        }
        self.refresh();
        let _ = group1;
    }

    fn deactivate(&mut self, cpu: usize, intid: u32) {
        if let Some(interrupt) = self.interrupt_mut(cpu, intid) {
            interrupt.active = false;
            // A level-sensitive interrupt whose line is still asserted
            // becomes pending again as soon as it is no longer active.
            if !interrupt.edge && interrupt.level {
                interrupt.pending = true;
            }
        }
        self.refresh();
    }

    /// ICC_SGI0R/SGI1R: the target list holds Aff0 bits for the cluster
    /// named by Aff1-Aff3, and IRM sends to every core but the writer.
    fn write_sgi(&mut self, cpu: usize, value: u64, group1: bool) {
        let intid = ((value >> 24) & 0xF) as usize;
        let targets = value & 0xFFFF;
        let cluster = (((value >> 48) & 0xFF) << 24)
            | (((value >> 32) & 0xFF) << 16)
            | (((value >> 16) & 0xFF) << 8);
        let all_but_self = value & (1 << 40) != 0;
        let _ = group1;
        for (index, state) in self.cpus.iter_mut().enumerate() {
            let hit = if all_but_self {
                index != cpu
            } else {
                state.affinity & !0xFF == cluster && targets & (1 << (state.affinity & 0xF)) != 0
            };
            if hit {
                state.private[intid].pending = true;
            }
        }
        self.refresh();
    }

    fn read_word(&self, offset: u64) -> u32 {
        if offset < self.dist_len {
            self.read_dist(offset) as u32
        } else if offset >= self.redist_base {
            self.read_redist(offset - self.redist_base) as u32
        } else {
            0
        }
    }

    fn write_word(&mut self, offset: u64, value: u32) {
        if offset < self.dist_len {
            self.write_dist(offset, u64::from(value));
        } else if offset >= self.redist_base {
            self.write_redist(offset - self.redist_base, u64::from(value));
        }
    }

    fn read_dist(&self, offset: u64) -> u64 {
        match offset {
            0x0000 => u64::from(self.dist_ctlr),
            0x0004 => u64::from(self.dist_typer),
            0x0008 => IIDR,
            0x0080..=0x00FC => self.read_bits(offset, 0x80, |i| i.group1),
            0x0D00..=0x0D7C => self.read_bits(offset, 0xD00, |i| i.group_modifier),
            0x0100..=0x01FC => self.read_bits(offset, 0x100, |i| i.enabled),
            0x0200..=0x02FC => self.read_bits(offset, 0x200, |i| i.pending),
            0x0300..=0x03FC => self.read_bits(offset, 0x300, |i| i.active),
            0x0400..=0x07FF => {
                let base = (offset - 0x400) as usize;
                let mut value = 0u64;
                for i in 0..4 {
                    value |= u64::from(self.priority((base + i) as u32)) << (8 * i);
                }
                value
            }
            0x0C00..=0x0CFC => {
                let base = ((offset - 0xC00) / 4) as usize * 16;
                let mut value = 0u64;
                for i in 0..16 {
                    let bits = u64::from(self.edge((base + i) as u32)) << 1;
                    value |= bits << (2 * i);
                }
                value
            }
            0x6000..=0x7FFC => {
                let intid = ((offset - 0x6000) / 8) as usize;
                let value = self.irouter.get(intid).copied().unwrap_or(0);
                if (offset - 0x6000) & 4 != 0 {
                    value >> 32
                } else {
                    value & 0xFFFF_FFFF
                }
            }
            0xFFD0..=0xFFFC => match offset {
                0xFFE8 => PIDR2_GICV3,
                0xFFE0 => 0x92,
                0xFFE4 => 0xB4,
                _ => 0,
            },
            _ => 0,
        }
    }

    fn priority(&self, intid: u32) -> u8 {
        self.interrupt(intid).map_or(0, |i| i.priority)
    }

    fn edge(&self, intid: u32) -> bool {
        self.interrupt(intid).is_some_and(|i| i.edge)
    }

    fn read_bits(&self, offset: u64, base: u64, get: impl Fn(&Interrupt) -> bool) -> u64 {
        let index = ((offset - base) / 4) as usize;
        let mut value = 0u64;
        for bit in 0..32u32 {
            let intid = (index as u32) * 32 + bit;
            if let Some(interrupt) = self.interrupt(intid)
                && self.accessible(interrupt)
                && get(interrupt)
            {
                value |= 1 << bit;
            }
        }
        value
    }

    fn write_dist(&mut self, offset: u64, value: u64) {
        match offset {
            0x0000 => {
                // The non-secure view only holds the non-secure enables,
                // which this model doesn't act on.
                if !self.non_secure {
                    self.dist_ctlr = (value as u32) & 0x0000_0077;
                }
                self.refresh();
            }
            0x0080..=0x00FC => self.write_bits(offset, 0x80, value, |i, bit| i.group1 = bit),
            0x0D00..=0x0D7C => {
                self.write_bits(offset, 0xD00, value, |i, bit| i.group_modifier = bit)
            }
            0x0100..=0x017C => self.write_bits(offset, 0x100, value, |i, bit| {
                if bit {
                    i.enabled = true
                }
            }),
            0x0180..=0x01FC => self.write_bits(offset, 0x180, value, |i, bit| {
                if bit {
                    i.enabled = false
                }
            }),
            0x0200..=0x027C => self.write_bits(offset, 0x200, value, |i, bit| {
                if bit {
                    i.pending = true
                }
            }),
            // A level-sensitive interrupt stays pending while its line is
            // asserted.
            0x0280..=0x02FC => self.write_bits(offset, 0x280, value, |i, bit| {
                if bit && (i.edge || !i.level) {
                    i.pending = false
                }
            }),
            0x0300..=0x037C => self.write_bits(offset, 0x300, value, |i, bit| {
                if bit {
                    i.active = true
                }
            }),
            0x0380..=0x03FC => self.write_bits(offset, 0x380, value, |i, bit| {
                if bit {
                    i.active = false
                }
            }),
            0x0400..=0x07FF => {
                for i in 0..4u64 {
                    let intid = (offset - 0x400 + i) as u32;
                    let byte = ((value >> (8 * i)) & 0xFF) as u8;
                    let non_secure = self.non_secure;
                    if intid >= 32
                        && let Some(interrupt) = self.interrupt_mut(0, intid)
                        && (!non_secure || interrupt.group1)
                    {
                        interrupt.priority = byte;
                    }
                }
            }
            0x0C00..=0x0CFC => {
                let base = ((offset - 0xC00) / 4) as usize * 16;
                for i in 0..16u32 {
                    let intid = (base as u32) + i;
                    let bits = (value >> (2 * i)) & 3;
                    let non_secure = self.non_secure;
                    if intid >= 32
                        && let Some(interrupt) = self.interrupt_mut(0, intid)
                        && (!non_secure || interrupt.group1)
                    {
                        interrupt.edge = bits & 2 != 0;
                    }
                }
            }
            0x6000..=0x7FFC => {
                let intid = ((offset - 0x6000) / 8) as usize;
                if self.non_secure
                    && self
                        .interrupt(intid as u32)
                        .is_some_and(|interrupt| !interrupt.group1)
                {
                    return;
                }
                if let Some(entry) = self.irouter.get_mut(intid) {
                    if (offset - 0x6000) & 4 != 0 {
                        *entry = (*entry & 0xFFFF_FFFF) | (value << 32);
                    } else {
                        *entry = (*entry & !0xFFFF_FFFF) | (value & 0xFFFF_FFFF);
                    }
                }
            }
            _ => {}
        }
        self.refresh();
    }

    fn write_bits(
        &mut self,
        offset: u64,
        base: u64,
        value: u64,
        mut apply: impl FnMut(&mut Interrupt, bool),
    ) {
        let index = ((offset - base) / 4) as u32;
        for bit in 0..32u32 {
            let intid = index * 32 + bit;
            if intid < 32 {
                continue;
            }
            let set = (value >> bit) & 1 == 1;
            let non_secure = self.non_secure;
            if let Some(interrupt) = self.interrupt_mut(0, intid)
                && (!non_secure || interrupt.group1)
            {
                apply(interrupt, set);
            }
        }
    }

    fn read_redist(&self, offset: u64) -> u64 {
        let frame = (offset / FRAME_LEN) as usize;
        let inner = offset % FRAME_LEN;
        let Some(cpu) = self.cpus.get(frame) else {
            return 0;
        };

        match inner {
            0x0000 => u64::from(cpu.redist_ctlr),
            0x0004 => IIDR,
            0x0008 => {
                let last = if frame + 1 == self.cpus.len() {
                    1 << 4
                } else {
                    0
                };
                last | ((frame as u64) << 8)
            }
            0x000C => cpu.affinity,
            0x0014 => {
                let children_asleep = if cpu.waker & 2 != 0 { 4 } else { 0 };
                u64::from(cpu.waker | children_asleep)
            }
            0xFFE8 => PIDR2_GICV3,
            0x1_0080 => private_bits(cpu, |i| i.group1),
            0x1_0D00 => private_bits(cpu, |i| i.group_modifier),
            0x1_0100 | 0x1_0180 => private_bits(cpu, |i| i.enabled),
            0x1_0200 | 0x1_0280 => private_bits(cpu, |i| i.pending),
            0x1_0300 | 0x1_0380 => private_bits(cpu, |i| i.active),
            0x1_0400..=0x1_041F => {
                let base = (inner - 0x1_0400) as usize;
                let mut acc = 0u64;
                for i in 0..4 {
                    acc |= u64::from(cpu.private[base + i].priority) << (8 * i);
                }
                acc
            }
            0x1_0C00 => private_config(cpu, 0),
            0x1_0C04 => private_config(cpu, 16),
            _ => 0,
        }
    }

    fn write_redist(&mut self, offset: u64, value: u64) {
        let frame = (offset / FRAME_LEN) as usize;
        let inner = offset % FRAME_LEN;
        let Some(cpu) = self.cpus.get_mut(frame) else {
            return;
        };
        match inner {
            0x0000 => cpu.redist_ctlr = value as u32 & 1,
            0x0014 => cpu.waker = value as u32 & 2,
            0x1_0080 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    interrupt.group1 = (value >> bit) & 1 == 1;
                }
            }
            0x1_0D00 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    interrupt.group_modifier = (value >> bit) & 1 == 1;
                }
            }
            0x1_0100 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    if (value >> bit) & 1 == 1 {
                        interrupt.enabled = true;
                    }
                }
            }
            0x1_0180 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    if (value >> bit) & 1 == 1 {
                        interrupt.enabled = false;
                    }
                }
            }
            0x1_0200 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    if (value >> bit) & 1 == 1 {
                        interrupt.pending = true;
                    }
                }
            }
            0x1_0280 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    if (value >> bit) & 1 == 1 && (interrupt.edge || !interrupt.level) {
                        interrupt.pending = false;
                    }
                }
            }
            0x1_0300 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    if (value >> bit) & 1 == 1 {
                        interrupt.active = true;
                    }
                }
            }
            0x1_0380 => {
                for (bit, interrupt) in cpu.private.iter_mut().enumerate() {
                    if (value >> bit) & 1 == 1 {
                        interrupt.active = false;
                    }
                }
            }
            0x1_0400..=0x1_041F => {
                let index = (inner - 0x1_0400) as usize;
                if index < 32 {
                    cpu.private[index].priority = (value & 0xFF) as u8;
                }
            }
            0x1_0C00 | 0x1_0C04 => {
                let base = if inner == 0x1_0C00 { 0 } else { 16 };
                for i in 0..16usize {
                    let bits = (value >> (2 * i)) & 3;
                    if base + i >= 16 {
                        cpu.private[base + i].edge = bits & 2 != 0;
                    }
                }
            }
            _ => {}
        }
        self.refresh();
    }
}

fn affinity_of(irouter: u64) -> u64 {
    let aff0 = irouter & 0xFF;
    let aff1 = (irouter >> 8) & 0xFF;
    let aff2 = (irouter >> 16) & 0xFF;
    let aff3 = (irouter >> 32) & 0xFF;
    (aff3 << 24) | (aff2 << 16) | (aff1 << 8) | aff0
}

fn private_bits(cpu: &CpuState, get: impl Fn(&Interrupt) -> bool) -> u64 {
    let mut value = 0u64;
    for (bit, interrupt) in cpu.private.iter().enumerate() {
        if get(interrupt) {
            value |= 1 << bit;
        }
    }
    value
}

fn private_config(cpu: &CpuState, base: usize) -> u64 {
    let mut value = 0u64;
    for i in 0..16usize {
        if cpu.private[base + i].edge {
            value |= 2 << (2 * i);
        }
    }
    value
}

impl Device for Gic {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: cpus, spi, irouter, dist_ctlr, dist_typer, any_pending, taken, non_secure)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        (
            self.cpus,
            self.spi,
            self.irouter,
            self.dist_ctlr,
            self.dist_typer,
            self.any_pending,
            self.taken,
            self.non_secure,
        ) = novem_core::state::decode(state)?;
        self.pending_cache
            .iter_mut()
            .for_each(|cached| *cached = None);
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        self.sync_lines();
        self.update_security();
        let word = offset & !3;
        let shift = 8 * (offset & 3);
        let low = u64::from(self.read_word(word));
        match size {
            AccessSize::Double => {
                let high = u64::from(self.read_word(word + 4));
                (low & 0xFFFF_FFFF) | (high << 32)
            }
            other => (low >> shift) & other.mask(),
        }
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        self.invalidate();
        self.update_security();
        let word = offset & !3;
        match size {
            AccessSize::Double => {
                self.write_word(word, value as u32);
                self.write_word(word + 4, (value >> 32) as u32);
            }
            AccessSize::Word => self.write_word(word, value as u32),
            other => {
                let shift = 8 * (offset & 3);
                let mask = other.mask() << shift;
                let current = u64::from(self.read_word(word));
                let merged = (current & !mask) | ((value & other.mask()) << shift);
                self.write_word(word, merged as u32);
            }
        }
    }

    fn reset(&mut self) {
        for cpu in &mut self.cpus {
            let affinity = cpu.affinity;
            *cpu = CpuState::new(affinity);
        }
        for interrupt in &mut self.spi {
            *interrupt = Interrupt::default();
        }
        self.dist_ctlr = 0;
        self.any_pending = false;
        self.invalidate();
    }

    fn as_irq_controller(&mut self) -> Option<&mut dyn IrqController> {
        Some(self)
    }

    fn describe(&self) -> Option<String> {
        if self.dist_len == 0 {
            return None;
        }
        let mut out = format!("dist_ctlr={:#x}\n", self.dist_ctlr);
        for (index, cpu) in self.cpus.iter().enumerate() {
            out.push_str(&format!(
                "cpu{index} pmr={:#x} grpen0={} grpen1={} running={:#x}",
                cpu.pmr,
                cpu.igrpen0,
                cpu.igrpen1,
                cpu.running_priority()
            ));
            for (intid, interrupt) in cpu.private.iter().enumerate() {
                if interrupt.enabled || interrupt.pending {
                    out.push_str(&format!(
                        " [{intid}{}{} p{:#x}]",
                        if interrupt.pending { " pend" } else { "" },
                        if interrupt.active { " act" } else { "" },
                        interrupt.priority
                    ));
                }
            }
            out.push('\n');
        }
        for (index, interrupt) in self.spi.iter().enumerate() {
            if interrupt.enabled || interrupt.pending {
                let intid = index + 32;
                out.push_str(&format!(
                    "spi {intid}{}{}{} p{:#x} g{}{} route={:#x} taken={}\n",
                    if interrupt.enabled { " en" } else { "" },
                    if interrupt.pending { " pend" } else { "" },
                    if interrupt.active { " act" } else { "" },
                    interrupt.priority,
                    u8::from(interrupt.group1),
                    if interrupt.group_modifier { "s" } else { "" },
                    self.irouter[intid],
                    self.taken[intid]
                ));
            }
        }
        Some(out)
    }
}

impl IrqController for Gic {
    fn cpu_count(&self) -> usize {
        self.cpus.len()
    }

    fn irq_pending(&mut self, cpu: usize) -> bool {
        self.pending_for(cpu).0
    }

    fn lines_changed(&self) -> bool {
        self.lines.as_ref().is_some_and(|lines| lines.is_dirty())
    }

    fn fiq_pending(&mut self, cpu: usize) -> bool {
        self.pending_for(cpu).1
    }

    fn set_ppi_level(&mut self, cpu: usize, intid: u32, level: bool) {
        if intid >= 32 {
            return;
        }
        let Some(state) = self.cpus.get_mut(cpu) else {
            return;
        };
        let interrupt = &mut state.private[intid as usize];
        if self.trace_ppi {
            novem_core::diag::trace(format_args!(
                "ppi {intid} level={level} pending={}",
                interrupt.pending
            ));
        }
        interrupt.level = level;
        if interrupt.edge {
            if level {
                interrupt.pending = true;
            }
        } else {
            interrupt.pending = level;
        }
        self.refresh();
    }

    fn sysreg_read(&mut self, cpu: usize, reg: IccReg) -> u64 {
        self.sync_lines();
        if matches!(reg, IccReg::Iar0 | IccReg::Iar1) {
            self.invalidate();
        }
        let trace = self.trace_icc;
        let Some(state) = self.cpus.get(cpu) else {
            return SPURIOUS;
        };
        match reg {
            IccReg::Pmr => u64::from(state.pmr),
            IccReg::Bpr0 => u64::from(state.bpr0),
            IccReg::Bpr1 => u64::from(state.bpr1),
            IccReg::Ctlr => u64::from(state.ctlr),
            IccReg::Igrpen0 => u64::from(state.igrpen0),
            IccReg::Igrpen1 => u64::from(state.igrpen1),
            IccReg::Sre => u64::from(state.sre | 1),
            IccReg::Rpr => u64::from(state.running_priority()),
            IccReg::Ap0r(i) => u64::from(state.ap0r[(i & 3) as usize]),
            IccReg::Ap1r(i) => u64::from(state.ap1r[(i & 3) as usize]),
            IccReg::Hppir0 => self
                .highest_pending(cpu, false)
                .map_or(SPURIOUS, |(id, _)| u64::from(id)),
            IccReg::Hppir1 => self
                .highest_pending(cpu, true)
                .map_or(SPURIOUS, |(id, _)| u64::from(id)),
            IccReg::Iar0 => {
                let value = self.acknowledge(cpu, false);
                if trace {
                    novem_core::diag::trace(format_args!("cpu{cpu} icc iar0 -> {value:#x}"));
                }
                value
            }
            IccReg::Iar1 => {
                let value = self.acknowledge(cpu, true);
                if trace {
                    novem_core::diag::trace(format_args!("cpu{cpu} icc iar1 -> {value:#x}"));
                }
                value
            }
            IccReg::Eoir0
            | IccReg::Eoir1
            | IccReg::Dir
            | IccReg::Sgi0r
            | IccReg::Sgi1r
            | IccReg::Asgi1r => 0,
        }
    }

    fn sysreg_write(&mut self, cpu: usize, reg: IccReg, value: u64) {
        // An end of interrupt must see the line as it is now.
        self.sync_lines();
        self.invalidate();
        let trace = self.trace_icc;
        let Some(state) = self.cpus.get_mut(cpu) else {
            return;
        };
        match reg {
            IccReg::Pmr => state.pmr = (value & 0xFF) as u8,
            IccReg::Bpr0 => state.bpr0 = (value & 0x7) as u8,
            IccReg::Bpr1 => state.bpr1 = (value & 0x7) as u8,
            IccReg::Ctlr => {
                // PRIbits reads back as the implemented priority bits, minus one.
                let mut ctlr = value as u32 & !(0x7 << 8);
                ctlr |= (self.priority_bits - 1) << 8;
                state.ctlr = ctlr;
            }
            IccReg::Igrpen0 => state.igrpen0 = value & 1 != 0,
            IccReg::Igrpen1 => state.igrpen1 = value & 1 != 0,
            IccReg::Sre => state.sre = value as u32 & 0xF,
            IccReg::Ap0r(i) => state.ap0r[(i & 3) as usize] = value as u32,
            IccReg::Ap1r(i) => state.ap1r[(i & 3) as usize] = value as u32,
            IccReg::Eoir0 => {
                if trace {
                    novem_core::diag::trace(format_args!("cpu{cpu} icc eoir0 <- {value:#x}"));
                }
                self.eoi(cpu, (value & 0xFFFFFF) as u32, false)
            }
            IccReg::Eoir1 => {
                if trace {
                    novem_core::diag::trace(format_args!("cpu{cpu} icc eoir1 <- {value:#x}"));
                }
                self.eoi(cpu, (value & 0xFFFFFF) as u32, true)
            }
            IccReg::Dir => {
                if trace {
                    novem_core::diag::trace(format_args!("icc dir <- {value:#x}"));
                }
                self.deactivate(cpu, (value & 0xFFFFFF) as u32)
            }
            IccReg::Sgi0r => self.write_sgi(cpu, value, false),
            IccReg::Sgi1r | IccReg::Asgi1r => self.write_sgi(cpu, value, true),
            IccReg::Iar0 | IccReg::Iar1 | IccReg::Hppir0 | IccReg::Hppir1 | IccReg::Rpr => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gic() -> Gic {
        Gic::new("gic", &[0, 1, 2, 3])
    }

    #[test]
    fn redistributor_frames_report_their_affinity() {
        let mut g = Gic::new("gic", &[0, 1, 2, 3]);
        for frame in 0..4u64 {
            let base = REDIST_BASE + frame * FRAME_LEN;
            assert_eq!(g.read(base + 0x000C, AccessSize::Word), frame);
            let last = g.read(base + 0x0008, AccessSize::Word) & 0x10;
            assert_eq!(last, if frame == 3 { 0x10 } else { 0 });
            assert_eq!(g.read(base + 0xFFE8, AccessSize::Word), 0x30);
        }
    }

    #[test]
    fn kernel_probe_sequence_finds_the_boot_cpu_frame() {
        let mut g = gic();
        assert_eq!(g.read(0x0004, AccessSize::Word) & 0x1F, 15);
        assert_eq!((g.read(0x0004, AccessSize::Word) & 0x1F) + 1, 16);
        assert_eq!(g.read(0xFFE8, AccessSize::Word) & 0xF0, 0x30);
        // Wake the redistributor: the driver waits for ChildrenAsleep to clear.
        let waker = REDIST_BASE + 3 * FRAME_LEN + 0x0014;
        g.write(waker, AccessSize::Word, 0);
        assert_eq!(g.read(waker, AccessSize::Word) & 4, 0);
    }

    #[test]
    fn loader_block_reports_the_boot_cpu_affinity() {
        let mut g = Gic::redistributor_only("gic-loader", 3);
        let typer = g.read(0x0008, AccessSize::Double);
        assert_eq!(
            typer >> 32,
            3,
            "U-Boot compares TYPER[63:32] with its MPIDR"
        );
        assert_eq!(g.read(0xFFE8, AccessSize::Word) & 0xF0, 0x30);
    }

    #[test]
    fn a_ppi_reaches_the_cpu_interface() {
        let mut g = gic();
        let sgi = REDIST_BASE + 3 * FRAME_LEN + 0x1_0000;
        g.write(sgi + 0x80, AccessSize::Word, 0xFFFF_FFFF);
        g.write(sgi + 0x400 + 14, AccessSize::Byte, 0x80);
        g.write(sgi + 0x100, AccessSize::Word, 1 << 14);
        g.sysreg_write(3, IccReg::Pmr, 0xF0);
        g.sysreg_write(3, IccReg::Igrpen1, 1);
        assert!(!g.irq_pending(3));
        g.set_ppi_level(3, 14, true);
        assert!(g.irq_pending(3));
        assert_eq!(g.sysreg_read(3, IccReg::Hppir1), 14);
        assert_eq!(g.sysreg_read(3, IccReg::Iar1), 14);
        assert!(
            !g.irq_pending(3),
            "acknowledged interrupts are no longer pending"
        );
        g.sysreg_write(3, IccReg::Eoir1, 14);
        g.set_ppi_level(3, 14, false);
        assert!(!g.irq_pending(3));
    }

    #[test]
    fn priority_masking_and_group_selection() {
        let mut g = gic();
        let sgi = REDIST_BASE + 3 * FRAME_LEN + 0x1_0000;
        g.write(sgi + 0x80, AccessSize::Word, 0);
        g.write(sgi + 0x400 + 14, AccessSize::Byte, 0x80);
        g.write(sgi + 0x100, AccessSize::Word, 1 << 14);
        g.sysreg_write(3, IccReg::Pmr, 0xF0);
        g.sysreg_write(3, IccReg::Igrpen1, 1);
        g.sysreg_write(3, IccReg::Igrpen0, 1);
        g.set_ppi_level(3, 14, true);
        assert!(
            !g.irq_pending(3),
            "group 0 interrupts are not signalled as IRQ"
        );
        assert!(g.fiq_pending(3));
    }

    #[test]
    fn distributor_spi_enable_and_route() {
        let mut g = gic();
        g.write(0x0080 + 4 * (64 / 32), AccessSize::Word, 1 << (64 % 32));
        g.write(0x0100 + 4 * (64 / 32), AccessSize::Word, 1 << (64 % 32));
        g.write(0x0400 + 64, AccessSize::Byte, 0x40);
        g.write(0x6000 + 8 * 64, AccessSize::Double, 3);
        g.sysreg_write(3, IccReg::Pmr, 0xF0);
        g.sysreg_write(3, IccReg::Igrpen1, 1);
        assert!(!g.irq_pending(3));
        g.write(0x0200 + 4 * (64 / 32), AccessSize::Word, 1 << (64 % 32));
        assert!(g.irq_pending(3));
        assert_eq!(g.sysreg_read(3, IccReg::Iar1), 64);
    }

    #[test]
    fn spi_priorities_land_on_their_interrupt() {
        let mut g = gic();
        g.write(0x0400 + 351, AccessSize::Byte, 0xA0);
        g.write(0x0400 + 64, AccessSize::Word, 0x1020_3040);
        assert_eq!(g.priority(351), 0xA0);
        assert_eq!(g.priority(64), 0x40);
        assert_eq!(g.priority(67), 0x10);
        assert_eq!(g.read(0x0400 + 348, AccessSize::Word), 0xA000_0000);
    }

    #[test]
    fn clearing_a_level_interrupt_keeps_it_pending_while_asserted() {
        let lines = novem_core::irq::IrqLines::new();
        let mut g = gic().with_lines(lines.clone());
        g.write(0x0080 + 4 * (351 / 32), AccessSize::Word, 1 << (351 % 32));
        g.write(0x6000 + 8 * 351, AccessSize::Double, 3);
        g.sysreg_write(3, IccReg::Pmr, 0xF0);
        g.sysreg_write(3, IccReg::Igrpen1, 1);
        lines.set(351, true);
        // Clear pending, then enable: the firmware's usual order.
        g.write(0x0280 + 4 * (351 / 32), AccessSize::Word, 1 << (351 % 32));
        g.write(0x0100 + 4 * (351 / 32), AccessSize::Word, 1 << (351 % 32));
        assert_eq!(g.sysreg_read(3, IccReg::Iar1), 351);
        g.sysreg_write(3, IccReg::Eoir1, 351);
        lines.set(351, false);
        assert!(!g.irq_pending(3));
    }

    #[test]
    fn eoi_mode_one_keeps_the_interrupt_active_until_dir() {
        let mut g = gic();
        let sgi = REDIST_BASE + 3 * FRAME_LEN + 0x1_0000;
        g.write(sgi + 0x80, AccessSize::Word, 0xFFFF_FFFF);
        g.write(sgi + 0x400 + 14, AccessSize::Byte, 0x80);
        g.write(sgi + 0x100, AccessSize::Word, 1 << 14);
        g.sysreg_write(3, IccReg::Pmr, 0xF0);
        g.sysreg_write(3, IccReg::Igrpen1, 1);
        g.sysreg_write(3, IccReg::Ctlr, 1 << 1);
        g.set_ppi_level(3, 14, true);
        assert_eq!(g.sysreg_read(3, IccReg::Iar1), 14);
        g.sysreg_write(3, IccReg::Eoir1, 14);
        assert_eq!(g.sysreg_read(3, IccReg::Rpr), 0xFF);
        g.sysreg_write(3, IccReg::Dir, 14);
        assert!(!g.interrupt(14).unwrap().active);
    }
}

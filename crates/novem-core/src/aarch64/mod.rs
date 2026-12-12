// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! An ARMv8.0-A (AArch64) interpreter, enough to bring up U-Boot and Linux.
//!
//! The S9's SoC carries four Cortex-A53 cores. This core models the boot CPU
//! with the pieces the boot chain needs: the MMU with block and page
//! mappings, the exception model, exclusive monitors, the generic timer and
//! the GICv3 CPU interface registers.

mod exec;
#[allow(unsafe_code)]
mod fast;
mod fp;
#[allow(unsafe_code)]
mod jit;
mod mmu;
mod neon;
mod saved;
mod simd;
mod spin;
mod sysreg;
mod timer;

pub use mmu::TlbStats;

use std::fmt;

use crate::bus::{AccessSize, Bus, BusError};
use crate::cpu::{Cpu, CpuFault};
use crate::sched::Cycles;

use mmu::{Access, Tlb};
use timer::Timer;

const HISTORY_LEN: usize = 32;
/// Cycles a WFE sleeps before it wakes. The architecture lets WFE wake at
/// any time, so firmware always re-checks its condition; sleeping this long
/// hands the rest of a slice to the other cores.
const WFE_SLEEP: Cycles = 4096;
/// How long `step` sleeps in WFI with no timer armed. `run_for` cuts it to
/// the end of the slice.
const WFI_SLEEP: Cycles = 1 << 20;

/// PPI numbers the generic timer drives, from the S9 device tree.
// GICv3 numbers the redistributor's private interrupts as SGIs 0-15 and
// PPIs 16-31, so the arch timer PPIs the DT lists as 10/11/13/14 arrive as
// intids 26/27/29/30.
pub const TIMER_PPI_PHYS: u32 = 30;
pub const TIMER_PPI_VIRT: u32 = 27;
pub const TIMER_PPI_HYP: u32 = 26;
pub const TIMER_PPI_SECURE: u32 = 29;

/// Where a trap came from, and what the core should do about it.
#[derive(Debug)]
pub(crate) enum Trap {
    /// Take a synchronous exception with this ESR and optional FAR.
    Sync { esr: u64, far: Option<u64> },
    /// The firmware asked the machine to stop.
    Halt(String),
    /// The emulator can't continue.
    Fault(CpuFault),
}

impl From<BusError> for Trap {
    fn from(err: BusError) -> Self {
        Self::Fault(CpuFault::Bus(err))
    }
}

impl Trap {
    pub(crate) fn undefined() -> Self {
        Self::Sync { esr: 0, far: None }
    }

    pub(crate) fn unimplemented(pc: u64, word: u32, what: &str) -> Self {
        Self::Fault(CpuFault::Unimplemented {
            pc,
            what: format!("{what} ({word:#010x})"),
        })
    }

    /// Exception classes: 0x20/0x24 report an abort from a lower exception
    /// level, 0x21/0x25 one taken without a change in exception level.
    pub(crate) fn data_abort(fsc: u64, write: bool, far: u64) -> Self {
        Self::Sync {
            esr: (0x25 << 26) | (u64::from(write) << 6) | (fsc & 0x3F),
            far: Some(far),
        }
    }

    pub(crate) fn instruction_abort(fsc: u64, far: u64) -> Self {
        Self::Sync {
            esr: (0x21 << 26) | (fsc & 0x3F),
            far: Some(far),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExceptionKind {
    Sync,
    Irq,
    Fiq,
}

impl ExceptionKind {
    fn vector_offset(self, from_lower: bool, sp_was_el0: bool) -> u64 {
        let slot = match self {
            Self::Sync => 0,
            Self::Irq => 1,
            Self::Fiq => 2,
        };
        let base = if from_lower {
            0x400
        } else if sp_was_el0 {
            0x000
        } else {
            0x200
        };
        base + slot * 0x80
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct Exclusive {
    addr: u64,
    size: AccessSize,
}

#[derive(Debug, Clone)]
pub struct Aarch64Config {
    /// MPIDR affinity of the CPU this core models.
    pub affinity: u64,
    /// Machine clock, used to turn the generic timer counter into cycles.
    pub cpu_hz: u64,
    /// Generic timer frequency reported after reset.
    pub counter_hz: u64,
    /// MIDR value; the S9's cores are Cortex-A53 r0p4.
    pub midr: u64,
}

impl Default for Aarch64Config {
    fn default() -> Self {
        Self {
            affinity: 3,
            cpu_hz: 1_000_000_000,
            counter_hz: 25_000_000,
            midr: 0x410F_D034,
        }
    }
}

pub struct Aarch64 {
    pub(crate) x: [u64; 31],
    pub(crate) sp: [u64; 4],
    pub(crate) pc: u64,
    /// The 32 SIMD and floating-point registers.
    pub(crate) simd: [u128; 32],
    /// Whether FP and SIMD instructions run without a trap, for translated
    /// code. Worked out when a block starts and after every instruction the
    /// interpreter runs for one.
    pub(crate) fp_allowed: bool,

    pub(crate) n: bool,
    pub(crate) z: bool,
    pub(crate) c: bool,
    pub(crate) v: bool,
    pub(crate) daif: u8,
    pub(crate) el: u8,
    pub(crate) sp_sel: bool,
    pub(crate) pan: bool,
    pub(crate) uao: bool,
    pub(crate) ssbs: bool,
    pub(crate) tco: bool,
    pub(crate) dit: bool,
    pub(crate) wfi: bool,
    pub(crate) wfe: bool,

    pub(crate) elr: [u64; 4],
    pub(crate) spsr: [u64; 4],
    pub(crate) vbar: [u64; 4],
    pub(crate) esr: [u64; 4],
    pub(crate) far: [u64; 4],
    pub(crate) sctlr: [u64; 4],
    pub(crate) cpacr: [u64; 4],
    pub(crate) cptr: [u64; 4],
    pub(crate) ttbr0: [u64; 4],
    pub(crate) ttbr1: [u64; 4],
    pub(crate) tcr: [u64; 4],
    pub(crate) mair: [u64; 4],
    pub(crate) contextidr: [u64; 4],
    pub(crate) tpidr: [u64; 4],
    pub(crate) tpidr_el0: u64,
    pub(crate) scr: u64,
    pub(crate) hcr: u64,
    pub(crate) cntkctl: u64,
    pub(crate) cnthctl: u64,
    pub(crate) cntvoff: u64,
    pub(crate) cntfrq: u64,
    pub(crate) fpcr: u64,
    pub(crate) fpsr: u64,
    /// Registers the core stores but does not model: hypervisor, debug, trace
    /// and performance-monitoring state.
    pub(crate) scratch: std::collections::BTreeMap<u32, u64>,

    pub(crate) id_aa64pfr0: u64,
    pub(crate) id_aa64pfr1: u64,
    pub(crate) id_aa64isar0: u64,
    pub(crate) id_aa64isar1: u64,
    pub(crate) id_aa64mmfr0: u64,
    pub(crate) id_aa64mmfr1: u64,
    pub(crate) ctr_el0: u64,
    pub(crate) clidr_el1: u64,
    pub(crate) ccsidr_el1: u64,
    pub(crate) csselr_el1: u64,
    pub(crate) dczid_el0: u64,

    pub(crate) timers: [Timer; 4],
    /// Machine cycle from which a timer can next change level.
    pub(crate) timer_check_at: Cycles,
    /// Host pointers for recently used RAM pages.
    fast: fast::FastMap,
    pub(crate) exclusive: Option<Exclusive>,
    pub(crate) irq_line: bool,
    pub(crate) fiq_line: bool,
    pub(crate) irq_pending: bool,
    pub(crate) fiq_pending: bool,
    /// Set when the interrupt controller may have changed its answer: at the
    /// start of a slice, after device and system register accesses,
    /// exceptions and timer changes. Nothing else can change it, so the
    /// core only asks then.
    pub(crate) poll_due: bool,
    pub(crate) tlb: Tlb,
    pub(crate) config: Aarch64Config,
    pub(crate) now: Cycles,
    pub(crate) instructions: u64,
    pub(crate) undefined_count: u64,
    pub(crate) interrupts_taken: u64,
    history: [(u64, u32); HISTORY_LEN],
    history_pos: usize,
    traced_zero: bool,
    trace_pc: std::collections::HashSet<u64>,
    /// Only trace `trace_pc` hits whose x0 has this value.
    trace_x0: Option<u64>,
    /// Diagnostic switches, sampled once so the hot path never reads the
    /// environment.
    pub(crate) no_tlb: bool,
    /// `NOVEM_NO_SPIN_SKIP`: run idle loops instruction by instruction.
    no_spin_skip: bool,
    pub(crate) tlb_check: bool,
    pub(crate) trace_mem: Option<u64>,
    pub(crate) trace_sp: bool,
    pub(crate) watch: bool,
    pub(crate) trace_el: bool,
    pub(crate) trace_irq: bool,
    pub(crate) trace_neg: bool,
    pub(crate) trace_exc: bool,
    pub(crate) trace_zero: bool,
    pub(crate) trace_svc: bool,
    pub(crate) trace_tlbi: bool,
    pub(crate) trace_timer: bool,
    pub(crate) trace_undef: bool,
    pub(crate) trace_walk: Option<u64>,
    /// Addresses of firmware printf-style functions; reaching one prints the
    /// formatted message to the trace output.
    /// `NOVEM_PRINTF=pc[/n],...`: print a printf-style call at `pc` whose
    /// format string is in register `n` (default 0).
    printf_hooks: Vec<(u64, usize)>,
    /// `NOVEM_POKE=pc:address:value`: store a 16-bit value at a physical
    /// address whenever an instruction at `pc` runs. A debugging aid for
    /// turning on firmware log flags.
    pokes: Vec<(u64, u64, u16)>,
    trace_exceptions: bool,
    trace_waits: bool,
    /// Bumped by anything an instruction does beyond registers and RAM
    /// reads: stores, device and system register accesses, exceptions.
    pub(crate) effects: u64,
    spin: spin::SpinDetector,
    /// The block translator, made on first use. `NOVEM_NO_JIT` turns it
    /// off, and so does any diagnostic hook that needs every instruction.
    jit: Option<Box<jit::Jit>>,
    /// Where a reset starts the core, from [`Aarch64::set_reset_vector`].
    reset_vector: u64,
    jit_wanted: bool,
}

impl fmt::Debug for Aarch64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Aarch64")
            .field("pc", &format_args!("{:#x}", self.pc))
            .field("el", &self.el)
            .field("instructions", &self.instructions)
            .finish()
    }
}

/// PSTATE as a packed SPSR value.
fn pack_pstate(state: &Aarch64) -> u64 {
    let mut value = (u64::from(state.el) << 2) | u64::from(state.sp_sel);
    value |= u64::from(state.n) << 31;
    value |= u64::from(state.z) << 30;
    value |= u64::from(state.c) << 29;
    value |= u64::from(state.v) << 28;
    value |= u64::from(state.pan) << 22;
    value |= u64::from(state.ssbs) << 23;
    value |= u64::from(state.uao) << 24;
    value |= u64::from(state.dit) << 25;
    value |= u64::from(state.tco) << 26;
    value |= u64::from(state.daif & 0xF) << 6;
    value
}

impl Aarch64 {
    pub fn new(config: Aarch64Config) -> Self {
        let affinity = config.affinity;
        let mut cpu = Self {
            x: [0; 31],
            sp: [0; 4],
            pc: 0,
            simd: [0; 32],
            fp_allowed: false,
            n: false,
            z: false,
            c: false,
            v: false,
            daif: 0xF,
            el: 3,
            sp_sel: true,
            pan: false,
            uao: false,
            ssbs: false,
            tco: false,
            dit: false,
            wfi: false,
            wfe: false,
            elr: [0; 4],
            spsr: [0; 4],
            vbar: [0; 4],
            esr: [0; 4],
            far: [0; 4],
            sctlr: [0x30C5_0830; 4],
            cpacr: [0; 4],
            cptr: [0; 4],
            ttbr0: [0; 4],
            ttbr1: [0; 4],
            tcr: [0; 4],
            mair: [0; 4],
            contextidr: [0; 4],
            tpidr: [0; 4],
            tpidr_el0: 0,
            scr: 0,
            hcr: 0,
            cntkctl: 0,
            cnthctl: 0,
            cntvoff: 0,
            cntfrq: config.counter_hz,
            fpcr: 0,
            fpsr: 0,
            scratch: std::collections::BTreeMap::new(),
            // AArch64 at every exception level, no FP/SIMD: the core doesn't
            // implement the SIMD instructions yet, and reporting them keeps
            // the kernel from using them.
            id_aa64pfr0: 0x0000_0000_0000_1111,
            id_aa64pfr1: 0,
            id_aa64isar0: 0,
            id_aa64isar1: 0,
            // Cortex-A53's reset value: 40-bit physical addresses, 16-bit
            // ASIDs, 4 KB and 64 KB granules.
            id_aa64mmfr0: 0x1122,
            id_aa64mmfr1: 0,
            ctr_el0: 0x0004_0004,
            clidr_el1: 0,
            ccsidr_el1: 0,
            csselr_el1: 0,
            dczid_el0: 4,
            timers: [
                Timer::new(TIMER_PPI_PHYS),
                Timer::new(TIMER_PPI_VIRT),
                Timer::new(TIMER_PPI_HYP),
                Timer::new(TIMER_PPI_SECURE),
            ],
            timer_check_at: 0,
            fast: fast::FastMap::new(),
            exclusive: None,
            irq_line: false,
            fiq_line: false,
            irq_pending: false,
            fiq_pending: false,
            poll_due: true,
            tlb: Tlb::new(),
            config,
            now: 0,
            instructions: 0,
            undefined_count: 0,
            interrupts_taken: 0,
            history: [(0, 0); HISTORY_LEN],
            history_pos: 0,
            traced_zero: false,
            trace_pc: std::env::var("NOVEM_TRACE_PC")
                .ok()
                .map(|v| {
                    v.split(',')
                        .filter_map(|a| {
                            u64::from_str_radix(a.trim().trim_start_matches("0x"), 16).ok()
                        })
                        .collect()
                })
                .unwrap_or_default(),
            trace_x0: std::env::var("NOVEM_TRACE_X0")
                .ok()
                .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()),
            no_tlb: std::env::var_os("NOVEM_NO_TLB").is_some(),
            no_spin_skip: std::env::var_os("NOVEM_NO_SPIN_SKIP").is_some(),
            tlb_check: std::env::var_os("NOVEM_TLB_CHECK").is_some(),
            trace_mem: std::env::var("NOVEM_TRACE_MEM")
                .ok()
                .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()),
            trace_sp: std::env::var_os("NOVEM_TRACE_SP").is_some(),
            watch: std::env::var_os("NOVEM_WATCH").is_some(),
            trace_el: std::env::var_os("NOVEM_TRACE_EL").is_some(),
            trace_irq: std::env::var_os("NOVEM_TRACE_IRQ").is_some(),
            trace_neg: std::env::var_os("NOVEM_TRACE_NEG").is_some(),
            trace_exc: std::env::var_os("NOVEM_TRACE_EXC").is_some(),
            trace_zero: std::env::var_os("NOVEM_TRACE_ZERO").is_some(),
            trace_svc: std::env::var_os("NOVEM_TRACE_SVC").is_some(),
            trace_tlbi: std::env::var_os("NOVEM_TRACE_TLBI").is_some(),
            trace_timer: std::env::var_os("NOVEM_TRACE_TIMER").is_some(),
            trace_undef: std::env::var_os("NOVEM_TRACE_UNDEF").is_some(),
            trace_walk: std::env::var("NOVEM_TRACE_WALK")
                .ok()
                .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()),
            printf_hooks: std::env::var("NOVEM_PRINTF")
                .ok()
                .map(|v| {
                    v.split(',')
                        .filter_map(|hook| {
                            let (pc, reg) = hook.split_once('/').unwrap_or((hook, "0"));
                            let pc =
                                u64::from_str_radix(pc.trim().trim_start_matches("0x"), 16).ok()?;
                            Some((pc, reg.trim().parse().ok()?))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            trace_waits: std::env::var_os("NOVEM_TRACE_WAITS").is_some(),
            effects: 0,
            spin: spin::SpinDetector::default(),
            jit: None,
            reset_vector: 0,
            jit_wanted: std::env::var_os("NOVEM_NO_JIT").is_none(),
            pokes: std::env::var("NOVEM_POKE")
                .ok()
                .map(|v| {
                    let hex =
                        |a: &str| u64::from_str_radix(a.trim().trim_start_matches("0x"), 16).ok();
                    v.split(',')
                        .filter_map(|poke| {
                            let mut parts = poke.split(':');
                            Some((
                                hex(parts.next()?)?,
                                hex(parts.next()?)?,
                                hex(parts.next()?)? as u16,
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            trace_exceptions: std::env::var("NOVEM_TRACE_EXC")
                .is_ok_and(|cpus| cpus.split(',').any(|c| c.trim() == affinity.to_string())),
        };
        cpu.reset_state();
        cpu
    }

    fn reset_state(&mut self) {
        self.el = 3;
        self.sp_sel = true;
        self.daif = 0xF;
        self.n = false;
        self.z = false;
        self.c = false;
        self.v = false;
        self.wfi = false;
        self.wfe = false;
        self.exclusive = None;
        self.irq_pending = false;
        self.fiq_pending = false;
        self.tlb.invalidate_all();
        self.cntfrq = self.config.counter_hz;
        for timer in &mut self.timers {
            timer.reset();
        }
        self.timer_check_at = 0;
    }

    /// Every register back to its value out of a cold reset, translated
    /// code and cached pages dropped. The instruction counts carry on, so
    /// a machine's totals keep growing across power cycles.
    fn cold_reset(&mut self) {
        let mut fresh = Self::new(self.config.clone());
        fresh.instructions = self.instructions;
        fresh.undefined_count = self.undefined_count;
        fresh.interrupts_taken = self.interrupts_taken;
        fresh.effects = self.effects;
        fresh.reset_vector = self.reset_vector;
        *self = fresh;
    }

    /// Sets the address the core starts executing from after reset.
    pub fn set_reset_vector(&mut self, addr: u64) {
        self.reset_vector = addr;
        self.pc = addr;
    }

    /// Puts the core at `el` with SP_ELx selected and interrupts masked, the
    /// state a loader leaves when it drops to a lower level with ERET.
    pub fn set_exception_level(&mut self, el: u8) {
        self.el = el.min(3);
        self.sp_sel = true;
        self.daif = 0xF;
    }

    pub fn config(&self) -> &Aarch64Config {
        &self.config
    }

    pub fn instructions(&self) -> u64 {
        self.instructions
    }

    pub fn current_el(&self) -> u8 {
        self.el
    }

    pub fn tlb_stats(&self) -> TlbStats {
        self.tlb.stats
    }

    pub fn register(&self, index: usize) -> u64 {
        if index >= 31 {
            self.sp()
        } else {
            self.x[index]
        }
    }

    pub fn undefined_count(&self) -> u64 {
        self.undefined_count
    }

    /// The last instructions executed, oldest first. Useful when a fault
    /// stops the machine.
    pub fn recent_instructions(&self) -> Vec<(u64, u32)> {
        let mut out = Vec::with_capacity(HISTORY_LEN);
        for i in 0..HISTORY_LEN {
            let idx = (self.history_pos + i) % HISTORY_LEN;
            if self.history[idx].1 != 0 {
                out.push(self.history[idx]);
            }
        }
        out
    }

    pub(crate) fn sp(&self) -> u64 {
        if self.el == 0 || !self.sp_sel {
            self.sp[0]
        } else {
            self.sp[self.el as usize]
        }
    }

    pub(crate) fn set_sp(&mut self, value: u64) {
        if value >> 63 == 1 && self.trace_sp {
            crate::diag::trace(format_args!("sp <- {value:#x} at pc={:#x}", self.pc));
        }
        if self.el == 0 || !self.sp_sel {
            self.sp[0] = value;
        } else {
            self.sp[self.el as usize] = value;
        }
    }

    pub(crate) fn rd(&self, reg: u32) -> u64 {
        if reg == 31 { 0 } else { self.x[reg as usize] }
    }

    pub(crate) fn wr(&mut self, reg: u32, value: u64) {
        if reg != 31 {
            if (reg == 19 || reg == 20) && value >> 31 == 1 && self.watch {
                crate::diag::trace(format_args!("x{reg} <- {value:#x} at pc={:#x}", self.pc));
            }
            self.x[reg as usize] = value;
        }
    }

    pub(crate) fn wr_sf(&mut self, reg: u32, value: u64, sf: bool) {
        if sf {
            self.wr(reg, value);
        } else {
            self.wr(reg, value & 0xFFFF_FFFF);
        }
    }

    pub(crate) fn set_flags(&mut self, n: bool, z: bool, c: bool, v: bool) {
        self.n = n;
        self.z = z;
        self.c = c;
        self.v = v;
    }

    pub(crate) fn condition_holds(&self, cond: u32) -> bool {
        let (n, z, c, v) = (self.n, self.z, self.c, self.v);
        let base = match cond >> 1 {
            0b000 => z,
            0b001 => c,
            0b010 => n,
            0b011 => v,
            0b100 => c && !z,
            0b101 => n == v,
            0b110 => (n == v) && !z,
            _ => true,
        };
        // NV (0b1111) means "always", like AL.
        base != (cond & 1 == 1 && cond != 0xF)
    }

    pub(crate) fn daif_masked(&self, mask: u8) -> bool {
        self.daif & mask != 0
    }

    /// True if a pending interrupt is not masked, so the core takes it
    /// before the next instruction.
    pub(crate) fn interrupt_deliverable(&self) -> bool {
        (self.irq_pending && !self.daif_masked(0b0010))
            || (self.fiq_pending && !self.daif_masked(0b0001))
    }

    fn record(&mut self, pc: u64, word: u32) {
        self.history[self.history_pos] = (pc, word);
        self.history_pos = (self.history_pos + 1) % HISTORY_LEN;
    }

    /// Physical counter value, derived from machine cycles.
    pub(crate) fn counter(&self) -> u64 {
        if self.config.cpu_hz == 0 || self.cntfrq == 0 {
            return 0;
        }
        let cycles = u128::from(self.now);
        (cycles * u128::from(self.cntfrq) / u128::from(self.config.cpu_hz)) as u64
    }

    pub(crate) fn virtual_counter(&self) -> u64 {
        self.counter().wrapping_sub(self.cntvoff)
    }

    fn update_timers(&mut self, bus: &mut Bus) {
        let phys = self.counter();
        let virt = phys.wrapping_sub(self.cntvoff);
        let mut changed = [false; 4];
        let mut levels = [false; 4];
        for (index, timer) in self.timers.iter_mut().enumerate() {
            let now = if index == 1 { virt } else { phys };
            let expired = timer.enabled && now >= timer.deadline;
            timer.expired = expired;
            let level = expired && !timer.masked;
            if level != timer.level {
                timer.level = level;
                changed[index] = true;
                levels[index] = level;
            }
        }
        self.timer_check_at = self.next_timer_change();
        if !changed.iter().any(|c| *c) {
            return;
        }
        self.poll_due = true;
        let cpu = self.config.affinity as usize;
        if let Some(gic) = bus.irq_controller_mut() {
            for index in 0..4 {
                if changed[index] {
                    let intid = self.timers[index].intid;
                    gic.set_ppi_level(cpu, intid, levels[index]);
                }
            }
        }
    }

    /// The machine cycle at which the earliest enabled, unexpired timer
    /// fires. Levels can't change before then unless a register is written.
    fn next_timer_change(&self) -> Cycles {
        if self.config.cpu_hz == 0 || self.cntfrq == 0 {
            return Cycles::MAX;
        }
        let mut earliest = Cycles::MAX;
        for (index, timer) in self.timers.iter().enumerate() {
            if !timer.enabled || timer.expired {
                continue;
            }
            let phys = if index == 1 {
                timer.deadline.wrapping_add(self.cntvoff)
            } else {
                timer.deadline
            };
            let cycles = (u128::from(phys) * u128::from(self.config.cpu_hz))
                .div_ceil(u128::from(self.cntfrq));
            earliest = earliest.min(Cycles::try_from(cycles).unwrap_or(Cycles::MAX));
        }
        earliest
    }

    /// Cycles until the earliest armed timer, used to idle instead of spin.
    fn next_timer_cycles(&self) -> Option<u64> {
        let phys = self.counter();
        let virt = phys.wrapping_sub(self.cntvoff);
        let mut earliest: Option<u64> = None;
        for (index, timer) in self.timers.iter().enumerate() {
            if !timer.enabled || timer.masked {
                continue;
            }
            let now = if index == 1 { virt } else { phys };
            let ticks = timer.deadline.saturating_sub(now);
            let cycles = (u128::from(ticks) * u128::from(self.config.cpu_hz)
                / u128::from(self.cntfrq.max(1))) as u64;
            earliest = Some(earliest.map_or(cycles, |e| e.min(cycles)));
        }
        earliest
    }

    fn poll_interrupts(&mut self, bus: &mut Bus) {
        let cpu = self.config.affinity as usize;
        let Some(gic) = bus.irq_controller_mut() else {
            self.irq_pending = self.irq_line;
            self.fiq_pending = self.fiq_line;
            return;
        };
        self.irq_pending = self.irq_line || gic.irq_pending(cpu);
        self.fiq_pending = self.fiq_line || gic.fiq_pending(cpu);
    }

    fn interrupt_target(&self, fiq: bool) -> u8 {
        match self.el {
            3 => 3,
            2 => 2,
            _ => {
                let routed = if fiq {
                    self.hcr & (1 << 3) != 0
                } else {
                    self.hcr & (1 << 4) != 0
                };
                let tge = self.hcr & (1 << 27) != 0;
                if self.el == 0 && (routed || tge) {
                    2
                } else {
                    1
                }
            }
        }
    }

    fn sync_target(&self) -> u8 {
        match self.el {
            3 => 3,
            2 => 2,
            0 if self.hcr & (1 << 27) != 0 => 2,
            _ => 1,
        }
    }

    fn take_exception(
        &mut self,
        kind: ExceptionKind,
        target: u8,
        elr: u64,
        esr: Option<u64>,
        far: Option<u64>,
    ) {
        self.effects += 1;
        self.poll_due = true;
        let from_lower = target > self.el;
        let sp_was_el0 = !self.sp_sel || self.el == 0;
        let spsr = pack_pstate(self);
        let el = target as usize;
        if self.trace_exceptions {
            crate::diag::trace(format_args!(
                "cpu{} {kind:?} el{}->el{target} elr={elr:#x} esr={:#x} far={:#x}",
                self.config.affinity,
                self.el,
                esr.unwrap_or(0),
                far.unwrap_or(0)
            ));
        }
        self.elr[el] = elr;
        self.spsr[el] = spsr;
        if let Some(esr) = esr {
            self.esr[el] = esr;
        }
        if let Some(far) = far {
            self.far[el] = far;
        }
        let offset = kind.vector_offset(from_lower, sp_was_el0);
        if self.trace_exc {
            crate::diag::trace(format_args!(
                "take {kind:?} el {} -> {target} vector={:#x} elr={elr:#x} esr={esr:?} far={far:?}",
                self.el,
                self.vbar[el].wrapping_add(offset)
            ));
        }
        if target != self.el && self.trace_el {
            crate::diag::trace(format_args!(
                "exception el {} -> {} ({:?}) at pc={:#x}",
                self.el, target, kind, self.pc
            ));
        }
        self.el = target;
        self.sp_sel = true;
        // Exception entry masks D, A, I and F. Leaving I clear lets an
        // interrupt fire inside the entry path, before the handler has
        // restored sp_el0 to the current task.
        self.daif |= 0b1111;
        let _ = kind;
        self.exclusive = None;
        self.wfi = false;
        self.pc = self.vbar[el].wrapping_add(offset);
    }

    fn take_pending_interrupt(&mut self) -> bool {
        if (self.fiq_pending || self.irq_pending) && self.trace_irq {
            crate::diag::trace(format_args!("interrupt at pc={:#x}", self.pc));
        }
        if self.fiq_pending && !self.daif_masked(0b0001) {
            let target = self.interrupt_target(true);
            self.take_exception(ExceptionKind::Fiq, target, self.pc, None, None);
            self.fiq_pending = false;
            return true;
        }
        if self.irq_pending && !self.daif_masked(0b0010) {
            let target = self.interrupt_target(false);
            self.take_exception(ExceptionKind::Irq, target, self.pc, None, None);
            self.irq_pending = false;
            self.interrupts_taken += 1;
            return true;
        }
        false
    }

    pub(crate) fn eret(&mut self) -> Result<(), Trap> {
        self.effects += 1;
        self.poll_due = true;
        if self.el == 0 {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        let el = self.el as usize;
        let spsr = self.spsr[el];
        let elr = self.elr[el];
        if spsr & 0x10 != 0 {
            return Err(Trap::unimplemented(elr, 0, "ERET to AArch32"));
        }
        let new_el = ((spsr & 0xF) >> 2) as u8;
        if new_el > self.el {
            self.undefined_count += 1;
            return Err(Trap::undefined());
        }
        if new_el != self.el && self.trace_el {
            crate::diag::trace(format_args!(
                "eret el {} -> {} at pc={:#x} spsr={spsr:#x} elr={elr:#x}",
                self.el, new_el, self.pc
            ));
        }
        self.el = new_el;
        self.sp_sel = spsr & 1 != 0;
        self.n = spsr & (1 << 31) != 0;
        self.z = spsr & (1 << 30) != 0;
        self.c = spsr & (1 << 29) != 0;
        self.v = spsr & (1 << 28) != 0;
        self.pan = spsr & (1 << 22) != 0;
        self.ssbs = spsr & (1 << 23) != 0;
        self.uao = spsr & (1 << 24) != 0;
        self.dit = spsr & (1 << 25) != 0;
        self.tco = spsr & (1 << 26) != 0;
        self.daif = ((spsr >> 6) & 0xF) as u8;
        self.pc = elr;
        if self.trace_waits {
            crate::diag::call_returned(elr, self.sp());
        }
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn fetch(&mut self, bus: &mut Bus, addr: u64) -> Result<u32, Trap> {
        let el = self.el;
        if let Some(word) = self
            .fast
            .read(self.tlb.generation, bus, addr, el, fast::Kind::Exec, 4)
        {
            return Ok(word as u32);
        }
        self.fetch_slow(bus, addr)
    }

    #[inline(never)]
    fn fetch_slow(&mut self, bus: &mut Bus, addr: u64) -> Result<u32, Trap> {
        let el = self.el;
        let translated = self.translate(bus, addr, Access::Exec, el)?;
        if !self.no_tlb
            && let Some(word) =
                self.fast
                    .fill_read(bus, addr, el, fast::Kind::Exec, translated.paddr, 4)
        {
            return Ok(word as u32);
        }
        Ok(bus.read_u32(translated.paddr)?)
    }

    /// Reads `len` bytes (1, 2, 4, 8 or 16) into a SIMD register value.
    pub(crate) fn read_bytes(
        &mut self,
        bus: &mut Bus,
        addr: u64,
        len: usize,
        el: u8,
    ) -> Result<u128, Trap> {
        let mut value = 0u128;
        let mut done = 0usize;
        while done < len {
            let remaining = len - done;
            let (chunk, size) = if remaining >= 8 {
                (8, AccessSize::Double)
            } else if remaining >= 4 {
                (4, AccessSize::Word)
            } else if remaining >= 2 {
                (2, AccessSize::Half)
            } else {
                (1, AccessSize::Byte)
            };
            let piece = self.read_mem(bus, addr.wrapping_add(done as u64), size, el)?;
            value |= u128::from(piece) << (8 * done);
            done += chunk;
        }
        Ok(value)
    }

    /// Writes the low `len` bytes of a SIMD register value.
    pub(crate) fn write_bytes(
        &mut self,
        bus: &mut Bus,
        addr: u64,
        len: usize,
        value: u128,
        el: u8,
    ) -> Result<(), Trap> {
        let mut done = 0usize;
        while done < len {
            let remaining = len - done;
            let (chunk, size) = if remaining >= 8 {
                (8, AccessSize::Double)
            } else if remaining >= 4 {
                (4, AccessSize::Word)
            } else if remaining >= 2 {
                (2, AccessSize::Half)
            } else {
                (1, AccessSize::Byte)
            };
            let piece = ((value >> (8 * done)) & u128::from(u64::MAX)) as u64;
            self.write_mem(bus, addr.wrapping_add(done as u64), size, piece, el)?;
            done += chunk;
        }
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn read_mem(
        &mut self,
        bus: &mut Bus,
        addr: u64,
        size: AccessSize,
        el: u8,
    ) -> Result<u64, Trap> {
        let total = size.bytes();
        if let Some(value) =
            self.fast
                .read(self.tlb.generation, bus, addr, el, fast::Kind::Read, total)
        {
            return Ok(value);
        }
        self.read_mem_slow(bus, addr, size, el)
    }

    #[inline(never)]
    fn read_mem_slow(
        &mut self,
        bus: &mut Bus,
        addr: u64,
        size: AccessSize,
        el: u8,
    ) -> Result<u64, Trap> {
        self.effects += 1;
        if addr >> 63 == 1 && self.trace_neg {
            crate::diag::trace(format_args!(
                "read {addr:#x} size={size:?} at pc={:#x} x19={:#x} x20={:#x} x21={:#x} x22={:#x} x23={:#x} x28={:#x}",
                self.pc, self.x[19], self.x[20], self.x[21], self.x[22], self.x[23], self.x[28]
            ));
        }
        let total = size.bytes();
        if (addr & 0xFFF) as usize + total <= 0x1000 && !self.no_tlb {
            let translated = self.translate(bus, addr, Access::Read, el)?;
            if let Some(value) =
                self.fast
                    .fill_read(bus, addr, el, fast::Kind::Read, translated.paddr, total)
            {
                return Ok(value);
            }
        }
        let mut value = 0u64;
        let mut done = 0usize;
        while done < total {
            let cur = addr.wrapping_add(done as u64);
            let chunk = (0x1000 - (cur & 0xFFF) as usize).min(total - done);
            let translated = self.translate(bus, cur, Access::Read, el)?;
            let paddr = translated.paddr;
            let piece = match chunk {
                1 => u64::from(bus.read_u8(paddr)?),
                2 => u64::from(bus.read_u16(paddr)?),
                4 => u64::from(bus.read_u32(paddr)?),
                8 => bus.read_u64(paddr)?,
                _ => {
                    let mut acc = 0u64;
                    for i in 0..chunk {
                        acc |= u64::from(bus.read_u8(paddr.wrapping_add(i as u64))?) << (8 * i);
                    }
                    acc
                }
            };
            value |= piece << (8 * done);
            done += chunk;
        }
        self.note_irq_news(bus);
        Ok(value)
    }

    #[inline(always)]
    pub(crate) fn write_mem(
        &mut self,
        bus: &mut Bus,
        addr: u64,
        size: AccessSize,
        value: u64,
        el: u8,
    ) -> Result<(), Trap> {
        self.effects += 1;
        let total = size.bytes();
        if self
            .fast
            .write(self.tlb.generation, bus, addr, el, total, value)
        {
            return Ok(());
        }
        self.write_mem_slow(bus, addr, size, value, el)
    }

    #[inline(never)]
    fn write_mem_slow(
        &mut self,
        bus: &mut Bus,
        addr: u64,
        size: AccessSize,
        value: u64,
        el: u8,
    ) -> Result<(), Trap> {
        let total = size.bytes();
        if (addr & 0xFFF) as usize + total <= 0x1000 && !self.no_tlb {
            let translated = self.translate(bus, addr, Access::Write, el)?;
            if self
                .fast
                .fill_write(bus, addr, el, translated.paddr, total, value)
            {
                return Ok(());
            }
        }
        let mut done = 0usize;
        while done < total {
            let cur = addr.wrapping_add(done as u64);
            let chunk = (0x1000 - (cur & 0xFFF) as usize).min(total - done);
            let translated = self.translate(bus, cur, Access::Write, el)?;
            let paddr = translated.paddr;
            let mask = if chunk >= 8 {
                u64::MAX
            } else {
                (1u64 << (8 * chunk)) - 1
            };
            let piece = (value >> (8 * done)) & mask;
            match chunk {
                1 => bus.write_u8(paddr, piece as u8)?,
                2 => bus.write_u16(paddr, piece as u16)?,
                4 => bus.write_u32(paddr, piece as u32)?,
                8 => bus.write_u64(paddr, piece)?,
                _ => {
                    for i in 0..chunk {
                        bus.write_u8(paddr.wrapping_add(i as u64), (piece >> (8 * i)) as u8)?;
                    }
                }
            }
            done += chunk;
        }
        self.note_irq_news(bus);
        Ok(())
    }

    /// Asks for an interrupt poll if a device access may have changed the
    /// answer.
    fn note_irq_news(&mut self, bus: &mut Bus) {
        if bus.take_irq_news() {
            self.poll_due = true;
        }
    }

    /// Zeroes the block the address points into, as DC ZVA does.
    pub(crate) fn dc_zva(&mut self, bus: &mut Bus, addr: u64, el: u8) -> Result<(), Trap> {
        let block = 4usize << (self.dczid_el0 & 0xF);
        let aligned = addr & !(block as u64 - 1);
        let mut offset = 0usize;
        while offset + 8 <= block {
            self.write_mem(
                bus,
                aligned.wrapping_add(offset as u64),
                AccessSize::Double,
                0,
                el,
            )?;
            offset += 8;
        }
        while offset < block {
            self.write_mem(
                bus,
                aligned.wrapping_add(offset as u64),
                AccessSize::Byte,
                0,
                el,
            )?;
            offset += 1;
        }
        Ok(())
    }

    /// Reads a NUL-terminated string through the MMU, for diagnostics.
    fn read_c_string(&mut self, bus: &mut Bus, addr: u64) -> String {
        let mut bytes = Vec::new();
        let el = self.el;
        for offset in 0..512u64 {
            match self.read_mem(bus, addr.wrapping_add(offset), AccessSize::Byte, el) {
                Ok(0) | Err(_) => break,
                Ok(byte) => bytes.push(byte as u8),
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Words on the stack that point into code: a rough backtrace for
    /// firmware built without frame pointers.
    fn stack_backtrace(&mut self, bus: &mut Bus) -> String {
        let el = self.el;
        let sp = self.sp();
        let mut out = String::new();
        let mut found = 0;
        for slot in 0..512u64 {
            let Ok(value) = self.read_mem(bus, sp.wrapping_add(slot * 8), AccessSize::Double, el)
            else {
                break;
            };
            let code = (0x1_0f92_6000..0x1_0fae_8000).contains(&value)
                || (0x1_1c33_6000..0x1_1e60_0000).contains(&value);
            if code && value & 3 == 0 {
                out.push_str(&format!(" {value:#x}"));
                found += 1;
                if found == 24 {
                    break;
                }
            }
        }
        out
    }

    /// Formats a printf call from x0 (format) and x1.. (arguments).
    fn trace_printf(&mut self, bus: &mut Bus, format_reg: usize) {
        let format = self.read_c_string(bus, self.x[format_reg.min(7)]);
        let mut out = String::new();
        let mut arg = format_reg.min(7) + 1;
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            let mut spec = String::new();
            while let Some(&next) = chars.peek() {
                chars.next();
                if next.is_ascii_alphabetic() && !matches!(next, 'l' | 'h' | 'z' | 'j' | 't') {
                    spec.push(next);
                    break;
                }
                if next == '%' && spec.is_empty() {
                    spec.push('%');
                    break;
                }
                spec.push(next);
            }
            let conv = spec.chars().last().unwrap_or('%');
            if conv == '%' {
                out.push('%');
                continue;
            }
            let value = if arg < 8 { self.x[arg] } else { 0 };
            arg += 1;
            let long = spec.contains('l');
            match conv {
                's' => {
                    let text = self.read_c_string(bus, value);
                    out.push_str(&text);
                }
                'd' | 'i' => {
                    let v = if long {
                        value as i64
                    } else {
                        i64::from(value as i32)
                    };
                    out.push_str(&v.to_string());
                }
                'u' => {
                    let v = if long { value } else { u64::from(value as u32) };
                    out.push_str(&v.to_string());
                }
                'x' | 'X' | 'p' => {
                    let v = if long || conv == 'p' {
                        value
                    } else {
                        u64::from(value as u32)
                    };
                    out.push_str(&format!("{v:x}"));
                }
                'c' => out.push(char::from(value as u8)),
                _ => out.push_str(&format!("<%{spec}>")),
            }
        }
        crate::diag::trace(format_args!(
            "[cpu{} printf lr={:#x}] {}",
            self.config.affinity,
            self.x[30],
            out.trim_end()
        ));
    }

    fn handle(&mut self, bus: &mut Bus, trap: Trap, insn_pc: u64) -> Result<Cycles, CpuFault> {
        if self.trace_undef {
            let word = self.history[self.history_pos.wrapping_sub(1) % HISTORY_LEN].1;
            crate::diag::trace(format_args!(
                "trap {trap:?} at {insn_pc:#x} word={word:#010x} el={}",
                self.el
            ));
        }
        match trap {
            Trap::Sync { esr, far } => {
                if self.trace_exc {
                    let word = self.history[self.history_pos.wrapping_sub(1) % HISTORY_LEN].1;
                    crate::diag::trace(format_args!(
                        "exception esr={esr:#x} ec={:#x} far={far:?} at {insn_pc:#x} word={word:#010x} el={}",
                        esr >> 26,
                        self.el
                    ));
                    for (pc, word) in self.recent_instructions().iter().rev().take(12) {
                        crate::diag::trace(format_args!("    {pc:#014x}: {word:#010x}"));
                    }
                    for (index, value) in self.x.iter().enumerate() {
                        crate::diag::trace(format_args!("    x{index:<2} = {value:#018x}"));
                    }
                    crate::diag::trace(format_args!(
                        "    sp={:#x} pc={:#x} el={} tpidr_el1={:#x} sp_el0={:#x}",
                        self.sp(),
                        self.pc,
                        self.el,
                        self.tpidr[1],
                        self.sp[0]
                    ));
                    let el = self.el as usize;
                    crate::diag::trace(format_args!(
                        "    sctlr={:#x} tcr={:#x} ttbr0={:#x} ttbr1={:#x} mair={:#x}",
                        self.sctlr[el], self.tcr[el], self.ttbr0[el], self.ttbr1[el], self.mair[el]
                    ));
                    let mut stack = String::new();
                    for index in 0..10u64 {
                        if let Ok(word) = bus.read_u64(self.sp().wrapping_add(index * 8)) {
                            stack.push_str(&format!("[{:#x}]={word:#x} ", self.sp() + index * 8));
                        }
                    }
                    crate::diag::trace(format_args!("    stack: {stack}"));
                }
                let mut target = self.sync_target();
                let mut esr = esr;
                let ec = esr >> 26;
                // SVC, HVC and SMC return to the instruction after them, and
                // HVC and SMC go to EL2 and EL3.
                if ec == 0x15 && self.trace_waits {
                    let stack = self.stack_backtrace(bus);
                    crate::diag::call_entered(crate::diag::PendingCall {
                        core: self.config.affinity,
                        function: self.x[16],
                        args: [self.x[0], self.x[1], self.x[2], self.x[3], self.x[4]],
                        lr: self.x[30],
                        return_pc: insn_pc.wrapping_add(4),
                        sp: self.sp(),
                        at: self.now,
                        stack,
                    });
                }
                let elr = match ec {
                    0x15 => insn_pc.wrapping_add(4),
                    0x16 => {
                        target = target.max(2);
                        insn_pc.wrapping_add(4)
                    }
                    0x17 => {
                        target = 3;
                        insn_pc.wrapping_add(4)
                    }
                    _ => insn_pc,
                };
                let from_lower = target > self.el;
                if from_lower && (ec == 0x21 || ec == 0x25) {
                    esr &= !(1 << 26);
                }
                // IL: every synchronous exception from AArch64 reports a
                // 32-bit instruction. Linux matches its BRK hooks on it.
                esr |= 1 << 25;
                self.take_exception(ExceptionKind::Sync, target, elr, Some(esr), far);
                Ok(1)
            }
            Trap::Halt(reason) => Err(CpuFault::Shutdown { reason }),
            Trap::Fault(fault) => Err(fault),
        }
    }
}

impl Cpu for Aarch64 {
    fn name(&self) -> &str {
        "armv8-a"
    }

    fn reset(&mut self, _bus: &mut Bus) {
        self.cold_reset();
        self.pc = self.reset_vector;
    }

    fn step(&mut self, bus: &mut Bus, now: Cycles) -> Result<Cycles, CpuFault> {
        self.now = now;
        bus.set_now(now);
        if now >= self.timer_check_at {
            self.update_timers(bus);
        }
        if self.poll_due {
            self.poll_due = false;
            self.poll_interrupts(bus);
        }
        if self.wfi {
            self.poll_interrupts(bus);
            if !(self.irq_pending || self.fiq_pending) {
                let jump = self.next_timer_cycles().unwrap_or(WFI_SLEEP).max(1);
                return Ok(jump);
            }
            self.wfi = false;
        }
        if self.wfe {
            self.wfe = false;
            return Ok(WFE_SLEEP);
        }
        if self.take_pending_interrupt() {
            return Ok(1);
        }

        let insn_pc = self.pc;
        if insn_pc == 0 && !self.traced_zero && self.trace_zero {
            self.traced_zero = true;
            crate::diag::trace(format_args!(
                "reached pc=0 after {} instructions; recent:",
                self.instructions
            ));
            for (pc, word) in self.recent_instructions() {
                crate::diag::trace(format_args!("  {pc:#014x}: {word:#010x}"));
            }
        }
        let insn = match self.fetch(bus, insn_pc) {
            Ok(word) => word,
            Err(trap) => return self.handle(bus, trap, insn_pc),
        };
        self.record(insn_pc, insn);
        self.instructions += 1;
        bus.set_pc(insn_pc);
        if !self.printf_hooks.is_empty()
            && let Some(&(_, reg)) = self.printf_hooks.iter().find(|(pc, _)| *pc == insn_pc)
        {
            self.trace_printf(bus, reg);
        }
        for &(pc, address, value) in &self.pokes {
            if pc == insn_pc {
                let _ = bus.write_u16(address, value);
            }
        }
        if !self.trace_pc.is_empty()
            && self.trace_pc.contains(&insn_pc)
            && self.trace_x0.is_none_or(|x0| self.x[0] == x0)
        {
            let mut line = String::new();
            for (index, value) in self.x.iter().enumerate() {
                line.push_str(&format!("x{index}={value:#x} "));
            }
            crate::diag::trace(format_args!(
                "cpu{} at {insn_pc:#x}: {line} sp={:#x}",
                self.config.affinity,
                self.sp()
            ));
            if std::env::var_os("NOVEM_TRACE_STACK").is_some() {
                let trace = self.stack_backtrace(bus);
                crate::diag::trace(format_args!("  stack:{trace}"));
            }
            if let Some(addr) = self.trace_mem {
                let mut bytes = String::new();
                for offset in 0..8u64 {
                    let value = bus.read_u64(addr + offset * 8).unwrap_or(0);
                    bytes.push_str(&format!("[{:#x}]={value:#x} ", addr + offset * 8));
                }
                crate::diag::trace(format_args!("  mem: {bytes}"));
            }
        }
        self.pc = insn_pc.wrapping_add(4);
        match self.execute(bus, insn, insn_pc) {
            Ok(()) => Ok(1),
            Err(trap) => self.handle(bus, trap, insn_pc),
        }
    }

    fn run_for(
        &mut self,
        bus: &mut Bus,
        start: Cycles,
        budget: Cycles,
    ) -> Result<(Cycles, u32), CpuFault> {
        // The trait's loop, with a short path for the common instruction:
        // no timer due, no interrupt poll, no pending interrupt, no sleep
        // and no diagnostic hooks. Everything else goes through `step`.
        let hooks = !self.printf_hooks.is_empty()
            || !self.pokes.is_empty()
            || !self.trace_pc.is_empty()
            || self.trace_zero;
        let jit = self.jit_wanted
            && !hooks
            && !self.no_tlb
            && !self.watch
            && !self.trace_sp
            && !self.trace_neg;
        if jit && self.jit.is_none() {
            self.jit = jit::Jit::new(0x8000_0000 | self.config.affinity).map(Box::new);
            if self.jit.is_none() {
                self.jit_wanted = false;
            }
        }
        let mut used: Cycles = 0;
        let mut steps = 0u32;
        let mut block_start = true;
        // Other cores and devices ran since the last slice, so memory and
        // interrupts may have changed.
        self.spin.reset();
        self.poll_due = true;
        while used < budget {
            let now = start + used;
            if hooks
                || self.poll_due
                || now >= self.timer_check_at
                || self.wfi
                || self.wfe
                || self.interrupt_deliverable()
            {
                let cost = <Self as Cpu>::step(self, bus, now)?.max(1);
                // Nothing in this slice can wake a core that sleeps without
                // a timer, so it sleeps to the end of the slice.
                used += if self.wfi {
                    cost.min(budget.saturating_sub(used).max(1))
                } else {
                    cost
                };
                steps += 1;
                block_start = true;
                continue;
            }
            // Blocks start where control arrives from elsewhere, not in the
            // middle of code the interpreter is walking through.
            let mut refused_here = false;
            if jit && block_start {
                let limit = (budget - used).min(self.timer_check_at - now);
                match self.run_block(bus, now, limit) {
                    jit::Exit::Done { count, last_pc } => {
                        self.instructions += count;
                        used += count;
                        steps += count as u32;
                        if self.pc <= last_pc && !self.no_spin_skip {
                            used += self.skip_spin(start + used, budget - used.min(budget));
                        }
                        block_start = true;
                        continue;
                    }
                    jit::Exit::Trap { count, pc, trap } => {
                        // The faulting instruction counts, as in the
                        // interpreter.
                        self.instructions += count + 1;
                        used += count;
                        steps += count as u32 + 1;
                        self.now = start + used;
                        bus.set_now(self.now);
                        self.pc = pc.wrapping_add(4);
                        used += self.handle(bus, trap, pc)?.max(1);
                        block_start = true;
                        continue;
                    }
                    jit::Exit::Interpret { next_too } => {
                        refused_here = next_too;
                    }
                }
            }
            self.now = now;
            bus.set_now(now);
            let insn_pc = self.pc;
            let insn = match self.fetch(bus, insn_pc) {
                Ok(word) => word,
                Err(trap) => {
                    used += self.handle(bus, trap, insn_pc)?.max(1);
                    steps += 1;
                    block_start = true;
                    continue;
                }
            };
            self.record(insn_pc, insn);
            self.instructions += 1;
            bus.set_pc(insn_pc);
            self.pc = insn_pc.wrapping_add(4);
            if let Err(trap) = self.execute(bus, insn, insn_pc) {
                used += self.handle(bus, trap, insn_pc)?.max(1);
                block_start = true;
            } else {
                used += 1;
                if self.pc <= insn_pc && !self.no_spin_skip {
                    used += self.skip_spin(start + used, budget - used.min(budget));
                }
                block_start = refused_here || self.pc != insn_pc.wrapping_add(4);
            }
            steps += 1;
        }
        Ok((used, steps))
    }

    fn pc(&self) -> u64 {
        self.pc
    }

    fn set_irq_line(&mut self, line: u32, asserted: bool) {
        match line {
            0 => self.irq_line = asserted,
            1 => self.fiq_line = asserted,
            _ => {}
        }
        self.poll_due = true;
    }

    fn instructions(&self) -> u64 {
        self.instructions
    }

    fn end_slice(&mut self) {
        self.exclusive = None;
    }

    fn debug_translate(&mut self, bus: &mut Bus, vaddr: u64) -> Option<u64> {
        let saved = self.trace_walk;
        self.trace_walk = Some(vaddr);
        self.tlb.invalidate_all();
        let result = self.translate(bus, vaddr, Access::Read, self.el).ok();
        self.trace_walk = saved;
        result.map(|t| t.paddr)
    }

    fn state_hash(&self) -> u64 {
        let mut hash = self.pc;
        let mix =
            |hash: u64, value: u64| (hash ^ value).wrapping_mul(0x100_0000_01B3).rotate_left(5);
        for value in self.x.iter().chain(self.sp.iter()) {
            hash = mix(hash, *value);
        }
        mix(
            hash,
            u64::from(self.n)
                | u64::from(self.z) << 1
                | u64::from(self.c) << 2
                | u64::from(self.v) << 3,
        )
    }

    fn is_secure(&self) -> bool {
        self.el == 3 || self.scr & 1 == 0
    }

    fn is_waiting(&self) -> bool {
        self.wfi && !self.irq_pending && !self.fiq_pending
    }

    fn wake_at(&self) -> Option<Cycles> {
        self.next_timer_cycles()
            .map(|cycles| self.now.saturating_add(cycles))
    }

    fn start_at(&mut self, _bus: &mut Bus, entry: u64, el: u8) {
        self.cold_reset();
        self.set_exception_level(el);
        self.pc = entry;
    }

    fn save_state(&self) -> crate::state::StateResult<Vec<u8>> {
        self.save()
    }

    fn load_state(&mut self, state: &[u8]) -> crate::state::StateResult<()> {
        self.load(state)
    }

    fn describe(&self) -> String {
        let mut out = format!(
            "armv8-a cpu{} el={} pc={:#x} instructions={} undefined={}\n",
            self.config.affinity, self.el, self.pc, self.instructions, self.undefined_count
        );
        for (index, value) in self.x.iter().enumerate() {
            out.push_str(&format!("x{index:<2}={value:#018x} "));
            if index % 4 == 3 {
                out.push('\n');
            }
        }
        out.push_str(&format!(
            "interrupts_taken={} wfi={} irq_pending={} fiq_pending={}\n",
            self.interrupts_taken,
            u8::from(self.wfi),
            u8::from(self.irq_pending),
            u8::from(self.fiq_pending)
        ));
        out.push_str(&format!(
            "cntfrq={:#x} counter={:#x} now={} el={} sctlr={:#x} tcr={:#x}\n",
            self.cntfrq,
            self.counter(),
            self.now,
            self.el,
            self.sctlr[self.el as usize],
            self.tcr[self.el as usize]
        ));
        out.push_str(&format!(
            "sp={:#018x} n={} z={} c={} v={} daif={:#x} wfi={}\n",
            self.sp(),
            u8::from(self.n),
            u8::from(self.z),
            u8::from(self.c),
            u8::from(self.v),
            self.daif,
            u8::from(self.wfi)
        ));
        out.push_str("recent instructions:\n");
        for (pc, word) in self.recent_instructions() {
            out.push_str(&format!("  {pc:#014x}: {word:#010x}\n"));
        }
        out
    }
}

#[cfg(test)]
mod bringup {
    use super::*;
    use crate::bus::UnmappedPolicy;
    use crate::memory::Memory;

    #[test]
    fn decode_coverage() {
        let Ok(path) = std::env::var("NOVEM_DECODE_FILE") else {
            return;
        };
        let data = std::fs::read(path).unwrap();
        let mut bus = Bus::new(UnmappedPolicy::Log);
        bus.map_memory("ram", 0x4_0000_0000, Memory::sparse_ram(0x1000_0000))
            .unwrap();
        bus.map_memory("low", 0, Memory::ram(0x10_0000)).unwrap();
        let mut out = String::new();
        for chunk in data.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*chunk);
            let mut cpu = Aarch64::new(Aarch64Config::default());
            cpu.x = [0x4_0000_1000; 31];
            cpu.sp[3] = 0x4_0000_2000;
            cpu.pc = 0x4_0000_3000;
            let result = cpu.execute(&mut bus, word, cpu.pc);
            let kind = match &result {
                Ok(()) => "ok",
                Err(Trap::Sync { esr: 0, .. }) => "undefined",
                Err(Trap::Sync { .. }) => "exception",
                Err(Trap::Halt(_)) => "halt",
                Err(Trap::Fault(CpuFault::Unimplemented { .. })) => "unimplemented",
                Err(Trap::Fault(_)) => "fault",
            };
            out.push_str(&format!("{word:08x} {kind}\n"));
        }
        std::fs::write(std::env::var("NOVEM_DECODE_OUT").unwrap_or_default(), out).unwrap();
    }

    #[test]
    fn sysreg_coverage() {
        let Ok(path) = std::env::var("NOVEM_DECODE_FILE") else {
            return;
        };
        let data = std::fs::read(path).unwrap();
        let mut bus = Bus::new(UnmappedPolicy::Log);
        bus.map_memory("ram", 0x4_0000_0000, Memory::sparse_ram(0x1000_0000))
            .unwrap();
        let mut cpu = Aarch64::new(Aarch64Config::default());
        let mut missing: std::collections::BTreeSet<String> = Default::default();
        for chunk in data.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*chunk);
            if word >> 22 != 0b11_0101_0100 {
                continue;
            }
            let op0 = (word >> 19) & 3;
            if op0 < 2 {
                continue;
            }
            let op1 = (word >> 16) & 7;
            let crn = (word >> 12) & 0xF;
            let crm = (word >> 8) & 0xF;
            let op2 = (word >> 5) & 7;
            let read = cpu.read_sysreg(&mut bus, op0, op1, crn, crm, op2);
            let write = cpu.write_sysreg(&mut bus, op0, op1, crn, crm, op2, 0);
            for result in [read.map(|_| ()), write] {
                if let Err(Trap::Fault(CpuFault::Unimplemented { .. })) = result {
                    missing.insert(format!("S{op0}_{op1}_C{crn}_C{crm}_{op2}"));
                }
            }
        }
        std::fs::write(
            std::env::var("NOVEM_DECODE_OUT").unwrap_or_default(),
            missing.into_iter().collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
    }
}

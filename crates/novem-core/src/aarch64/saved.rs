// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! A core's state in a saved machine: registers, system registers, timers
//! and interrupt lines. Caches (TLB, host pages, translated code) aren't
//! saved; they fill again as the core runs.

use serde::{Deserialize, Serialize};

use super::timer::Timer;
use super::{Aarch64, Exclusive};
use crate::sched::Cycles;
use crate::state::{self, StateResult};

macro_rules! saved_fields {
    ($($field:ident: $ty:ty),* $(,)?) => {
        #[derive(Serialize, Deserialize)]
        struct Saved {
            affinity: u64,
            $($field: $ty,)*
        }

        impl Aarch64 {
            fn saved(&self) -> Saved {
                Saved {
                    affinity: self.config.affinity,
                    $($field: self.$field.clone(),)*
                }
            }

            fn restore_saved(&mut self, saved: Saved) {
                $(self.$field = saved.$field;)*
            }
        }
    };
}

saved_fields! {
    x: [u64; 31],
    sp: [u64; 4],
    pc: u64,
    simd: [u128; 32],
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    daif: u8,
    el: u8,
    sp_sel: bool,
    pan: bool,
    uao: bool,
    ssbs: bool,
    tco: bool,
    dit: bool,
    wfi: bool,
    wfe: bool,
    elr: [u64; 4],
    spsr: [u64; 4],
    vbar: [u64; 4],
    esr: [u64; 4],
    far: [u64; 4],
    sctlr: [u64; 4],
    cpacr: [u64; 4],
    cptr: [u64; 4],
    ttbr0: [u64; 4],
    ttbr1: [u64; 4],
    tcr: [u64; 4],
    mair: [u64; 4],
    contextidr: [u64; 4],
    tpidr: [u64; 4],
    tpidr_el0: u64,
    scr: u64,
    hcr: u64,
    cntkctl: u64,
    cnthctl: u64,
    cntvoff: u64,
    cntfrq: u64,
    fpcr: u64,
    fpsr: u64,
    scratch: std::collections::BTreeMap<u32, u64>,
    id_aa64pfr0: u64,
    id_aa64pfr1: u64,
    id_aa64isar0: u64,
    id_aa64isar1: u64,
    id_aa64mmfr0: u64,
    id_aa64mmfr1: u64,
    ctr_el0: u64,
    clidr_el1: u64,
    ccsidr_el1: u64,
    csselr_el1: u64,
    dczid_el0: u64,
    timers: [Timer; 4],
    timer_check_at: Cycles,
    exclusive: Option<Exclusive>,
    irq_line: bool,
    fiq_line: bool,
    irq_pending: bool,
    fiq_pending: bool,
    now: Cycles,
    instructions: u64,
    undefined_count: u64,
    interrupts_taken: u64,
    effects: u64,
}

impl Aarch64 {
    pub(crate) fn save(&self) -> StateResult<Vec<u8>> {
        state::encode(&self.saved())
    }

    pub(crate) fn load(&mut self, bytes: &[u8]) -> StateResult<()> {
        let saved: Saved = state::decode(bytes)?;
        if saved.affinity != self.config.affinity {
            return Err(state::StateError::Mismatch(format!(
                "saved core {} loaded into core {}",
                saved.affinity, self.config.affinity
            )));
        }
        if saved.el > 3 {
            return Err(state::StateError::Format(format!(
                "exception level {}",
                saved.el
            )));
        }
        self.restore_saved(saved);
        self.tlb.invalidate_all();
        self.fast = super::fast::FastMap::new();
        self.jit = None;
        self.spin.reset();
        self.poll_due = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Aarch64Config, Cpu};

    #[test]
    fn registers_survive_a_round_trip() {
        let mut cpu = Aarch64::new(Aarch64Config::default());
        cpu.x[5] = 0x1234;
        cpu.simd[31] = u128::MAX - 1;
        cpu.pc = 0x8000;
        cpu.scratch.insert(7, 9);
        let bytes = cpu.save_state().unwrap();
        let mut other = Aarch64::new(Aarch64Config::default());
        other.load_state(&bytes).unwrap();
        assert_eq!(other.state_hash(), cpu.state_hash());
        assert_eq!(other.simd[31], u128::MAX - 1);
        assert_eq!(other.scratch.get(&7), Some(&9));
        let mut elsewhere = Aarch64::new(Aarch64Config {
            affinity: 0,
            ..Aarch64Config::default()
        });
        assert!(
            elsewhere.load_state(&bytes).is_err(),
            "another core's state"
        );
        cpu.el = 4;
        let bytes = cpu.save_state().unwrap();
        assert!(other.load_state(&bytes).is_err(), "no EL4");
    }
}

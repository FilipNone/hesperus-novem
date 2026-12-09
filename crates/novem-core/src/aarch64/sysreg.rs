// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! System register accesses (MRS/MSR and the system instructions that share
//! the same encoding space).

use crate::bus::Bus;
use crate::irq::IccReg;

use super::timer::{TIMER_HYP, TIMER_PHYS, TIMER_SECURE, TIMER_VIRT};
use super::{Aarch64, Trap};

const fn key(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
    (op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2
}

const MIDR_EL1: u32 = key(3, 0, 0, 0, 0);
const MPIDR_EL1: u32 = key(3, 0, 0, 0, 5);
const REVIDR_EL1: u32 = key(3, 0, 0, 0, 6);
const ID_AA64PFR0_EL1: u32 = key(3, 0, 0, 4, 0);
const ID_AA64PFR1_EL1: u32 = key(3, 0, 0, 4, 1);
const ID_AA64DFR0_EL1: u32 = key(3, 0, 0, 5, 0);
const ID_AA64DFR1_EL1: u32 = key(3, 0, 0, 5, 1);
const ID_AA64ISAR0_EL1: u32 = key(3, 0, 0, 6, 0);
const ID_AA64ISAR1_EL1: u32 = key(3, 0, 0, 6, 1);
const ID_AA64ISAR2_EL1: u32 = key(3, 0, 0, 6, 2);
const ID_AA64MMFR0_EL1: u32 = key(3, 0, 0, 7, 0);
const ID_AA64MMFR1_EL1: u32 = key(3, 0, 0, 7, 1);
const ID_AA64MMFR2_EL1: u32 = key(3, 0, 0, 7, 2);
const CCSIDR_EL1: u32 = key(3, 1, 0, 0, 0);
const CLIDR_EL1: u32 = key(3, 1, 0, 0, 1);
const CSSELR_EL1: u32 = key(3, 2, 0, 0, 0);
const CTR_EL0: u32 = key(3, 3, 0, 0, 1);
const DCZID_EL0: u32 = key(3, 3, 0, 0, 7);

const SCTLR_EL1: u32 = key(3, 0, 1, 0, 0);
const SCTLR_EL2: u32 = key(3, 4, 1, 0, 0);
const SCTLR_EL3: u32 = key(3, 6, 1, 0, 0);
const CPACR_EL1: u32 = key(3, 0, 1, 0, 2);
const CPTR_EL2: u32 = key(3, 4, 1, 1, 2);
const CPTR_EL3: u32 = key(3, 6, 1, 1, 2);
const HCR_EL2: u32 = key(3, 4, 1, 1, 0);
const SCR_EL3: u32 = key(3, 6, 1, 1, 0);

const TTBR0_EL1: u32 = key(3, 0, 2, 0, 0);
const TTBR1_EL1: u32 = key(3, 0, 2, 0, 1);
const TTBR0_EL2: u32 = key(3, 4, 2, 0, 0);
const TTBR0_EL3: u32 = key(3, 6, 2, 0, 0);
const TCR_EL1: u32 = key(3, 0, 2, 0, 2);
const TCR_EL2: u32 = key(3, 4, 2, 0, 2);
const TCR_EL3: u32 = key(3, 6, 2, 0, 2);

const SPSR_EL1: u32 = key(3, 0, 4, 0, 0);
const SPSR_EL2: u32 = key(3, 4, 4, 0, 0);
const SPSR_EL3: u32 = key(3, 6, 4, 0, 0);
const ELR_EL1: u32 = key(3, 0, 4, 0, 1);
const ELR_EL2: u32 = key(3, 4, 4, 0, 1);
const ELR_EL3: u32 = key(3, 6, 4, 0, 1);
const SP_EL0: u32 = key(3, 0, 4, 1, 0);
const SP_EL1: u32 = key(3, 4, 4, 1, 0);
const SP_EL2: u32 = key(3, 6, 4, 1, 0);
const CURRENT_EL: u32 = key(3, 0, 4, 2, 2);
const PAN: u32 = key(3, 0, 4, 2, 3);
const UAO: u32 = key(3, 0, 4, 2, 4);
const NZCV: u32 = key(3, 3, 4, 2, 0);
const DAIF: u32 = key(3, 3, 4, 2, 1);
const DIT: u32 = key(3, 3, 4, 2, 5);
const SSBS: u32 = key(3, 3, 4, 2, 6);
const TCO: u32 = key(3, 3, 4, 2, 7);
const FPCR: u32 = key(3, 3, 4, 4, 0);
const FPSR: u32 = key(3, 3, 4, 4, 1);

const ESR_EL1: u32 = key(3, 0, 5, 2, 0);
const ESR_EL2: u32 = key(3, 4, 5, 2, 0);
const ESR_EL3: u32 = key(3, 6, 5, 2, 0);
const FAR_EL1: u32 = key(3, 0, 6, 0, 0);
const FAR_EL2: u32 = key(3, 4, 6, 0, 0);
const FAR_EL3: u32 = key(3, 6, 6, 0, 0);

const MAIR_EL1: u32 = key(3, 0, 10, 2, 0);
const MAIR_EL2: u32 = key(3, 4, 10, 2, 0);
const MAIR_EL3: u32 = key(3, 6, 10, 2, 0);
const AMAIR_EL1: u32 = key(3, 0, 10, 3, 0);
const AMAIR_EL2: u32 = key(3, 4, 10, 3, 0);
const AMAIR_EL3: u32 = key(3, 6, 10, 3, 0);

const VBAR_EL1: u32 = key(3, 0, 12, 0, 0);
const VBAR_EL2: u32 = key(3, 4, 12, 0, 0);
const VBAR_EL3: u32 = key(3, 6, 12, 0, 0);
const RVBAR_EL1: u32 = key(3, 0, 12, 0, 1);
const RVBAR_EL2: u32 = key(3, 4, 12, 0, 1);
const RVBAR_EL3: u32 = key(3, 6, 12, 0, 1);
const ISR_EL1: u32 = key(3, 0, 12, 1, 0);

const CONTEXTIDR_EL1: u32 = key(3, 0, 13, 0, 1);
const CONTEXTIDR_EL2: u32 = key(3, 4, 13, 0, 1);
const TPIDR_EL1: u32 = key(3, 0, 13, 0, 4);
const TPIDR_EL2: u32 = key(3, 4, 13, 0, 2);
const TPIDR_EL3: u32 = key(3, 6, 13, 0, 2);
const TPIDR_EL0: u32 = key(3, 3, 13, 0, 2);
const TPIDRRO_EL0: u32 = key(3, 3, 13, 0, 3);

const CNTKCTL_EL1: u32 = key(3, 0, 14, 1, 0);
const CNTHCTL_EL2: u32 = key(3, 4, 14, 1, 0);
const CNTVOFF_EL2: u32 = key(3, 4, 14, 0, 3);
const CNTFRQ_EL0: u32 = key(3, 3, 14, 0, 0);
const CNTPCT_EL0: u32 = key(3, 3, 14, 0, 1);
const CNTVCT_EL0: u32 = key(3, 3, 14, 0, 2);
const CNTP_TVAL_EL0: u32 = key(3, 3, 14, 2, 0);
const CNTP_CTL_EL0: u32 = key(3, 3, 14, 2, 1);
const CNTP_CVAL_EL0: u32 = key(3, 3, 14, 2, 2);
const CNTV_TVAL_EL0: u32 = key(3, 3, 14, 3, 0);
const CNTV_CTL_EL0: u32 = key(3, 3, 14, 3, 1);
const CNTV_CVAL_EL0: u32 = key(3, 3, 14, 3, 2);
const CNTH_TVAL_EL2: u32 = key(3, 4, 14, 2, 0);
const CNTH_CTL_EL2: u32 = key(3, 4, 14, 2, 1);
const CNTH_CVAL_EL2: u32 = key(3, 4, 14, 2, 2);
const CNTPS_TVAL_EL1: u32 = key(3, 7, 14, 2, 0);
const CNTPS_CTL_EL1: u32 = key(3, 7, 14, 2, 1);
const CNTPS_CVAL_EL1: u32 = key(3, 7, 14, 2, 2);
const SPSEL: u32 = key(3, 0, 4, 2, 0);

fn icc_reg(op1: u32, crn: u32, crm: u32, op2: u32) -> Option<IccReg> {
    if op1 != 0 {
        return None;
    }
    if crn == 4 {
        return match (crm, op2) {
            (6, 0) => Some(IccReg::Pmr),
            _ => None,
        };
    }
    if crn != 12 {
        return None;
    }
    Some(match (crm, op2) {
        (8, 0) => IccReg::Iar0,
        (8, 1) => IccReg::Eoir0,
        (8, 2) => IccReg::Hppir0,
        (8, 3) => IccReg::Bpr0,
        (8, 4) => IccReg::Ap0r(0),
        (8, 5) => IccReg::Ap0r(1),
        (8, 6) => IccReg::Ap0r(2),
        (8, 7) => IccReg::Ap0r(3),
        (9, 0) => IccReg::Ap1r(0),
        (9, 1) => IccReg::Ap1r(1),
        (9, 2) => IccReg::Ap1r(2),
        (9, 3) => IccReg::Ap1r(3),
        (11, 1) => IccReg::Dir,
        (11, 3) => IccReg::Rpr,
        (11, 5) => IccReg::Sgi1r,
        (11, 6) => IccReg::Asgi1r,
        (11, 7) => IccReg::Sgi0r,
        (12, 0) => IccReg::Iar1,
        (12, 1) => IccReg::Eoir1,
        (12, 2) => IccReg::Hppir1,
        (12, 3) => IccReg::Bpr1,
        (12, 4) => IccReg::Ctlr,
        (12, 5) => IccReg::Sre,
        (12, 6) => IccReg::Igrpen0,
        (12, 7) => IccReg::Igrpen1,
        _ => return None,
    })
}

fn icc_reg_el23(op1: u32, crn: u32, crm: u32, op2: u32) -> Option<IccReg> {
    match (op1, crn, crm, op2) {
        (4, 12, 9, 5) | (6, 12, 12, 5) => Some(IccReg::Sre),
        (6, 12, 12, 4) => Some(IccReg::Ctlr),
        (6, 12, 12, 7) => Some(IccReg::Igrpen1),
        _ => None,
    }
}

/// Registers that only need to hold a value: the hypervisor, debug, trace and
/// performance-monitoring blocks are not modelled beyond that.
fn stored(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> bool {
    if op0 == 2 {
        return true;
    }
    if op0 != 3 {
        return false;
    }
    matches!(
        (op1, crn, crm, op2),
        (4, 0, 0, 0)      // VPIDR_EL2
            | (4, 0, 0, 5) // VMPIDR_EL2
            | (4, 1, _, _) // MDCR_EL2 and friends
            | (4, 2, _, _)
            | (4, 12, _, _)
            | (4, 9, _, _)
            | (_, 9, _, _)  // PMU
            | (_, 10, 4, _) // LOR / AMU
            | (_, 13, 5, _)
            | (0, 12, 1, 1) // DISR_EL1
            | (1, 15, _, _) // Cortex-A53 CPUACTLR, CPUECTLR, CPUMERRSR
            | (1, 11, 0, _) // Cortex-A53 L2CTLR, L2ECTLR
    )
}

/// Identification registers that report "nothing implemented".
fn reads_zero(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> bool {
    op0 == 3 && op1 == 0 && crn == 0 && (matches!(crm, 1..=3) || (crm == 4 && op2 == 4))
}

impl Aarch64 {
    pub(crate) fn read_sysreg(
        &mut self,
        bus: &mut Bus,
        op0: u32,
        op1: u32,
        crn: u32,
        crm: u32,
        op2: u32,
    ) -> Result<u64, Trap> {
        self.effects += 1;
        if let Some(reg) = icc_reg(op1, crn, crm, op2).or_else(|| icc_reg_el23(op1, crn, crm, op2))
        {
            // Only the CPU interface registers change what the controller
            // says, acknowledging for one.
            self.poll_due = true;
            let cpu = self.config.affinity as usize;
            return Ok(match bus.irq_controller_mut() {
                Some(gic) => gic.sysreg_read(cpu, reg),
                None => match reg {
                    IccReg::Iar0 | IccReg::Iar1 | IccReg::Hppir0 | IccReg::Hppir1 => 1023,
                    IccReg::Pmr | IccReg::Rpr => 0xFF,
                    IccReg::Sre => 1,
                    _ => 0,
                },
            });
        }

        if reads_zero(op0, op1, crn, crm, op2) {
            return Ok(0);
        }
        if stored(op0, op1, crn, crm, op2) {
            let register = key(op0, op1, crn, crm, op2);
            return Ok(self.scratch.get(&register).copied().unwrap_or(0));
        }

        Ok(match key(op0, op1, crn, crm, op2) {
            MIDR_EL1 => self.config.midr,
            MPIDR_EL1 => 0x8000_0000 | self.config.affinity,
            REVIDR_EL1 => 0,
            ID_AA64PFR0_EL1 => self.id_aa64pfr0,
            ID_AA64PFR1_EL1 => self.id_aa64pfr1,
            ID_AA64DFR0_EL1 | ID_AA64DFR1_EL1 => 0,
            ID_AA64ISAR0_EL1 => self.id_aa64isar0,
            ID_AA64ISAR1_EL1 => self.id_aa64isar1,
            ID_AA64ISAR2_EL1 => 0,
            ID_AA64MMFR0_EL1 => self.id_aa64mmfr0,
            ID_AA64MMFR1_EL1 => self.id_aa64mmfr1,
            ID_AA64MMFR2_EL1 => 0,
            CCSIDR_EL1 => self.ccsidr_el1,
            CLIDR_EL1 => self.clidr_el1,
            CSSELR_EL1 => self.csselr_el1,
            CTR_EL0 => self.ctr_el0,
            DCZID_EL0 => self.dczid_el0,

            SCTLR_EL1 => self.sctlr[1],
            SCTLR_EL2 => self.sctlr[2],
            SCTLR_EL3 => self.sctlr[3],
            CPACR_EL1 => self.cpacr[1],
            CPTR_EL2 => self.cptr[2],
            CPTR_EL3 => self.cptr[3],
            HCR_EL2 => self.hcr,
            SCR_EL3 => self.scr,

            TTBR0_EL1 => self.ttbr0[1],
            TTBR1_EL1 => self.ttbr1[1],
            TTBR0_EL2 => self.ttbr0[2],
            TTBR0_EL3 => self.ttbr0[3],
            TCR_EL1 => self.tcr[1],
            TCR_EL2 => self.tcr[2],
            TCR_EL3 => self.tcr[3],

            SPSR_EL1 => self.spsr[1],
            SPSR_EL2 => self.spsr[2],
            SPSR_EL3 => self.spsr[3],
            ELR_EL1 => self.elr[1],
            ELR_EL2 => self.elr[2],
            ELR_EL3 => self.elr[3],
            SP_EL0 => self.sp[0],
            SP_EL1 => self.sp[1],
            SP_EL2 => self.sp[2],
            CURRENT_EL => u64::from(self.el) << 2,
            SPSEL => u64::from(self.sp_sel),
            PAN => u64::from(self.pan),
            UAO => u64::from(self.uao),
            NZCV => {
                (u64::from(self.n) << 31)
                    | (u64::from(self.z) << 30)
                    | (u64::from(self.c) << 29)
                    | (u64::from(self.v) << 28)
            }
            DAIF => u64::from(self.daif) << 6,
            DIT => u64::from(self.dit),
            SSBS => u64::from(self.ssbs),
            TCO => u64::from(self.tco),
            FPCR => self.fpcr,
            FPSR => self.fpsr,

            ESR_EL1 => self.esr[1],
            ESR_EL2 => self.esr[2],
            ESR_EL3 => self.esr[3],
            FAR_EL1 => self.far[1],
            FAR_EL2 => self.far[2],
            FAR_EL3 => self.far[3],

            MAIR_EL1 => self.mair[1],
            MAIR_EL2 => self.mair[2],
            MAIR_EL3 => self.mair[3],
            AMAIR_EL1 | AMAIR_EL2 | AMAIR_EL3 => 0,

            VBAR_EL1 => self.vbar[1],
            VBAR_EL2 => self.vbar[2],
            VBAR_EL3 => self.vbar[3],
            RVBAR_EL1 | RVBAR_EL2 | RVBAR_EL3 => 0,
            ISR_EL1 => {
                (u64::from(self.irq_pending && !self.daif_masked(0b0010)) << 8)
                    | (u64::from(self.fiq_pending && !self.daif_masked(0b0001)) << 6)
            }

            CONTEXTIDR_EL1 => self.contextidr[1],
            CONTEXTIDR_EL2 => self.contextidr[2],
            TPIDR_EL1 => self.tpidr[1],
            TPIDR_EL2 => self.tpidr[2],
            TPIDR_EL3 => self.tpidr[3],
            TPIDR_EL0 | TPIDRRO_EL0 => self.tpidr_el0,

            CNTKCTL_EL1 => self.cntkctl,
            CNTHCTL_EL2 => self.cnthctl,
            CNTVOFF_EL2 => self.cntvoff,
            CNTFRQ_EL0 => self.cntfrq,
            CNTPCT_EL0 => self.counter(),
            CNTVCT_EL0 => self.virtual_counter(),
            CNTP_TVAL_EL0 => self.timer_read_tval(TIMER_PHYS),
            CNTP_CTL_EL0 => self.timer_read_ctl(TIMER_PHYS),
            CNTP_CVAL_EL0 => self.timer_read_cval(TIMER_PHYS),
            CNTV_TVAL_EL0 => self.timer_read_tval(TIMER_VIRT),
            CNTV_CTL_EL0 => self.timer_read_ctl(TIMER_VIRT),
            CNTV_CVAL_EL0 => self.timer_read_cval(TIMER_VIRT),
            CNTH_TVAL_EL2 => self.timer_read_tval(TIMER_HYP),
            CNTH_CTL_EL2 => self.timer_read_ctl(TIMER_HYP),
            CNTH_CVAL_EL2 => self.timer_read_cval(TIMER_HYP),
            CNTPS_TVAL_EL1 => self.timer_read_tval(TIMER_SECURE),
            CNTPS_CTL_EL1 => self.timer_read_ctl(TIMER_SECURE),
            CNTPS_CVAL_EL1 => self.timer_read_cval(TIMER_SECURE),

            other => {
                return Err(Trap::unimplemented(
                    self.pc,
                    0,
                    &format!(
                        "read of sysreg {:#x} (S{op0}_{op1}_C{crn}_C{crm}_{op2})",
                        other
                    ),
                ));
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_sysreg(
        &mut self,
        bus: &mut Bus,
        op0: u32,
        op1: u32,
        crn: u32,
        crm: u32,
        op2: u32,
        value: u64,
    ) -> Result<(), Trap> {
        self.effects += 1;
        if let Some(reg) = icc_reg(op1, crn, crm, op2).or_else(|| icc_reg_el23(op1, crn, crm, op2))
        {
            self.poll_due = true;
            let cpu = self.config.affinity as usize;
            if let Some(gic) = bus.irq_controller_mut() {
                gic.sysreg_write(cpu, reg, value);
            }
            return Ok(());
        }
        // SCTLR, HCR and SCR (CRn 1) and the TTBRs and TCR (CRn 2) change
        // translation.
        if op0 == 3 && (crn == 1 || crn == 2) {
            self.tlb.generation += 1;
        }

        if reads_zero(op0, op1, crn, crm, op2) {
            return Ok(());
        }
        if stored(op0, op1, crn, crm, op2) {
            self.scratch.insert(key(op0, op1, crn, crm, op2), value);
            return Ok(());
        }

        match key(op0, op1, crn, crm, op2) {
            SCTLR_EL1 => self.sctlr[1] = value,
            SCTLR_EL2 => self.sctlr[2] = value,
            SCTLR_EL3 => self.sctlr[3] = value,
            CPACR_EL1 => self.cpacr[1] = value,
            CPTR_EL2 => self.cptr[2] = value,
            CPTR_EL3 => self.cptr[3] = value,
            HCR_EL2 => self.hcr = value,
            SCR_EL3 => self.scr = value,

            TTBR0_EL1 => self.ttbr0[1] = value,
            TTBR1_EL1 => self.ttbr1[1] = value,
            TTBR0_EL2 => self.ttbr0[2] = value,
            TTBR0_EL3 => self.ttbr0[3] = value,
            TCR_EL1 => self.tcr[1] = value,
            TCR_EL2 => self.tcr[2] = value,
            TCR_EL3 => self.tcr[3] = value,

            SPSR_EL1 => self.spsr[1] = value,
            SPSR_EL2 => self.spsr[2] = value,
            SPSR_EL3 => self.spsr[3] = value,
            ELR_EL1 => self.elr[1] = value,
            ELR_EL2 => self.elr[2] = value,
            ELR_EL3 => self.elr[3] = value,
            SP_EL0 => {
                if self.trace_sp {
                    crate::diag::trace(format_args!("msr sp_el0, {value:#x} at pc={:#x}", self.pc));
                }
                self.sp[0] = value;
            }
            SP_EL1 => self.sp[1] = value,
            SP_EL2 => self.sp[2] = value,
            SPSEL => self.sp_sel = value & 1 != 0,
            PAN => self.pan = value & 1 != 0,
            UAO => self.uao = value & 1 != 0,
            NZCV => {
                self.n = value & (1 << 31) != 0;
                self.z = value & (1 << 30) != 0;
                self.c = value & (1 << 29) != 0;
                self.v = value & (1 << 28) != 0;
            }
            DAIF => self.daif = ((value >> 6) & 0xF) as u8,
            DIT => self.dit = value & 1 != 0,
            SSBS => self.ssbs = value & 1 != 0,
            TCO => self.tco = value & 1 != 0,
            FPCR => self.fpcr = value,
            FPSR => self.fpsr = value,

            ESR_EL1 => self.esr[1] = value,
            ESR_EL2 => self.esr[2] = value,
            ESR_EL3 => self.esr[3] = value,
            FAR_EL1 => self.far[1] = value,
            FAR_EL2 => self.far[2] = value,
            FAR_EL3 => self.far[3] = value,

            MAIR_EL1 => self.mair[1] = value,
            MAIR_EL2 => self.mair[2] = value,
            MAIR_EL3 => self.mair[3] = value,

            VBAR_EL1 => self.vbar[1] = value,
            VBAR_EL2 => self.vbar[2] = value,
            VBAR_EL3 => self.vbar[3] = value,

            CONTEXTIDR_EL1 => self.contextidr[1] = value,
            CONTEXTIDR_EL2 => self.contextidr[2] = value,
            TPIDR_EL1 => self.tpidr[1] = value,
            TPIDR_EL2 => self.tpidr[2] = value,
            TPIDR_EL3 => self.tpidr[3] = value,
            TPIDR_EL0 | TPIDRRO_EL0 => self.tpidr_el0 = value,

            CSSELR_EL1 => self.csselr_el1 = value,
            CNTKCTL_EL1 => self.cntkctl = value,
            CNTHCTL_EL2 => self.cnthctl = value,
            CNTVOFF_EL2 => {
                self.cntvoff = value;
                self.timer_check_at = 0;
            }
            CNTFRQ_EL0 => {
                self.cntfrq = value & 0xFFFF_FFFF;
                self.timer_check_at = 0;
            }
            CNTP_TVAL_EL0 => self.timer_write_tval(TIMER_PHYS, value),
            CNTP_CTL_EL0 => self.timer_write_ctl(TIMER_PHYS, value),
            CNTP_CVAL_EL0 => self.timer_write_cval(TIMER_PHYS, value),
            CNTV_TVAL_EL0 => self.timer_write_tval(TIMER_VIRT, value),
            CNTV_CTL_EL0 => self.timer_write_ctl(TIMER_VIRT, value),
            CNTV_CVAL_EL0 => self.timer_write_cval(TIMER_VIRT, value),
            CNTH_TVAL_EL2 => self.timer_write_tval(TIMER_HYP, value),
            CNTH_CTL_EL2 => self.timer_write_ctl(TIMER_HYP, value),
            CNTH_CVAL_EL2 => self.timer_write_cval(TIMER_HYP, value),
            CNTPS_TVAL_EL1 => self.timer_write_tval(TIMER_SECURE, value),
            CNTPS_CTL_EL1 => self.timer_write_ctl(TIMER_SECURE, value),
            CNTPS_CVAL_EL1 => self.timer_write_cval(TIMER_SECURE, value),

            other => {
                return Err(Trap::unimplemented(
                    self.pc,
                    0,
                    &format!(
                        "write to sysreg {:#x} (S{op0}_{op1}_C{crn}_C{crm}_{op2})",
                        other
                    ),
                ));
            }
        }
        Ok(())
    }
}

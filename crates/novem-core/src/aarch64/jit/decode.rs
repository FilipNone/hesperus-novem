// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Decodes the instructions the translator handles into a form with every
//! constant worked out. Anything else returns `None` and ends the block, so
//! the interpreter runs it. Field layouts follow `exec.rs`, and so does every
//! corner case: the two must agree bit for bit.

use super::super::exec::{decode_bit_masks, sign_extend};

/// Register number 31, which is XZR or SP depending on the instruction.
pub(super) const ZR: u8 = 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

impl Shift {
    fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::Lsl,
            1 => Self::Lsr,
            2 => Self::Asr,
            _ => Self::Ror,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OneSource {
    Rbit,
    Rev16,
    Rev32,
    Rev64,
    Clz,
    Cls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MulKind {
    Madd,
    Msub,
    Smaddl,
    Smsubl,
    Smulh,
    Umaddl,
    Umsubl,
    Umulh,
}

/// How a loaded value reaches the register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Extend {
    Zero,
    /// Sign-extend to 64 bits.
    Sign64,
    /// Sign-extend to 32 bits, upper half cleared.
    Sign32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Offset {
    Imm(i64),
    /// Register offset: `option` and shift as in the encoding.
    Reg {
        rm: u8,
        option: u8,
        shift: u8,
    },
}

/// Address of a single load or store: `base` (31 is SP) plus `offset`.
/// Post-indexed accesses use the base and then write back base + offset;
/// pre-indexed ones use and write back base + offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Address {
    pub base: u8,
    pub offset: Offset,
    pub post: bool,
    pub writeback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Op {
    /// `rd` <- constant (ADR, ADRP, MOVZ, MOVN). XZR discards.
    Const {
        rd: u8,
        value: u64,
    },
    MovK {
        sf: bool,
        rd: u8,
        shift: u8,
        imm: u16,
    },
    AddImm {
        sf: bool,
        sub: bool,
        flags: bool,
        rd: u8,
        rn: u8,
        imm: u64,
    },
    LogicImm {
        sf: bool,
        opc: u8,
        rd: u8,
        rn: u8,
        imm: u64,
    },
    Bitfield {
        sf: bool,
        opc: u8,
        rd: u8,
        rn: u8,
        immr: u8,
        imms: u8,
    },
    Extr {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        lsb: u8,
    },
    LogicReg {
        sf: bool,
        opc: u8,
        invert: bool,
        shift: Shift,
        amount: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    AddReg {
        sf: bool,
        sub: bool,
        flags: bool,
        shift: Shift,
        amount: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    AddExt {
        sf: bool,
        sub: bool,
        flags: bool,
        option: u8,
        amount: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Adc {
        sf: bool,
        sub: bool,
        flags: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    CondCmp {
        sf: bool,
        sub: bool,
        cond: u8,
        imm: Option<u8>,
        rm: u8,
        rn: u8,
        nzcv: u8,
    },
    CondSel {
        sf: bool,
        invert: bool,
        increment: bool,
        cond: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Div {
        sf: bool,
        signed: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    ShiftVar {
        sf: bool,
        shift: Shift,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    OneSource {
        sf: bool,
        kind: OneSource,
        rd: u8,
        rn: u8,
    },
    Mul {
        sf: bool,
        kind: MulKind,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    Nop,
    Load {
        rt: u8,
        size: u8,
        extend: Extend,
        addr: Address,
    },
    Store {
        rt: u8,
        size: u8,
        addr: Address,
    },
    /// PRFM: the address is worked out, memory isn't touched.
    Prefetch {
        addr: Address,
    },
    LoadPair {
        rt: u8,
        rt2: u8,
        size: u8,
        signed: bool,
        addr: Address,
    },
    StorePair {
        rt: u8,
        rt2: u8,
        size: u8,
        addr: Address,
    },
    LoadLiteral {
        rt: u8,
        size: u8,
        signed: bool,
        addr: u64,
    },
    /// LDR and STR of a SIMD register, 1 to 16 bytes. A load clears the
    /// rest of the register.
    LoadVector {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        rt: u8,
        bytes: u8,
        addr: Address,
    },
    StoreVector {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        rt: u8,
        bytes: u8,
        addr: Address,
    },
    LoadVectorPair {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        rt: u8,
        rt2: u8,
        bytes: u8,
        addr: Address,
    },
    StoreVectorPair {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        rt: u8,
        rt2: u8,
        bytes: u8,
        addr: Address,
    },
    /// AND, BIC, ORR, ORN, EOR, BSL, BIT and BIF on 64 or 128 bits; `op`
    /// is U:size.
    VectorLogic {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        q: bool,
        op: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// ADD and SUB on lanes of `8 << size` bits.
    VectorAdd {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        q: bool,
        sub: bool,
        size: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// SHL and USHR by an immediate, on lanes of `esize` bits.
    VectorShift {
        /// The word, for the interpreter when FP and SIMD are trapped.
        insn: u32,
        q: bool,
        left: bool,
        esize: u8,
        amount: u8,
        rd: u8,
        rn: u8,
    },
    Branch {
        target: u64,
        link: bool,
    },
    BranchCond {
        cond: u8,
        target: u64,
    },
    CompareBranch {
        sf: bool,
        nonzero: bool,
        rt: u8,
        target: u64,
    },
    TestBranch {
        nonzero: bool,
        rt: u8,
        bit: u8,
        target: u64,
    },
    BranchReg {
        rn: u8,
        link: bool,
    },
    /// MRS of MPIDR_EL1.
    ReadMpidr {
        rt: u8,
    },
    /// MRS and MSR of DAIF.
    ReadDaif {
        rt: u8,
    },
    WriteDaif {
        rt: u8,
    },
    /// MSR DAIFSet and DAIFClr.
    MaskDaif {
        set: bool,
        imm: u8,
    },
    /// MRS and MSR of a system register held in one core field.
    ReadField {
        rt: u8,
        field: Field,
    },
    WriteField {
        rt: u8,
        field: Field,
    },
    /// Anything else, run by the interpreter from inside the block.
    Interp {
        insn: u32,
    },
}

/// System registers that are a plain field of the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    SpsrEl1,
    ElrEl1,
    EsrEl1,
}

impl Op {
    /// True for instructions that end a block.
    pub(super) fn is_branch(&self) -> bool {
        matches!(
            self,
            Self::Branch { .. }
                | Self::BranchCond { .. }
                | Self::CompareBranch { .. }
                | Self::TestBranch { .. }
                | Self::BranchReg { .. }
        )
    }

    /// The target of a direct branch.
    pub(super) fn direct_target(&self) -> Option<u64> {
        match *self {
            Self::Branch { target, .. }
            | Self::BranchCond { target, .. }
            | Self::CompareBranch { target, .. }
            | Self::TestBranch { target, .. } => Some(target),
            _ => None,
        }
    }

    /// True for instructions that may call into the bus.
    pub(super) fn touches_memory(&self) -> bool {
        matches!(
            self,
            Self::Load { .. }
                | Self::Store { .. }
                | Self::LoadPair { .. }
                | Self::StorePair { .. }
                | Self::LoadLiteral { .. }
                | Self::LoadVector { .. }
                | Self::StoreVector { .. }
                | Self::LoadVectorPair { .. }
                | Self::StoreVectorPair { .. }
        )
    }

    /// True for instructions that write memory.
    pub(super) fn stores(&self) -> bool {
        matches!(
            self,
            Self::Store { .. }
                | Self::StorePair { .. }
                | Self::StoreVector { .. }
                | Self::StoreVectorPair { .. }
        )
    }

    /// Whether the instruction reads or writes SP, and whether it writes it.
    pub(super) fn stack_pointer(&self) -> (bool, bool) {
        match *self {
            Self::AddImm { flags, rd, rn, .. } | Self::AddExt { flags, rd, rn, .. } => {
                let writes = rd == ZR && !flags;
                (rn == ZR || writes, writes)
            }
            Self::LogicImm { opc, rd, .. } => {
                let writes = rd == ZR && opc != 0b11;
                (writes, writes)
            }
            Self::Load { addr, .. }
            | Self::Store { addr, .. }
            | Self::Prefetch { addr }
            | Self::LoadPair { addr, .. }
            | Self::StorePair { addr, .. }
            | Self::LoadVector { addr, .. }
            | Self::StoreVector { addr, .. }
            | Self::LoadVectorPair { addr, .. }
            | Self::StoreVectorPair { addr, .. } => {
                let uses = addr.base == ZR;
                (uses, uses && addr.writeback)
            }
            _ => (false, false),
        }
    }
}

fn reg(insn: u32, shift: u32) -> u8 {
    ((insn >> shift) & 0x1F) as u8
}

/// Decodes one instruction at `pc`, or `None` if the translator leaves it
/// to the interpreter.
pub(super) fn decode(insn: u32, pc: u64) -> Option<Op> {
    match (insn >> 25) & 0xF {
        0b1000 | 0b1001 => data_processing_imm(insn, pc),
        0b1010 | 0b1011 => branch_system(insn, pc),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => load_store(insn, pc),
        0b0101 | 0b1101 => data_processing_reg(insn),
        0b0111 | 0b1111 => vector(insn),
        _ => None,
    }
}

/// The few Advanced SIMD instructions hot enough to translate: bitwise
/// ops, lane-wise ADD and SUB, and SHL and USHR by an immediate.
fn vector(insn: u32) -> Option<Op> {
    let q = (insn >> 30) & 1 == 1;
    let u = (insn >> 29) & 1;
    let rd = reg(insn, 0);
    let rn = reg(insn, 5);
    if insn & 0x9F20_0400 == 0x0E20_0400 {
        let size = ((insn >> 22) & 3) as u8;
        let rm = reg(insn, 16);
        return match (insn >> 11) & 0x1F {
            0x03 => Some(Op::VectorLogic {
                insn,
                q,
                op: (u as u8) << 2 | size,
                rd,
                rn,
                rm,
            }),
            // One 64-bit lane in a 64-bit vector is reserved.
            0x10 if q || size != 3 => Some(Op::VectorAdd {
                insn,
                q,
                sub: u == 1,
                size,
                rd,
                rn,
                rm,
            }),
            _ => None,
        };
    }
    if insn & 0x9F80_0400 == 0x0F00_0400 {
        let immh = (insn >> 19) & 0xF;
        if immh == 0 {
            return None;
        }
        let esize = 8u32 << (31 - immh.leading_zeros());
        if esize == 64 && !q {
            return None;
        }
        let immhb = (insn >> 16) & 0x7F;
        let (left, amount) = match ((insn >> 11) & 0x1F, u) {
            (0x0A, 0) => (true, immhb - esize),
            (0x00, 1) => (false, 2 * esize - immhb),
            _ => return None,
        };
        return Some(Op::VectorShift {
            insn,
            q,
            left,
            esize: esize as u8,
            amount: amount as u8,
            rd,
            rn,
        });
    }
    None
}

fn data_processing_imm(insn: u32, pc: u64) -> Option<Op> {
    let sf = insn >> 31 == 1;
    let rd = reg(insn, 0);
    let rn = reg(insn, 5);
    match (insn >> 23) & 0x7 {
        0b000 | 0b001 => {
            let immlo = (insn >> 29) & 3;
            let immhi = (insn >> 5) & 0x7_FFFF;
            let imm = sign_extend((u64::from(immhi) << 2) | u64::from(immlo), 21);
            let value = if insn >> 31 == 1 {
                (pc & !0xFFF).wrapping_add(imm.wrapping_shl(12))
            } else {
                pc.wrapping_add(imm)
            };
            Some(Op::Const { rd, value })
        }
        0b010 => {
            let imm12 = u64::from((insn >> 10) & 0xFFF);
            let imm = if (insn >> 22) & 1 == 1 {
                imm12 << 12
            } else {
                imm12
            };
            Some(Op::AddImm {
                sf,
                sub: (insn >> 30) & 1 == 1,
                flags: (insn >> 29) & 1 == 1,
                rd,
                rn,
                imm,
            })
        }
        0b100 => {
            let n = (insn >> 22) & 1;
            let immr = (insn >> 16) & 0x3F;
            let imms = (insn >> 10) & 0x3F;
            let (wmask, _) = decode_bit_masks(n, imms, immr)?;
            let imm = if sf { wmask } else { wmask & 0xFFFF_FFFF };
            Some(Op::LogicImm {
                sf,
                opc: ((insn >> 29) & 3) as u8,
                rd,
                rn,
                imm,
            })
        }
        0b101 => {
            let opc = (insn >> 29) & 3;
            let hw = (insn >> 21) & 3;
            let imm16 = u64::from((insn >> 5) & 0xFFFF);
            if !sf && hw > 1 {
                return None;
            }
            let shift = hw * 16;
            let mask = if sf { u64::MAX } else { 0xFFFF_FFFF };
            match opc {
                0b00 => Some(Op::Const {
                    rd,
                    value: !(imm16 << shift) & mask,
                }),
                0b10 => Some(Op::Const {
                    rd,
                    value: (imm16 << shift) & mask,
                }),
                0b11 => Some(Op::MovK {
                    sf,
                    rd,
                    shift: shift as u8,
                    imm: imm16 as u16,
                }),
                _ => None,
            }
        }
        0b011 => None,
        0b110 => {
            let opc = ((insn >> 29) & 3) as u8;
            let n = (insn >> 22) & 1;
            let immr = (insn >> 16) & 0x3F;
            let imms = (insn >> 10) & 0x3F;
            // The reserved 32-bit forms with a 6-bit field stay with the
            // interpreter.
            if opc == 0b11 || (!sf && (n == 1 || immr >= 32 || imms >= 32)) {
                return None;
            }
            Some(Op::Bitfield {
                sf,
                opc,
                rd,
                rn,
                immr: ((insn >> 16) & 0x3F) as u8,
                imms: ((insn >> 10) & 0x3F) as u8,
            })
        }
        _ => {
            let op21 = (insn >> 29) & 3;
            let n = (insn >> 22) & 1;
            if op21 != 0 || (!sf && n == 1) {
                return None;
            }
            let lsb = ((insn >> 10) & 0x3F) as u8;
            if !sf && lsb >= 32 {
                return None;
            }
            Some(Op::Extr {
                sf,
                rd,
                rn,
                rm: reg(insn, 16),
                lsb,
            })
        }
    }
}

fn branch_system(insn: u32, pc: u64) -> Option<Op> {
    let top = insn >> 26;
    let bit25 = (insn >> 25) & 1;
    let bit24 = (insn >> 24) & 1;
    match top {
        0b000101 | 0b100101 => {
            let imm = sign_extend(u64::from(insn & 0x03FF_FFFF), 26) << 2;
            Some(Op::Branch {
                target: pc.wrapping_add(imm),
                link: top == 0b100101,
            })
        }
        0b010101 => {
            if bit24 == 1 || (insn >> 4) & 1 == 1 {
                return None;
            }
            let offset = sign_extend(u64::from((insn >> 5) & 0x7_FFFF), 19) << 2;
            Some(Op::BranchCond {
                cond: (insn & 0xF) as u8,
                target: pc.wrapping_add(offset),
            })
        }
        0b001101 | 0b101101 => {
            let rt = reg(insn, 0);
            if bit25 == 0 {
                let offset = sign_extend(u64::from((insn >> 5) & 0x7_FFFF), 19) << 2;
                Some(Op::CompareBranch {
                    sf: top == 0b101101,
                    nonzero: bit24 == 1,
                    rt,
                    target: pc.wrapping_add(offset),
                })
            } else {
                let b5 = (insn >> 31) & 1;
                let b40 = (insn >> 19) & 0x1F;
                let offset = sign_extend(u64::from((insn >> 5) & 0x3FFF), 14) << 2;
                Some(Op::TestBranch {
                    nonzero: bit24 == 1,
                    rt,
                    bit: ((b5 << 5) | b40) as u8,
                    target: pc.wrapping_add(offset),
                })
            }
        }
        0b110101 => {
            if bit25 == 1 {
                let opc = (insn >> 21) & 0xF;
                let op2 = (insn >> 16) & 0x1F;
                let op3 = (insn >> 10) & 0x3F;
                let op4 = insn & 0x1F;
                if op2 != 0b1_1111 || op3 != 0 || op4 != 0 {
                    return None;
                }
                let rn = reg(insn, 5);
                match opc {
                    0b0000 | 0b0010 => Some(Op::BranchReg { rn, link: false }),
                    0b0001 => Some(Op::BranchReg { rn, link: true }),
                    _ => None,
                }
            } else if bit24 == 1 {
                hint_or_barrier(insn).or_else(|| system_register(insn))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The few system register accesses hot enough to translate.
fn system_register(insn: u32) -> Option<Op> {
    let rt = reg(insn, 0);
    match insn & !0x1F {
        0xD538_00A0 => return Some(Op::ReadMpidr { rt }),
        0xD53B_4220 => return Some(Op::ReadDaif { rt }),
        0xD51B_4220 => return Some(Op::WriteDaif { rt }),
        0xD538_4000 => {
            return Some(Op::ReadField {
                rt,
                field: Field::SpsrEl1,
            });
        }
        0xD538_4020 => {
            return Some(Op::ReadField {
                rt,
                field: Field::ElrEl1,
            });
        }
        0xD538_5200 => {
            return Some(Op::ReadField {
                rt,
                field: Field::EsrEl1,
            });
        }
        0xD518_4000 => {
            return Some(Op::WriteField {
                rt,
                field: Field::SpsrEl1,
            });
        }
        0xD518_4020 => {
            return Some(Op::WriteField {
                rt,
                field: Field::ElrEl1,
            });
        }
        0xD518_5200 => {
            return Some(Op::WriteField {
                rt,
                field: Field::EsrEl1,
            });
        }
        _ => {}
    }
    // Cache maintenance by address, which the interpreter ignores. DC ZVA
    // writes memory and stays with it.
    let op1 = (insn >> 16) & 7;
    let crm = (insn >> 8) & 0xF;
    let op2 = (insn >> 5) & 7;
    if insn & 0xFFF8_F000 == 0xD508_7000 && matches!(op1, 0 | 3) && (op1, crm, op2) != (3, 4, 1) {
        return Some(Op::Nop);
    }
    let imm = ((insn >> 8) & 0xF) as u8;
    match insn & 0xFFFF_F0FF {
        0xD503_40DF => Some(Op::MaskDaif { set: true, imm }),
        0xD503_40FF => Some(Op::MaskDaif { set: false, imm }),
        _ => None,
    }
}

/// The hints and barriers the interpreter treats as no-ops.
fn hint_or_barrier(insn: u32) -> Option<Op> {
    let l = (insn >> 21) & 1;
    let op0 = (insn >> 19) & 3;
    let op1 = (insn >> 16) & 7;
    let crn = (insn >> 12) & 0xF;
    let crm = (insn >> 8) & 0xF;
    let op2 = (insn >> 5) & 7;
    let rt = insn & 0x1F;
    if l != 0 || op0 != 0 || op1 != 3 || rt != 31 {
        return None;
    }
    match (crn, crm, op2) {
        // WFE and WFI sleep, so they stay with the interpreter; every
        // other hint is a NOP on an ARMv8.0 core.
        (2, 0, 2 | 3) => None,
        (2, _, _) => Some(Op::Nop),
        // DSB, DMB and ISB.
        (3, _, 4..=6) => Some(Op::Nop),
        _ => None,
    }
}

fn load_store(insn: u32, pc: u64) -> Option<Op> {
    // SIMD structures, exclusives and SIMD registers stay with the
    // interpreter.
    if insn >> 31 == 0 && (insn >> 24) & 0x3E == 0b001100 {
        return None;
    }
    if (insn >> 24) & 0x3F == 0b001000 {
        return acquire_release(insn);
    }
    if (insn >> 26) & 1 == 1 {
        return match (insn >> 27) & 7 {
            0b101 => vector_pair(insn),
            0b111 => vector_single(insn),
            _ => None,
        };
    }
    match (insn >> 27) & 7 {
        0b011 if (insn >> 24) & 3 == 0 => load_literal(insn, pc),
        0b101 => pair(insn),
        0b111 => single(insn),
        _ => None,
    }
}

/// LDAR and STLR, which the interpreter runs as plain accesses.
fn acquire_release(insn: u32) -> Option<Op> {
    let o2 = (insn >> 23) & 1;
    let l = (insn >> 22) & 1;
    let o1 = (insn >> 21) & 1;
    let o0 = (insn >> 15) & 1;
    if o2 != 1 || o1 != 0 || o0 != 1 {
        return None;
    }
    let size = ((insn >> 30) & 3) as u8;
    let addr = Address {
        base: reg(insn, 5),
        offset: Offset::Imm(0),
        post: false,
        writeback: false,
    };
    let rt = reg(insn, 0);
    if l == 1 {
        Some(Op::Load {
            rt,
            size,
            extend: Extend::Zero,
            addr,
        })
    } else {
        Some(Op::Store { rt, size, addr })
    }
}

fn load_literal(insn: u32, pc: u64) -> Option<Op> {
    let opc = (insn >> 30) & 3;
    let addr = pc.wrapping_add(sign_extend(u64::from((insn >> 5) & 0x7_FFFF), 19) << 2);
    let rt = reg(insn, 0);
    match opc {
        0b00 => Some(Op::LoadLiteral {
            rt,
            size: 2,
            signed: false,
            addr,
        }),
        0b01 => Some(Op::LoadLiteral {
            rt,
            size: 3,
            signed: false,
            addr,
        }),
        0b10 => Some(Op::LoadLiteral {
            rt,
            size: 2,
            signed: true,
            addr,
        }),
        _ => Some(Op::Nop),
    }
}

fn pair(insn: u32) -> Option<Op> {
    let opc = (insn >> 30) & 3;
    let mode = (insn >> 23) & 7;
    let l = (insn >> 22) & 1;
    if mode > 0b011 {
        return None;
    }
    let (size, signed) = match opc {
        0b00 => (2u8, false),
        0b01 => (2, true),
        0b10 => (3, false),
        _ => return None,
    };
    let imm7 = u64::from((insn >> 15) & 0x7F);
    let offset = sign_extend(imm7, 7).wrapping_mul(1 << size) as i64;
    let addr = Address {
        base: reg(insn, 5),
        offset: Offset::Imm(offset),
        post: mode == 0b001,
        writeback: mode == 0b001 || mode == 0b011,
    };
    let rt = reg(insn, 0);
    let rt2 = reg(insn, 10);
    if l == 1 {
        Some(Op::LoadPair {
            rt,
            rt2,
            size,
            signed,
            addr,
        })
    } else {
        Some(Op::StorePair {
            rt,
            rt2,
            size,
            addr,
        })
    }
}

fn vector_pair(insn: u32) -> Option<Op> {
    let mode = (insn >> 23) & 7;
    let bytes: u8 = match (insn >> 30) & 3 {
        0b00 => 4,
        0b01 => 8,
        0b10 => 16,
        _ => return None,
    };
    if mode > 0b011 {
        return None;
    }
    let imm7 = u64::from((insn >> 15) & 0x7F);
    let addr = Address {
        base: reg(insn, 5),
        offset: Offset::Imm(sign_extend(imm7, 7).wrapping_mul(u64::from(bytes)) as i64),
        post: mode == 0b001,
        writeback: mode == 0b001 || mode == 0b011,
    };
    let (rt, rt2) = (reg(insn, 0), reg(insn, 10));
    Some(if (insn >> 22) & 1 == 1 {
        Op::LoadVectorPair {
            insn,
            rt,
            rt2,
            bytes,
            addr,
        }
    } else {
        Op::StoreVectorPair {
            insn,
            rt,
            rt2,
            bytes,
            addr,
        }
    })
}

fn vector_single(insn: u32) -> Option<Op> {
    let opc = (insn >> 22) & 3;
    let bytes: u8 = match ((insn >> 30) & 3, opc) {
        (0, 0b00 | 0b01) => 1,
        (0, _) => 16,
        (size, 0b00 | 0b01) => 1 << size,
        _ => return None,
    };
    let addr = single_address(insn, bytes.trailing_zeros() as u8)?;
    let rt = reg(insn, 0);
    Some(if opc & 1 == 1 {
        Op::LoadVector {
            insn,
            rt,
            bytes,
            addr,
        }
    } else {
        Op::StoreVector {
            insn,
            rt,
            bytes,
            addr,
        }
    })
}

/// The address of a single-register load or store whose access is
/// `1 << scale` bytes.
fn single_address(insn: u32, scale: u8) -> Option<Address> {
    let mode = (insn >> 24) & 3;
    let bit21 = (insn >> 21) & 1;
    let base = reg(insn, 5);
    Some(match mode {
        0b01 => Address {
            base,
            offset: Offset::Imm((u64::from((insn >> 10) & 0xFFF) << scale) as i64),
            post: false,
            writeback: false,
        },
        0b00 if bit21 == 1 => {
            let option = ((insn >> 13) & 7) as u8;
            if !matches!(option, 0b010 | 0b011 | 0b110 | 0b111) {
                return None;
            }
            // Bits 11:10 must be 0b10 for the register offset form.
            if (insn >> 10) & 3 != 0b10 {
                return None;
            }
            Address {
                base,
                offset: Offset::Reg {
                    rm: reg(insn, 16),
                    option,
                    shift: if (insn >> 12) & 1 == 1 { scale } else { 0 },
                },
                post: false,
                writeback: false,
            }
        }
        0b00 => {
            let offset = sign_extend(u64::from((insn >> 12) & 0x1FF), 9) as i64;
            match (insn >> 10) & 3 {
                0b00 => Address {
                    base,
                    offset: Offset::Imm(offset),
                    post: false,
                    writeback: false,
                },
                0b01 => Address {
                    base,
                    offset: Offset::Imm(offset),
                    post: true,
                    writeback: true,
                },
                0b11 => Address {
                    base,
                    offset: Offset::Imm(offset),
                    post: false,
                    writeback: true,
                },
                // Unprivileged LDTR/STTR.
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn single(insn: u32) -> Option<Op> {
    let size = ((insn >> 30) & 3) as u8;
    let opc = (insn >> 22) & 3;
    let addr = single_address(insn, size)?;
    let rt = reg(insn, 0);
    match (size, opc) {
        (_, 0b00) => Some(Op::Store { rt, size, addr }),
        (_, 0b01) => Some(Op::Load {
            rt,
            size,
            extend: Extend::Zero,
            addr,
        }),
        (0..=2, 0b10) => Some(Op::Load {
            rt,
            size,
            extend: Extend::Sign64,
            addr,
        }),
        (3, 0b10) => Some(Op::Prefetch { addr }),
        (0 | 1, 0b11) => Some(Op::Load {
            rt,
            size,
            extend: Extend::Sign32,
            addr,
        }),
        _ => None,
    }
}

fn data_processing_reg(insn: u32) -> Option<Op> {
    let sf = insn >> 31 == 1;
    let rd = reg(insn, 0);
    let rn = reg(insn, 5);
    let rm = reg(insn, 16);
    let op = (insn >> 21) & 0xFF;
    match op {
        0x50..=0x57 => {
            let amount = ((insn >> 10) & 0x3F) as u8;
            if !sf && amount >= 32 {
                return None;
            }
            Some(Op::LogicReg {
                sf,
                opc: ((insn >> 29) & 3) as u8,
                invert: (insn >> 21) & 1 == 1,
                shift: Shift::from_bits(insn >> 22),
                amount,
                rd,
                rn,
                rm,
            })
        }
        0x58 | 0x5a | 0x5c => {
            let amount = ((insn >> 10) & 0x3F) as u8;
            if !sf && amount >= 32 {
                return None;
            }
            Some(Op::AddReg {
                sf,
                sub: (insn >> 30) & 1 == 1,
                flags: (insn >> 29) & 1 == 1,
                shift: Shift::from_bits(insn >> 22),
                amount,
                rd,
                rn,
                rm,
            })
        }
        0x59 => {
            let amount = ((insn >> 10) & 7) as u8;
            if amount > 4 {
                return None;
            }
            Some(Op::AddExt {
                sf,
                sub: (insn >> 30) & 1 == 1,
                flags: (insn >> 29) & 1 == 1,
                option: ((insn >> 13) & 7) as u8,
                amount,
                rd,
                rn,
                rm,
            })
        }
        0xd0 => Some(Op::Adc {
            sf,
            sub: (insn >> 30) & 1 == 1,
            flags: (insn >> 29) & 1 == 1,
            rd,
            rn,
            rm,
        }),
        0xd2 => Some(Op::CondCmp {
            sf,
            sub: (insn >> 30) & 1 == 1,
            cond: ((insn >> 12) & 0xF) as u8,
            imm: ((insn >> 11) & 1 == 1).then_some(rm),
            rm,
            rn,
            nzcv: (insn & 0xF) as u8,
        }),
        0xd4 => {
            let op = (insn >> 30) & 1;
            let op2 = (insn >> 10) & 3;
            if op2 > 1 {
                return None;
            }
            Some(Op::CondSel {
                sf,
                invert: op == 1,
                increment: op2 == 1,
                cond: ((insn >> 12) & 0xF) as u8,
                rd,
                rn,
                rm,
            })
        }
        0xd6 => {
            let opcode = (insn >> 10) & 0x3F;
            if (insn >> 30) & 1 == 1 {
                let kind = match opcode {
                    0b000000 => OneSource::Rbit,
                    0b000001 => OneSource::Rev16,
                    0b000010 => OneSource::Rev32,
                    0b000011 if sf => OneSource::Rev64,
                    0b000100 => OneSource::Clz,
                    0b000101 => OneSource::Cls,
                    _ => return None,
                };
                Some(Op::OneSource { sf, kind, rd, rn })
            } else {
                match opcode {
                    0b000010 | 0b000011 => Some(Op::Div {
                        sf,
                        signed: opcode == 0b000011,
                        rd,
                        rn,
                        rm,
                    }),
                    0b001000..=0b001011 => Some(Op::ShiftVar {
                        sf,
                        shift: Shift::from_bits(opcode),
                        rd,
                        rn,
                        rm,
                    }),
                    _ => None,
                }
            }
        }
        0xd8..=0xdf => {
            if (insn >> 29) & 3 != 0 {
                return None;
            }
            let op31 = (insn >> 21) & 7;
            let o0 = (insn >> 15) & 1;
            let kind = match (op31, o0) {
                (0b000, 0) => MulKind::Madd,
                (0b000, 1) => MulKind::Msub,
                (0b001, 0) => MulKind::Smaddl,
                (0b001, 1) => MulKind::Smsubl,
                (0b010, 0) => MulKind::Smulh,
                (0b101, 0) => MulKind::Umaddl,
                (0b101, 1) => MulKind::Umsubl,
                (0b110, 0) => MulKind::Umulh,
                _ => return None,
            };
            Some(Op::Mul {
                sf,
                kind,
                rd,
                rn,
                rm,
                ra: reg(insn, 10),
            })
        }
        _ => None,
    }
}

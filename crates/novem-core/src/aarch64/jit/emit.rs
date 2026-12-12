// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Turns a decoded block into Cranelift IR.
//!
//! Guest registers stay in the core: every read is a load and every write a
//! store. Each register has its own alias region, so Cranelift forwards
//! values between instructions and drops repeated loads, and a block that
//! leaves early has nothing to write back.
//! Loads and stores look up the core's page table of host pointers
//! (`fast.rs`) inline and go straight to RAM on a hit. Everything else goes
//! through two helper calls, which run the core's own `read_mem` and
//! `write_mem`. A helper that faults leaves the trap in the context and the
//! block leaves before the faulting instruction changes anything. After an
//! access that went through the bus the block also leaves when the core
//! asks for an interrupt poll, exactly where the interpreter would poll.
//!
//! Direct branches to an instruction of the same block jump there. Going
//! backwards, the jump first checks that another pass fits in the
//! instructions the block may still run, and leaves otherwise, so a loop
//! runs inside the block without going back to the dispatcher.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{BlockArg, FuncRef, InstBuilder, MemFlagsData, Type, Value, types};
use cranelift_frontend::{FunctionBuilder, Variable};

use super::super::fast;
use super::decode::{Extend, Field, MulKind, Offset, OneSource, Op, Shift, ZR};

/// How a branch inside a block is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flow {
    /// The block ends here.
    End,
    /// A conditional branch: leave if taken, carry on otherwise.
    FallThrough,
    /// A direct branch the block follows to its target.
    Follow,
}

/// Field offsets the generated code needs.
#[derive(Debug, Clone, Copy)]
pub(super) struct Layout {
    pub x: i32,
    pub simd: i32,
    pub sp: i32,
    pub pc: i32,
    pub flags: [i32; 4],
    pub el: i32,
    pub sp_sel: i32,
    pub poll_due: i32,
    pub effects: i32,
    pub daif: i32,
    pub spsr_el1: i32,
    pub elr_el1: i32,
    pub esr_el1: i32,
    pub irq_pending: i32,
    pub fp_allowed: i32,
    pub fiq_pending: i32,
    pub faulted: i32,
    pub table: i32,
    pub last_pc: i32,
    pub limit: i32,
}

/// Instructions a block may run before it leaves through a loop's back
/// edge. Small enough for the spin detector, which compares whole exits.
const LOOP_CAP: i64 = 2048;

/// Exit status for a stop after an instruction the interpreter ran: Rust
/// looks at the core before going on.
const STATUS_STOP: u64 = 2;

/// Memory flags for each kind of state the block touches. Distinct alias
/// regions tell Cranelift that a store to one can't change another.
#[derive(Debug, Clone, Copy)]
pub(super) struct Regions {
    pub x: [MemFlagsData; 31],
    pub sp: MemFlagsData,
    pub nzcv: [MemFlagsData; 4],
    /// The SIMD registers.
    pub simd: MemFlagsData,
    /// Other core fields and the context.
    pub misc: MemFlagsData,
    /// The page table of host pointers.
    pub table: MemFlagsData,
    /// Guest RAM.
    pub guest: MemFlagsData,
}

impl Regions {
    pub(super) fn new(b: &mut FunctionBuilder<'_>) -> Self {
        let mut region = |id: u32, name: &'static str, base: MemFlagsData| {
            let region = b
                .func
                .dfg
                .alias_regions
                .insert(cranelift_codegen::ir::AliasRegionData {
                    user_id: id,
                    description: name.into(),
                });
            base.with_alias_region(Some(region))
        };
        let trusted = MemFlagsData::trusted();
        let x = std::array::from_fn(|reg| region(reg as u32, "x", trusted));
        let sp = region(31, "sp", trusted);
        let nzcv = std::array::from_fn(|flag| region(32 + flag as u32, "nzcv", trusted));
        let misc = region(36, "core", trusted);
        let table = region(37, "table", trusted);
        let guest = region(38, "guest", MemFlagsData::new().with_notrap());
        let simd = region(39, "simd", trusted);
        Self {
            x,
            sp,
            nzcv,
            simd,
            misc,
            table,
            guest,
        }
    }
}

pub(super) struct Emitter<'a, 'b> {
    pub b: &'a mut FunctionBuilder<'b>,
    pub layout: Layout,
    pub cpu: Value,
    pub ctx: Value,
    pub regions: Regions,
    /// Where the current SP lives in the core, if the block uses it.
    pub sp_addr: Value,
    pub exit: cranelift_codegen::ir::Block,
    pub load: FuncRef,
    pub store: FuncRef,
    pub exec: FuncRef,
    /// The page table and the exception level shifted into tag position.
    pub table: Value,
    pub el_tag: Value,
    /// Instructions run beyond the position in the block: grows by a pass
    /// on every loop, shrinks on a forward jump.
    pub extra: Variable,
    /// Set when an access of the current instruction went through a
    /// helper.
    pub slow: Variable,
    pub limit: Value,
    pub len: u32,
    /// Instructions that direct branches in the block jump to, by PC.
    pub heads: std::collections::HashMap<u64, (cranelift_codegen::ir::Block, u32)>,
    /// True once the instruction just emitted ended the block on every
    /// path.
    pub terminated: bool,
    /// Instructions the chain ran before this block, the third parameter.
    pub total: Value,
    /// MPIDR_EL1 of the core the block is for.
    pub mpidr: u64,
}

fn flags() -> MemFlagsData {
    MemFlagsData::trusted()
}

fn ones(width: u32) -> u64 {
    if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

/// `lane`, `width` bits wide, repeated across 64 bits.
fn replicate(lane: u64, width: u32) -> u64 {
    (0..64)
        .step_by(width as usize)
        .fold(0, |out, at| out | (lane & ones(width)) << at)
}

// The SIMD registers are read as two u64 halves.
const _: () = assert!(cfg!(target_endian = "little"));

fn ror_const(value: u64, amount: u32, width: u32) -> u64 {
    let amount = amount % width;
    let value = value & ones(width);
    if amount == 0 {
        return value;
    }
    ((value >> amount) | (value << (width - amount))) & ones(width)
}

impl Emitter<'_, '_> {
    fn imm(&mut self, value: u64) -> Value {
        self.b.ins().iconst(types::I64, value as i64)
    }

    fn x(&mut self, reg: u8) -> Value {
        if reg == ZR {
            return self.imm(0);
        }
        let offset = self.layout.x + 8 * i32::from(reg);
        self.b
            .ins()
            .load(types::I64, self.regions.x[reg as usize], self.cpu, offset)
    }

    fn x_or_sp(&mut self, reg: u8) -> Value {
        if reg == ZR {
            self.b
                .ins()
                .load(types::I64, self.regions.sp, self.sp_addr, 0)
        } else {
            self.x(reg)
        }
    }

    fn set_x(&mut self, reg: u8, value: Value) {
        if reg != ZR {
            let offset = self.layout.x + 8 * i32::from(reg);
            self.b
                .ins()
                .store(self.regions.x[reg as usize], value, self.cpu, offset);
        }
    }

    /// Half `high` of SIMD register `reg`; the registers are `u128` on a
    /// little-endian host, so the low half comes first.
    fn v(&mut self, reg: u8, high: bool) -> Value {
        let offset = self.layout.simd + 16 * i32::from(reg) + 8 * i32::from(high);
        self.b
            .ins()
            .load(types::I64, self.regions.simd, self.cpu, offset)
    }

    fn set_v(&mut self, reg: u8, low: Value, high: Value) {
        let offset = self.layout.simd + 16 * i32::from(reg);
        let region = self.regions.simd;
        self.b.ins().store(region, low, self.cpu, offset);
        self.b.ins().store(region, high, self.cpu, offset + 8);
    }

    /// Both halves of a vector operand, the high one zero for 64 bits.
    fn vector_operand(&mut self, reg: u8, q: bool) -> [Value; 2] {
        let low = self.v(reg, false);
        let high = if q { self.v(reg, true) } else { self.imm(0) };
        [low, high]
    }

    /// Loads `bytes` from `at` into SIMD register `rt`'s halves, in the
    /// interpreter's order: the low eight bytes before the high eight.
    fn vector_read(&mut self, at: Value, bytes: u8, index: u32, pc: u64) -> [Value; 2] {
        if bytes == 16 {
            let low = self.mem_read(at, 3, index, pc);
            let next = self.b.ins().iadd_imm_s(at, 8);
            let high = self.mem_read(next, 3, index, pc);
            [low, high]
        } else {
            let low = self.mem_read(at, bytes.trailing_zeros() as u8, index, pc);
            [low, self.imm(0)]
        }
    }

    fn vector_write(&mut self, at: Value, rt: u8, bytes: u8, index: u32, pc: u64) {
        let low = self.v(rt, false);
        if bytes == 16 {
            let high = self.v(rt, true);
            self.mem_write(at, low, 3, index, pc);
            let next = self.b.ins().iadd_imm_s(at, 8);
            self.mem_write(next, high, 3, index, pc);
        } else {
            self.mem_write(at, low, bytes.trailing_zeros() as u8, index, pc);
        }
    }

    /// Lane-wise ADD or SUB of one 64-bit half, with the top bit of every
    /// lane in `top` keeping carries inside their lanes.
    fn lanes_add(&mut self, a: Value, b: Value, top: u64, sub: bool) -> Value {
        let low = !top as i64;
        if sub {
            let lifted = self.b.ins().bor_imm_s(a, top as i64);
            let taken = self.b.ins().band_imm_s(b, low);
            let raw = self.b.ins().isub(lifted, taken);
            let not_b = self.b.ins().bnot(b);
            let tops = self.b.ins().bxor(a, not_b);
            let tops = self.b.ins().band_imm_s(tops, top as i64);
            self.b.ins().bxor(raw, tops)
        } else {
            let a_low = self.b.ins().band_imm_s(a, low);
            let b_low = self.b.ins().band_imm_s(b, low);
            let raw = self.b.ins().iadd(a_low, b_low);
            let tops = self.b.ins().bxor(a, b);
            let tops = self.b.ins().band_imm_s(tops, top as i64);
            self.b.ins().bxor(raw, tops)
        }
    }

    fn set_sp(&mut self, value: Value) {
        self.b.ins().store(self.regions.sp, value, self.sp_addr, 0);
    }

    fn read_flag(&mut self, index: usize) -> Value {
        let offset = self.layout.flags[index];
        self.b
            .ins()
            .load(types::I8, self.regions.nzcv[index], self.cpu, offset)
    }

    fn read_flags(&mut self) -> [Value; 4] {
        [0, 1, 2, 3].map(|index| self.read_flag(index))
    }

    fn set_x_or_sp(&mut self, reg: u8, value: Value) {
        if reg == ZR {
            self.set_sp(value);
        } else {
            self.set_x(reg, value);
        }
    }

    fn width_mask(&mut self, value: Value, sf: bool) -> Value {
        if sf {
            value
        } else {
            self.b.ins().band_imm_s(value, 0xFFFF_FFFF)
        }
    }

    fn set_x_sf(&mut self, reg: u8, value: Value, sf: bool) {
        let value = self.width_mask(value, sf);
        self.set_x(reg, value);
    }

    fn set_flags(&mut self, values: [Value; 4]) {
        for (index, value) in values.into_iter().enumerate() {
            let offset = self.layout.flags[index];
            self.b
                .ins()
                .store(self.regions.nzcv[index], value, self.cpu, offset);
        }
    }

    fn top_bit(&mut self, value: Value, sf: bool) -> Value {
        let shifted = self.b.ins().ushr_imm_s(value, if sf { 63 } else { 31 });
        let bit = self.b.ins().band_imm_s(shifted, 1);
        self.b.ins().ireduce(types::I8, bit)
    }

    fn is_zero(&mut self, value: Value) -> Value {
        self.b.ins().icmp_imm_s(IntCC::Equal, value, 0)
    }

    /// AddWithCarry as `exec.rs` has it: the result and N, Z, C, V.
    fn add_carry(&mut self, a: Value, b: Value, carry: Value, sf: bool) -> (Value, [Value; 4]) {
        let a = self.width_mask(a, sf);
        let b = self.width_mask(b, sf);
        if sf {
            let partial = self.b.ins().iadd(a, b);
            let sum = self.b.ins().iadd(partial, carry);
            // Carry out of bit 63: (a & b) | ((a | b) & !sum).
            let both = self.b.ins().band(a, b);
            let either = self.b.ins().bor(a, b);
            let not_sum = self.b.ins().bnot(sum);
            let lost = self.b.ins().band(either, not_sum);
            let carries = self.b.ins().bor(both, lost);
            let c = self.top_bit(carries, true);
            // Overflow: (a ^ sum) & (b ^ sum) has bit 63 set.
            let ax = self.b.ins().bxor(a, sum);
            let bx = self.b.ins().bxor(b, sum);
            let both_flip = self.b.ins().band(ax, bx);
            let v = self.top_bit(both_flip, true);
            let n = self.top_bit(sum, true);
            let z = self.is_zero(sum);
            (sum, [n, z, c, v])
        } else {
            let partial = self.b.ins().iadd(a, b);
            let sum = self.b.ins().iadd(partial, carry);
            let result = self.b.ins().band_imm_s(sum, 0xFFFF_FFFF);
            let carry_out = self.b.ins().ushr_imm_s(sum, 32);
            let carry_bit = self.b.ins().band_imm_s(carry_out, 1);
            let c = self.b.ins().ireduce(types::I8, carry_bit);
            let ax = self.b.ins().bxor(a, result);
            let bx = self.b.ins().bxor(b, result);
            let both_flip = self.b.ins().band(ax, bx);
            let v = self.top_bit(both_flip, false);
            let n = self.top_bit(result, false);
            let z = self.is_zero(result);
            (result, [n, z, c, v])
        }
    }

    fn add_sub(&mut self, a: Value, b: Value, sub: bool, sf: bool) -> (Value, [Value; 4]) {
        if sub {
            let inverted = self.b.ins().bnot(b);
            let one = self.imm(1);
            self.add_carry(a, inverted, one, sf)
        } else {
            let zero = self.imm(0);
            self.add_carry(a, b, zero, sf)
        }
    }

    /// ConditionHolds, as an I8 that is 0 or 1.
    fn condition(&mut self, cond: u8) -> Value {
        let [n, z, c, v] = self.read_flags();
        let base = match cond >> 1 {
            0b000 => z,
            0b001 => c,
            0b010 => n,
            0b011 => v,
            0b100 => {
                let not_z = self.b.ins().bxor_imm_s(z, 1);
                self.b.ins().band(c, not_z)
            }
            0b101 => self.b.ins().icmp(IntCC::Equal, n, v),
            0b110 => {
                let same = self.b.ins().icmp(IntCC::Equal, n, v);
                let not_z = self.b.ins().bxor_imm_s(z, 1);
                self.b.ins().band(same, not_z)
            }
            _ => self.b.ins().iconst(types::I8, 1),
        };
        if cond & 1 == 1 && cond != 0xF {
            self.b.ins().bxor_imm_s(base, 1)
        } else {
            base
        }
    }

    /// A 32-bit operation done on the low half, zero-extended back.
    fn narrow(&mut self, value: Value, op: impl FnOnce(&mut Self, Value) -> Value) -> Value {
        let low = self.b.ins().ireduce(types::I32, value);
        let result = op(self, low);
        self.b.ins().uextend(types::I64, result)
    }

    fn shift_imm(&mut self, value: Value, shift: Shift, amount: u8, sf: bool) -> Value {
        let amount = i64::from(amount);
        let apply = |e: &mut Self, v: Value| match shift {
            Shift::Lsl => e.b.ins().ishl_imm_s(v, amount),
            Shift::Lsr => e.b.ins().ushr_imm_s(v, amount),
            Shift::Asr => e.b.ins().sshr_imm_s(v, amount),
            Shift::Ror => e.b.ins().rotr_imm_s(v, amount),
        };
        if sf {
            apply(self, value)
        } else {
            self.narrow(value, apply)
        }
    }

    fn extend(&mut self, value: Value, option: u8, amount: u8, sf: bool) -> Value {
        let extended = match option {
            0 => self.b.ins().band_imm_s(value, 0xFF),
            1 => self.b.ins().band_imm_s(value, 0xFFFF),
            2 => self.b.ins().band_imm_s(value, 0xFFFF_FFFF),
            4 => self.sign_from(value, types::I8),
            5 => self.sign_from(value, types::I16),
            6 => self.sign_from(value, types::I32),
            _ => value,
        };
        let shifted = self.b.ins().ishl_imm_s(extended, i64::from(amount));
        self.width_mask(shifted, sf)
    }

    fn sign_from(&mut self, value: Value, ty: Type) -> Value {
        let low = self.b.ins().ireduce(ty, value);
        self.b.ins().sextend(types::I64, low)
    }

    fn rotate_right(&mut self, value: Value, amount: u32, sf: bool) -> Value {
        if amount == 0 {
            return value;
        }
        let amount = i64::from(amount);
        if sf {
            self.b.ins().rotr_imm_s(value, amount)
        } else {
            self.narrow(value, |e, v| e.b.ins().rotr_imm_s(v, amount))
        }
    }

    /// `index` instructions into the block, counting earlier passes and
    /// the blocks before it in the chain.
    fn counted(&mut self, index: u32) -> Value {
        let extra = self.b.use_var(self.extra);
        let before = self.b.ins().iadd(extra, self.total);
        self.b.ins().iadd_imm_s(before, i64::from(index))
    }

    /// Jumps to the exit block with these values.
    pub(super) fn leave(&mut self, next: Value, count: u32, status: u64, last_pc: u64) {
        let count = self.counted(count);
        let status = self.imm(status);
        let last = self.imm(last_pc);
        let exit = self.exit;
        self.b.ins().jump(
            exit,
            &[
                BlockArg::Value(next),
                BlockArg::Value(count),
                BlockArg::Value(status),
                BlockArg::Value(last),
            ],
        );
    }

    /// Leaves the block for the exit block if `condition` holds.
    fn leave_if(&mut self, condition: Value, next: Value, count: u32, status: u64, last_pc: u64) {
        let count = self.counted(count);
        let status = self.imm(status);
        let last = self.imm(last_pc);
        let stay = self.b.create_block();
        let out = self.b.create_block();
        self.b.set_cold_block(out);
        self.b.ins().brif(condition, out, &[], stay, &[]);
        self.b.switch_to_block(out);
        let exit = self.exit;
        self.b.ins().jump(
            exit,
            &[
                BlockArg::Value(next),
                BlockArg::Value(count),
                BlockArg::Value(status),
                BlockArg::Value(last),
            ],
        );
        self.b.switch_to_block(stay);
    }

    fn check_fault(&mut self, index: u32, pc: u64) {
        let ctx = self.ctx;
        let faulted = self
            .b
            .ins()
            .uload8(types::I32, flags(), ctx, self.layout.faulted);
        let next = self.imm(pc.wrapping_add(4));
        self.leave_if(faulted, next, index, 1, pc);
    }

    /// Branches to `direct` with the host address of an access of `bytes`
    /// at `addr` if the page table has it for this `kind`, and to `helper`
    /// otherwise. Accesses that cross into the next page always go to
    /// `helper`.
    fn probe(
        &mut self,
        addr: Value,
        bytes: i64,
        kind: usize,
        direct: cranelift_codegen::ir::Block,
        helper: cranelift_codegen::ir::Block,
    ) {
        let page = self.b.ins().ushr_imm_s(addr, 12);
        let slot = self
            .b
            .ins()
            .band_imm_s(page, (fast::TABLE_PAGES - 1) as i64);
        let offset = self.b.ins().ishl_imm_s(slot, fast::ENTRY_SHIFT);
        let entry = self.b.ins().iadd(self.table, offset);
        // The tag of the page the last byte is on. The next page can't
        // share this entry, so a crossing access never matches.
        let last = self.b.ins().iadd_imm_s(addr, bytes - 1);
        let masked = self.b.ins().band_imm_s(last, !0xFFF);
        let probe = self.b.ins().bor(masked, self.el_tag);
        let tag = self.b.ins().load(
            types::I64,
            self.regions.table,
            entry,
            fast::TAG_OFFSET[kind],
        );
        let hit = self.b.ins().icmp(IntCC::Equal, probe, tag);
        self.b
            .ins()
            .brif(hit, direct, &[BlockArg::Value(entry)], helper, &[]);
    }

    fn host(&mut self, block: cranelift_codegen::ir::Block, addr: Value) -> Value {
        let entry = self.b.append_block_param(block, types::I64);
        let addend = self
            .b
            .ins()
            .load(types::I64, self.regions.table, entry, fast::ADDEND_OFFSET);
        self.b.ins().iadd(addr, addend)
    }

    fn mem_read(&mut self, addr: Value, size: u8, index: u32, pc: u64) -> Value {
        let direct = self.b.create_block();
        let helper = self.b.create_block();
        let done = self.b.create_block();
        self.b.set_cold_block(helper);
        self.b.append_block_param(done, types::I64);
        self.probe(addr, 1 << size, fast::Kind::Read as usize, direct, helper);

        self.b.switch_to_block(direct);
        let host = self.host(direct, addr);
        // RAM is little-endian and so are the hosts Cranelift targets here.
        let raw = self.regions.guest;
        let value = match size {
            0 => self.b.ins().uload8(types::I64, raw, host, 0),
            1 => self.b.ins().uload16(types::I64, raw, host, 0),
            2 => self.b.ins().uload32(raw, host, 0),
            _ => self.b.ins().load(types::I64, raw, host, 0),
        };
        self.b.ins().jump(done, &[BlockArg::Value(value)]);

        self.b.switch_to_block(helper);
        let size = self.b.ins().iconst(types::I32, i64::from(size));
        let at = self.counted(index);
        let at = self.b.ins().ireduce(types::I32, at);
        let pc_value = self.imm(pc);
        let call = self
            .b
            .ins()
            .call(self.load, &[self.cpu, self.ctx, addr, size, at, pc_value]);
        let value = self.b.inst_results(call)[0];
        self.check_fault(index, pc);
        self.note_slow();
        self.b.ins().jump(done, &[BlockArg::Value(value)]);

        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    fn mem_write(&mut self, addr: Value, value: Value, size: u8, index: u32, pc: u64) {
        let direct = self.b.create_block();
        let helper = self.b.create_block();
        let done = self.b.create_block();
        self.b.set_cold_block(helper);
        self.probe(addr, 1 << size, fast::Kind::Write as usize, direct, helper);

        self.b.switch_to_block(direct);
        let host = self.host(direct, addr);
        let raw = self.regions.guest;
        match size {
            0 => self.b.ins().istore8(raw, value, host, 0),
            1 => self.b.ins().istore16(raw, value, host, 0),
            2 => self.b.ins().istore32(raw, value, host, 0),
            _ => self.b.ins().store(raw, value, host, 0),
        };
        self.b.ins().jump(done, &[]);

        self.b.switch_to_block(helper);
        let size = self.b.ins().iconst(types::I32, i64::from(size));
        let at = self.counted(index);
        let at = self.b.ins().ireduce(types::I32, at);
        let pc_value = self.imm(pc);
        self.b.ins().call(
            self.store,
            &[self.cpu, self.ctx, addr, value, size, at, pc_value],
        );
        self.check_fault(index, pc);
        self.note_slow();
        self.b.ins().jump(done, &[]);

        self.b.switch_to_block(done);
    }

    /// Notes that an access went through a helper, which may have asked
    /// for an interrupt poll.
    fn note_slow(&mut self) {
        let one = self.b.ins().iconst(types::I8, 1);
        self.b.def_var(self.slow, one);
    }

    /// Leaves after a memory instruction if one of its helpers asked for an
    /// interrupt poll. Only helpers can set the request.
    fn poll_exit(&mut self, index: u32, pc: u64) {
        let cpu = self.cpu;
        let due = self
            .b
            .ins()
            .uload8(types::I32, flags(), cpu, self.layout.poll_due);
        let next = self.imm(pc.wrapping_add(4));
        self.leave_if(due, next, index + 1, 0, pc);
    }

    /// After a memory instruction: leaves for an interrupt poll if one of
    /// its accesses went through a helper that asked for one.
    pub(super) fn slow_poll(&mut self, index: u32, pc: u64) {
        let slow = self.b.use_var(self.slow);
        let check = self.b.create_block();
        let after = self.b.create_block();
        self.b.set_cold_block(check);
        self.b.ins().brif(slow, check, &[], after, &[]);
        self.b.switch_to_block(check);
        let zero = self.b.ins().iconst(types::I8, 0);
        self.b.def_var(self.slow, zero);
        self.poll_exit(index, pc);
        self.b.ins().jump(after, &[]);
        self.b.switch_to_block(after);
    }

    /// Starts the instruction at `pc`, which is `index` into the block.
    pub(super) fn begin(&mut self, index: u32, pc: u64) {
        self.terminated = false;
        if let Some(&(head, _)) = self.heads.get(&pc) {
            debug_assert_eq!(self.heads[&pc].1, index);
            self.b.ins().jump(head, &[]);
            self.b.switch_to_block(head);
        }
    }

    /// Goes to the instruction at `target`, `k` into the block, from the
    /// branch `index` at `pc`. Backwards, only while another pass fits.
    pub(super) fn jump_within(&mut self, index: u32, pc: u64, target: u64) {
        let (head, k) = self.heads[&target];
        let extra = self.b.use_var(self.extra);
        let moved = self
            .b
            .ins()
            .iadd_imm_s(extra, i64::from(index) + 1 - i64::from(k));
        if k > index {
            self.b.def_var(self.extra, moved);
            self.b.ins().jump(head, &[]);
            return;
        }
        let ahead = self.b.ins().iadd(moved, self.total);
        let worst = self.b.ins().iadd_imm_s(ahead, i64::from(self.len));
        let fits = self
            .b
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, worst, self.limit);
        let short = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedLessThanOrEqual, moved, LOOP_CAP);
        let go = self.b.ins().band(fits, short);
        let again = self.b.create_block();
        let stop = self.b.create_block();
        self.b.ins().brif(go, again, &[], stop, &[]);

        self.b.switch_to_block(again);
        self.b.def_var(self.extra, moved);
        self.b.ins().jump(head, &[]);

        self.b.switch_to_block(stop);
        let next = self.imm(target);
        self.leave(next, index + 1, 0, pc);
    }

    /// A direct branch to an instruction of this block.
    fn local_branch(&mut self, op: Op, index: u32, pc: u64, flow: Flow, target: u64) {
        if let Op::Branch { link, .. } = op {
            if link {
                let ret = self.imm(pc.wrapping_add(4));
                self.set_x(30, ret);
            }
            self.jump_within(index, pc, target);
            self.terminated = true;
            return;
        }
        // Work out the next PC as an ordinary branch would.
        let heads = std::mem::take(&mut self.heads);
        let next = self.op(op, index, pc, Flow::End);
        self.heads = heads;
        let next = next.expect("branches give a next PC");
        let taken = self.b.ins().icmp_imm_s(IntCC::Equal, next, target as i64);
        let inside = self.b.create_block();
        let past = self.b.create_block();
        self.b.ins().brif(taken, inside, &[], past, &[]);

        self.b.switch_to_block(inside);
        self.jump_within(index, pc, target);

        self.b.switch_to_block(past);
        if flow == Flow::End {
            let next = self.imm(pc.wrapping_add(4));
            self.leave(next, index + 1, 0, pc);
            self.terminated = true;
        }
    }

    fn address(&mut self, base: u8, offset: Offset) -> (Value, Value) {
        let base = self.x_or_sp(base);
        let offset = match offset {
            Offset::Imm(value) => self.imm(value as u64),
            Offset::Reg { rm, option, shift } => {
                let index = self.x(rm);
                let index = match option {
                    0b010 => self.b.ins().band_imm_s(index, 0xFFFF_FFFF),
                    0b110 => self.sign_from(index, types::I32),
                    _ => index,
                };
                self.b.ins().ishl_imm_s(index, i64::from(shift))
            }
        };
        let moved = self.b.ins().iadd(base, offset);
        (base, moved)
    }

    fn loaded(&mut self, value: Value, size: u8, extend: Extend) -> Value {
        let ty = match size {
            0 => types::I8,
            1 => types::I16,
            2 => types::I32,
            _ => types::I64,
        };
        match extend {
            Extend::Zero => value,
            Extend::Sign64 => self.sign_from(value, ty),
            Extend::Sign32 => {
                let low = self.b.ins().ireduce(ty, value);
                let wide = self.b.ins().sextend(types::I32, low);
                self.b.ins().uextend(types::I64, wide)
            }
        }
    }

    /// Emits one instruction. Returns the next PC for a branch that ends
    /// the block. A conditional branch with `Flow::FallThrough` leaves when
    /// taken; a direct branch with `Flow::Follow` only sets the link
    /// register.
    pub(super) fn op(&mut self, op: Op, index: u32, pc: u64, flow: Flow) -> Option<Value> {
        if flow != Flow::Follow
            && let Some(target) = op.direct_target()
            && self.heads.contains_key(&target)
        {
            self.local_branch(op, index, pc, flow, target);
            return None;
        }
        if op.is_branch() && flow != Flow::End {
            self.inner_branch(op, index, pc, flow);
            return None;
        }
        match op {
            Op::Const { rd, value } => {
                let value = self.imm(value);
                self.set_x(rd, value);
            }
            Op::MovK { sf, rd, shift, imm } => {
                let old = self.x(rd);
                let kept = self.b.ins().band_imm_s(old, !(0xFFFFu64 << shift) as i64);
                let value = self
                    .b
                    .ins()
                    .bor_imm_s(kept, (u64::from(imm) << shift) as i64);
                self.set_x_sf(rd, value, sf);
            }
            Op::AddImm {
                sf,
                sub,
                flags,
                rd,
                rn,
                imm,
            } => {
                let base = self.x_or_sp(rn);
                let operand = self.imm(imm);
                let (result, nzcv) = self.add_sub(base, operand, sub, sf);
                if flags {
                    self.set_flags(nzcv);
                    self.set_x_sf(rd, result, sf);
                } else if rd == ZR {
                    let result = self.width_mask(result, sf);
                    self.set_sp(result);
                } else {
                    self.set_x_sf(rd, result, sf);
                }
            }
            Op::LogicImm {
                sf,
                opc,
                rd,
                rn,
                imm,
            } => {
                let base = self.x(rn);
                let result = match opc {
                    0b01 => self.b.ins().bor_imm_s(base, imm as i64),
                    0b10 => self.b.ins().bxor_imm_s(base, imm as i64),
                    _ => self.b.ins().band_imm_s(base, imm as i64),
                };
                let result = self.width_mask(result, sf);
                if opc == 0b11 {
                    let n = self.top_bit(result, sf);
                    let z = self.is_zero(result);
                    let c = self.read_flag(2);
                    let v = self.read_flag(3);
                    self.set_flags([n, z, c, v]);
                    self.set_x(rd, result);
                } else if rd == ZR {
                    self.set_sp(result);
                } else {
                    self.set_x(rd, result);
                }
            }
            Op::Bitfield {
                sf,
                opc,
                rd,
                rn,
                immr,
                imms,
            } => {
                let width = if sf { 64 } else { 32 };
                let (immr, imms) = (u32::from(immr), u32::from(imms));
                let source = self.x(rn);
                let source = self.width_mask(source, sf);
                let (mask, field) = if imms >= immr {
                    let mask = ones(imms - immr + 1) & ones(width);
                    let shifted = self.b.ins().ushr_imm_s(source, i64::from(immr));
                    (mask, self.b.ins().band_imm_s(shifted, mask as i64))
                } else {
                    let mask = ror_const(ones(imms + 1), immr, width);
                    let rotated = self.rotate_right(source, immr, sf);
                    (mask, self.b.ins().band_imm_s(rotated, mask as i64))
                };
                let result = match opc {
                    0b00 => {
                        let sign_bit = 63 - mask.leading_zeros();
                        let up = i64::from(63 - sign_bit);
                        let raised = self.b.ins().ishl_imm_s(field, up);
                        let extended = self.b.ins().sshr_imm_s(raised, up);
                        self.width_mask(extended, sf)
                    }
                    0b01 => {
                        let old = self.x(rd);
                        let old = self.width_mask(old, sf);
                        let kept = self.b.ins().band_imm_s(old, !mask as i64);
                        self.b.ins().bor(kept, field)
                    }
                    _ => field,
                };
                self.set_x_sf(rd, result, sf);
            }
            Op::Extr {
                sf,
                rd,
                rn,
                rm,
                lsb,
            } => {
                let width = if sf { 64 } else { 32 };
                let hi = self.x(rn);
                let hi = self.width_mask(hi, sf);
                let lo = self.x(rm);
                let lo = self.width_mask(lo, sf);
                let result = if lsb == 0 {
                    lo
                } else {
                    let low_part = self.b.ins().ushr_imm_s(lo, i64::from(lsb));
                    let high_part = self.b.ins().ishl_imm_s(hi, i64::from(width - lsb));
                    let joined = self.b.ins().bor(low_part, high_part);
                    self.width_mask(joined, sf)
                };
                self.set_x_sf(rd, result, sf);
            }
            Op::LogicReg {
                sf,
                opc,
                invert,
                shift,
                amount,
                rd,
                rn,
                rm,
            } => {
                let operand = self.x(rm);
                let operand = self.width_mask(operand, sf);
                let operand = self.shift_imm(operand, shift, amount, sf);
                let operand = if invert {
                    self.b.ins().bnot(operand)
                } else {
                    operand
                };
                let base = self.x(rn);
                let result = match opc {
                    0b01 => self.b.ins().bor(base, operand),
                    0b10 => self.b.ins().bxor(base, operand),
                    _ => self.b.ins().band(base, operand),
                };
                let result = self.width_mask(result, sf);
                if opc == 0b11 {
                    let n = self.top_bit(result, sf);
                    let z = self.is_zero(result);
                    let c = self.read_flag(2);
                    let v = self.read_flag(3);
                    self.set_flags([n, z, c, v]);
                }
                self.set_x(rd, result);
            }
            Op::AddReg {
                sf,
                sub,
                flags,
                shift,
                amount,
                rd,
                rn,
                rm,
            } => {
                let operand = self.x(rm);
                let operand = self.width_mask(operand, sf);
                let operand = self.shift_imm(operand, shift, amount, sf);
                let base = self.x(rn);
                let (result, nzcv) = self.add_sub(base, operand, sub, sf);
                if flags {
                    self.set_flags(nzcv);
                }
                self.set_x_sf(rd, result, sf);
            }
            Op::AddExt {
                sf,
                sub,
                flags,
                option,
                amount,
                rd,
                rn,
                rm,
            } => {
                let base = self.x_or_sp(rn);
                let operand = self.x(rm);
                let operand = self.extend(operand, option, amount, sf);
                let (result, nzcv) = self.add_sub(base, operand, sub, sf);
                if flags {
                    self.set_flags(nzcv);
                    self.set_x_sf(rd, result, sf);
                } else if rd == ZR {
                    let result = self.width_mask(result, sf);
                    self.set_sp(result);
                } else {
                    self.set_x_sf(rd, result, sf);
                }
            }
            Op::Adc {
                sf,
                sub,
                flags,
                rd,
                rn,
                rm,
            } => {
                let c = self.read_flag(2);
                let carry = self.b.ins().uextend(types::I64, c);
                let a = self.x(rn);
                let b = self.x(rm);
                let b = if sub { self.b.ins().bnot(b) } else { b };
                let (result, nzcv) = self.add_carry(a, b, carry, sf);
                if flags {
                    self.set_flags(nzcv);
                }
                self.set_x_sf(rd, result, sf);
            }
            Op::CondCmp {
                sf,
                sub,
                cond,
                imm,
                rm,
                rn,
                nzcv,
            } => {
                let holds = self.condition(cond);
                let a = self.x(rn);
                let b = match imm {
                    Some(value) => self.imm(u64::from(value)),
                    None => self.x(rm),
                };
                let (_, computed) = self.add_sub(a, b, sub, sf);
                let mut chosen = computed;
                for (index, value) in chosen.iter_mut().enumerate() {
                    let bit = (nzcv >> (3 - index)) & 1;
                    let constant = self.b.ins().iconst(types::I8, i64::from(bit));
                    *value = self.b.ins().select(holds, *value, constant);
                }
                self.set_flags(chosen);
            }
            Op::CondSel {
                sf,
                invert,
                increment,
                cond,
                rd,
                rn,
                rm,
            } => {
                let holds = self.condition(cond);
                let a = self.x(rn);
                let b = self.x(rm);
                let other = match (invert, increment) {
                    (false, false) => b,
                    (false, true) => self.b.ins().iadd_imm_s(b, 1),
                    (true, false) => self.b.ins().bnot(b),
                    (true, true) => self.b.ins().ineg(b),
                };
                let result = self.b.ins().select(holds, a, other);
                self.set_x_sf(rd, result, sf);
            }
            Op::Div {
                sf,
                signed,
                rd,
                rn,
                rm,
            } => {
                let a = self.x(rn);
                let a = self.width_mask(a, sf);
                let b = self.x(rm);
                let b = self.width_mask(b, sf);
                let zero = self.is_zero(b);
                let one = self.imm(1);
                let result = if signed {
                    let (sa, sb) = if sf {
                        (a, b)
                    } else {
                        (self.sign_from(a, types::I32), self.sign_from(b, types::I32))
                    };
                    let most_negative = self.b.ins().icmp_imm_s(IntCC::Equal, sa, i64::MIN);
                    let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, sb, -1);
                    let overflow = self.b.ins().band(most_negative, minus_one);
                    let unsafe_divisor = self.b.ins().bor(zero, overflow);
                    let divisor = self.b.ins().select(unsafe_divisor, one, sb);
                    let quotient = self.b.ins().sdiv(sa, divisor);
                    let nothing = self.imm(0);
                    self.b.ins().select(zero, nothing, quotient)
                } else {
                    let divisor = self.b.ins().select(zero, one, b);
                    let quotient = self.b.ins().udiv(a, divisor);
                    let nothing = self.imm(0);
                    self.b.ins().select(zero, nothing, quotient)
                };
                self.set_x_sf(rd, result, sf);
            }
            Op::ShiftVar {
                sf,
                shift,
                rd,
                rn,
                rm,
            } => {
                let a = self.x(rn);
                let amount = self.x(rm);
                let apply = |e: &mut Self, v: Value| {
                    let amount = if sf {
                        amount
                    } else {
                        e.b.ins().ireduce(types::I32, amount)
                    };
                    match shift {
                        Shift::Lsl => e.b.ins().ishl(v, amount),
                        Shift::Lsr => e.b.ins().ushr(v, amount),
                        Shift::Asr => e.b.ins().sshr(v, amount),
                        Shift::Ror => e.b.ins().rotr(v, amount),
                    }
                };
                let result = if sf {
                    apply(self, a)
                } else {
                    self.narrow(a, apply)
                };
                self.set_x(rd, result);
            }
            Op::OneSource { sf, kind, rd, rn } => {
                let a = self.x(rn);
                let a = self.width_mask(a, sf);
                let result = match kind {
                    OneSource::Rbit => {
                        if sf {
                            self.b.ins().bitrev(a)
                        } else {
                            self.narrow(a, |e, v| e.b.ins().bitrev(v))
                        }
                    }
                    OneSource::Rev16 => {
                        let low_bytes = if sf {
                            0x00FF_00FF_00FF_00FFu64
                        } else {
                            0x00FF_00FF
                        };
                        let low = self.b.ins().band_imm_s(a, low_bytes as i64);
                        let up = self.b.ins().ishl_imm_s(low, 8);
                        let down = self.b.ins().ushr_imm_s(a, 8);
                        let high = self.b.ins().band_imm_s(down, low_bytes as i64);
                        self.b.ins().bor(up, high)
                    }
                    OneSource::Rev32 => {
                        if sf {
                            let swapped = self.b.ins().bswap(a);
                            self.b.ins().rotr_imm_s(swapped, 32)
                        } else {
                            self.narrow(a, |e, v| e.b.ins().bswap(v))
                        }
                    }
                    OneSource::Rev64 => self.b.ins().bswap(a),
                    OneSource::Clz => {
                        if sf {
                            self.b.ins().clz(a)
                        } else {
                            self.narrow(a, |e, v| e.b.ins().clz(v))
                        }
                    }
                    OneSource::Cls => {
                        let count = |e: &mut Self, v: Value, bits: i64| {
                            let sign = e.b.ins().sshr_imm_s(v, bits - 1);
                            let folded = e.b.ins().bxor(v, sign);
                            let leading = e.b.ins().clz(folded);
                            e.b.ins().iadd_imm_s(leading, -1)
                        };
                        if sf {
                            count(self, a, 64)
                        } else {
                            self.narrow(a, |e, v| count(e, v, 32))
                        }
                    }
                };
                self.set_x_sf(rd, result, sf);
            }
            Op::Mul {
                sf,
                kind,
                rd,
                rn,
                rm,
                ra,
            } => {
                let a = self.x(rn);
                let b = self.x(rm);
                let acc = self.x(ra);
                let result = match kind {
                    MulKind::Madd | MulKind::Msub => {
                        let product = self.b.ins().imul(a, b);
                        if kind == MulKind::Madd {
                            self.b.ins().iadd(acc, product)
                        } else {
                            self.b.ins().isub(acc, product)
                        }
                    }
                    MulKind::Smaddl | MulKind::Smsubl => {
                        let a = self.sign_from(a, types::I32);
                        let b = self.sign_from(b, types::I32);
                        let product = self.b.ins().imul(a, b);
                        if kind == MulKind::Smaddl {
                            self.b.ins().iadd(acc, product)
                        } else {
                            self.b.ins().isub(acc, product)
                        }
                    }
                    MulKind::Umaddl | MulKind::Umsubl => {
                        let a = self.b.ins().band_imm_s(a, 0xFFFF_FFFF);
                        let b = self.b.ins().band_imm_s(b, 0xFFFF_FFFF);
                        let product = self.b.ins().imul(a, b);
                        if kind == MulKind::Umaddl {
                            self.b.ins().iadd(acc, product)
                        } else {
                            self.b.ins().isub(acc, product)
                        }
                    }
                    MulKind::Smulh => self.b.ins().smulhi(a, b),
                    MulKind::Umulh => self.b.ins().umulhi(a, b),
                };
                self.set_x_sf(rd, result, sf);
            }
            Op::Nop => {}
            Op::Load {
                rt,
                size,
                extend,
                addr,
            } => {
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let value = self.mem_read(at, size, index, pc);
                let value = self.loaded(value, size, extend);
                self.set_x(rt, value);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::Store { rt, size, addr } => {
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let value = self.x(rt);
                self.mem_write(at, value, size, index, pc);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::Prefetch { addr } => {
                let (_, moved) = self.address(addr.base, addr.offset);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::LoadPair {
                rt,
                rt2,
                size,
                signed,
                addr,
            } => {
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let second_at = self.b.ins().iadd_imm_s(at, 1i64 << size);
                let first = self.mem_read(at, size, index, pc);
                let second = self.mem_read(second_at, size, index, pc);
                let extend = if signed { Extend::Sign64 } else { Extend::Zero };
                let first = self.loaded(first, size, extend);
                let second = self.loaded(second, size, extend);
                self.set_x(rt, first);
                self.set_x(rt2, second);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::StorePair {
                rt,
                rt2,
                size,
                addr,
            } => {
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let second_at = self.b.ins().iadd_imm_s(at, 1i64 << size);
                let first = self.x(rt);
                let second = self.x(rt2);
                self.mem_write(at, first, size, index, pc);
                self.mem_write(second_at, second, size, index, pc);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::LoadLiteral {
                rt,
                size,
                signed,
                addr,
            } => {
                let at = self.imm(addr);
                let value = self.mem_read(at, size, index, pc);
                let extend = if signed { Extend::Sign64 } else { Extend::Zero };
                let value = self.loaded(value, size, extend);
                self.set_x(rt, value);
            }
            Op::Branch { target, link } => {
                if link {
                    let ret = self.imm(pc.wrapping_add(4));
                    self.set_x(30, ret);
                }
                return Some(self.imm(target));
            }
            Op::BranchCond { cond, target } => {
                let holds = self.condition(cond);
                let taken = self.imm(target);
                let next = self.imm(pc.wrapping_add(4));
                return Some(self.b.ins().select(holds, taken, next));
            }
            Op::CompareBranch {
                sf,
                nonzero,
                rt,
                target,
            } => {
                let value = self.x(rt);
                let value = self.width_mask(value, sf);
                let cc = if nonzero {
                    IntCC::NotEqual
                } else {
                    IntCC::Equal
                };
                let taken = self.b.ins().icmp_imm_s(cc, value, 0);
                let target = self.imm(target);
                let next = self.imm(pc.wrapping_add(4));
                return Some(self.b.ins().select(taken, target, next));
            }
            Op::TestBranch {
                nonzero,
                rt,
                bit,
                target,
            } => {
                let value = self.x(rt);
                let shifted = self.b.ins().ushr_imm_s(value, i64::from(bit));
                let bit = self.b.ins().band_imm_s(shifted, 1);
                let cc = if nonzero {
                    IntCC::NotEqual
                } else {
                    IntCC::Equal
                };
                let taken = self.b.ins().icmp_imm_s(cc, bit, 0);
                let target = self.imm(target);
                let next = self.imm(pc.wrapping_add(4));
                return Some(self.b.ins().select(taken, target, next));
            }
            Op::ReadMpidr { rt } => {
                self.count_effect();
                let value = self.imm(self.mpidr);
                self.set_x(rt, value);
            }
            Op::ReadDaif { rt } => {
                self.count_effect();
                let daif = self.load_daif();
                let value = self.b.ins().ishl_imm_s(daif, 6);
                self.set_x(rt, value);
            }
            Op::WriteDaif { rt } => {
                self.count_effect();
                let value = self.x(rt);
                let shifted = self.b.ins().ushr_imm_s(value, 6);
                let daif = self.b.ins().band_imm_s(shifted, 0xF);
                self.store_daif(daif);
                self.leave_if_deliverable(daif, index, pc);
            }
            Op::MaskDaif { set, imm } => {
                let daif = self.load_daif();
                let daif = if set {
                    self.b.ins().bor_imm_s(daif, i64::from(imm))
                } else {
                    self.b.ins().band_imm_s(daif, !i64::from(imm))
                };
                self.store_daif(daif);
                if !set {
                    self.leave_if_deliverable(daif, index, pc);
                }
            }
            Op::ReadField { rt, field } => {
                self.count_effect();
                let offset = self.field_offset(field);
                let cpu = self.cpu;
                let value = self
                    .b
                    .ins()
                    .load(types::I64, self.regions.misc, cpu, offset);
                self.set_x(rt, value);
            }
            Op::WriteField { rt, field } => {
                self.count_effect();
                let offset = self.field_offset(field);
                let value = self.x(rt);
                let cpu = self.cpu;
                self.b.ins().store(self.regions.misc, value, cpu, offset);
            }
            Op::LoadVector {
                insn,
                rt,
                bytes,
                addr,
            } => {
                self.fp_guard(insn, index, pc);
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let [low, high] = self.vector_read(at, bytes, index, pc);
                self.set_v(rt, low, high);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::StoreVector {
                insn,
                rt,
                bytes,
                addr,
            } => {
                self.fp_guard(insn, index, pc);
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                self.vector_write(at, rt, bytes, index, pc);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::LoadVectorPair {
                insn,
                rt,
                rt2,
                bytes,
                addr,
            } => {
                self.fp_guard(insn, index, pc);
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let second_at = self.b.ins().iadd_imm_s(at, i64::from(bytes));
                let [low, high] = self.vector_read(at, bytes, index, pc);
                let [low2, high2] = self.vector_read(second_at, bytes, index, pc);
                self.set_v(rt, low, high);
                self.set_v(rt2, low2, high2);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::StoreVectorPair {
                insn,
                rt,
                rt2,
                bytes,
                addr,
            } => {
                self.fp_guard(insn, index, pc);
                let (base, moved) = self.address(addr.base, addr.offset);
                let at = if addr.post { base } else { moved };
                let second_at = self.b.ins().iadd_imm_s(at, i64::from(bytes));
                self.vector_write(at, rt, bytes, index, pc);
                self.vector_write(second_at, rt2, bytes, index, pc);
                if addr.writeback {
                    self.set_x_or_sp(addr.base, moved);
                }
            }
            Op::VectorLogic {
                insn,
                q,
                op,
                rd,
                rn,
                rm,
            } => {
                self.fp_guard(insn, index, pc);
                let n = self.vector_operand(rn, q);
                let m = self.vector_operand(rm, q);
                let d = self.vector_operand(rd, q);
                let mut out = [n[0]; 2];
                for half in 0..2 {
                    let (n, m, d) = (n[half], m[half], d[half]);
                    let ins = self.b.ins();
                    out[half] = match op {
                        0 => ins.band(n, m),
                        1 => ins.band_not(n, m),
                        2 => ins.bor(n, m),
                        3 => ins.bor_not(n, m),
                        4 => ins.bxor(n, m),
                        // BSL, BIT and BIF pick bits by a mask.
                        5 => ins.bitselect(d, n, m),
                        6 => ins.bitselect(m, n, d),
                        _ => ins.bitselect(m, d, n),
                    };
                }
                // A 64-bit operation clears the top half, whatever ORN
                // makes of the zeros there.
                let high = if q { out[1] } else { self.imm(0) };
                self.set_v(rd, out[0], high);
            }
            Op::VectorAdd {
                insn,
                q,
                sub,
                size,
                rd,
                rn,
                rm,
            } => {
                self.fp_guard(insn, index, pc);
                let n = self.vector_operand(rn, q);
                let m = self.vector_operand(rm, q);
                let top = replicate(1 << ((8 << size) - 1), 8 << size);
                let low = self.lanes_add(n[0], m[0], top, sub);
                let high = if q {
                    self.lanes_add(n[1], m[1], top, sub)
                } else {
                    self.imm(0)
                };
                self.set_v(rd, low, high);
            }
            Op::VectorShift {
                insn,
                q,
                left,
                esize,
                amount,
                rd,
                rn,
            } => {
                self.fp_guard(insn, index, pc);
                let n = self.vector_operand(rn, q);
                let (esize, amount) = (u32::from(esize), u32::from(amount));
                let lane = ones(esize);
                let mut out = [n[0]; 2];
                for half in 0..2 {
                    out[half] = if amount >= esize {
                        // USHR by the lane width leaves nothing.
                        self.imm(0)
                    } else if left {
                        let shifted = self.b.ins().ishl_imm_s(n[half], i64::from(amount));
                        let keep = replicate((lane << amount) & lane, esize);
                        self.b.ins().band_imm_s(shifted, keep as i64)
                    } else {
                        let shifted = self.b.ins().ushr_imm_s(n[half], i64::from(amount));
                        let keep = replicate(lane >> amount, esize);
                        self.b.ins().band_imm_s(shifted, keep as i64)
                    };
                }
                let high = if q { out[1] } else { self.imm(0) };
                self.set_v(rd, out[0], high);
            }
            Op::Interp { insn } => {
                let (stop, next) = self.interpret(insn, index, pc);
                self.leave_if(stop, next, index + 1, STATUS_STOP, pc);
            }
            Op::BranchReg { rn, link } => {
                let target = self.x(rn);
                if link {
                    let ret = self.imm(pc.wrapping_add(4));
                    self.set_x(30, ret);
                }
                return Some(target);
            }
        }
        None
    }

    fn inner_branch(&mut self, op: Op, index: u32, pc: u64, flow: Flow) {
        match (op, flow) {
            (Op::Branch { link, .. }, Flow::Follow) => {
                if link {
                    let ret = self.imm(pc.wrapping_add(4));
                    self.set_x(30, ret);
                }
            }
            (
                Op::BranchCond { target, .. }
                | Op::CompareBranch { target, .. }
                | Op::TestBranch { target, .. },
                Flow::FallThrough,
            ) => {
                let next = self
                    .op(op, index, pc, Flow::End)
                    .expect("branches give a next PC");
                let taken = self.b.ins().icmp_imm_s(IntCC::Equal, next, target as i64);
                // A branch to the next instruction is taken and not taken
                // at once; either way the block goes on.
                if target != pc.wrapping_add(4) {
                    self.leave_if(taken, next, index + 1, 0, pc);
                }
            }
            _ => unreachable!("only direct and conditional branches stay inside a block"),
        }
    }

    /// Runs `insn` in the interpreter. Returns its request to stop and
    /// the PC after it; a fault has already left the block.
    fn interpret(&mut self, insn: u32, index: u32, pc: u64) -> (Value, Value) {
        let insn = self.b.ins().iconst(types::I32, i64::from(insn));
        let at = self.counted(index);
        let at = self.b.ins().ireduce(types::I32, at);
        let pc_value = self.imm(pc);
        let call = self
            .b
            .ins()
            .call(self.exec, &[self.cpu, self.ctx, insn, at, pc_value]);
        let stop = self.b.inst_results(call)[0];
        self.check_fault(index, pc);
        let cpu = self.cpu;
        let next = self
            .b
            .ins()
            .load(types::I64, self.regions.misc, cpu, self.layout.pc);
        (stop, next)
    }

    /// Hands a SIMD instruction to the interpreter, and leaves after it,
    /// while FP and SIMD are trapped; the interpreter raises the trap.
    fn fp_guard(&mut self, insn: u32, index: u32, pc: u64) {
        let cpu = self.cpu;
        let allowed =
            self.b
                .ins()
                .uload8(types::I32, self.regions.misc, cpu, self.layout.fp_allowed);
        let run = self.b.create_block();
        let trapped = self.b.create_block();
        self.b.set_cold_block(trapped);
        self.b.ins().brif(allowed, run, &[], trapped, &[]);
        self.b.switch_to_block(trapped);
        let (_, next) = self.interpret(insn, index, pc);
        self.leave(next, index + 1, STATUS_STOP, pc);
        self.b.switch_to_block(run);
    }

    fn field_offset(&self, field: Field) -> i32 {
        match field {
            Field::SpsrEl1 => self.layout.spsr_el1,
            Field::ElrEl1 => self.layout.elr_el1,
            Field::EsrEl1 => self.layout.esr_el1,
        }
    }

    /// As `read_sysreg` and `write_sysreg` do, for the spin detector.
    fn count_effect(&mut self) {
        let cpu = self.cpu;
        let misc = self.regions.misc;
        let effects = self
            .b
            .ins()
            .load(types::I64, misc, cpu, self.layout.effects);
        let more = self.b.ins().iadd_imm_s(effects, 1);
        self.b.ins().store(misc, more, cpu, self.layout.effects);
    }

    fn load_daif(&mut self) -> Value {
        let cpu = self.cpu;
        self.b
            .ins()
            .uload8(types::I64, self.regions.misc, cpu, self.layout.daif)
    }

    fn store_daif(&mut self, daif: Value) {
        let cpu = self.cpu;
        self.b
            .ins()
            .istore8(self.regions.misc, daif, cpu, self.layout.daif);
    }

    /// Leaves after an unmask that lets a pending interrupt in, as
    /// `interrupt_deliverable` decides.
    fn leave_if_deliverable(&mut self, daif: Value, index: u32, pc: u64) {
        let cpu = self.cpu;
        let misc = self.regions.misc;
        let irq = self
            .b
            .ins()
            .uload8(types::I64, misc, cpu, self.layout.irq_pending);
        let fiq = self
            .b
            .ins()
            .uload8(types::I64, misc, cpu, self.layout.fiq_pending);
        let irq_open = self.b.ins().band_imm_s(daif, 0b0010);
        let irq_open = self.b.ins().icmp_imm_s(IntCC::Equal, irq_open, 0);
        let fiq_open = self.b.ins().band_imm_s(daif, 0b0001);
        let fiq_open = self.b.ins().icmp_imm_s(IntCC::Equal, fiq_open, 0);
        let irq_in = self.b.ins().icmp_imm_s(IntCC::NotEqual, irq, 0);
        let fiq_in = self.b.ins().icmp_imm_s(IntCC::NotEqual, fiq, 0);
        let irq_now = self.b.ins().band(irq_in, irq_open);
        let fiq_now = self.b.ins().band(fiq_in, fiq_open);
        let now = self.b.ins().bor(irq_now, fiq_now);
        let next = self.imm(pc.wrapping_add(4));
        self.leave_if(now, next, index + 1, STATUS_STOP, pc);
    }

    /// Stores the PC and returns.
    /// The exit block: stores the PC and returns.
    pub(super) fn finish_exit(&mut self) {
        let exit = self.exit;
        self.b.switch_to_block(exit);
        let params = self.b.block_params(exit).to_vec();
        let (next, count, status, last) = (params[0], params[1], params[2], params[3]);
        let (cpu, ctx, layout) = (self.cpu, self.ctx, self.layout);
        let misc = self.regions.misc;
        self.b.ins().store(misc, last, ctx, layout.last_pc);
        self.b.ins().store(misc, next, cpu, layout.pc);
        let status = self.b.ins().ishl_imm_s(status, 32);
        let packed = self.b.ins().bor(count, status);
        self.b.ins().return_(&[packed]);
    }
}

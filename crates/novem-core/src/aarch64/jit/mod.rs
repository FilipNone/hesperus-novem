// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! A block translator for the AArch64 core, built on Cranelift.
//!
//! Code that runs often is translated a block at a time: integer,
//! load/store and branch instructions on one page, following direct
//! branches and the not-taken side of conditional ones, up to an indirect
//! branch, the first instruction the translator doesn't handle or the end of
//! the page. The rest stays with the interpreter. A block only runs when it can't
//! cross a point where the interpreter would do something between
//! instructions (the end of the slice, a timer, an interrupt poll), so both
//! paths give the same machine state instruction for instruction.
//!
//! Blocks are keyed by virtual PC and the host address of the code. Pages
//! that blocks came from are marked on the bus; a write to one drops the
//! blocks from that page, and it is translated again when it runs.
//!
//! Translation runs on a few threads of its own, so the cores carry on in
//! the interpreter while a block is being made.
//!
//! A block goes straight on to the block at the PC it leaves for, until the
//! instruction budget runs out, an interrupt poll is due, there is no block
//! there or a backward branch might be a spin loop. A small jump cache,
//! indexed by PC, finds the next block without going to the slot table.

mod decode;
mod emit;
mod memory;

use cranelift_codegen::ir::{AbiParam, InstBuilder, types};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};

use crate::bus::{AccessSize, Bus};
use crate::sched::Cycles;

use super::{Aarch64, Trap};
use decode::{Op, decode};
use emit::{Emitter, Flow, Layout};

/// Runs of a block before it is translated. Lower means more cold code
/// queued for the compile threads ahead of the code that matters.
const HOT: u16 = 64;
/// Longest block, in instructions.
const MAX_BLOCK: usize = 64;
const SLOTS: usize = 1 << 16;
/// Bits that say a PC may have a block in the spill map.
const SPILL_BITS: usize = 1 << 16;
/// A page whose code was overwritten this often is left to the
/// interpreter.
const MAX_CODE_WRITES: u32 = 8;
/// Translated blocks kept before the code memory is thrown away.
const MAX_BLOCKS: usize = 1 << 16;
/// Address space reserved for translated code; only what is used gets
/// memory.
const ARENA_BYTES: usize = 1 << 30;

/// A translated block. It takes the core, the context and the instructions
/// the chain ran before it, and returns the instructions run in total, with
/// a status in the top half: 0 ran normally, 1 trapped, 2 stopped after an
/// instruction the interpreter ran.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
struct BlockFn(std::ptr::NonNull<u8>);

type BlockCode = unsafe extern "C" fn(*mut Aarch64, *mut Context, u64) -> u64;

impl BlockFn {
    /// # Safety
    /// The block must come from the translator's live code memory.
    unsafe fn call(self, cpu: *mut Aarch64, ctx: *mut Context, total: u64) -> u64 {
        // SAFETY: blocks are built with exactly this signature.
        let code = unsafe { std::mem::transmute::<*const u8, BlockCode>(self.0.as_ptr()) };
        // SAFETY: the caller's promise.
        unsafe { code(cpu, ctx, total) }
    }
}

const STATUS_TRAP: u64 = 1;

/// What a running block shares with the helpers it calls.
#[repr(C)]
pub(crate) struct Context {
    faulted: u8,
    bus: *mut Bus,
    /// Machine cycle of the chain's first instruction.
    now: Cycles,
    /// The core's page table of host pointers.
    table: *mut u8,
    /// PC of the last instruction run, set on exit.
    last_pc: u64,
    /// Most instructions the chain may run.
    limit: u64,
    trap: Option<Trap>,
}

#[derive(Clone, Copy)]
struct Slot {
    pc: u64,
    host: usize,
    code: Option<BlockFn>,
    len: u16,
    hits: u16,
    /// Not translatable: the first instruction is left to the interpreter.
    refused: bool,
    /// Sent to the compile thread.
    pending: bool,
}

const EMPTY: Slot = Slot {
    pc: u64::MAX,
    host: 0,
    code: None,
    len: 0,
    hits: 0,
    refused: false,
    pending: false,
};

pub(crate) struct Jit {
    module: Option<JITModule>,
    helpers: Helpers,
    mpidr: u64,
    compiler: Compiler,
    /// Recently run blocks by PC; cleared with every change to translation
    /// by moving `jump_epoch`, which entries carry.
    jumps: Box<[Jump]>,
    jump_epoch: u64,
    /// Jobs sent and not yet installed.
    in_flight: usize,
    /// Bumped by a module reset; older jobs are dropped.
    module_generation: u64,
    slots: Box<[Slot]>,
    /// Translated blocks pushed out of `slots` by other PCs, so they don't
    /// have to be translated again.
    spill: std::collections::HashMap<(u64, usize), Slot>,
    spill_bits: Box<[u64]>,
    /// Translated blocks by the physical page their code came from.
    pages: std::collections::HashMap<u64, Vec<(u64, usize)>>,
    map_generation: u64,
    code_epoch: u64,
    blocks: usize,
    tlb_generation: u64,
    pub(crate) stats: JitStats,
}

// SAFETY: the module's code memory is owned by this value and only used by
// the thread that holds the core.
unsafe impl Send for Jit {}

impl std::fmt::Debug for Jit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jit")
            .field("blocks", &self.blocks)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct JitStats {
    compiled: u64,
    instructions: u64,
    runs: u64,
    flushes: u64,
    /// Pages whose blocks a code write dropped.
    pages_dropped: u64,
    /// Jobs the compile threads skipped because a flush made them stale.
    skipped: u64,
}

/// How a block ended.
pub(crate) enum Exit {
    /// `count` instructions ran, the last at `last_pc`, and the PC is set.
    Done { count: u64, last_pc: u64 },
    /// The instruction at `pc` faulted after `count` others ran.
    Trap { count: u64, pc: u64, trap: Trap },
    /// No block ran; the interpreter takes the next instruction. With
    /// `next_too`, the translator can't start here, so the instruction after
    /// it is worth trying.
    Interpret { next_too: bool },
}

/// A jump cache entry: the block at `tag`, which is the PC with the
/// exception level in its low bits, valid while `epoch` is current.
#[derive(Clone, Copy)]
struct Jump {
    tag: u64,
    code: Option<BlockFn>,
    len: u64,
    epoch: u64,
}

const NO_JUMP: Jump = Jump {
    tag: u64::MAX,
    code: None,
    len: 0,
    epoch: u64::MAX,
};
const JUMPS: usize = 1 << 15;

fn jump_index(pc: u64) -> usize {
    ((pc >> 2) as usize ^ (pc >> 15) as usize) & (JUMPS - 1)
}

fn layout() -> Layout {
    use std::mem::offset_of;
    Layout {
        x: offset_of!(Aarch64, x) as i32,
        simd: offset_of!(Aarch64, simd) as i32,
        sp: offset_of!(Aarch64, sp) as i32,
        pc: offset_of!(Aarch64, pc) as i32,
        flags: [
            offset_of!(Aarch64, n) as i32,
            offset_of!(Aarch64, z) as i32,
            offset_of!(Aarch64, c) as i32,
            offset_of!(Aarch64, v) as i32,
        ],
        el: offset_of!(Aarch64, el) as i32,
        sp_sel: offset_of!(Aarch64, sp_sel) as i32,
        poll_due: offset_of!(Aarch64, poll_due) as i32,
        effects: offset_of!(Aarch64, effects) as i32,
        daif: offset_of!(Aarch64, daif) as i32,
        spsr_el1: (offset_of!(Aarch64, spsr) + 8) as i32,
        elr_el1: (offset_of!(Aarch64, elr) + 8) as i32,
        esr_el1: (offset_of!(Aarch64, esr) + 8) as i32,
        irq_pending: offset_of!(Aarch64, irq_pending) as i32,
        fp_allowed: offset_of!(Aarch64, fp_allowed) as i32,
        fiq_pending: offset_of!(Aarch64, fiq_pending) as i32,
        faulted: offset_of!(Context, faulted) as i32,
        table: offset_of!(Context, table) as i32,
        last_pc: offset_of!(Context, last_pc) as i32,
        limit: offset_of!(Context, limit) as i32,
    }
}

fn access(size: u32) -> AccessSize {
    match size {
        0 => AccessSize::Byte,
        1 => AccessSize::Half,
        2 => AccessSize::Word,
        _ => AccessSize::Double,
    }
}

/// Loads for translated code.
///
/// # Safety
/// `cpu` and `ctx` come from [`Aarch64::run_block`], which holds both for
/// the length of the call.
unsafe extern "C" fn helper_load(
    cpu: *mut Aarch64,
    ctx: *mut Context,
    vaddr: u64,
    size: u32,
    index: u32,
    pc: u64,
) -> u64 {
    // SAFETY: see above; the block itself holds no references.
    let (cpu, ctx) = unsafe { (&mut *cpu, &mut *ctx) };
    // SAFETY: the bus outlives the block call.
    let bus = unsafe { &mut *ctx.bus };
    let now = ctx.now + u64::from(index);
    cpu.now = now;
    bus.set_now(now);
    bus.set_pc(pc);
    let el = cpu.el;
    match cpu.read_mem(bus, vaddr, access(size), el) {
        Ok(value) => value,
        Err(trap) => {
            ctx.trap = Some(trap);
            ctx.faulted = 1;
            0
        }
    }
}

/// Stores for translated code.
///
/// # Safety
/// As for [`helper_load`].
unsafe extern "C" fn helper_store(
    cpu: *mut Aarch64,
    ctx: *mut Context,
    vaddr: u64,
    value: u64,
    size: u32,
    index: u32,
    pc: u64,
) {
    // SAFETY: as in `helper_load`.
    let (cpu, ctx) = unsafe { (&mut *cpu, &mut *ctx) };
    // SAFETY: as in `helper_load`.
    let bus = unsafe { &mut *ctx.bus };
    let now = ctx.now + u64::from(index);
    cpu.now = now;
    bus.set_now(now);
    bus.set_pc(pc);
    let el = cpu.el;
    if let Err(trap) = cpu.write_mem(bus, vaddr, access(size), value, el) {
        ctx.trap = Some(trap);
        ctx.faulted = 1;
    }
}

/// Runs one instruction the translator has no code for, the way the
/// interpreter would. Returns 0 to carry on with the block and 1 to leave
/// it, which it does whenever the instruction did more than change
/// registers and memory: branched, trapped, slept, changed the exception
/// level, the interrupt mask, translation or a timer, or touched a device
/// that may have news for the interrupt controller.
///
/// # Safety
/// As for [`helper_load`].
unsafe extern "C" fn helper_exec(
    cpu: *mut Aarch64,
    ctx: *mut Context,
    insn: u32,
    index: u32,
    pc: u64,
) -> u64 {
    // SAFETY: as in `helper_load`.
    let (cpu, ctx) = unsafe { (&mut *cpu, &mut *ctx) };
    // SAFETY: as in `helper_load`.
    let bus = unsafe { &mut *ctx.bus };
    let now = ctx.now + u64::from(index);
    cpu.now = now;
    bus.set_now(now);
    bus.set_pc(pc);
    let before = (
        cpu.el,
        cpu.daif,
        cpu.sp_sel,
        cpu.tlb.generation,
        cpu.timer_check_at,
        bus.generation(),
        bus.code_epoch(),
    );
    cpu.pc = pc.wrapping_add(4);
    if let Err(trap) = cpu.execute(bus, insn, pc) {
        ctx.trap = Some(trap);
        ctx.faulted = 1;
        return 1;
    }
    // An MSR may have opened or closed FP and SIMD.
    cpu.fp_allowed = cpu.check_fp_access().is_ok();
    let after = (
        cpu.el,
        cpu.daif,
        cpu.sp_sel,
        cpu.tlb.generation,
        cpu.timer_check_at,
        bus.generation(),
        bus.code_epoch(),
    );
    // A change to the interrupt mask only matters if it lets a pending
    // interrupt in.
    let unmasked = after.1 != before.1 && cpu.interrupt_deliverable();
    let (mut before, mut after) = (before, after);
    before.1 = 0;
    after.1 = 0;
    let stop = cpu.pc != pc.wrapping_add(4)
        || cpu.poll_due
        || cpu.wfi
        || cpu.wfe
        || unmasked
        || before != after;
    u64::from(stop)
}

struct Helpers {
    load: FuncId,
    store: FuncId,
    exec: FuncId,
}

/// The signature every block has.
fn block_signature(module: &JITModule) -> cranelift_codegen::ir::Signature {
    let ptr = module.target_config().pointer_type();
    let mut signature = module.make_signature();
    for ty in [ptr, ptr, types::I64] {
        signature.params.push(AbiParam::new(ty));
    }
    signature.returns.push(AbiParam::new(types::I64));
    signature
}

fn new_module() -> Result<(JITModule, Helpers, cranelift_codegen::isa::OwnedTargetIsa), String> {
    let mut flags = settings::builder();
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(|e| e.to_string())?;
    flags.set("is_pic", "false").map_err(|e| e.to_string())?;
    flags.set("opt_level", "speed").map_err(|e| e.to_string())?;
    let verify = if cfg!(debug_assertions) {
        "true"
    } else {
        "false"
    };
    flags
        .set("enable_verifier", verify)
        .map_err(|e| e.to_string())?;
    let isa = cranelift_native::builder()?
        .finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())?;
    let mut builder = JITBuilder::with_isa(isa.clone(), default_libcall_names());
    // Blocks packed back to back, so the host's instruction cache and TLB
    // cover more of them.
    let memory = memory::PackedMemory::new(ARENA_BYTES).map_err(|e| e.to_string())?;
    builder.memory_provider(Box::new(memory));
    builder.symbol("novem_jit_load", helper_load as *const u8);
    builder.symbol("novem_jit_store", helper_store as *const u8);
    builder.symbol("novem_jit_exec", helper_exec as *const u8);
    let mut module = JITModule::new(builder);
    let ptr = module.target_config().pointer_type();

    let mut load = module.make_signature();
    for ty in [ptr, ptr, types::I64, types::I32, types::I32, types::I64] {
        load.params.push(AbiParam::new(ty));
    }
    load.returns.push(AbiParam::new(types::I64));
    let mut store = module.make_signature();
    for ty in [
        ptr,
        ptr,
        types::I64,
        types::I64,
        types::I32,
        types::I32,
        types::I64,
    ] {
        store.params.push(AbiParam::new(ty));
    }
    let mut exec = module.make_signature();
    for ty in [ptr, ptr, types::I32, types::I32, types::I64] {
        exec.params.push(AbiParam::new(ty));
    }
    exec.returns.push(AbiParam::new(types::I64));
    let load = module
        .declare_function("novem_jit_load", Linkage::Import, &load)
        .map_err(|e| e.to_string())?;
    let store = module
        .declare_function("novem_jit_store", Linkage::Import, &store)
        .map_err(|e| e.to_string())?;
    let exec = module
        .declare_function("novem_jit_exec", Linkage::Import, &exec)
        .map_err(|e| e.to_string())?;
    Ok((module, Helpers { load, store, exec }, isa))
}

fn imports(module: &JITModule, helpers: &Helpers, mpidr: u64) -> Imports {
    let signature = |id: FuncId| {
        (
            module
                .declarations()
                .get_function_decl(id)
                .signature
                .clone(),
            id.as_u32(),
        )
    };
    Imports {
        block_sig: block_signature(module),
        load: signature(helpers.load),
        store: signature(helpers.store),
        exec: signature(helpers.exec),
        frontend: module.target_config(),
        mpidr,
    }
}

/// What a block needs from the module it goes into.
#[derive(Clone)]
struct Imports {
    block_sig: cranelift_codegen::ir::Signature,
    load: (cranelift_codegen::ir::Signature, u32),
    store: (cranelift_codegen::ir::Signature, u32),
    exec: (cranelift_codegen::ir::Signature, u32),
    frontend: cranelift_codegen::isa::TargetFrontendConfig,
    /// MPIDR_EL1 of the core, a constant.
    mpidr: u64,
}

/// Imports a helper into `func` the way `Module::declare_func_in_func`
/// does, so relocations name the same function.
fn import_helper(
    func: &mut cranelift_codegen::ir::Function,
    (signature, index): &(cranelift_codegen::ir::Signature, u32),
) -> cranelift_codegen::ir::FuncRef {
    let signature = func.import_signature(signature.clone());
    let name = func.declare_imported_user_function(cranelift_codegen::ir::UserExternalName {
        namespace: 0,
        index: *index,
    });
    func.import_function(cranelift_codegen::ir::ExtFuncData {
        name: cranelift_codegen::ir::ExternalName::user(name),
        signature,
        colocated: false,
        patchable: false,
    })
}

/// Builds the IR for a block into `context.func`.
fn build_ir(
    context: &mut cranelift_codegen::Context,
    builder_context: &mut FunctionBuilderContext,
    imports: &Imports,
    ops: &[(Op, u64, Flow)],
    next_pc: u64,
) -> Option<()> {
    let frontend = imports.frontend;
    let load = import_helper(&mut context.func, &imports.load);
    let store = import_helper(&mut context.func, &imports.store);
    let exec = import_helper(&mut context.func, &imports.exec);
    let sp_used = ops.iter().any(|(op, _, _)| op.stack_pointer().0);
    let layout = layout();
    {
        let mut b = FunctionBuilder::new(&mut context.func, builder_context);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let cpu = b.block_params(entry)[0];
        let ctx = b.block_params(entry)[1];
        let total = b.block_params(entry)[2];
        let regions = emit::Regions::new(&mut b);
        let flags = regions.misc;

        let el = b.ins().uload8(types::I64, flags, cpu, layout.el);
        let sp_addr = if sp_used {
            // SP_ELx or SP_EL0, chosen as `Aarch64::sp` does.
            let sp_sel = b.ins().uload8(types::I64, flags, cpu, layout.sp_sel);
            let at_el0 = b
                .ins()
                .icmp_imm_s(cranelift_codegen::ir::condcodes::IntCC::Equal, el, 0);
            let no_sel =
                b.ins()
                    .icmp_imm_s(cranelift_codegen::ir::condcodes::IntCC::Equal, sp_sel, 0);
            let use_el0 = b.ins().bor(at_el0, no_sel);
            let zero = b.ins().iconst(types::I64, 0);
            let index = b.ins().select(use_el0, zero, el);
            let scaled = b.ins().ishl_imm_s(index, 3);
            let base = b.ins().iadd_imm_s(cpu, i64::from(layout.sp));
            b.ins().iadd(base, scaled)
        } else {
            cpu
        };

        let table = b.ins().load(types::I64, flags, ctx, layout.table);
        let el_tag = b.ins().ishl_imm_s(el, super::fast::TAG_EL_SHIFT);
        let limit = b.ins().load(types::I64, flags, ctx, layout.limit);
        let extra = b.declare_var(types::I64);
        let zero = b.ins().iconst(types::I64, 0);
        b.def_var(extra, zero);
        let slow = b.declare_var(types::I8);
        let no = b.ins().iconst(types::I8, 0);
        b.def_var(slow, no);
        // `write_mem` counts stores for the spin detector; a block that
        // may store counts once, which is enough to rule out a spin.
        if ops.iter().any(|(op, _, _)| op.stores()) {
            let effects = b.ins().load(types::I64, regions.misc, cpu, layout.effects);
            let more = b.ins().iadd_imm_s(effects, 1);
            b.ins().store(regions.misc, more, cpu, layout.effects);
        }

        // Instructions some direct branch in the block goes to, and the
        // one a block that runs into code it already has carries on at.
        let mut heads = std::collections::HashMap::new();
        for (op, _, flow) in ops {
            let target = match (op.direct_target(), flow) {
                (Some(target), Flow::End | Flow::FallThrough) => target,
                _ => continue,
            };
            if let Some(k) = ops.iter().position(|(_, at, _)| *at == target) {
                heads.entry(target).or_insert((b.create_block(), k as u32));
            }
        }
        if let Some(k) = ops.iter().position(|(_, at, _)| *at == next_pc) {
            heads.entry(next_pc).or_insert((b.create_block(), k as u32));
        }

        let exit = b.create_block();
        for _ in 0..4 {
            b.append_block_param(exit, types::I64);
        }

        let mut emitter = Emitter {
            b: &mut b,
            layout,
            cpu,
            ctx,
            regions,
            sp_addr,
            exit,
            load,
            store,
            exec,
            table,
            el_tag,
            extra,
            slow,
            limit,
            len: ops.len() as u32,
            heads,
            terminated: false,
            total,
            mpidr: imports.mpidr,
        };
        let mut ended = false;
        for (index, &(op, at, flow)) in ops.iter().enumerate() {
            let index = index as u32;
            emitter.begin(index, at);
            if let Some(next) = emitter.op(op, index, at, flow) {
                emitter.leave(next, index + 1, 0, at);
                ended = true;
                break;
            }
            if emitter.terminated {
                ended = true;
                break;
            }
            if op.touches_memory() {
                emitter.slow_poll(index, at);
            }
        }
        if !ended {
            let &(_, last, _) = ops.last()?;
            if emitter.heads.contains_key(&next_pc) {
                emitter.jump_within(ops.len() as u32 - 1, last, next_pc);
            } else {
                let next = emitter.b.ins().iconst(types::I64, next_pc as i64);
                emitter.leave(next, ops.len() as u32, 0, last);
            }
        }
        emitter.finish_exit();
        b.seal_all_blocks();
        b.finalize(frontend);
    }
    Some(())
}

/// Whether translation runs on its own thread. `NOVEM_JIT_SYNC` waits for
/// each block instead, which makes runs repeat exactly; tests always wait.
fn background_compile() -> bool {
    static BACKGROUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !cfg!(test) && *BACKGROUND.get_or_init(|| std::env::var_os("NOVEM_JIT_SYNC").is_none())
}

/// Work for the compile threads.
struct Job {
    ops: Vec<(Op, u64, Flow)>,
    next_pc: u64,
    pc: u64,
    host: usize,
    /// The module generation the job was made for; a reset drops it.
    generation: u64,
    /// The flush the job was made after; a later flush makes it stale.
    flush: u64,
    /// The code's physical page, and how often it had been rewritten.
    page: u64,
    writes: u32,
}

/// A compiled block, ready to go into code memory.
struct Done {
    job: Job,
    code: Option<Compiled>,
    /// Not compiled, because a flush made the job stale first.
    skipped: bool,
}

struct Compiled {
    bytes: Vec<u8>,
    align: u64,
    relocs: Vec<cranelift_codegen::MachReloc>,
    /// Function index of each user name the code refers to.
    names: Vec<u32>,
}

/// Compile threads per core: a share of the host's threads, leaving one
/// for the cores and one for the window. `NOVEM_JIT_THREADS` overrides it.
fn compile_threads() -> usize {
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| {
        std::env::var("NOVEM_JIT_THREADS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| {
                let host = std::thread::available_parallelism().map_or(1, |n| n.get());
                (host.saturating_sub(2) / 4).clamp(1, 4)
            })
            .max(1)
    })
}

/// What a core's compile threads share with it.
#[derive(Default)]
struct Shared {
    /// The core's latest flush; jobs from before it are skipped.
    flush: std::sync::atomic::AtomicU64,
    /// Set when the compiler goes away; queued jobs are dropped.
    closing: std::sync::atomic::AtomicBool,
}

/// Compiles blocks on threads of its own, so the core keeps running on
/// the interpreter while they work.
struct Compiler {
    jobs: Option<std::sync::mpsc::Sender<Job>>,
    done: std::sync::mpsc::Receiver<Done>,
    /// Received and not installed yet.
    ready: Vec<Done>,
    shared: std::sync::Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Compiler {
    fn new(isa: std::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, imports: Imports) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let (jobs, inbox) = std::sync::mpsc::channel::<Job>();
        let (outbox, done) = std::sync::mpsc::channel::<Done>();
        let inbox = std::sync::Arc::new(std::sync::Mutex::new(inbox));
        let shared = std::sync::Arc::new(Shared::default());
        let threads = (0..compile_threads())
            .filter_map(|_| {
                let (inbox, outbox) = (inbox.clone(), outbox.clone());
                let (isa, imports, shared) = (isa.clone(), imports.clone(), shared.clone());
                std::thread::Builder::new()
                    .name("novem-jit".into())
                    .spawn(move || {
                        let mut context = cranelift_codegen::Context::new();
                        let mut builder_context = FunctionBuilderContext::new();
                        loop {
                            let job = match inbox.lock() {
                                Ok(inbox) => inbox.recv(),
                                Err(_) => break,
                            };
                            let Ok(job) = job else { break };
                            if shared.closing.load(Relaxed) {
                                break;
                            }
                            let skipped = job.flush != shared.flush.load(Relaxed);
                            let code = if skipped {
                                None
                            } else {
                                compile_job(
                                    &*isa,
                                    &imports,
                                    &mut context,
                                    &mut builder_context,
                                    &job,
                                )
                            };
                            if outbox.send(Done { job, code, skipped }).is_err() {
                                break;
                            }
                        }
                    })
                    .ok()
            })
            .collect();
        Self {
            jobs: Some(jobs),
            done,
            ready: Vec::new(),
            shared,
            threads,
        }
    }
}

impl Drop for Compiler {
    fn drop(&mut self) {
        self.shared
            .closing
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.jobs = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn compile_job(
    isa: &dyn cranelift_codegen::isa::TargetIsa,
    imports: &Imports,
    context: &mut cranelift_codegen::Context,
    builder_context: &mut FunctionBuilderContext,
    job: &Job,
) -> Option<Compiled> {
    context.clear();
    context.func.signature = imports.block_sig.clone();
    build_ir(context, builder_context, imports, &job.ops, job.next_pc)?;
    let mut plane = cranelift_codegen::control::ControlPlane::default();
    let compiled = match context.compile(isa, &mut plane) {
        Ok(compiled) => compiled,
        Err(error) => {
            if cfg!(test) {
                crate::diag::trace(format_args!("jit: {:#x}: {:?}", job.pc, error.inner));
            }
            return None;
        }
    };
    let align = u64::from(compiled.buffer.min_alignment)
        .max(isa.function_alignment().minimum.into())
        .max(isa.symbol_alignment());
    let bytes = compiled.code_buffer().to_vec();
    let relocs = compiled.buffer.relocs().to_vec();
    let names = context
        .func
        .params
        .user_named_funcs()
        .values()
        .map(|name| name.index)
        .collect();
    Some(Compiled {
        bytes,
        align,
        relocs,
        names,
    })
}

impl Jit {
    pub(crate) fn new(mpidr: u64) -> Option<Self> {
        let (module, helpers, isa) = new_module().ok()?;
        let compiler = Compiler::new(isa, imports(&module, &helpers, mpidr));
        Some(Self {
            module: Some(module),
            helpers,
            compiler,
            jumps: vec![NO_JUMP; JUMPS].into_boxed_slice(),
            jump_epoch: 0,
            in_flight: 0,
            module_generation: 0,
            mpidr,
            slots: vec![EMPTY; SLOTS].into_boxed_slice(),
            spill: std::collections::HashMap::new(),
            spill_bits: vec![0; SPILL_BITS / 64].into_boxed_slice(),
            pages: std::collections::HashMap::new(),
            map_generation: 0,
            code_epoch: 0,
            blocks: 0,
            tlb_generation: u64::MAX,
            stats: JitStats::default(),
        })
    }

    fn slot_index(pc: u64) -> usize {
        ((pc >> 2) as usize ^ (pc >> 18) as usize) & (SLOTS - 1)
    }

    fn spill_bit(pc: u64) -> (usize, u64) {
        let hash = ((pc >> 2) as usize).wrapping_mul(0x9E37_79B9) >> 7;
        let bit = hash & (SPILL_BITS - 1);
        (bit / 64, 1 << (bit % 64))
    }

    /// Puts `slot` at `index`, keeping a translated block it replaces.
    fn replace(&mut self, index: usize, slot: Slot) {
        let old = self.slots[index];
        if old.code.is_some() {
            let (word, bit) = Self::spill_bit(old.pc);
            self.spill_bits[word] |= bit;
            self.spill.insert((old.pc, old.host), old);
        }
        self.slots[index] = slot;
    }

    /// A translated block for `pc` pushed out earlier, if any.
    fn unspill(&mut self, pc: u64, host: usize) -> Option<Slot> {
        let (word, bit) = Self::spill_bit(pc);
        if self.spill_bits[word] & bit == 0 {
            return None;
        }
        self.spill.remove(&(pc, host))
    }

    /// Drops the blocks from pages that were written, every block when
    /// memory was remapped or the bus lost track, and every link when
    /// translation changed.
    fn sync(&mut self, bus: &Bus, tlb_generation: u64) {
        if self.tlb_generation != tlb_generation {
            self.tlb_generation = tlb_generation;
            self.jump_epoch += 1;
        }
        if self.map_generation == bus.map_generation() && self.code_epoch == bus.code_epoch() {
            return;
        }
        if self.map_generation == bus.map_generation()
            && self.blocks <= MAX_BLOCKS
            && let Some(pages) = bus.code_written_since(self.code_epoch)
        {
            for page in pages {
                self.drop_page(page);
            }
            self.jump_epoch += 1;
            self.code_epoch = bus.code_epoch();
            return;
        }
        self.jump_epoch += 1;
        self.map_generation = bus.map_generation();
        self.code_epoch = bus.code_epoch();
        self.slots.fill(EMPTY);
        self.spill.clear();
        self.spill_bits.fill(0);
        self.pages.clear();
        self.stats.flushes += 1;
        self.compiler
            .shared
            .flush
            .store(self.stats.flushes, std::sync::atomic::Ordering::Relaxed);
        if self.blocks > MAX_BLOCKS {
            self.reset_module();
        }
    }

    /// Forgets the blocks translated from physical page `page`.
    fn drop_page(&mut self, page: u64) {
        let Some(blocks) = self.pages.remove(&page) else {
            return;
        };
        self.stats.pages_dropped += 1;
        for (pc, host) in blocks {
            let index = Self::slot_index(pc);
            let slot = &mut self.slots[index];
            if slot.pc == pc && slot.host == host {
                *slot = EMPTY;
            } else {
                self.spill.remove(&(pc, host));
            }
        }
    }

    fn reset_module(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: every slot was cleared, so nothing points into the
            // module's code any more.
            unsafe { module.free_memory() };
        }
        if let Ok((module, helpers, isa)) = new_module() {
            self.compiler = Compiler::new(isa, imports(&module, &helpers, self.mpidr));
            self.compiler
                .shared
                .flush
                .store(self.stats.flushes, std::sync::atomic::Ordering::Relaxed);
            self.in_flight = 0;
            self.helpers = helpers;
            self.module = Some(module);
        }
        self.module_generation += 1;
        self.blocks = 0;
    }

    /// Puts a finished block into code memory. It can run once the module
    /// is finalized. `None` if the module can't take it.
    fn define(&mut self, compiled: &Compiled) -> Option<FuncId> {
        let module = self.module.as_mut()?;
        let signature = block_signature(module);
        let id = module.declare_anonymous_function(&signature).ok()?;
        let relocs: Vec<cranelift_module::ModuleReloc> = compiled
            .relocs
            .iter()
            .map(|reloc| {
                use cranelift_codegen::RelocTarget;
                use cranelift_codegen::entity::EntityRef;
                use cranelift_codegen::ir::ExternalName;
                use cranelift_module::ModuleRelocTarget;
                let name = match &reloc.target {
                    RelocTarget::ExternalName(ExternalName::User(reference)) => {
                        ModuleRelocTarget::user(0, compiled.names[reference.index()])
                    }
                    RelocTarget::ExternalName(ExternalName::LibCall(libcall)) => {
                        ModuleRelocTarget::LibCall(*libcall)
                    }
                    RelocTarget::ExternalName(ExternalName::KnownSymbol(symbol)) => {
                        ModuleRelocTarget::KnownSymbol(*symbol)
                    }
                    RelocTarget::ExternalName(ExternalName::TestCase(_)) => {
                        unreachable!("blocks name no test cases")
                    }
                    RelocTarget::Label(label) => {
                        ModuleRelocTarget::FunctionOffset(id, label.as_offset())
                    }
                };
                cranelift_module::ModuleReloc {
                    offset: reloc.offset,
                    kind: reloc.kind,
                    name,
                    addend: reloc.addend,
                }
            })
            .collect();
        module
            .define_function_bytes(id, compiled.align, &compiled.bytes, &relocs)
            .ok()?;
        Some(id)
    }

    /// The entry of a block defined before the last finalize.
    fn finalized(&mut self, id: FuncId, pc: u64, ops: usize, bytes: usize) -> Option<BlockFn> {
        let module = self.module.as_mut()?;
        let code = module.get_finalized_function(id);
        if std::env::var_os("NOVEM_JIT_PERFMAP").is_some() {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(format!("/tmp/perf-{}.map", std::process::id()))
            {
                let _ = writeln!(f, "{:x} {bytes:x} g{pc:x}_n{ops}", code as usize);
            }
        }
        self.blocks += 1;
        self.stats.compiled += 1;
        std::ptr::NonNull::new(code.cast_mut()).map(BlockFn)
    }

    /// Waits for every job in flight and installs it. Tests use this to
    /// translate on the spot.
    fn wait_for_jobs(&mut self, bus: &Bus) {
        while self.in_flight > 0 {
            let Ok(done) = self.compiler.done.recv() else {
                self.in_flight = 0;
                break;
            };
            self.compiler.ready.push(done);
            self.in_flight -= 1;
        }
        self.collect(bus);
    }

    /// Installs the blocks the compile thread finished.
    #[inline]
    fn collect(&mut self, bus: &Bus) {
        if self.in_flight != 0 || !self.compiler.ready.is_empty() {
            self.collect_now(bus);
        }
    }

    #[inline(never)]
    fn collect_now(&mut self, bus: &Bus) {
        while let Ok(done) = self.compiler.done.try_recv() {
            self.in_flight -= 1;
            self.compiler.ready.push(done);
        }
        // Everything ready goes in with one finalize, which changes page
        // protections, rather than one per block.
        let mut defined = Vec::new();
        for Done { job, code, skipped } in std::mem::take(&mut self.compiler.ready) {
            // A flush, a write to the code's page or a new memory map since
            // the job was made means the block may be stale; it is made
            // again if it runs.
            self.stats.skipped += u64::from(skipped);
            let fresh = job.generation == self.module_generation
                && job.flush == self.stats.flushes
                && bus.code_writes(job.page << 12) == job.writes
                && self.map_generation == bus.map_generation();
            if !fresh {
                if let Some(slot) = self.slot_for(&job) {
                    slot.pending = false;
                    slot.hits = 0;
                }
                continue;
            }
            match code.as_ref().and_then(|compiled| self.define(compiled)) {
                Some(id) => defined.push((job, id, code.map_or(0, |c| c.bytes.len()))),
                None => self.refuse(&job),
            }
        }
        if defined.is_empty() {
            return;
        }
        let finalized = self
            .module
            .as_mut()
            .is_some_and(|module| module.finalize_definitions().is_ok());
        for (job, id, bytes) in defined {
            let block = if finalized {
                self.finalized(id, job.pc, job.ops.len(), bytes)
            } else {
                None
            };
            let Some(block) = block else {
                self.refuse(&job);
                continue;
            };
            let index = Self::slot_index(job.pc);
            let here = self.slots[index].pc == job.pc && self.slots[index].host == job.host;
            self.pages
                .entry(job.page)
                .or_default()
                .push((job.pc, job.host));
            let slot = Slot {
                pc: job.pc,
                host: job.host,
                code: Some(block),
                len: job.ops.len() as u16,
                hits: 0,
                refused: false,
                pending: false,
            };
            if here {
                self.slots[index] = slot;
            } else {
                let (word, bit) = Self::spill_bit(job.pc);
                self.spill_bits[word] |= bit;
                self.spill.insert((job.pc, job.host), slot);
            }
        }
    }

    /// The slot waiting for `job`'s block, if it still is.
    fn slot_for(&mut self, job: &Job) -> Option<&mut Slot> {
        let slot = &mut self.slots[Self::slot_index(job.pc)];
        (slot.pc == job.pc && slot.host == job.host).then_some(slot)
    }

    /// Leaves the code of a block that couldn't be installed to the
    /// interpreter.
    fn refuse(&mut self, job: &Job) {
        if let Some(slot) = self.slot_for(job) {
            slot.pending = false;
            slot.refused = true;
        }
    }
}

impl Aarch64 {
    /// Runs a translated block at the PC if there is one that fits in
    /// `limit` instructions, translating hot code on the way.
    pub(crate) fn run_block(&mut self, bus: &mut Bus, now: Cycles, limit: u64) -> Exit {
        self.try_block(bus, now, limit)
            .unwrap_or(Exit::Interpret { next_too: false })
    }

    fn try_block(&mut self, bus: &mut Bus, now: Cycles, limit: u64) -> Option<Exit> {
        let (code, len) = self.find_block(bus, true)?;
        if len > limit {
            return Some(Exit::Interpret { next_too: false });
        }
        let mut code = match code {
            Ok(code) => code,
            Err(exit) => return Some(exit),
        };
        // What an instruction run by the interpreter helper may change.
        let entry = (self.el, self.tlb.generation, self.timer_check_at);
        self.fp_allowed = self.check_fp_access().is_ok();

        let mut ctx = Context {
            faulted: 0,
            bus: std::ptr::from_mut(bus),
            now,
            table: self.fast.table(),
            last_pc: self.pc,
            limit,
            trap: None,
        };
        let cpu = std::ptr::from_mut(self);
        let mut total = 0u64;
        let mut runs = 0u64;
        let exit = loop {
            // SAFETY: `code` was translated for this core layout; it only
            // touches the core and the context, and the helpers it calls
            // get the same pointers back.
            let packed = unsafe { code.call(cpu, &mut ctx, total) };
            total = packed & 0xFFFF_FFFF;
            let status = packed >> 32;
            runs += 1;
            if status == STATUS_TRAP {
                let trap = ctx.trap.take().unwrap_or_else(Trap::undefined);
                break Exit::Trap {
                    count: total,
                    pc: ctx.last_pc,
                    trap,
                };
            }
            let done = Exit::Done {
                count: total,
                last_pc: ctx.last_pc,
            };
            if self.poll_due
                || self.wfi
                || self.wfe
                || (self.el, self.tlb.generation, self.timer_check_at) != entry
                || self.interrupt_deliverable()
            {
                break done;
            }
            if self.pc <= ctx.last_pc && self.spin_candidate() {
                break done;
            }
            match self.find_block(bus, false) {
                Some((Ok(next), len)) if len <= limit - total => code = next,
                _ => break done,
            }
        };
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.stats.runs += runs;
            jit.stats.instructions += total;
        }
        Some(exit)
    }

    /// The translated block at the PC and its length. Without one, counts
    /// a run towards translating the code there when `count` is set, and
    /// says what the interpreter should do.
    #[inline]
    fn find_block(&mut self, bus: &mut Bus, count: bool) -> Option<(Result<BlockFn, Exit>, u64)> {
        let pc = self.pc;
        let tag = pc | u64::from(self.el);
        {
            let jit = self.jit.as_deref()?;
            let jump = jit.jumps[jump_index(pc)];
            if jump.tag == tag
                && jump.epoch == jit.jump_epoch
                && let Some(code) = jump.code
                && jit.tlb_generation == self.tlb.generation
                && jit.code_epoch == bus.code_epoch()
                && jit.map_generation == bus.map_generation()
            {
                return Some((Ok(code), jump.len));
            }
        }
        self.find_slot(bus, count)
    }

    #[inline(never)]
    fn find_slot(&mut self, bus: &mut Bus, count: bool) -> Option<(Result<BlockFn, Exit>, u64)> {
        let pc = self.pc;
        let el = self.el;
        let host = self.fast.exec_identity(self.tlb.generation, bus, pc, el)?;
        let jit = self.jit.as_deref_mut()?;
        jit.sync(bus, self.tlb.generation);
        jit.collect(bus);
        let index = Jit::slot_index(pc);
        let mut slot = jit.slots[index];
        if slot.pc != pc || slot.host != host {
            if let Some(found) = jit.unspill(pc, host) {
                jit.replace(index, found);
                slot = found;
            } else {
                if count {
                    jit.replace(
                        index,
                        Slot {
                            pc,
                            host,
                            hits: 1,
                            ..EMPTY
                        },
                    );
                }
                return None;
            }
        }
        if slot.refused {
            return Some((Err(Exit::Interpret { next_too: true }), 0));
        }
        if let Some(code) = slot.code {
            let len = u64::from(slot.len);
            jit.jumps[jump_index(pc)] = Jump {
                tag: pc | u64::from(el),
                code: Some(code),
                len,
                epoch: jit.jump_epoch,
            };
            return Some((Ok(code), len));
        }
        if !count || slot.pending {
            return None;
        }
        let hits = slot.hits + 1;
        jit.slots[index].hits = hits;
        if hits >= HOT {
            self.translate_block(bus, pc, host, index);
        }
        None
    }

    fn translate_block(&mut self, bus: &mut Bus, pc: u64, host: usize, index: usize) {
        let el = self.el;
        let page = pc & !0xFFF;
        let mut words = [0u32; 1024];
        let count = self
            .fast
            .copy_code(self.tlb.generation, bus, page, el, &mut words);
        let mut ops: Vec<(Op, u64, Flow)> = Vec::with_capacity(16);
        let mut at = pc;
        while ops.len() < MAX_BLOCK {
            let slot = ((at & 0xFFF) / 4) as usize;
            if at & !0xFFF != page || slot >= count {
                break;
            }
            if ops.iter().any(|(_, seen, _)| *seen == at) {
                break;
            }
            let op = decode(words[slot], at).unwrap_or(Op::Interp { insn: words[slot] });
            match op {
                Op::Branch { target, .. }
                    if target & !0xFFF == page
                        && target & 3 == 0
                        && !ops.iter().any(|(_, seen, _)| *seen == target) =>
                {
                    ops.push((op, at, Flow::Follow));
                    at = target;
                }
                Op::BranchCond { .. } | Op::CompareBranch { .. } | Op::TestBranch { .. } => {
                    ops.push((op, at, Flow::FallThrough));
                    at = at.wrapping_add(4);
                }
                _ if op.is_branch() => {
                    ops.push((op, at, Flow::End));
                    break;
                }
                _ => {
                    ops.push((op, at, Flow::End));
                    at = at.wrapping_add(4);
                }
            }
        }
        // A conditional branch last in the block ends it like any branch.
        if let Some(last) = ops.last_mut()
            && last.2 == Flow::FallThrough
        {
            last.2 = Flow::End;
        }
        let paddr = self
            .translate(bus, pc, super::mmu::Access::Exec, el)
            .ok()
            .map(|t| t.paddr);
        let Some(jit) = self.jit.as_deref_mut() else {
            return;
        };
        let too_often = paddr.is_some_and(|p| bus.code_writes(p) >= MAX_CODE_WRITES);
        if cfg!(test) && (ops.is_empty() || paddr.is_none() || too_often) {
            crate::diag::trace(format_args!(
                "jit refused {pc:#x}: ops={} paddr={paddr:?} writes={}",
                ops.len(),
                paddr.map_or(0, |p| bus.code_writes(p))
            ));
        }
        let Some(paddr) = paddr.filter(|_| !ops.is_empty() && !too_often) else {
            jit.slots[index].refused = true;
            return;
        };
        // Marking the page only moves the bus generation, not the code
        // epoch: the block was read before any write.
        bus.mark_code(paddr);
        let job = Job {
            ops,
            next_pc: at,
            pc,
            host,
            generation: jit.module_generation,
            flush: jit.stats.flushes,
            page: paddr >> 12,
            writes: bus.code_writes(paddr),
        };
        let sent = jit
            .compiler
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok());
        if !sent {
            jit.slots[index].refused = true;
            return;
        }
        jit.in_flight += 1;
        if jit.slots[index].pc == pc && jit.slots[index].host == host {
            jit.slots[index].pending = true;
        } else {
            jit.replace(
                index,
                Slot {
                    pc,
                    host,
                    pending: true,
                    ..EMPTY
                },
            );
        }
        if !background_compile() {
            jit.wait_for_jobs(bus);
        }
    }
}

impl Drop for Jit {
    fn drop(&mut self) {
        if crate::diag::enabled("NOVEM_JIT_STATS") {
            crate::diag::trace(format_args!(
                "[jit] {:?} blocks={}",
                self.stats, self.blocks
            ));
        }
    }
}

#[cfg(test)]
mod tests;

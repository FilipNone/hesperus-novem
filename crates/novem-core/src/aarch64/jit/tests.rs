// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Runs random instructions through both the interpreter and the
//! translator and checks they leave the core and memory the same.

use super::*;
use crate::aarch64::Aarch64Config;
use crate::bus::UnmappedPolicy;
use crate::cpu::CpuFault;
use crate::memory::Memory;

const RAM: u64 = 0x4000_0000;
const RAM_LEN: usize = 0x1_0000;
const CODE: u64 = RAM + 0xF000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn vector(&mut self) -> u128 {
        u128::from(self.next()) << 64 | u128::from(self.next())
    }

    /// Register values that make loads and stores land in RAM often.
    fn value(&mut self) -> u64 {
        match self.next() % 6 {
            0 => self.next(),
            1 => self.next() % 64,
            2 => RAM + 0x4000 + (self.next() % 0x2000) * 8,
            3 => RAM + 0x6000 + self.next() % 0x100,
            4 => u64::from(self.next() as u32),
            _ => (self.next() as i8) as u64,
        }
    }
}

fn machine() -> (Aarch64, Bus) {
    let mut bus = Bus::new(UnmappedPolicy::Fault);
    bus.map_memory("ram", RAM, Memory::ram(RAM_LEN)).unwrap();
    let cpu = Aarch64::new(Aarch64Config::default());
    (cpu, bus)
}

#[derive(Debug, PartialEq)]
struct State {
    x: [u64; 31],
    sp: [u64; 4],
    pc: u64,
    flags: [bool; 4],
    el: u8,
    daif: u8,
    instructions: u64,
    elr: [u64; 4],
    esr: [u64; 4],
    far: [u64; 4],
    spsr: [u64; 4],
    pending: [bool; 2],
    simd: [u128; 32],
}

fn state(cpu: &Aarch64) -> State {
    State {
        x: cpu.x,
        sp: cpu.sp,
        pc: cpu.pc,
        flags: [cpu.n, cpu.z, cpu.c, cpu.v],
        el: cpu.el,
        daif: cpu.daif,
        instructions: cpu.instructions,
        elr: cpu.elr,
        esr: cpu.esr,
        far: cpu.far,
        spsr: cpu.spsr,
        pending: [cpu.irq_pending, cpu.fiq_pending],
        simd: cpu.simd,
    }
}

fn set_state(cpu: &mut Aarch64, rng: &mut Rng, seed_state: &State, sp_sel: bool) {
    cpu.x = seed_state.x;
    cpu.sp = seed_state.sp;
    cpu.pc = CODE;
    [cpu.n, cpu.z, cpu.c, cpu.v] = seed_state.flags;
    cpu.el = seed_state.el;
    cpu.sp_sel = sp_sel;
    cpu.daif = seed_state.daif;
    cpu.instructions = 0;
    cpu.elr = [0; 4];
    cpu.esr = [0; 4];
    cpu.far = [0; 4];
    cpu.spsr = [0; 4];
    cpu.exclusive = None;
    cpu.poll_due = false;
    // Pending interrupts: unmasking one leaves the block.
    [cpu.irq_pending, cpu.fiq_pending] = seed_state.pending;
    cpu.simd = seed_state.simd;
    cpu.irq_line = false;
    cpu.fiq_line = false;
    let _ = rng;
}

fn interpret(cpu: &mut Aarch64, bus: &mut Bus, insn: u32) -> Result<(), String> {
    let pc = cpu.pc;
    cpu.instructions += 1;
    cpu.pc = pc.wrapping_add(4);
    if let Err(trap) = cpu.execute(bus, insn, pc) {
        cpu.handle(bus, trap, pc).map_err(|f| format!("{f}"))?;
    }
    Ok(())
}

/// Interprets `count` instructions, fetching each from memory.
fn interpret_run(cpu: &mut Aarch64, bus: &mut Bus, count: u64) -> Result<(), String> {
    for _ in 0..count {
        let pc = cpu.pc;
        let insn = bus.read_u32(pc).map_err(|e| format!("{e}"))?;
        interpret(cpu, bus, insn)?;
    }
    Ok(())
}

fn translated_run(cpu: &mut Aarch64, bus: &mut Bus, limit: u64) -> Result<(), String> {
    let pc = cpu.pc;
    let el = cpu.el;
    cpu.fetch(bus, pc).map_err(|_| "fetch".to_owned())?;
    let host = cpu
        .fast
        .exec_identity(cpu.tlb.generation, bus, pc, el)
        .expect("code page cached");
    if let Some(jit) = cpu.jit.as_deref_mut() {
        jit.sync(bus, cpu.tlb.generation);
    }
    let index = Jit::slot_index(pc);
    cpu.translate_block(bus, pc, host, index);
    // Marking the code page dropped the cached page pointers.
    cpu.fetch(bus, pc).map_err(|_| "fetch".to_owned())?;
    match cpu.run_block(bus, 0, limit) {
        Exit::Done { count, .. } => {
            cpu.instructions += count;
            Ok(())
        }
        Exit::Trap {
            count,
            pc: at,
            trap,
        } => {
            cpu.instructions += count + 1;
            cpu.pc = at.wrapping_add(4);
            cpu.handle(bus, trap, at)
                .map(drop)
                .map_err(|f: CpuFault| format!("{f}"))
        }
        Exit::Interpret { .. } => Err("no block".to_owned()),
    }
}

fn memory(bus: &mut Bus) -> Vec<u8> {
    let mut out = vec![0; RAM_LEN];
    bus.read_block(RAM, &mut out).unwrap();
    out
}

fn op_name(op: &Op) -> String {
    let text = format!("{op:?}");
    text.split([' ', '{', '(']).next().unwrap_or("").to_owned()
}

/// SIMD encodings the translator handles: fixed bits, and the fields a test
/// may fill at random.
const VECTOR_FORMS: [(u32, u32); 10] = [
    // LDR/STR (B to Q) with an unsigned offset, and the unscaled, pre- and
    // post-indexed and register-offset forms.
    (0x3D00_0000, 0xC0FF_FFFF),
    (0x3C00_0000, 0xC0DF_FFFF),
    (0x3C20_0800, 0xC0DF_F3FF),
    // LDP/STP of S, D and Q registers.
    (0x2C00_0000, 0xC1FF_FFFF),
    // Three-same bitwise ops and ADD/SUB.
    (0x0E20_1C00, 0x60DF_03FF),
    (0x0E20_8400, 0x60DF_03FF),
    // SHL and USHR by an immediate.
    (0x0F00_5400, 0x407F_03FF),
    (0x2F00_0400, 0x407F_03FF),
    // Integer and SIMD forms the translator leaves alone.
    (0x0E20_0400, 0x60DF_FBFF),
    (0x0F00_0400, 0x607F_FBFF),
];

#[test]
fn translated_instructions_match_the_interpreter() {
    let iterations: usize = std::env::var("NOVEM_JIT_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4000);
    let (mut slow, mut slow_bus) = machine();
    let (mut fast, mut fast_bus) = machine();
    fast.jit = Jit::new(0x8000_0000 | fast.config.affinity).map(Box::new);
    assert!(fast.jit.is_some(), "Cranelift supports this host");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    let mut image = vec![0u8; RAM_LEN];
    let mut tested = 0;
    while tested < iterations {
        // Every fourth word is a SIMD form the translator handles, with
        // random register and offset fields; random words rarely hit one.
        let insn = if tested % 4 == 3 {
            let (base, fields) = VECTOR_FORMS[(rng.next() % VECTOR_FORMS.len() as u64) as usize];
            base | (rng.next() as u32 & fields)
        } else {
            rng.next() as u32
        };
        // Mostly instructions with their own code, some for the
        // interpreter helper.
        let op = match decode(insn, CODE) {
            Some(op) => op,
            None if rng.next().is_multiple_of(4) => Op::Interp { insn },
            None => continue,
        };
        tested += 1;
        *seen.entry(op_name(&op)).or_default() += 1;

        for byte in image.iter_mut() {
            *byte = rng.next() as u8;
        }
        image[(CODE - RAM) as usize..(CODE - RAM) as usize + 4]
            .copy_from_slice(&insn.to_le_bytes());
        // An undefined instruction ends the block after this one.
        image[(CODE - RAM) as usize + 4..(CODE - RAM) as usize + 8].fill(0);
        slow_bus.load(RAM, &image).unwrap();
        fast_bus.load(RAM, &image).unwrap();
        fast_bus.clear_code_writes();

        let mut regs = [0u64; 31];
        for reg in regs.iter_mut() {
            *reg = rng.value();
        }
        let seed = State {
            x: regs,
            sp: [rng.value(), rng.value(), rng.value(), rng.value()],
            pc: CODE,
            flags: [
                rng.next() & 1 == 1,
                rng.next() & 1 == 1,
                rng.next() & 1 == 1,
                rng.next() & 1 == 1,
            ],
            el: [1, 3][(rng.next() % 2) as usize],
            daif: 0xF,
            instructions: 0,
            elr: [0; 4],
            esr: [0; 4],
            far: [0; 4],
            spsr: [0; 4],
            pending: [false; 2],
            simd: std::array::from_fn(|_| rng.vector()),
        };
        let sp_sel = rng.next() & 1 == 1;
        set_state(&mut slow, &mut rng, &seed, sp_sel);
        set_state(&mut fast, &mut rng, &seed, sp_sel);

        // The block may run on into the undefined word that follows.
        let b = translated_run(&mut fast, &mut fast_bus, 64);
        let a = interpret_run(&mut slow, &mut slow_bus, fast.instructions.max(1));
        assert_eq!(a, b, "outcome of {insn:#010x} {op:?}");
        assert_eq!(
            state(&slow),
            state(&fast),
            "state after {insn:#010x} {op:?}"
        );
        assert!(
            memory(&mut slow_bus) == memory(&mut fast_bus),
            "memory after {insn:#010x} {op:?}"
        );
    }
    // Every kind of instruction came up at least once.
    assert!(seen.len() >= 20, "coverage: {seen:?}");
    for kind in [
        "LoadVector",
        "StoreVector",
        "LoadVectorPair",
        "StoreVectorPair",
        "VectorLogic",
        "VectorAdd",
        "VectorShift",
    ] {
        assert!(seen.contains_key(kind), "{kind} never came up: {seen:?}");
    }
}

#[test]
fn translated_sequences_match_the_interpreter() {
    let iterations: usize = std::env::var("NOVEM_JIT_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let (mut slow, mut slow_bus) = machine();
    let (mut fast, mut fast_bus) = machine();
    fast.jit = Jit::new(0x8000_0000 | fast.config.affinity).map(Box::new);
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut image = vec![0u8; RAM_LEN];
    for _ in 0..iterations {
        for byte in image.iter_mut() {
            *byte = rng.next() as u8;
        }
        let length = 2 + (rng.next() % 7) as usize;
        let mut words = Vec::new();
        while words.len() < length {
            // Short forward branches and conditional branches give blocks
            // that follow a branch or leave on one.
            // Short branches either way give blocks that follow a branch,
            // leave on one or loop.
            let reach = (rng.next() % 7) as i64 - 3;
            // The system register forms the translator handles.
            let system = [
                0xD538_00A0,
                0xD53B_4220,
                0xD51B_4220,
                0xD503_40DF,
                0xD503_40FF,
                0xD538_4000,
                0xD538_4020,
                0xD538_5200,
                0xD518_4000,
                0xD518_4020,
                0xD518_5200,
                0xD50B_7E20,
                0xD508_7620,
            ];
            let insn = match rng.next() % 9 {
                8 => {
                    let base = system[(rng.next() % system.len() as u64) as usize];
                    if base & 0xFF == 0xDF || base & 0xFF == 0xFF {
                        base | (((rng.next() % 16) as u32) << 8)
                    } else {
                        base | (rng.next() % 32) as u32
                    }
                }
                0 => 0x1400_0000 | (reach as u32 & 0x03FF_FFFF),
                1 => 0x5400_0000 | (((reach as u32) & 0x7_FFFF) << 5) | (rng.next() % 16) as u32,
                2 => {
                    0xB400_0000
                        | (((reach as u32) & 0x7_FFFF) << 5)
                        | (rng.next() % 31) as u32
                        | ((rng.next() % 2) as u32) << 24
                }
                _ => rng.next() as u32,
            };
            let at = CODE + 4 * words.len() as u64;
            if decode(insn, at).is_none() && !rng.next().is_multiple_of(8) {
                continue;
            }
            words.push(insn);
        }
        let start = (CODE - RAM) as usize;
        for (index, word) in words.iter().enumerate() {
            image[start + 4 * index..start + 4 * index + 4].copy_from_slice(&word.to_le_bytes());
        }
        image[start + 4 * words.len()..start + 4 * words.len() + 4].fill(0);
        slow_bus.load(RAM, &image).unwrap();
        fast_bus.load(RAM, &image).unwrap();
        fast_bus.clear_code_writes();

        let mut regs = [0u64; 31];
        for reg in regs.iter_mut() {
            *reg = rng.value();
        }
        let seed = State {
            x: regs,
            sp: [rng.value(), rng.value(), rng.value(), rng.value()],
            pc: CODE,
            flags: [
                rng.next() & 1 == 1,
                rng.next() & 1 == 1,
                rng.next() & 1 == 1,
                rng.next() & 1 == 1,
            ],
            el: [1, 3][(rng.next() % 2) as usize],
            daif: (rng.next() % 16) as u8,
            instructions: 0,
            elr: [0; 4],
            esr: [0; 4],
            far: [0; 4],
            spsr: [0; 4],
            pending: [rng.next().is_multiple_of(4), rng.next().is_multiple_of(4)],
            simd: std::array::from_fn(|_| rng.vector()),
        };
        let sp_sel = rng.next() & 1 == 1;
        set_state(&mut slow, &mut rng, &seed, sp_sel);
        set_state(&mut fast, &mut rng, &seed, sp_sel);

        let b = translated_run(&mut fast, &mut fast_bus, 64);
        // The interpreter runs as many instructions as the block did.
        let a = interpret_run(&mut slow, &mut slow_bus, fast.instructions);
        let listing: Vec<String> = words
            .iter()
            .map(|w| format!("{w:#010x} {:?}", decode(*w, CODE)))
            .collect();
        assert_eq!(a.is_ok(), b.is_ok(), "outcome of {listing:#?}: {a:?} {b:?}");
        assert_eq!(state(&slow), state(&fast), "state after {listing:#?}");
        assert!(
            memory(&mut slow_bus) == memory(&mut fast_bus),
            "memory after {listing:#?}"
        );
    }
}

#[test]
fn a_code_write_drops_only_its_page() {
    let (mut cpu, mut bus) = machine();
    cpu.jit = Jit::new(0x8000_0000).map(Box::new);
    cpu.jit_wanted = true;
    cpu.el = 1;
    cpu.daif = 0xF;
    let first = RAM + 0x1000;
    let second = RAM + 0x2000;
    // add x1, x1, #1; ret, on two pages.
    for at in [first, second] {
        bus.write_u32(at, 0x9100_0421).unwrap();
        bus.write_u32(at + 4, 0xD65F_03C0).unwrap();
    }
    for at in [first, second] {
        cpu.pc = at;
        translated_run(&mut cpu, &mut bus, 8).unwrap();
    }
    assert_eq!(cpu.x[1], 2);
    let flushes = cpu.jit.as_deref().unwrap().stats.flushes;
    // add x1, x1, #2 over the first page's code.
    bus.write_u32(first, 0x9100_0821).unwrap();
    let jit = cpu.jit.as_deref_mut().unwrap();
    jit.sync(&bus, cpu.tlb.generation);
    assert_eq!(jit.stats.flushes, flushes);
    assert_eq!(jit.stats.pages_dropped, 1);
    let kept = |cpu: &Aarch64, pc| {
        let jit = cpu.jit.as_deref().unwrap();
        let slot = jit.slots[Jit::slot_index(pc)];
        slot.pc == pc && slot.code.is_some()
    };
    assert!(!kept(&cpu, first));
    assert!(kept(&cpu, second));
    cpu.pc = first;
    translated_run(&mut cpu, &mut bus, 8).unwrap();
    assert_eq!(cpu.x[1], 4, "the new code runs");
}

#[test]
#[ignore]
fn bench_loops() {
    use crate::cpu::Cpu;
    let cases: [(&str, &[u32]); 3] = [
        // add x1, x1, #1; cmp x1, x2; b.ne -2
        ("alu", &[0x9100_0421, 0xEB02_003F, 0x54FF_FFC1]),
        // ldr x3, [x0, #8]; add x3, x3, #1; str x3, [x0, #8]; add x1, x1, #1; cmp x1, x2; b.ne -5
        (
            "mem",
            &[
                0xF940_0403,
                0x9100_0463,
                0xF900_0403,
                0x9100_0421,
                0xEB02_003F,
                0x54FF_FF61,
            ],
        ),
        // add x1,x1,#1; bl +2 ; cmp x1,x2; b.ne -3 ; (callee) ret
        (
            "call",
            &[
                0x9100_0421,
                0x9400_0003,
                0xEB02_003F,
                0x54FF_FFA1,
                0xD65F_03C0,
            ],
        ),
    ];
    for (name, code) in cases {
        for jit in [false, true] {
            let (mut cpu, mut bus) = machine();
            if jit {
                cpu.jit = Jit::new(0x8000_0000 | cpu.config.affinity).map(Box::new);
            }
            cpu.jit_wanted = jit;
            for (i, w) in code.iter().enumerate() {
                bus.write_u32(CODE + 4 * i as u64, *w).unwrap();
            }
            cpu.pc = CODE;
            cpu.el = 1;
            cpu.daif = 0xF;
            cpu.x[0] = RAM + 0x100;
            cpu.x[2] = 20_000_000;
            cpu.no_spin_skip = true;
            let start = std::time::Instant::now();
            let mut now = 0;
            while cpu.x[1] != cpu.x[2] {
                let (used, _) = cpu.run_for(&mut bus, now, 10_000).unwrap();
                now += used;
            }
            let wall = start.elapsed().as_secs_f64();
            crate::diag::trace(format_args!(
                "{name} jit={jit}: {} instructions, {:.2} ns each",
                cpu.instructions,
                wall * 1e9 / cpu.instructions as f64
            ));
        }
    }
}

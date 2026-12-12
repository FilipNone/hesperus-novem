// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The image-stabiliser coprocessor (`bis_apu` in the application), a CEVA
//! TeakLite-4 DSP (`DD_TL4_*`). Its instruction set isn't public, so this
//! models the DSP at its host interface only, the way `SystemController`
//! stands in for the sub-microcontroller's firmware.
//!
//! The host side, from `bis_apu_boot.c` (0x11C7E43B0 and 0x11C7AF4F0):
//! - Control registers at 0x0DF80000: +0x04 bit 0 reads 1 while the DSP is
//!   halted, +0x14 bit 0 holds it in reset, +0x30 is its interrupt vector.
//! - The host copies the DSP's code to 0x1E200000 and its data to
//!   0x1E000000, then lets it out of reset.
//! - The DSP announces itself in data memory: word 0x4000 becomes non-zero,
//!   0x400C and 0x4010 hold the 16-bit word addresses of two shared
//!   structures, and those carry check values the host compares (0x1234 at
//!   +0x6C of the first; 0x1234, 0x5678, 0x9012, 0x3456, 0x7890, 0x5678 at
//!   +0x160, +0x164C, +0x2528, +0x27B0, +0x297C, +0x67A4 of the second).
//! - The host then writes 1 to 0x4004 and waits for 0x4008.
//! - To stop it, the host writes 1 to 0x402C and waits for control +0x3C
//!   bit 3, the DSP's standby flag, before halting it (0x11C7AF790 and
//!   0x11C7E4520).
//!
//! The model answers those handshakes and nothing more: no stabilisation
//! runs.

use std::sync::{Arc, Mutex};

use novem_core::bus::AccessSize;
use novem_core::device::Device;

/// Size of each memory window. The host copies at most 0x20000 bytes into
/// each; the shared structures go above that.
pub const MEMORY_LEN: u64 = 0x4_0000;

const READY: usize = 0x4000;
const START: usize = 0x4004;
const STARTED: usize = 0x4008;
const FIRST_POINTER: usize = 0x400C;
const SECOND_POINTER: usize = 0x4010;
const STOP: usize = 0x402C;
/// Where the model puts the shared structures, as byte offsets.
const FIRST: usize = 0x3_0000;
const FIRST_BUFFER: usize = 0x3_0800;
const SECOND: usize = 0x3_1000;

const CONTROL_HALTED: u64 = 0x04;
const CONTROL_RESET: u64 = 0x14;
const CONTROL_STATUS: u64 = 0x3C;
const STATUS_STANDBY: u32 = 1 << 3;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct State {
    data: Vec<u8>,
    code: Vec<u8>,
    #[serde(with = "novem_core::state::big_array")]
    control: [u32; 0x40],
}

impl State {
    fn put_u32(&mut self, offset: usize, value: u32) {
        self.data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u16(&mut self, offset: usize, value: u16) {
        self.data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    /// What the DSP firmware does when it comes out of reset.
    fn boot(&mut self) {
        let word = |offset: usize| (offset / 2) as u32;
        self.put_u16(FIRST + 0x6C, 0x1234);
        self.put_u32(FIRST + 0x5C, word(FIRST_BUFFER));
        for (offset, value) in [
            (0x160, 0x1234),
            (0x164C, 0x5678),
            (0x2528, 0x9012),
            (0x27B0, 0x3456),
            (0x297C, 0x7890),
            (0x67A4, 0x5678),
        ] {
            self.put_u32(SECOND + offset, value);
        }
        self.put_u32(FIRST_POINTER, word(FIRST));
        self.put_u32(SECOND_POINTER, word(SECOND));
        self.put_u32(READY, 1);
        self.control[(CONTROL_HALTED / 4) as usize] &= !1;
        self.control[(CONTROL_STATUS / 4) as usize] &= !STATUS_STANDBY;
    }
}

pub type SharedApu = Arc<Mutex<State>>;

impl State {
    fn fresh() -> Self {
        let mut control = [0u32; 0x40];
        control[(CONTROL_HALTED / 4) as usize] = 1;
        Self {
            data: vec![0; MEMORY_LEN as usize],
            code: vec![0; MEMORY_LEN as usize],
            control,
        }
    }
}

pub fn shared() -> SharedApu {
    Arc::new(Mutex::new(State::fresh()))
}

fn read_bytes(bytes: &[u8], offset: u64, size: AccessSize) -> u64 {
    let start = offset as usize;
    let mut value = 0u64;
    for i in 0..size.bytes() {
        value |= u64::from(bytes.get(start + i).copied().unwrap_or(0)) << (8 * i);
    }
    value
}

fn write_bytes(bytes: &mut [u8], offset: u64, size: AccessSize, value: u64) {
    let start = offset as usize;
    for i in 0..size.bytes() {
        if let Some(byte) = bytes.get_mut(start + i) {
            *byte = (value >> (8 * i)) as u8;
        }
    }
}

/// Which of the DSP's windows a device answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApuWindow {
    Data,
    Code,
    Control,
}

#[derive(Debug)]
pub struct Apu {
    name: &'static str,
    window: ApuWindow,
    state: SharedApu,
}

impl Apu {
    pub fn new(state: SharedApu, window: ApuWindow) -> Self {
        let name = match window {
            ApuWindow::Data => "apu-data",
            ApuWindow::Code => "apu-code",
            ApuWindow::Control => "apu-control",
        };
        Self {
            name,
            window,
            state,
        }
    }
}

impl Device for Apu {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        // The three windows share one state; the control window keeps it.
        if self.window != ApuWindow::Control {
            return Ok(Vec::new());
        }
        let state = self
            .state
            .lock()
            .map_err(|_| novem_core::StateError::Format("apu".into()))?;
        novem_core::state::encode(&*state)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        if self.window == ApuWindow::Control {
            let loaded = novem_core::state::decode(state)?;
            if let Ok(mut shared) = self.state.lock() {
                *shared = loaded;
            }
        }
        Ok(())
    }

    fn name(&self) -> &str {
        self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let Ok(state) = self.state.lock() else {
            return 0;
        };
        match self.window {
            ApuWindow::Data => read_bytes(&state.data, offset, size),
            ApuWindow::Code => read_bytes(&state.code, offset, size),
            ApuWindow::Control => {
                let word = u64::from(*state.control.get((offset / 4) as usize).unwrap_or(&0));
                (word >> (8 * (offset & 3))) & size.mask()
            }
        }
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        match self.window {
            ApuWindow::Data => {
                write_bytes(&mut state.data, offset, size, value);
                if offset as usize == START && value != 0 {
                    state.put_u32(STARTED, 1);
                }
                if offset as usize == STOP && value != 0 {
                    state.control[(CONTROL_STATUS / 4) as usize] |= STATUS_STANDBY;
                }
            }
            ApuWindow::Code => write_bytes(&mut state.code, offset, size, value),
            ApuWindow::Control => {
                let index = (offset / 4) as usize;
                let Some(&old) = state.control.get(index) else {
                    return;
                };
                let value = value as u32;
                state.control[index] = value;
                if offset == CONTROL_RESET && old & 1 != 0 && value & 1 == 0 {
                    state.boot();
                }
            }
        }
    }

    fn reset(&mut self) {
        if self.window == ApuWindow::Control
            && let Ok(mut state) = self.state.lock()
        {
            *state = State::fresh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaving_reset_answers_the_boot_handshake() {
        let state = shared();
        let mut control = Apu::new(state.clone(), ApuWindow::Control);
        let mut data = Apu::new(state, ApuWindow::Data);
        assert_eq!(control.read(CONTROL_HALTED, AccessSize::Word) & 1, 1);
        control.write(CONTROL_RESET, AccessSize::Word, 1);
        assert_eq!(data.read(READY as u64, AccessSize::Word), 0);
        control.write(CONTROL_RESET, AccessSize::Word, 0);
        assert_eq!(data.read(READY as u64, AccessSize::Word), 1);
        let first = data.read(FIRST_POINTER as u64, AccessSize::Word) * 2;
        assert_eq!(data.read(first + 0x6C, AccessSize::Half), 0x1234);
        let second = data.read(SECOND_POINTER as u64, AccessSize::Word) * 2;
        assert_eq!(data.read(second + 0x67A4, AccessSize::Word), 0x5678);
        data.write(START as u64, AccessSize::Word, 1);
        assert_eq!(data.read(STARTED as u64, AccessSize::Word), 1);
        assert_eq!(control.read(CONTROL_STATUS, AccessSize::Word) & 8, 0);
        data.write(STOP as u64, AccessSize::Word, 1);
        assert_eq!(control.read(CONTROL_STATUS, AccessSize::Word) & 8, 8);
    }
}

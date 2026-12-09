// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The M20V SPI controllers ("socionext,milbeaut-spi"): three at
//! 0x0F000000, 0x0F001000 and 0x0F002000, per Linux's device tree.
//!
//! The registers come from the application's polled `DD_SPI` driver
//! (0x11CE3ED80 to 0x11CE41990):
//! - +0x00 transmit data, +0x04 receive data.
//! - +0x10 bits 8 to 12: bits per frame minus one.
//! - +0x14 status: bit 0 busy, bit 4 transmit FIFO full, bit 5 receive
//!   FIFO empty, bit 8 error.
//! - +0x2C receive FIFO level, +0x30 transmit FIFO level.
//! - +0x3C bit 0 enables the FIFOs; the driver clears it and waits for it
//!   to read back clear.
//!
//! Every word written to +0x00 goes straight to the attached device, and
//! the word it shifts back lands in the receive FIFO, so a transfer never
//! waits.

use std::collections::VecDeque;

use novem_core::bus::AccessSize;
use novem_core::device::Device;

const TX: u64 = 0x00;
const RX: u64 = 0x04;
const FRAME: u64 = 0x10;
const STATUS: u64 = 0x14;
const RX_LEVEL: u64 = 0x2C;
const TX_LEVEL: u64 = 0x30;
const STATUS_RX_EMPTY: u64 = 1 << 5;
const FIFO_LEN: usize = 128;

/// A device on the bus.
pub trait SpiSlave: Send {
    /// Takes one frame of `bits` bits and returns the frame shifted back.
    fn exchange(&mut self, bits: u32, word: u32) -> u32;
    /// State kept between frames, for a saved machine.
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        Ok(Vec::new())
    }
    fn load_state(&mut self, _state: &[u8]) -> novem_core::StateResult<()> {
        Ok(())
    }
}

impl std::fmt::Debug for dyn SpiSlave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SpiSlave")
    }
}

#[derive(Debug)]
pub struct SpiController {
    name: String,
    regs: std::collections::BTreeMap<u64, u64>,
    rx: VecDeque<u32>,
    slave: Option<Box<dyn SpiSlave>>,
}

impl SpiController {
    pub fn new(name: impl Into<String>, slave: Option<Box<dyn SpiSlave>>) -> Self {
        Self {
            name: name.into(),
            regs: Default::default(),
            rx: VecDeque::new(),
            slave,
        }
    }

    fn reg(&self, offset: u64) -> u64 {
        self.regs.get(&offset).copied().unwrap_or(0)
    }

    fn bits(&self) -> u32 {
        ((self.reg(FRAME) >> 8) & 0x1F) as u32 + 1
    }
}

impl Device for SpiController {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        let slave = match &self.slave {
            Some(slave) => slave.save_state()?,
            None => Vec::new(),
        };
        novem_core::state::encode(&(&self.regs, &self.rx, novem_core::state::Blob(slave)))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let slave: novem_core::state::Blob;
        (self.regs, self.rx, slave) = novem_core::state::decode(state)?;
        match &mut self.slave {
            Some(device) => device.load_state(&slave.0),
            None => Ok(()),
        }
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let value = match offset {
            RX => u64::from(self.rx.pop_front().unwrap_or(0)),
            STATUS => {
                if self.rx.is_empty() {
                    STATUS_RX_EMPTY
                } else {
                    0
                }
            }
            RX_LEVEL => self.rx.len() as u64,
            TX_LEVEL => 0,
            _ => self.reg(offset),
        };
        value & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        let value = value & size.mask();
        match offset {
            TX => {
                let bits = self.bits();
                let mask = if bits >= 32 {
                    u32::MAX
                } else {
                    (1 << bits) - 1
                };
                let word = value as u32 & mask;
                let back = match self.slave.as_mut() {
                    Some(slave) => slave.exchange(bits, word) & mask,
                    None => 0,
                };
                if self.rx.len() < FIFO_LEN {
                    self.rx.push_back(back);
                }
            }
            RX | STATUS | RX_LEVEL | TX_LEVEL => {}
            _ => {
                self.regs.insert(offset, value);
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.rx.clear();
    }

    fn describe(&self) -> Option<String> {
        Some(format!("bits={} rx={}\n", self.bits(), self.rx.len()))
    }
}

/// SambaZ, the body stabiliser's DSP on SPI channel 1 (`sambaZ_boot.c`).
///
/// The application downloads three code and data blocks into it at boot
/// (0x11CBE5760) and checks each one by reading back its checksum. Without
/// the right answer it reports error 0x2000 and the camera shows a system
/// error. What the firmware sends, per `sambaZ_boot.c`:
/// - 8-bit frames of five bytes, `cmd b1 b2 b3 0xA0`. 0xE3 sets the load
///   address, 0xE4 the length, 0xE1 starts the download.
/// - The block itself as 32-bit frames, big-endian words.
/// - 0x66 and 0x67 read the checksum: the device shifts out its low and
///   high halves in bytes 2 and 3 of the frame. The application compares
///   them with the 32-bit sum of the block's big-endian words.
#[derive(Debug, Default)]
pub struct SambaZ {
    frame: [u8; 5],
    index: usize,
    sum: u32,
}

impl SambaZ {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SpiSlave for SambaZ {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: frame, index, sum)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => frame, index, sum)
    }

    fn exchange(&mut self, bits: u32, word: u32) -> u32 {
        if bits == 32 {
            self.index = 0;
            self.sum = self.sum.wrapping_add(word);
            return 0;
        }
        if bits != 8 {
            self.index = 0;
            return 0;
        }
        let i = self.index;
        self.frame[i] = word as u8;
        self.index = (i + 1) % self.frame.len();
        let reply = match (self.frame[0], i) {
            (0x66, 2) => self.sum,
            (0x66, 3) => self.sum >> 8,
            (0x67, 2) => self.sum >> 16,
            (0x67, 3) => self.sum >> 24,
            _ => 0,
        };
        if i == 0 && self.frame[0] == 0xE3 {
            self.sum = 0;
        }
        reply & 0xFF
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spi() -> SpiController {
        SpiController::new("spi1", Some(Box::new(SambaZ::new())))
    }

    fn send(spi: &mut SpiController, bits: u32, words: &[u32]) -> Vec<u32> {
        spi.write(FRAME, AccessSize::Word, u64::from(bits - 1) << 8);
        words
            .iter()
            .map(|w| {
                spi.write(TX, AccessSize::Word, u64::from(*w));
                assert_eq!(spi.read(STATUS, AccessSize::Word) & STATUS_RX_EMPTY, 0);
                spi.read(RX, AccessSize::Word) as u32
            })
            .collect()
    }

    #[test]
    fn sambaz_reports_the_sum_of_the_downloaded_block() {
        let mut spi = spi();
        send(&mut spi, 8, &[0xE3, 0, 2, 0, 0xA0]);
        send(&mut spi, 32, &[0x1122_3344, 0xFFFF_FFFF, 2]);
        let sum = 0x1122_3344u32.wrapping_add(0xFFFF_FFFF).wrapping_add(2);
        let low = send(&mut spi, 8, &[0x66, 0, 0, 0, 0xA0]);
        let high = send(&mut spi, 8, &[0x67, 0, 0, 0, 0xA0]);
        assert_eq!(low[2..4], [sum & 0xFF, (sum >> 8) & 0xFF]);
        assert_eq!(high[2..4], [(sum >> 16) & 0xFF, sum >> 24]);
        assert_eq!(spi.read(STATUS, AccessSize::Word), STATUS_RX_EMPTY);
    }

    #[test]
    fn a_new_load_address_restarts_the_sum() {
        let mut spi = spi();
        send(&mut spi, 32, &[5]);
        send(&mut spi, 8, &[0xE3, 0, 0, 0, 0xA0]);
        send(&mut spi, 32, &[7]);
        assert_eq!(send(&mut spi, 8, &[0x66, 0, 0, 0, 0xA0])[2], 7);
    }
}

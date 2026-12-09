// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The M20V I2C controllers: three at 0x0E005000, 0x0E005400 and 0x0E005800
//! and a fourth at 0x0DFF7000 in the always-on domain.
//!
//! Register names and the interrupt bits come from Linux's
//! `drivers/i2c/busses/i2c-milbeaut.c`; how a transfer runs comes from the
//! application's `DD_I2C` driver (0x11CE38940 to 0x11CE3A850):
//! - CR (+0x00): bit 0 reads, bit 3 acknowledges, bit 4 holds the bus (the
//!   driver clears it to end the transfer with a stop), bit 6 empties the
//!   FIFOs.
//! - SR (+0x04): bit 5 while received data waits.
//! - AR (+0x08): the slave address. Writing it starts the transfer.
//! - DR (+0x0C): the data FIFO, 16 bytes deep.
//! - ISR (+0x10): COMP, DATA, NACK, TO, SLVRDY, RXOVF, TXOVF, RXUNF and
//!   ARBLOST, cleared by writing ones. The driver reads ISR & ~IMR.
//! - TSR (+0x14): bytes in the transmit FIFO when writing; bytes still to
//!   receive when reading.
//! - IMR (+0x20) masks interrupts; IER (+0x24) and IDR (+0x28) clear and
//!   set mask bits.
//!
//! A write sends the FIFO to the slave and raises COMP once it's out; the
//! driver refills the FIFO or clears CR bit 4 to stop. A read fetches TSR
//! bytes and raises COMP. A slave that isn't there answers NACK.

use std::collections::VecDeque;

use novem_core::Cycles;
use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

const CR: u64 = 0x00;
const SR: u64 = 0x04;
const AR: u64 = 0x08;
const DR: u64 = 0x0C;
const ISR: u64 = 0x10;
const TSR: u64 = 0x14;
const IMR: u64 = 0x20;
const IER: u64 = 0x24;
const IDR: u64 = 0x28;

const CR_READ: u32 = 1 << 0;
const CR_HOLD: u32 = 1 << 4;
const CR_CLEAR_FIFO: u32 = 1 << 6;
const SR_RX_DATA: u32 = 1 << 5;
const ISR_COMP: u32 = 1 << 0;
const ISR_NACK: u32 = 1 << 2;
const ISR_ALL: u32 = 0x2FF;
const FIFO_LEN: usize = 16;
/// About 100 kHz: nine clocks per byte.
const BYTE_CYCLES: Cycles = 90_000;

/// A device on the bus.
pub trait I2cSlave: Send {
    /// Takes bytes written to the device; false refuses them (NACK).
    fn write(&mut self, bytes: &[u8]) -> bool;
    /// Gives `len` bytes, or `None` to refuse.
    fn read(&mut self, len: usize) -> Option<Vec<u8>>;
    /// The master released the bus.
    fn stop(&mut self) {}
    /// State kept between transfers, for a saved machine.
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        Ok(Vec::new())
    }
    fn load_state(&mut self, _state: &[u8]) -> novem_core::StateResult<()> {
        Ok(())
    }
}

impl std::fmt::Debug for dyn I2cSlave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("I2cSlave")
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Transfer {
    address: u16,
    read: bool,
    due: Cycles,
}

#[derive(Debug)]
pub struct I2cController {
    name: String,
    lines: SharedIrqLines,
    irq: u32,
    slaves: Vec<(u16, Box<dyn I2cSlave>)>,
    cr: u32,
    ar: u32,
    isr: u32,
    imr: u32,
    tsr: u32,
    other: [u32; 0x40],
    tx: VecDeque<u8>,
    rx: VecDeque<u8>,
    transfer: Option<Transfer>,
    now: Cycles,
    trace: bool,
}

impl I2cController {
    pub fn new(name: impl Into<String>, lines: SharedIrqLines, irq: u32) -> Self {
        Self {
            name: name.into(),
            lines,
            irq,
            slaves: Vec::new(),
            cr: 0,
            ar: 0,
            isr: 0,
            imr: ISR_ALL,
            tsr: 0,
            other: [0; 0x40],
            tx: VecDeque::new(),
            rx: VecDeque::new(),
            transfer: None,
            now: 0,
            trace: std::env::var_os("NOVEM_TRACE_I2C").is_some(),
        }
    }

    pub fn with_slave(mut self, address: u16, slave: Box<dyn I2cSlave>) -> Self {
        self.slaves.push((address, slave));
        self
    }

    fn slave(&mut self, address: u16) -> Option<&mut Box<dyn I2cSlave>> {
        self.slaves
            .iter_mut()
            .find(|(a, _)| *a == address)
            .map(|(_, slave)| slave)
    }

    fn update_line(&self) {
        self.lines
            .set(self.irq, self.isr & !self.imr & ISR_ALL != 0);
    }

    fn raise(&mut self, bits: u32) {
        self.isr |= bits;
        self.update_line();
    }

    fn start(&mut self) {
        let read = self.cr & CR_READ != 0;
        let address = (self.ar & 0x3FF) as u16;
        self.transfer = Some(Transfer {
            address,
            read,
            due: self.now + BYTE_CYCLES,
        });
    }

    fn stop(&mut self) {
        if let Some(transfer) = self.transfer.take()
            && let Some(slave) = self.slave(transfer.address)
        {
            slave.stop();
        }
    }

    /// Moves data once the bus has had time to clock it.
    fn run(&mut self) {
        let Some(transfer) = self.transfer.as_ref() else {
            return;
        };
        if self.now < transfer.due {
            return;
        }
        let (address, read) = (transfer.address, transfer.read);
        if read {
            let len = (self.tsr & 0x1F) as usize;
            if len == 0 {
                return;
            }
            let data = self.slave(address).and_then(|slave| slave.read(len));
            if self.trace {
                novem_core::diag::trace(format_args!(
                    "[{}] read {address:#x} x{len} -> {data:02x?}",
                    self.name
                ));
            }
            match data {
                Some(data) => {
                    self.rx.extend(data);
                    self.tsr &= !0x1F;
                    self.raise(ISR_COMP);
                }
                None => self.nack(),
            }
        } else {
            if self.tx.is_empty() {
                return;
            }
            let bytes: Vec<u8> = self.tx.drain(..).collect();
            let ack = self.slave(address).is_some_and(|slave| slave.write(&bytes));
            if self.trace {
                novem_core::diag::trace(format_args!(
                    "[{}] write {address:#x} {bytes:02x?} ack={ack}",
                    self.name
                ));
            }
            if ack {
                self.raise(ISR_COMP);
            } else {
                self.nack();
            }
        }
        if let Some(transfer) = self.transfer.as_mut() {
            transfer.due = Cycles::MAX;
        }
    }

    fn nack(&mut self) {
        self.tx.clear();
        self.transfer = None;
        self.raise(ISR_NACK);
    }

    /// Restarts the bus clock after the driver gives the controller more to do.
    fn kick(&mut self) {
        if let Some(transfer) = self.transfer.as_mut() {
            transfer.due = self.now + BYTE_CYCLES;
        }
    }

    fn sr(&self) -> u32 {
        if self.rx.is_empty() { 0 } else { SR_RX_DATA }
    }

    fn tsr_value(&self) -> u32 {
        match self.transfer.as_ref() {
            Some(transfer) if transfer.read => self.tsr,
            _ => (self.tsr & !0x1F) | self.tx.len().min(0x1F) as u32,
        }
    }
}

impl Device for I2cController {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        let slaves: Vec<novem_core::state::Blob> = self
            .slaves
            .iter()
            .map(|(_, slave)| slave.save_state().map(novem_core::state::Blob))
            .collect::<Result<_, _>>()?;
        let other: &[u32] = &self.other;
        novem_core::state::encode(&(
            self.cr,
            self.ar,
            self.isr,
            self.imr,
            self.tsr,
            other,
            &self.tx,
            &self.rx,
            &self.transfer,
            self.now,
            slaves,
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let other: Vec<u32>;
        let slaves: Vec<novem_core::state::Blob>;
        (
            self.cr,
            self.ar,
            self.isr,
            self.imr,
            self.tsr,
            other,
            self.tx,
            self.rx,
            self.transfer,
            self.now,
            slaves,
        ) = novem_core::state::decode(state)?;
        if other.len() != self.other.len() || slaves.len() != self.slaves.len() {
            return Err(novem_core::StateError::Mismatch(self.name.clone()));
        }
        self.other.copy_from_slice(&other);
        for ((_, slave), saved) in self.slaves.iter_mut().zip(&slaves) {
            slave.load_state(&saved.0)?;
        }
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        let value = match offset & !3 {
            CR => self.cr,
            SR => self.sr(),
            AR => self.ar,
            DR => {
                let byte = self.rx.pop_front().unwrap_or(0);
                u32::from(byte)
            }
            ISR => self.isr,
            TSR => self.tsr_value(),
            IMR => self.imr,
            other => self.other[((other / 4) as usize) % 0x40],
        };
        u64::from(value) & size.mask()
    }

    fn write(&mut self, offset: u64, _size: AccessSize, value: u64) {
        let value = value as u32;
        match offset & !3 {
            CR => {
                let was_holding = self.cr & CR_HOLD != 0;
                self.cr = value & !CR_CLEAR_FIFO;
                if value & CR_CLEAR_FIFO != 0 {
                    self.tx.clear();
                    self.rx.clear();
                }
                if was_holding && value & CR_HOLD == 0 {
                    self.stop();
                }
            }
            AR => {
                self.ar = value;
                self.start();
            }
            DR => {
                if self.tx.len() < FIFO_LEN {
                    self.tx.push_back(value as u8);
                }
                self.kick();
            }
            ISR => {
                self.isr &= !value;
                self.update_line();
            }
            TSR => {
                self.tsr = value;
                self.kick();
            }
            IER => {
                self.imr &= !value;
                self.update_line();
            }
            IDR => {
                self.imr |= value & ISR_ALL;
                self.update_line();
            }
            other => self.other[((other / 4) as usize) % 0x40] = value,
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        self.transfer
            .as_ref()
            .map(|transfer| transfer.due)
            .filter(|&due| due != Cycles::MAX)
    }

    fn tick(&mut self, now: Cycles) {
        if now > self.now {
            self.now = now;
            self.run();
        }
    }

    fn reset(&mut self) {
        self.cr = 0;
        self.ar = 0;
        self.isr = 0;
        self.imr = ISR_ALL;
        self.tsr = 0;
        self.other = [0; 0x40];
        self.tx.clear();
        self.rx.clear();
        self.transfer = None;
        self.update_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo(Vec<u8>);

    impl I2cSlave for Echo {
        fn write(&mut self, bytes: &[u8]) -> bool {
            self.0.extend_from_slice(bytes);
            true
        }

        fn read(&mut self, len: usize) -> Option<Vec<u8>> {
            Some(self.0.iter().copied().cycle().take(len).collect())
        }
    }

    fn controller() -> (I2cController, SharedIrqLines) {
        let lines = novem_core::irq::IrqLines::new();
        let i2c = I2cController::new("i2c", lines.clone(), 268)
            .with_slave(0x53, Box::new(Echo(vec![0xA5])));
        (i2c, lines)
    }

    #[test]
    fn a_write_then_read_runs_like_the_driver_expects() {
        let (mut i2c, lines) = controller();
        i2c.write(IDR, AccessSize::Word, 0x2FF);
        i2c.write(ISR, AccessSize::Word, 0x2FF);
        i2c.write(CR, AccessSize::Word, 0x48);
        i2c.write(IER, AccessSize::Word, 0x257);
        i2c.write(DR, AccessSize::Word, 0x10);
        assert_eq!(i2c.read(TSR, AccessSize::Word) & 0x1F, 1);
        i2c.write(CR, AccessSize::Word, 0x18);
        i2c.write(AR, AccessSize::Word, 0x53);
        i2c.tick(BYTE_CYCLES);
        assert!(lines.level(268));
        assert_eq!(i2c.read(ISR, AccessSize::Word) & 1, 1);
        i2c.write(ISR, AccessSize::Word, 1);
        assert!(!lines.level(268));
        i2c.write(CR, AccessSize::Word, 0x08);

        i2c.write(CR, AccessSize::Word, 0x59);
        i2c.write(TSR, AccessSize::Word, 2);
        i2c.write(AR, AccessSize::Word, 0x53);
        i2c.tick(3 * BYTE_CYCLES);
        assert!(lines.level(268));
        assert_ne!(i2c.read(SR, AccessSize::Word) & u64::from(SR_RX_DATA), 0);
        assert_eq!(i2c.read(DR, AccessSize::Word), 0xA5);
        assert_eq!(i2c.read(DR, AccessSize::Word), 0x10);
        assert_eq!(i2c.read(SR, AccessSize::Word) & u64::from(SR_RX_DATA), 0);
    }

    #[test]
    fn a_missing_slave_answers_nack() {
        let (mut i2c, lines) = controller();
        i2c.write(IER, AccessSize::Word, 0x2FF);
        i2c.write(DR, AccessSize::Word, 0);
        i2c.write(CR, AccessSize::Word, 0x18);
        i2c.write(AR, AccessSize::Word, 0x20);
        i2c.tick(BYTE_CYCLES);
        assert!(lines.level(268));
        assert_eq!(i2c.read(ISR, AccessSize::Word), u64::from(ISR_NACK));
    }
}

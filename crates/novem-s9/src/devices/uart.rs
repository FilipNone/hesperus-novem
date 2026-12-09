// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Milbeaut USIO UART, the serial block U-Boot and Linux use for the console.
//!
//! Register layout from `drivers/tty/serial/milbeaut_usio.c` and U-Boot's
//! `drivers/serial/serial_milbeaut.c`: SMR, SCR, ESCR, SSR, DR, BGR, FCR and
//! FBYTE. Bytes written to DR go into the transmit FIFO and leave a short
//! time later, to the peer on the line or, for console ports, into a shared
//! sink the machine drains. The data register always reads as empty.
//!
//! FCR.FDRQ asks for transmit data while the FIFO is empty. Software clears
//! it after filling the FIFO and the hardware sets it again once the FIFO has
//! drained; the application's driver (put-char at 0x11CE453F0) relies on
//! that edge, and on SSR.TBI rising when the line goes idle.
//!
//! Each channel has a receive and a transmit interrupt (SPI 305 + n and
//! 314 + n in the device tree). Receive raises when SCR.RIE is set and data
//! waits; transmit when SCR.TIE and TDRE, SCR.TBIE and TBI, or FCR.FTIE and
//! FCR.FDRQ are set.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use novem_core::Cycles;
use novem_core::bus::AccessSize;
use novem_core::device::Device;
use novem_core::irq::SharedIrqLines;

/// Serial Control Register: transmitter and receiver enable, interrupt
/// enables.
const SCR_TXE: u8 = 1 << 0;
const SCR_RXE: u8 = 1 << 1;
const SCR_TBIE: u8 = 1 << 2;
const SCR_TIE: u8 = 1 << 3;
const SCR_RIE: u8 = 1 << 4;
/// FIFO control: clear requests, transmit interrupt enable and request.
const FCR_FCL1: u16 = 1 << 2;
const FCR_FCL2: u16 = 1 << 3;
const FCR_FTIE: u16 = 1 << 9;
const FCR_FDRQ: u16 = 1 << 10;
/// SMR bits 7:5 select the mode; 2 is clock-synchronous (`DD_CSIO`).
const SMR_MODE_CSIO: u8 = 2;
static TRACE_UART: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static TRACE_CSIO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Reads a trace switch once; the firmware polls these registers millions
/// of times.
fn trace_enabled(cell: &std::sync::OnceLock<bool>, name: &str) -> bool {
    *cell.get_or_init(|| std::env::var_os(name).is_some())
}

const SSR_TBI: u8 = 1 << 0;
const SSR_TDRE: u8 = 1 << 1;
const SSR_RDRF: u8 = 1 << 2;
const SSR_REC: u8 = 1 << 7;
/// How long a byte takes to leave the FIFO, in machine cycles: about one
/// byte at the system controller's 4 Mbaud with a 1 GHz clock.
const BYTE_CYCLES: Cycles = 2_000;

/// Shared console output. The machine owns one of these and hands a clone to
/// every UART, so all ports end up in one stream.
#[derive(Debug, Default)]
pub struct UartSink {
    bytes: Vec<u8>,
    /// Echo to stdout as it arrives, for headless bring-up runs.
    pub echo: bool,
}

impl UartSink {
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }

    /// Everything written so far, without taking it.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Replaces the output so far, when a saved machine is loaded.
    pub fn replace(&mut self, bytes: Vec<u8>) {
        self.bytes = bytes;
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn contains(&self, needle: &str) -> bool {
        self.bytes
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    fn push(&mut self, byte: u8) {
        if self.echo {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(&[byte]);
            let _ = out.flush();
        }
        self.bytes.push(byte);
    }
}

pub type SharedSink = Arc<Mutex<UartSink>>;

/// A device on the other end of a serial line. It sees every byte the SoC
/// sends and returns the bytes it answers with.
pub trait SerialPeer: Send + std::fmt::Debug {
    fn receive(&mut self, byte: u8) -> Vec<u8>;
    fn reset(&mut self) {}
    /// State kept between bytes, for a saved machine.
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        Ok(Vec::new())
    }
    fn load_state(&mut self, _state: &[u8]) -> novem_core::StateResult<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub struct UsioUart {
    name: String,
    smr: u8,
    scr: u8,
    escr: u8,
    ssr: u8,
    bgr: u16,
    fcr: u16,
    fbyte: u16,
    rx: VecDeque<u8>,
    /// Bytes in the transmit FIFO, and when the last of them is out.
    tx: VecDeque<u8>,
    tx_done_at: Cycles,
    /// Latest machine time the device has seen.
    now: Cycles,
    fdrq: bool,
    sink: SharedSink,
    /// What sits on the line instead of the console, if anything.
    peer: Option<Box<dyn SerialPeer>>,
    /// Receive and transmit interrupt lines.
    irqs: Option<(SharedIrqLines, u32, u32)>,
}

impl UsioUart {
    pub fn new(name: impl Into<String>, sink: SharedSink) -> Self {
        Self {
            name: name.into(),
            smr: 0,
            // The camera's loader leaves the ports enabled; the kernel's
            // earlycon setup refuses to use a port whose TXE bit is clear.
            scr: SCR_TXE | SCR_RXE,
            escr: 0,
            ssr: SSR_TDRE | SSR_TBI,
            bgr: 0,
            fcr: 0,
            fbyte: 0,
            rx: VecDeque::new(),
            tx: VecDeque::new(),
            tx_done_at: 0,
            now: 0,
            fdrq: true,
            sink,
            peer: None,
            irqs: None,
        }
    }

    /// Connects the receive and transmit interrupts.
    pub fn with_irqs(mut self, lines: SharedIrqLines, rx: u32, tx: u32) -> Self {
        self.irqs = Some((lines, rx, tx));
        self
    }

    fn update_irqs(&self) {
        let Some((lines, rx, tx)) = &self.irqs else {
            return;
        };
        let rx_level = self.scr & SCR_RIE != 0 && self.ssr & SSR_RDRF != 0;
        let tx_level = (self.scr & SCR_TIE != 0 && self.ssr & SSR_TDRE != 0)
            || (self.scr & SCR_TBIE != 0 && self.ssr & SSR_TBI != 0)
            || (self.fcr & FCR_FTIE != 0 && self.fdrq);
        lines.set(*rx, rx_level);
        lines.set(*tx, tx_level);
    }

    /// Connects the line to `peer` instead of the console.
    pub fn with_peer(mut self, peer: Box<dyn SerialPeer>) -> Self {
        self.peer = Some(peer);
        self
    }

    /// Queues a byte for the firmware to read.
    pub fn push_input(&mut self, byte: u8) {
        self.rx.push_back(byte);
        self.ssr |= SSR_RDRF;
        self.update_irqs();
    }

    /// FCL1 and FCL2 empty the FIFOs. Writing FDRQ as zero withdraws the
    /// request, which only sticks while the FIFO still holds data.
    fn write_fcr(&mut self, fcr: u16, high_byte: bool) {
        self.fcr = fcr;
        if fcr & FCR_FCL1 != 0 {
            self.tx.clear();
            self.ssr |= SSR_TBI;
        }
        if fcr & FCR_FCL2 != 0 {
            self.rx.clear();
            self.ssr &= !SSR_RDRF;
        }
        if high_byte && fcr & FCR_FDRQ == 0 && !self.tx.is_empty() {
            self.fdrq = false;
        }
        if self.tx.is_empty() {
            self.fdrq = true;
        }
        self.update_irqs();
    }

    /// Sends what the FIFO holds once its time is up.
    fn drain(&mut self) {
        if self.tx.is_empty() || self.now < self.tx_done_at {
            return;
        }
        let synchronous = self.smr >> 5 == SMR_MODE_CSIO;
        if synchronous && trace_enabled(&TRACE_CSIO, "NOVEM_TRACE_CSIO") {
            novem_core::diag::trace(format_args!("[{}] out {:02x?}", self.name, self.tx));
        }
        while let Some(byte) = self.tx.pop_front() {
            if let Some(peer) = self.peer.as_mut() {
                let answer = peer.receive(byte);
                for byte in answer {
                    self.rx.push_back(byte);
                    self.ssr |= SSR_RDRF;
                }
            } else if synchronous {
                // Clock-synchronous mode shifts a byte in for every byte
                // out; with nothing on the bus the input reads high.
                if self.scr & SCR_RXE != 0 {
                    self.rx.push_back(0xFF);
                    self.ssr |= SSR_RDRF;
                }
            } else if let Ok(mut sink) = self.sink.lock() {
                sink.push(byte);
            }
        }
        self.ssr |= SSR_TBI;
        self.fdrq = true;
        self.update_irqs();
    }

    fn image(&self) -> [u8; 16] {
        let mut image = [0u8; 16];
        image[0] = self.smr;
        image[1] = self.scr;
        image[2] = self.escr;
        image[3] = self.ssr;
        image[4] = self.rx.front().copied().unwrap_or(0);
        image[6] = self.bgr as u8;
        image[7] = (self.bgr >> 8) as u8;
        let mut fcr = self.fcr & !(FCR_FCL1 | FCR_FCL2 | FCR_FDRQ);
        if self.fdrq {
            fcr |= FCR_FDRQ;
        }
        image[12] = fcr as u8;
        image[13] = (fcr >> 8) as u8;
        // FBYTE counts the bytes in each FIFO: transmit, then receive.
        image[14] = self.tx.len().min(0xFF) as u8;
        image[15] = self.rx.len().min(0xFF) as u8;
        image
    }
}

impl Device for UsioUart {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        let peer = match &self.peer {
            Some(peer) => peer.save_state()?,
            None => Vec::new(),
        };
        novem_core::state::encode(&(
            [self.smr, self.scr, self.escr, self.ssr],
            [self.bgr, self.fcr, self.fbyte],
            &self.rx,
            &self.tx,
            self.tx_done_at,
            self.now,
            self.fdrq,
            novem_core::state::Blob(peer),
        ))
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        let bytes: [u8; 4];
        let halves: [u16; 3];
        let saved_peer: novem_core::state::Blob;
        (
            bytes,
            halves,
            self.rx,
            self.tx,
            self.tx_done_at,
            self.now,
            self.fdrq,
            saved_peer,
        ) = novem_core::state::decode(state)?;
        [self.smr, self.scr, self.escr, self.ssr] = bytes;
        [self.bgr, self.fcr, self.fbyte] = halves;
        match &mut self.peer {
            Some(peer) => peer.load_state(&saved_peer.0),
            None => Ok(()),
        }
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        if offset < 8 && trace_enabled(&TRACE_UART, "NOVEM_TRACE_UART") {
            novem_core::diag::trace(format_args!(
                "{} read offset={offset:#x} size={size:?}",
                self.name
            ));
        }
        let image = self.image();
        let mut value = 0u64;
        for i in 0..size.bytes() {
            let index = ((offset as usize) + i) & 0xF;
            value |= u64::from(image[index]) << (8 * i);
        }
        if offset == 4 {
            // Reading the data register consumes the byte.
            if self.rx.pop_front().is_some() && self.rx.is_empty() {
                self.ssr &= !SSR_RDRF;
                self.update_irqs();
            }
        }
        value & size.mask()
    }

    fn write(&mut self, offset: u64, size: AccessSize, value: u64) {
        if offset < 16 && trace_enabled(&TRACE_UART, "NOVEM_TRACE_UART") {
            novem_core::diag::trace(format_args!(
                "{} write offset={offset:#x} value={value:#x}",
                self.name
            ));
        }
        match offset {
            0 => self.smr = value as u8,
            1 => {
                self.scr = value as u8;
                self.update_irqs();
            }
            2 => self.escr = value as u8,
            3 => {
                // REC clears the receive error flags, which this model
                // never raises.
                let _ = value as u8 & SSR_REC;
            }
            4 => {
                self.tx.push_back(value as u8);
                self.tx_done_at = self.now.max(self.tx_done_at) + BYTE_CYCLES;
                self.ssr = (self.ssr | SSR_TDRE) & !SSR_TBI;
                self.update_irqs();
            }
            6 => self.bgr = value as u16,
            12 => {
                let fcr = match size {
                    AccessSize::Byte => (self.fcr & 0xFF00) | (value as u16 & 0xFF),
                    _ => value as u16,
                };
                self.write_fcr(fcr, size != AccessSize::Byte);
            }
            13 => {
                let fcr = (self.fcr & 0xFF) | ((value as u16 & 0xFF) << 8);
                self.write_fcr(fcr, true);
            }
            14 => self.fbyte = value as u16,
            _ => {}
        }
    }

    fn is_active(&self) -> bool {
        true
    }

    fn next_event(&self) -> Option<Cycles> {
        (!self.tx.is_empty()).then_some(self.tx_done_at)
    }

    fn tick(&mut self, now: Cycles) {
        self.now = self.now.max(now);
        self.drain();
    }

    fn reset(&mut self) {
        self.smr = 0;
        self.scr = SCR_TXE | SCR_RXE;
        self.escr = 0;
        self.ssr = SSR_TDRE | SSR_TBI;
        self.bgr = 0;
        self.fcr = 0;
        self.fbyte = 0;
        self.rx.clear();
        self.tx.clear();
        self.fdrq = true;
        if let Some(peer) = self.peer.as_mut() {
            peer.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uart() -> (UsioUart, SharedSink) {
        let sink: SharedSink = Arc::new(Mutex::new(UartSink::default()));
        (UsioUart::new("uart", sink.clone()), sink)
    }

    #[test]
    fn transmit_reports_ready_and_collects_bytes() {
        let (mut u, sink) = uart();
        assert_eq!(
            u.read(3, AccessSize::Byte) & u64::from(SSR_TDRE),
            u64::from(SSR_TDRE)
        );
        u.write(4, AccessSize::Half, u64::from(b'A'));
        u.write(4, AccessSize::Half, u64::from(b'\n'));
        u.tick(BYTE_CYCLES * 2);
        assert_eq!(sink.lock().unwrap().take(), b"A\n".to_vec());
    }

    #[test]
    fn receive_sets_the_ready_flag_and_pops() {
        let (mut u, _) = uart();
        assert_eq!(u.read(3, AccessSize::Byte) & u64::from(SSR_RDRF), 0);
        u.push_input(b'x');
        assert_eq!(
            u.read(3, AccessSize::Byte) & u64::from(SSR_RDRF),
            u64::from(SSR_RDRF)
        );
        assert_eq!(u.read(4, AccessSize::Half), u64::from(b'x'));
        assert_eq!(u.read(3, AccessSize::Byte) & u64::from(SSR_RDRF), 0);
    }

    #[derive(Debug)]
    struct Echo;

    impl SerialPeer for Echo {
        fn receive(&mut self, byte: u8) -> Vec<u8> {
            vec![byte, byte.wrapping_add(1)]
        }
    }

    #[test]
    fn a_peer_answers_instead_of_the_console() {
        let sink: SharedSink = Arc::new(Mutex::new(UartSink::default()));
        let mut u = UsioUart::new("uart", sink.clone()).with_peer(Box::new(Echo));
        u.write(4, AccessSize::Half, 0x40);
        u.tick(BYTE_CYCLES);
        assert!(sink.lock().unwrap().is_empty());
        assert_eq!(u.read(3, AccessSize::Byte) & 7, 7);
        assert_eq!(u.read(4, AccessSize::Byte), 0x40);
        assert_eq!(u.read(4, AccessSize::Byte), 0x41);
        assert_eq!(u.read(3, AccessSize::Byte) & u64::from(SSR_RDRF), 0);
    }

    #[test]
    fn ports_come_up_enabled() {
        let (mut u, _) = uart();
        // The kernel's earlycon setup checks TXE before using a port.
        assert_eq!(
            u.read(1, AccessSize::Byte) & u64::from(SCR_TXE),
            u64::from(SCR_TXE)
        );
        u.reset();
        assert_eq!(
            u.read(1, AccessSize::Byte) & u64::from(SCR_TXE),
            u64::from(SCR_TXE)
        );
    }

    #[test]
    fn console_polling_loop_sees_the_status_register() {
        // The Linux console writes 16-bit values and polls SSR with a 16-bit
        // read at offset 3, which also covers the low half of the data register.
        let (mut u, sink) = uart();
        let status = u.read(3, AccessSize::Half);
        assert_eq!(status & u64::from(SSR_TDRE), u64::from(SSR_TDRE));
        u.write(4, AccessSize::Half, u64::from(b'#'));
        u.tick(BYTE_CYCLES);
        assert_eq!(sink.lock().unwrap().take(), b"#".to_vec());
    }

    #[test]
    fn the_fifo_asks_for_data_again_once_it_drains() {
        // The application's put-char: wait for FDRQ, write a byte, then
        // clear FDRQ and enable FTIE, expecting an interrupt once the byte
        // is out.
        let lines = novem_core::irq::IrqLines::new();
        let (u, _) = uart();
        let mut u = u.with_irqs(lines.clone(), 342, 351);
        u.write(12, AccessSize::Half, 0x080F);
        assert_ne!(u.read(12, AccessSize::Half) & u64::from(FCR_FDRQ), 0);
        u.write(4, AccessSize::Half, 0x60);
        assert_eq!(u.read(14, AccessSize::Byte), 1);
        assert_eq!(u.read(3, AccessSize::Byte) & u64::from(SSR_TBI), 0);
        u.write(12, AccessSize::Half, 0x0A03);
        assert_eq!(u.read(12, AccessSize::Half) & u64::from(FCR_FDRQ), 0);
        assert!(!lines.level(351));
        u.tick(BYTE_CYCLES);
        assert!(lines.level(351));
        assert_ne!(u.read(12, AccessSize::Half) & u64::from(FCR_FDRQ), 0);
        assert_ne!(u.read(3, AccessSize::Byte) & u64::from(SSR_TBI), 0);
        u.write(12, AccessSize::Half, 0x0803);
        assert!(!lines.level(351));
    }
}

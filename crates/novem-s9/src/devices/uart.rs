// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Milbeaut USIO UART, the serial block U-Boot and Linux use for the console.
//!
//! Register layout from `drivers/tty/serial/milbeaut_usio.c` and U-Boot's
//! `drivers/serial/serial_milbeaut.c`: SMR, SCR, ESCR, SSR, DR, BGR, FCR and
//! FBYTE. The transmit side always reports "data register empty" and pushes
//! bytes into a shared sink the machine drains.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use novem_core::bus::AccessSize;
use novem_core::device::Device;

/// Serial Control Register: transmitter and receiver enable.
const SCR_TXE: u8 = 1 << 0;
const SCR_RXE: u8 = 1 << 1;
const SSR_TBI: u8 = 1 << 0;
const SSR_TDRE: u8 = 1 << 1;
const SSR_RDRF: u8 = 1 << 2;
const SSR_REC: u8 = 1 << 7;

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
    sink: SharedSink,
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
            ssr: SSR_TDRE,
            bgr: 0,
            fcr: 0,
            fbyte: 0,
            rx: VecDeque::new(),
            sink,
        }
    }

    /// Queues a byte for the firmware to read.
    pub fn push_input(&mut self, byte: u8) {
        self.rx.push_back(byte);
        self.ssr |= SSR_RDRF;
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
        image[12] = self.fcr as u8;
        image[13] = (self.fcr >> 8) as u8;
        image[14] = self.fbyte as u8;
        image[15] = (self.fbyte >> 8) as u8;
        image
    }
}

impl Device for UsioUart {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, size: AccessSize) -> u64 {
        if std::env::var_os("NOVEM_TRACE_UART").is_some() && offset < 8 {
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
            }
        }
        value & size.mask()
    }

    fn write(&mut self, offset: u64, _size: AccessSize, value: u64) {
        if std::env::var_os("NOVEM_TRACE_UART").is_some() && offset < 16 {
            novem_core::diag::trace(format_args!(
                "{} write offset={offset:#x} value={value:#x}",
                self.name
            ));
        }
        match offset {
            0 => self.smr = value as u8,
            1 => self.scr = value as u8,
            2 => self.escr = value as u8,
            3 => {
                if value as u8 & SSR_REC != 0 {
                    self.ssr &= !(SSR_TBI | SSR_RDRF);
                }
            }
            4 => {
                if let Ok(mut sink) = self.sink.lock() {
                    sink.push(value as u8);
                }
                self.ssr |= SSR_TDRE;
            }
            6 => self.bgr = value as u16,
            12 => self.fcr = value as u16,
            14 => self.fbyte = value as u16,
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.smr = 0;
        self.scr = SCR_TXE | SCR_RXE;
        self.escr = 0;
        self.ssr = SSR_TDRE;
        self.bgr = 0;
        self.fcr = 0;
        self.fbyte = 0;
        self.rx.clear();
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
        assert_eq!(sink.lock().unwrap().take(), b"#".to_vec());
    }
}

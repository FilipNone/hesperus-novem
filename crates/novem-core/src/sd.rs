// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! An SD memory card as its host sees it on the bus: the command set,
//! card states and registers of the SD Physical Layer Simplified
//! Specification, over any block store. The card is SDHC (block
//! addressed, CSD version 2.0) with a 4-bit bus and high speed, and it
//! doesn't offer 1.8 V signalling, so hosts stay in default or high speed
//! mode.

use serde::{Deserialize, Serialize};

use crate::state::{self, Blob, StateError, StateResult};

pub const BLOCK: usize = 512;

/// Where the card keeps its blocks.
pub trait BlockStore: Send + std::fmt::Debug {
    fn blocks(&self) -> u64;
    fn read_block(&mut self, lba: u64, out: &mut [u8; BLOCK]);
    fn write_block(&mut self, lba: u64, data: &[u8; BLOCK]);
    /// The blocks for a saved state, in the form
    /// [`SparseStore::load_state`] reads. Stores that can't do this make
    /// the save fail.
    fn save_state(&self) -> StateResult<Vec<u8>> {
        Err(StateError::Unsupported("the card's block store".to_owned()))
    }
}

/// The card's answer to a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    /// No response: the card is in the wrong state or ignores the command.
    None,
    /// R1, R1b (`busy`), R3, R6 and R7: 32 bits of content.
    Short { value: u32, busy: bool },
    /// R2: the 128-bit CID or CSD, CRC and end bit included, most
    /// significant word first.
    Long([u32; 4]),
}

/// Card states, as CURRENT_STATE in the card status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum CardState {
    Idle = 0,
    Ready = 1,
    Ident = 2,
    Standby = 3,
    Transfer = 4,
    Data = 5,
    Receive = 6,
    Program = 7,
}

/// The data phase that follows a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    None,
    /// Blocks to send, starting at `next`; `left` is `None` until CMD12.
    ReadBlocks {
        next: u64,
        left: Option<u64>,
    },
    /// A register or status block, sent once.
    ReadBytes(Vec<u8>),
    WriteBlocks {
        next: u64,
        left: Option<u64>,
    },
    /// A block the card takes and drops (CMD42).
    WriteBytes,
}

const STATUS_OUT_OF_RANGE: u32 = 1 << 31;
const STATUS_ADDRESS_ERROR: u32 = 1 << 30;
const STATUS_ILLEGAL_COMMAND: u32 = 1 << 22;
const STATUS_READY_FOR_DATA: u32 = 1 << 8;
const STATUS_APP_CMD: u32 = 1 << 5;

const OCR_BUSY_DONE: u32 = 1 << 31;
const OCR_CCS: u32 = 1 << 30;
/// 2.7 to 3.6 V.
const OCR_VOLTAGES: u32 = 0x00FF_8000;

#[derive(Serialize, Deserialize)]
struct SavedCard {
    state: CardState,
    rca: u16,
    app_cmd: bool,
    errors: u32,
    bus_width_4: bool,
    high_speed: bool,
    preset_count: Option<u32>,
    transfer: Phase,
    identity: Identity,
    store: Blob,
}

#[derive(Debug)]
pub struct SdCard {
    store: Box<dyn BlockStore>,
    state: CardState,
    rca: u16,
    app_cmd: bool,
    /// Error bits reported once, by the next response.
    errors: u32,
    bus_width_4: bool,
    high_speed: bool,
    /// Blocks CMD23 announced for the next multi-block transfer.
    preset_count: Option<u32>,
    transfer: Phase,
    identity: Identity,
}

/// What the card says about itself in the CID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub manufacturer: u8,
    pub oem: [u8; 2],
    pub product: [u8; 5],
    pub revision: u8,
    pub serial: u32,
    /// Manufacturing year and month.
    pub date: (u16, u8),
}

impl Default for Identity {
    fn default() -> Self {
        Self {
            manufacturer: 0x4E,
            oem: *b"NV",
            product: *b"NOVEM",
            revision: 0x10,
            serial: 0x0009_0009,
            date: (2026, 1),
        }
    }
}

impl SdCard {
    pub fn new(store: Box<dyn BlockStore>) -> Self {
        Self {
            store,
            state: CardState::Idle,
            rca: 0,
            app_cmd: false,
            errors: 0,
            bus_width_4: false,
            high_speed: false,
            preset_count: None,
            transfer: Phase::None,
            identity: Identity::default(),
        }
    }

    pub fn blocks(&self) -> u64 {
        self.store.blocks()
    }

    pub fn store_mut(&mut self) -> &mut dyn BlockStore {
        self.store.as_mut()
    }

    pub fn bus_width_4(&self) -> bool {
        self.bus_width_4
    }

    /// The card's registers, state and blocks, for a saved machine.
    pub fn save_state(&self) -> StateResult<Vec<u8>> {
        state::encode(&SavedCard {
            state: self.state,
            rca: self.rca,
            app_cmd: self.app_cmd,
            errors: self.errors,
            bus_width_4: self.bus_width_4,
            high_speed: self.high_speed,
            preset_count: self.preset_count,
            transfer: self.transfer.clone(),
            identity: self.identity.clone(),
            store: Blob(self.store.save_state()?),
        })
    }

    /// A card from [`SdCard::save_state`], with its blocks in a
    /// [`SparseStore`].
    pub fn load_state(bytes: &[u8]) -> StateResult<Self> {
        let saved: SavedCard = state::decode(bytes)?;
        Ok(Self {
            store: Box::new(SparseStore::load_state(&saved.store.0)?),
            state: saved.state,
            rca: saved.rca,
            app_cmd: saved.app_cmd,
            errors: saved.errors,
            bus_width_4: saved.bus_width_4,
            high_speed: saved.high_speed,
            preset_count: saved.preset_count,
            transfer: saved.transfer,
            identity: saved.identity,
        })
    }

    /// Power cycle: back to the idle state.
    pub fn power_on(&mut self) {
        let store = std::mem::replace(&mut self.store, Box::new(NoStore));
        let identity = self.identity.clone();
        *self = Self::new(store);
        self.identity = identity;
    }

    fn status(&mut self) -> u32 {
        let mut status = self.errors | ((self.state as u32) << 9);
        self.errors = 0;
        if matches!(self.state, CardState::Transfer | CardState::Receive) {
            status |= STATUS_READY_FOR_DATA;
        }
        if self.app_cmd {
            status |= STATUS_APP_CMD;
        }
        status
    }

    fn r1(&mut self) -> Response {
        Response::Short {
            value: self.status(),
            busy: false,
        }
    }

    fn illegal(&mut self) -> Response {
        self.errors |= STATUS_ILLEGAL_COMMAND;
        Response::None
    }

    /// Takes a command and answers it. Application commands are the ones
    /// that follow CMD55.
    pub fn command(&mut self, index: u8, arg: u32) -> Response {
        let app = std::mem::take(&mut self.app_cmd);
        if app && let Some(response) = self.app_command(index, arg) {
            return response;
        }
        use CardState::*;
        match (index, self.state) {
            (0, _) => {
                self.power_on();
                Response::None
            }
            (8, Idle) => {
                // Echo the voltage and check pattern when the host offers
                // 2.7 to 3.6 V.
                if (arg >> 8) & 0xF == 1 {
                    Response::Short {
                        value: arg & 0xFFF,
                        busy: false,
                    }
                } else {
                    Response::None
                }
            }
            (2, Ready) => {
                self.state = Ident;
                Response::Long(self.cid())
            }
            (3, Ident | Standby) => {
                self.rca = self.rca.wrapping_add(0x1234).max(1);
                self.state = Standby;
                let status = self.status();
                // R6: the RCA, then status bits 23, 22, 19 and 12 to 0.
                let packed =
                    ((status >> 8) & 0xC000) | ((status >> 6) & 0x2000) | (status & 0x1FFF);
                Response::Short {
                    value: (u32::from(self.rca) << 16) | packed,
                    busy: false,
                }
            }
            (9, Standby) if self.selected(arg) => Response::Long(self.csd()),
            (10, Standby) if self.selected(arg) => Response::Long(self.cid()),
            (7, _) => {
                let ours = self.selected(arg);
                match self.state {
                    Standby if ours => {
                        self.state = Transfer;
                        Response::Short {
                            value: self.status(),
                            busy: true,
                        }
                    }
                    Transfer | Data | Receive | Program if !ours => {
                        self.state = Standby;
                        Response::None
                    }
                    _ => Response::None,
                }
            }
            (13, Standby | Transfer | Data | Receive | Program) => {
                if self.selected(arg) {
                    self.r1()
                } else {
                    Response::None
                }
            }
            (15, _) => {
                self.state = Idle;
                Response::None
            }
            (55, Idle | Standby | Transfer) => {
                self.app_cmd = true;
                self.r1()
            }
            (6, Transfer) => {
                let switch = arg & (1 << 31) != 0;
                if switch && arg & 0xF == 1 {
                    self.high_speed = true;
                }
                self.start(Phase::ReadBytes(self.switch_status(arg)))
            }
            (16, Transfer) => {
                if arg as usize != BLOCK {
                    self.errors |= 1 << 29; // BLOCK_LEN_ERROR
                }
                self.r1()
            }
            (17 | 18, Transfer) => {
                if u64::from(arg) >= self.store.blocks() {
                    self.errors |= STATUS_OUT_OF_RANGE | STATUS_ADDRESS_ERROR;
                    return self.r1();
                }
                let left = if index == 17 {
                    Some(1)
                } else {
                    self.preset_count.take().map(u64::from)
                };
                self.start(Phase::ReadBlocks {
                    next: u64::from(arg),
                    left,
                })
            }
            (19, Transfer) => self.start(Phase::ReadBytes(TUNING_BLOCK.to_vec())),
            (23, Transfer) => {
                // A count of 0 sets no count: the transfer runs to CMD12.
                self.preset_count = (arg != 0).then_some(arg);
                self.r1()
            }
            (24 | 25, Transfer) => {
                if u64::from(arg) >= self.store.blocks() {
                    self.errors |= STATUS_OUT_OF_RANGE | STATUS_ADDRESS_ERROR;
                    return self.r1();
                }
                let left = if index == 24 {
                    Some(1)
                } else {
                    self.preset_count.take().map(u64::from)
                };
                let response = self.r1();
                self.transfer = Phase::WriteBlocks {
                    next: u64::from(arg),
                    left,
                };
                self.state = Receive;
                response
            }
            (12, Data | Receive | Transfer) => {
                let response = Response::Short {
                    value: self.status(),
                    busy: true,
                };
                self.transfer = Phase::None;
                self.state = Transfer;
                response
            }
            (20, Transfer) => Response::Short {
                value: self.status(),
                busy: true,
            },
            (32 | 33, Transfer) => self.r1(),
            (38, Transfer) => Response::Short {
                value: self.status(),
                busy: true,
            },
            (42, Transfer) => {
                let response = self.r1();
                self.transfer = Phase::WriteBytes;
                self.state = Receive;
                response
            }
            _ => self.illegal(),
        }
    }

    fn app_command(&mut self, index: u8, arg: u32) -> Option<Response> {
        use CardState::*;
        let response = match (index, self.state) {
            (41, Idle) => {
                // An inquiry (no voltage window) leaves the card idle.
                let mut ocr = OCR_VOLTAGES;
                if arg & OCR_VOLTAGES != 0 {
                    ocr |= OCR_BUSY_DONE;
                    if arg & OCR_CCS != 0 || self.store.blocks() > 0 {
                        ocr |= OCR_CCS;
                    }
                    self.state = Ready;
                }
                Response::Short {
                    value: ocr,
                    busy: false,
                }
            }
            (6, Transfer) => {
                self.bus_width_4 = arg & 3 == 2;
                self.r1_app()
            }
            (13, Transfer) => {
                let status = self.sd_status();
                self.start_app(Phase::ReadBytes(status))
            }
            (22, Transfer) => self.start_app(Phase::ReadBytes(vec![0; 4])),
            (23, Transfer) => self.r1_app(),
            (42, Transfer) => self.r1_app(),
            (51, Transfer) => self.start_app(Phase::ReadBytes(self.scr().to_vec())),
            _ => return None,
        };
        Some(response)
    }

    fn r1_app(&mut self) -> Response {
        let value = self.status() | STATUS_APP_CMD;
        Response::Short { value, busy: false }
    }

    fn start(&mut self, transfer: Phase) -> Response {
        let response = self.r1();
        self.transfer = transfer;
        self.state = CardState::Data;
        response
    }

    fn start_app(&mut self, transfer: Phase) -> Response {
        let response = self.r1_app();
        self.transfer = transfer;
        self.state = CardState::Data;
        response
    }

    fn selected(&self, arg: u32) -> bool {
        (arg >> 16) as u16 == self.rca
    }

    /// The next block of a read, or `None` when there's nothing to send.
    pub fn read_data(&mut self) -> Option<Vec<u8>> {
        match &mut self.transfer {
            Phase::ReadBlocks { next, left } => {
                if *next >= self.store.blocks() {
                    self.errors |= STATUS_OUT_OF_RANGE;
                    self.transfer = Phase::None;
                    self.state = CardState::Transfer;
                    return None;
                }
                let mut block = [0u8; BLOCK];
                let lba = *next;
                *next += 1;
                if let Some(left) = left {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        self.transfer = Phase::None;
                        self.state = CardState::Transfer;
                    }
                }
                self.store.read_block(lba, &mut block);
                Some(block.to_vec())
            }
            Phase::ReadBytes(_) => {
                let Phase::ReadBytes(bytes) = std::mem::replace(&mut self.transfer, Phase::None)
                else {
                    unreachable!()
                };
                self.state = CardState::Transfer;
                Some(bytes)
            }
            _ => None,
        }
    }

    /// Takes one block of a write. Returns `false` when the card wasn't
    /// expecting data.
    pub fn write_data(&mut self, data: &[u8]) -> bool {
        match &mut self.transfer {
            Phase::WriteBlocks { next, left } => {
                let lba = *next;
                *next += 1;
                let done = match left {
                    Some(left) => {
                        *left = left.saturating_sub(1);
                        *left == 0
                    }
                    None => false,
                };
                if lba < self.store.blocks() {
                    let mut block = [0u8; BLOCK];
                    let len = data.len().min(BLOCK);
                    block[..len].copy_from_slice(&data[..len]);
                    self.store.write_block(lba, &block);
                } else {
                    self.errors |= STATUS_OUT_OF_RANGE;
                }
                if done {
                    self.transfer = Phase::None;
                    self.state = CardState::Transfer;
                }
                true
            }
            Phase::WriteBytes => {
                self.transfer = Phase::None;
                self.state = CardState::Transfer;
                true
            }
            _ => false,
        }
    }

    fn cid(&self) -> [u32; 4] {
        let id = &self.identity;
        let mut bytes = [0u8; 16];
        bytes[0] = id.manufacturer;
        bytes[1..3].copy_from_slice(&id.oem);
        bytes[3..8].copy_from_slice(&id.product);
        bytes[8] = id.revision;
        bytes[9..13].copy_from_slice(&id.serial.to_be_bytes());
        let years = id.date.0.saturating_sub(2000).min(255);
        let date = (years << 4) | u16::from(id.date.1 & 0xF);
        bytes[13..15].copy_from_slice(&(date & 0x0FFF).to_be_bytes());
        bytes[15] = (crc7(&bytes[..15]) << 1) | 1;
        words(&bytes)
    }

    /// CSD version 2.0: capacity in 512 KiB units, 512-byte blocks.
    fn csd(&self) -> [u32; 4] {
        let c_size = (self.store.blocks() / 1024)
            .saturating_sub(1)
            .min(0x3F_FFFF) as u32;
        let tran_speed = if self.high_speed { 0x5A } else { 0x32 };
        let mut bytes = [0u8; 16];
        bytes[0] = 0x40; // CSD_STRUCTURE = 1
        bytes[1] = 0x0E; // TAAC
        bytes[2] = 0x00; // NSAC
        bytes[3] = tran_speed;
        // CCC 0x5B5 and READ_BL_LEN 9.
        bytes[4] = 0x5B;
        bytes[5] = 0x59;
        // READ_BL_PARTIAL..DSR_IMP all clear; C_SIZE in bits 69:48.
        bytes[6] = 0x00;
        bytes[7] = (c_size >> 16) as u8 & 0x3F;
        bytes[8] = (c_size >> 8) as u8;
        bytes[9] = c_size as u8;
        // ERASE_BLK_EN, SECTOR_SIZE 0x7F, WP_GRP_SIZE 0.
        bytes[10] = 0x7F;
        bytes[11] = 0x80;
        // R2W_FACTOR 2, WRITE_BL_LEN 9.
        bytes[12] = 0x0A;
        bytes[13] = 0x40;
        bytes[14] = 0x00;
        bytes[15] = (crc7(&bytes[..15]) << 1) | 1;
        words(&bytes)
    }

    /// SCR: spec version 3.0x, SD security none, 1- and 4-bit buses,
    /// CMD23 supported.
    fn scr(&self) -> [u8; 8] {
        [0x02, 0x35, 0x80, 0x02, 0, 0, 0, 0]
    }

    /// The 64-byte SD status: bus width, an ordinary card, speed class 10.
    fn sd_status(&self) -> Vec<u8> {
        let mut status = vec![0u8; 64];
        status[0] = if self.bus_width_4 { 0x80 } else { 0 };
        status[8] = 4; // SPEED_CLASS: class 10
        status[9] = 0; // PERFORMANCE_MOVE
        status[10] = 0x90; // AU_SIZE 4 MiB
        status
    }

    /// The 64-byte CMD6 status: access modes 0 and 1 (default and high
    /// speed) in group 1, with the one asked for selected when supported.
    fn switch_status(&self, arg: u32) -> Vec<u8> {
        let mut status = vec![0u8; 64];
        // Maximum current, 200 mA.
        status[0] = 0;
        status[1] = 200;
        // Supported functions per group, groups 6 to 1, two bytes each;
        // every group supports function 0.
        for group in 0..6 {
            status[2 + group * 2 + 1] = 1;
        }
        status[13] = 0x03;
        // Selected functions, four bits per group: group 1 in the low
        // nibble of byte 16.
        let wanted = arg & 0xF;
        let group1 = match wanted {
            0 | 1 => wanted as u8,
            0xF => u8::from(self.high_speed),
            _ => 0xF,
        };
        status[16] = group1;
        // Data structure version 1.
        status[17] = 1;
        status
    }
}

#[derive(Debug)]
struct NoStore;

impl BlockStore for NoStore {
    fn blocks(&self) -> u64 {
        0
    }
    fn read_block(&mut self, _lba: u64, out: &mut [u8; BLOCK]) {
        out.fill(0);
    }
    fn write_block(&mut self, _lba: u64, _data: &[u8; BLOCK]) {}
}

/// The UHS-I tuning pattern for a 4-bit bus.
const TUNING_BLOCK: [u8; 64] = [
    0xFF, 0x0F, 0xFF, 0x00, 0xFF, 0xCC, 0xC3, 0xCC, 0xC3, 0x3C, 0xCC, 0xFF, 0xFE, 0xFF, 0xFE, 0xEF,
    0xFF, 0xDF, 0xFF, 0xDD, 0xFF, 0xFB, 0xFF, 0xFB, 0xBF, 0xFF, 0x7F, 0xFF, 0x77, 0xF7, 0xBD, 0xEF,
    0xFF, 0xF0, 0xFF, 0xF0, 0x0F, 0xFC, 0xCC, 0x3C, 0xCC, 0x33, 0xCC, 0xCF, 0xFF, 0xEF, 0xFF, 0xEE,
    0xFF, 0xFD, 0xFF, 0xFD, 0xDF, 0xFF, 0xBF, 0xFF, 0xBB, 0xFF, 0xF7, 0xFF, 0xF7, 0x7F, 0x7B, 0xDE,
];

fn words(bytes: &[u8; 16]) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_be_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
}

/// CRC7 with polynomial x^7 + x^3 + 1, as the CID and CSD carry it.
fn crc7(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        for bit in (0..8).rev() {
            let input = (byte >> bit) & 1;
            let top = (crc >> 6) & 1;
            crc = (crc << 1) & 0x7F;
            if input ^ top != 0 {
                crc ^= 0x09;
            }
        }
    }
    crc
}

/// A block store in memory that keeps only blocks that were written.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SparseStore {
    blocks: u64,
    data: std::collections::BTreeMap<u64, Box<[u8; BLOCK]>>,
}

impl SparseStore {
    pub fn new(blocks: u64) -> Self {
        Self {
            blocks,
            data: std::collections::BTreeMap::new(),
        }
    }

    /// The blocks that hold data.
    pub fn used(&self) -> impl Iterator<Item = (u64, &[u8; BLOCK])> {
        self.data.iter().map(|(lba, block)| (*lba, block.as_ref()))
    }

    /// Reads what [`BlockStore::save_state`] wrote.
    pub fn load_state(bytes: &[u8]) -> StateResult<Self> {
        let (blocks, lbas, data): (u64, Vec<u64>, Blob) = state::decode(bytes)?;
        if data.0.len() != lbas.len() * BLOCK {
            return Err(StateError::Format("card blocks cut short".to_owned()));
        }
        let mut store = Self::new(blocks);
        let (blocks, _) = data.0.as_chunks::<BLOCK>();
        for (lba, block) in lbas.into_iter().zip(blocks) {
            store.data.insert(lba, Box::new(*block));
        }
        Ok(store)
    }
}

impl BlockStore for SparseStore {
    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read_block(&mut self, lba: u64, out: &mut [u8; BLOCK]) {
        match self.data.get(&lba) {
            Some(block) => out.copy_from_slice(block.as_ref()),
            None => out.fill(0),
        }
    }

    fn write_block(&mut self, lba: u64, data: &[u8; BLOCK]) {
        if lba >= self.blocks {
            return;
        }
        if data.iter().all(|b| *b == 0) {
            self.data.remove(&lba);
        } else {
            self.data.insert(lba, Box::new(*data));
        }
    }

    fn save_state(&self) -> StateResult<Vec<u8>> {
        let lbas: Vec<u64> = self.data.keys().copied().collect();
        let mut data = Vec::with_capacity(lbas.len() * BLOCK);
        for block in self.data.values() {
            data.extend_from_slice(block.as_ref());
        }
        state::encode(&(self.blocks, lbas, Blob(data)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> SdCard {
        SdCard::new(Box::new(SparseStore::new(8 * 1024 * 1024)))
    }

    fn short(response: Response) -> u32 {
        match response {
            Response::Short { value, .. } => value,
            other => panic!("{other:?}"),
        }
    }

    fn identify(card: &mut SdCard) -> u32 {
        card.command(0, 0);
        assert_eq!(short(card.command(8, 0x1AA)), 0x1AA);
        short(card.command(55, 0));
        let inquiry = short(card.command(41, 0));
        assert_eq!(inquiry & OCR_BUSY_DONE, 0);
        short(card.command(55, 0));
        let ocr = short(card.command(41, 0x40FF_8000));
        assert_ne!(ocr & OCR_BUSY_DONE, 0);
        assert_ne!(ocr & OCR_CCS, 0, "SDHC");
        assert_eq!(ocr & (1 << 24), 0, "no 1.8 V");
        assert!(matches!(card.command(2, 0), Response::Long(_)));
        let rca = short(card.command(3, 0)) >> 16;
        assert_ne!(rca, 0);
        rca << 16
    }

    #[test]
    fn identification_reaches_the_transfer_state() {
        let mut card = card();
        let rca = identify(&mut card);
        let Response::Long(csd) = card.command(9, rca) else {
            panic!()
        };
        assert_eq!(csd[0] >> 30, 1, "CSD 2.0");
        let c_size = ((csd[1] & 0x3F) << 16) | (csd[2] >> 16);
        assert_eq!(u64::from(c_size + 1) * 1024, card.blocks());
        assert_eq!(csd[3] & 1, 1, "end bit");
        card.command(7, rca);
        let status = short(card.command(13, rca));
        assert_eq!((status >> 9) & 0xF, CardState::Transfer as u32);
        assert_ne!(status & STATUS_READY_FOR_DATA, 0);
    }

    #[test]
    fn blocks_round_trip_and_cmd12_ends_a_multi_block_read() {
        let mut card = card();
        let rca = identify(&mut card);
        card.command(7, rca);
        card.command(25, 100);
        assert!(card.write_data(&[0xAB; BLOCK]));
        assert!(card.write_data(&[0xCD; BLOCK]));
        card.command(12, 0);
        card.command(18, 100);
        assert_eq!(card.read_data().unwrap()[0], 0xAB);
        assert_eq!(card.read_data().unwrap()[0], 0xCD);
        assert_eq!(card.read_data().unwrap()[0], 0x00);
        card.command(12, 0);
        assert_eq!(card.read_data(), None);
        card.command(23, 1);
        card.command(18, 101);
        assert!(card.read_data().is_some());
        assert_eq!(card.read_data(), None, "CMD23 counted one block");
        card.command(23, 0);
        card.command(18, 101);
        for _ in 0..3 {
            assert!(card.read_data().is_some(), "a count of 0 runs to CMD12");
        }
        card.command(12, 0);
        assert_eq!(card.read_data(), None);
    }

    #[test]
    fn app_commands_answer_and_bad_commands_are_flagged() {
        let mut card = card();
        let rca = identify(&mut card);
        card.command(7, rca);
        card.command(55, rca);
        card.command(6, 2);
        assert!(card.bus_width_4());
        card.command(55, rca);
        card.command(51, 0);
        assert_eq!(card.read_data().unwrap().len(), 8);
        card.command(6, 0x80FF_FFF1);
        assert_eq!(card.read_data().unwrap()[16] & 0xF, 1, "high speed");
        assert_eq!(card.command(41, 0), Response::None, "ACMD41 without CMD55");
        let status = short(card.command(13, rca));
        assert_ne!(status & STATUS_ILLEGAL_COMMAND, 0);
    }

    #[test]
    fn a_saved_card_comes_back_selected_and_with_its_blocks() {
        let mut card = card();
        let rca = identify(&mut card);
        card.command(7, rca);
        card.command(24, 42);
        card.write_data(&[0x5A; BLOCK]);

        let mut back = SdCard::load_state(&card.save_state().unwrap()).unwrap();
        assert_eq!(back.blocks(), card.blocks());
        let status = short(back.command(13, rca));
        assert_eq!((status >> 9) & 0xF, CardState::Transfer as u32);
        back.command(17, 42);
        assert_eq!(back.read_data().unwrap(), vec![0x5A; BLOCK]);
        assert!(SdCard::load_state(&[1, 2, 3]).is_err());
    }

    #[test]
    fn crc7_matches_a_known_cmd0() {
        assert_eq!(crc7(&[0x40, 0, 0, 0, 0]), 0x4A);
    }
}

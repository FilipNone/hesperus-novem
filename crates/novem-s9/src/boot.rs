// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The boot table at the start of the `program` partition, and the copy into
//! DRAM that the camera's first loader performs before handing control to
//! U-Boot.
//!
//! Layout, read off the shipping image: 32-byte entries of
//! `{ load: u64, second: u64, offset: u32, size: u32, offset: u32, size: u32 }`
//! where offset and size count 512-byte blocks from the start of the
//! partition. The table ends with an all-zero entry.

use novem_core::Bus;
use novem_core::bus::AccessSize;

use crate::fdt;

/// Where the `program` partition starts in the camera's flash.
pub const PROGRAM_FLASH_OFFSET: u64 = 0x0008_0000;
/// Size of the `program` partition, from the update table.
pub const PROGRAM_FLASH_SIZE: u64 = 0x02CC_0000;
/// Block size the table's offsets and sizes count in.
pub const BLOCK: u64 = 512;
/// Where U-Boot (loader2) is loaded, and where the emulator starts the CPU.
pub const LOADER2_LOAD: u64 = 0x0004_0018_0000;
/// Kernel command line that makes the shipped kernel talk to the emulated
/// hardware. The device tree's own `bootargs` leave the console silent, and
/// the root filesystem needs the two RAM disks the kernel's `slram` driver
/// builds. It is exactly as long as the property allows, so a longer line
/// has to fit by shortening `earlycon` or dropping a disk.
pub const BRINGUP_CMDLINE: &str = "rdinit=/sbin/finit root=/dev/mtdblock0 slram=slram0,0x4012A0000,+0x00400000,slram1,0x4016A0000,+0x02060000 console=ttyUSI0 earlycon=mlb_usio,0xe700010";

/// The header the boot ROM reads at the start of flash: a version word
/// (1), the load address, the entry point, the code size and the code's
/// offset in the image. Loader1's says 0x1F800 bytes from 0x800, loaded and
/// entered at 0x08200000.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loader1Header {
    pub load: u64,
    pub entry: u64,
    pub size: usize,
    pub offset: usize,
}

impl Loader1Header {
    pub fn parse(flash: &[u8]) -> Result<Self, BootError> {
        if flash.len() < 0x14 || read_u32(flash, 0) != 1 {
            return Err(BootError::Loader1("no loader1 header at flash address 0"));
        }
        Ok(Self {
            load: u64::from(read_u32(flash, 4)),
            entry: u64::from(read_u32(flash, 8)),
            size: read_u32(flash, 12) as usize,
            offset: read_u32(flash, 16) as usize,
        })
    }
}

const ENTRY_LEN: usize = 32;
const MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootEntry {
    pub load: u64,
    pub second: u64,
    pub offset_blocks: u32,
    pub size_blocks: u32,
    pub offset2_blocks: u32,
    pub size2_blocks: u32,
}

impl BootEntry {
    pub fn offset(&self) -> u64 {
        u64::from(self.offset_blocks) * BLOCK
    }

    pub fn size(&self) -> u64 {
        u64::from(self.size_blocks) * BLOCK
    }

    pub fn is_terminator(&self) -> bool {
        self.load == 0
            && self.second == 0
            && self.offset_blocks == 0
            && self.size_blocks == 0
            && self.offset2_blocks == 0
            && self.size2_blocks == 0
    }
}

/// Options for a boot, applied to the images after they land in DRAM.
#[derive(Debug, Clone, Default)]
pub struct BootOptions {
    /// Replaces the kernel command line in the device tree.
    pub cmdline: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BootError {
    #[error("boot table is missing or truncated")]
    NoTable,
    #[error("device tree patch failed: {0}")]
    Fdt(#[from] fdt::FdtError),
    #[error("no device tree among the boot images")]
    NoDeviceTree,
    #[error("boot entry {index} points outside the program partition")]
    OutOfBounds { index: usize },
    #[error("boot entry {index} does not fit in DRAM at {load:#x}")]
    DoesNotFit { index: usize, load: u64 },
    #[error("no boot entry loads U-Boot at {LOADER2_LOAD:#x}")]
    NoLoader2,
    #[error("{0}")]
    Loader1(&'static str),
    #[error("a boot device can't be set up: {0}")]
    Device(String),
}

fn read_u64(data: &[u8], offset: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&data[offset..offset + 8]);
    u64::from_le_bytes(bytes)
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&data[offset..offset + 4]);
    u32::from_le_bytes(bytes)
}

/// Parses the boot table at the start of a program partition.
pub fn parse_boot_table(program: &[u8]) -> Result<Vec<BootEntry>, BootError> {
    if program.len() < ENTRY_LEN {
        return Err(BootError::NoTable);
    }
    let mut entries = Vec::new();
    for index in 0..MAX_ENTRIES {
        let at = index * ENTRY_LEN;
        if at + ENTRY_LEN > program.len() {
            break;
        }
        let entry = BootEntry {
            load: read_u64(program, at),
            second: read_u64(program, at + 8),
            offset_blocks: read_u32(program, at + 16),
            size_blocks: read_u32(program, at + 20),
            offset2_blocks: read_u32(program, at + 24),
            size2_blocks: read_u32(program, at + 28),
        };
        if entry.is_terminator() {
            return Ok(entries);
        }
        entries.push(entry);
    }
    Err(BootError::NoTable)
}

/// One image copied into DRAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedImage {
    pub index: usize,
    pub load: u64,
    pub size: u64,
}

fn read_blob(bus: &mut Bus, addr: u64, len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len);
    let mut offset = 0usize;
    while offset < len {
        let chunk = (len - offset).min(8);
        let size = match chunk {
            8 => AccessSize::Double,
            4 => AccessSize::Word,
            2 => AccessSize::Half,
            _ => AccessSize::Byte,
        };
        let value = bus.read(addr + offset as u64, size).unwrap_or(0);
        bytes.extend_from_slice(&value.to_le_bytes()[..chunk]);
        offset += chunk;
    }
    bytes
}

fn write_blob(bus: &mut Bus, addr: u64, bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let chunk = (bytes.len() - offset).min(8);
        let size = match chunk {
            8 => AccessSize::Double,
            4 => AccessSize::Word,
            2 => AccessSize::Half,
            _ => AccessSize::Byte,
        };
        let mut value = 0u64;
        for (index, byte) in bytes[offset..offset + chunk].iter().enumerate() {
            value |= u64::from(*byte) << (8 * index);
        }
        let _ = bus.write(addr + offset as u64, size, value);
        offset += chunk;
    }
}

/// Rewrites the kernel command line in the device tree the boot table loaded.
pub fn patch_device_tree(
    bus: &mut Bus,
    images: &[LoadedImage],
    cmdline: &str,
) -> Result<u64, BootError> {
    for image in images {
        // Device tree fields are big-endian.
        let magic = bus.read_u32(image.load).unwrap_or(0).swap_bytes();
        if magic != fdt::FDT_MAGIC {
            continue;
        }
        let total = bus.read_u32(image.load + 4).unwrap_or(0).swap_bytes() as usize;
        if total == 0 || total as u64 > image.size {
            continue;
        }
        let mut blob = read_blob(bus, image.load, total);
        fdt::set_bootargs(&mut blob, cmdline)?;
        write_blob(bus, image.load, &blob);
        return Ok(image.load);
    }
    Err(BootError::NoDeviceTree)
}

/// Copies every boot-table image into DRAM, the way the camera's first loader
/// does before it jumps to U-Boot.
pub fn load_boot_images(bus: &mut Bus, program: &[u8]) -> Result<Vec<LoadedImage>, BootError> {
    let entries = parse_boot_table(program)?;
    let mut loaded = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let size = entry.size();
        if size == 0 {
            continue;
        }
        let offset = entry.offset();
        let start = usize::try_from(offset).map_err(|_| BootError::OutOfBounds { index })?;
        let end = start
            .checked_add(usize::try_from(size).map_err(|_| BootError::OutOfBounds { index })?)
            .ok_or(BootError::OutOfBounds { index })?;
        let bytes = program
            .get(start..end)
            .ok_or(BootError::OutOfBounds { index })?;
        bus.load(entry.load, bytes)
            .map_err(|_| BootError::DoesNotFit {
                index,
                load: entry.load,
            })?;
        loaded.push(LoadedImage {
            index,
            load: entry.load,
            size,
        });
    }
    if !entries.iter().any(|e| e.load == LOADER2_LOAD) {
        return Err(BootError::NoLoader2);
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader1_header_gives_where_it_runs() {
        let mut flash = vec![0u8; 0x20];
        for (index, word) in [1u32, 0x0820_0000, 0x0820_0000, 0x1_F800, 0x800]
            .iter()
            .enumerate()
        {
            flash[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        let header = Loader1Header::parse(&flash).unwrap();
        assert_eq!(header.load, 0x0820_0000);
        assert_eq!(header.size, 0x1_F800);
        assert_eq!(header.offset, 0x800);
        flash[0] = 2;
        assert!(Loader1Header::parse(&flash).is_err());
    }
    use novem_core::{Memory, UnmappedPolicy};

    fn synthetic_table(entries: &[(u64, u64, u32, u32)]) -> Vec<u8> {
        let mut table = Vec::new();
        for (load, second, offset, size) in entries {
            table.extend_from_slice(&load.to_le_bytes());
            table.extend_from_slice(&second.to_le_bytes());
            table.extend_from_slice(&offset.to_le_bytes());
            table.extend_from_slice(&size.to_le_bytes());
            table.extend_from_slice(&offset.to_le_bytes());
            table.extend_from_slice(&size.to_le_bytes());
        }
        table.extend_from_slice(&[0u8; ENTRY_LEN]);
        table
    }

    #[test]
    fn parses_entries_until_the_terminator() {
        let table = synthetic_table(&[(0x4_0018_0000, 0, 2, 3), (0x4_0020_0000, 0, 5, 1)]);
        let entries = parse_boot_table(&table).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].load, 0x4_0018_0000);
        assert_eq!(entries[0].offset(), 2 * BLOCK);
        assert_eq!(entries[1].size(), BLOCK);
    }

    #[test]
    fn a_table_without_a_terminator_is_rejected() {
        let mut table = synthetic_table(&[(0x4_0018_0000, 0, 2, 3)]);
        table.truncate(ENTRY_LEN);
        assert_eq!(parse_boot_table(&table), Err(BootError::NoTable));
    }

    #[test]
    fn images_land_in_dram_and_zero_sized_entries_are_skipped() {
        let mut program = synthetic_table(&[
            (LOADER2_LOAD, 0, 1, 1),
            (0x4_0370_0000, 0, 2, 0),
            (0x4_0020_0000, 0, 2, 2),
        ]);
        program.resize(4 * BLOCK as usize, 0);
        program[BLOCK as usize] = 0xAA;
        program[2 * BLOCK as usize] = 0xBB;
        program[3 * BLOCK as usize] = 0xCC;

        let mut bus = Bus::new(UnmappedPolicy::Fault);
        bus.map_memory("dram", 0x4_0000_0000, Memory::ram(0x1000_0000))
            .unwrap();
        let loaded = load_boot_images(&mut bus, &program).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(bus.read_u8(LOADER2_LOAD).unwrap(), 0xAA);
        assert_eq!(bus.read_u8(0x4_0020_0000).unwrap(), 0xBB);
        assert_eq!(bus.read_u8(0x4_0020_0000 + BLOCK).unwrap(), 0xCC);
    }

    #[test]
    fn a_missing_loader2_entry_is_an_error() {
        let mut program = synthetic_table(&[(0x4_0020_0000, 0, 1, 1)]);
        program.resize(2 * BLOCK as usize, 0);
        let mut bus = Bus::new(UnmappedPolicy::Fault);
        bus.map_memory("dram", 0x4_0000_0000, Memory::ram(0x1000_0000))
            .unwrap();
        assert_eq!(
            load_boot_images(&mut bus, &program),
            Err(BootError::NoLoader2)
        );
    }

    #[test]
    fn out_of_range_images_are_reported() {
        let mut program = synthetic_table(&[(LOADER2_LOAD, 0, 100, 4)]);
        program.resize(8 * BLOCK as usize, 0);
        let mut bus = Bus::new(UnmappedPolicy::Fault);
        bus.map_memory("dram", 0x4_0000_0000, Memory::ram(0x1000_0000))
            .unwrap();
        assert_eq!(
            load_boot_images(&mut bus, &program),
            Err(BootError::OutOfBounds { index: 0 })
        );
    }
}

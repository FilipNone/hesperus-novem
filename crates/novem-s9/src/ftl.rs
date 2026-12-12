// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The camera's NAND flash as the chip holds it: 2048 blocks of 64 pages of
//! 2048 bytes, each page with 64 spare bytes, under the flash translation
//! layer loader1 and the application share.
//!
//! An installed flash image is laid out by flash address, the addresses the
//! firmware update writes to. Above the four reserved blocks those are FTL
//! logical addresses, so this module builds the physical array the FTL
//! would have left behind:
//!
//! - Physical blocks 0 to 3 are outside the FTL and hold the image's first
//!   0x80000 bytes as they are: loader1 lives in block 0.
//! - Logical block L sits in physical block 4 + L. Page 0 of the block
//!   carries the FTL tag `[0, L >> 8, L & 0xFF, sequence]` in its eight
//!   ECC-protected metadata bytes.
//! - The update writes its partitions back to back from flash address 0,
//!   blank stretches included, so every logical block up to the last one
//!   with data in the image is mapped, even when it reads as all ones. The
//!   application loads its boot stages from partitions that end in such
//!   blocks (stage 0 at 0x3D40000, 0x660000 bytes), and its FTL fails a read
//!   of an unmapped block. Blocks past the last one stay erased, which the
//!   FTL reads as free.
//! - Logical sector 0 holds a master boot record. Partition 0 starts at
//!   sector 0x400: loader1 reads `compress_pr` at partition sector 0x16600,
//!   and the update writes it at flash address 0x2D40000. Partition 1 holds
//!   loader1's saved DDR training. It gets the free sectors 0x100 to 0x1FF
//!   and starts empty, which makes loader1 train and save it on the first
//!   boot. The camera's own update writes a different record, partition 0
//!   at sector 0x100 and partition 1 at 0x78000; the firmware takes either.
//!
//! The tag layout, the reserved blocks, the 2000 logical blocks and the MBR
//! checks come from loader1's FTL (mount at 0x0820AD04 and the block scan
//! it calls). Pages programmed or blocks erased after power-on are kept
//! apart from the image.

use std::collections::{HashMap, HashSet};

pub const PAGE_SIZE: usize = 2048;
pub const SPARE_SIZE: usize = 64;
pub const META_SIZE: usize = 8;
pub const PAGES_PER_BLOCK: u32 = 64;
pub const BLOCKS: u32 = 2048;
pub const BLOCK_SIZE: usize = PAGE_SIZE * PAGES_PER_BLOCK as usize;
/// Blocks before the FTL's area, and how many logical blocks it offers.
pub const RESERVED_BLOCKS: u32 = 4;
pub const LOGICAL_BLOCKS: u32 = 2000;
pub const SECTOR_SIZE: usize = 512;
/// First sector of partition 0, which holds the `program` partition.
pub const PROGRAM_PARTITION_SECTOR: u32 = 0x400;
/// Partition 1, loader1's DDR training store. Location synthetic.
pub const TRAINING_PARTITION_SECTOR: u32 = 0x100;
pub const TRAINING_PARTITION_SECTORS: u32 = 0x100;

/// Bytes the controller adds around the metadata in a raw read of the spare
/// area: a two-byte bad-block marker before it (loader1 sets the skip-bytes
/// registers to skip two bytes at column 0x800), ECC after it.
const MARKER_LEN: usize = 2;

/// One page as the controller reads it back.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Page {
    pub data: Vec<u8>,
    pub meta: [u8; META_SIZE],
    /// False for an erased page, whose spare area reads as all ones.
    pub programmed: bool,
}

impl Page {
    fn erased() -> Self {
        Self {
            data: vec![0xFF; PAGE_SIZE],
            meta: [0xFF; META_SIZE],
            programmed: false,
        }
    }

    /// The spare area as a raw read returns it. Real ECC bytes depend on
    /// the BCH code; programmed pages here read them as zeros, so only the
    /// marker and the metadata carry meaning.
    pub fn raw_spare(&self) -> [u8; SPARE_SIZE] {
        let mut spare = [0xFF; SPARE_SIZE];
        if self.programmed {
            spare[MARKER_LEN..MARKER_LEN + META_SIZE].copy_from_slice(&self.meta);
            spare[MARKER_LEN + META_SIZE..].fill(0);
        }
        spare
    }
}

pub struct NandArray {
    image: Vec<u8>,
    /// Physical block to logical block, for blocks the image fills.
    mapping: Vec<Option<u32>>,
    written: HashMap<u32, Page>,
    erased: HashSet<u32>,
}

impl std::fmt::Debug for NandArray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NandArray")
            .field("image_len", &self.image.len())
            .field("written", &self.written.len())
            .field("erased", &self.erased.len())
            .finish()
    }
}

/// Flash address of partition 0, where the loader1 blocks end.
const FLASH_BASE: usize = RESERVED_BLOCKS as usize * BLOCK_SIZE;

/// A [`NandArray`] read by flash address.
#[derive(Debug)]
pub struct FlashView<'a> {
    nand: &'a NandArray,
    blocks: HashMap<u32, u32>,
    /// Partition 0's first byte in the FTL's logical space.
    start: usize,
}

impl FlashView<'_> {
    /// Fills `out` from flash address `address` on.
    pub fn read(&self, address: usize, out: &mut [u8]) {
        let below = FLASH_BASE.saturating_sub(address).min(out.len());
        let (raw, logical) = out.split_at_mut(below);
        if !raw.is_empty() {
            raw.copy_from_slice(&self.nand.read_bytes(address, raw.len()));
        }
        let from = address.max(FLASH_BASE) - FLASH_BASE + self.start;
        self.nand.read_logical(&self.blocks, from, logical);
    }
}

/// The MBR the FTL's logical sector 0 holds.
pub fn master_boot_record() -> [u8; SECTOR_SIZE] {
    let mut mbr = [0u8; SECTOR_SIZE];
    let mut entry = |index: usize, kind: u8, start: u32, sectors: u32| {
        let at = 0x1BE + index * 16;
        mbr[at + 4] = kind;
        mbr[at + 8..at + 12].copy_from_slice(&start.to_le_bytes());
        mbr[at + 12..at + 16].copy_from_slice(&sectors.to_le_bytes());
    };
    let total = LOGICAL_BLOCKS * (BLOCK_SIZE / SECTOR_SIZE) as u32;
    entry(
        0,
        0x0B,
        PROGRAM_PARTITION_SECTOR,
        total - PROGRAM_PARTITION_SECTOR,
    );
    entry(
        1,
        0xDA,
        TRAINING_PARTITION_SECTOR,
        TRAINING_PARTITION_SECTORS,
    );
    mbr[0x1FE] = 0x55;
    mbr[0x1FF] = 0xAA;
    mbr
}

impl NandArray {
    /// Builds the array from an installed flash image laid out by flash
    /// address.
    pub fn from_image(image: Vec<u8>) -> Self {
        let has_data = |logical: u32| {
            let start = logical as usize * BLOCK_SIZE;
            image
                .get(start..(start + BLOCK_SIZE).min(image.len()))
                .is_some_and(|block| block.iter().any(|b| *b != 0xFF))
        };
        let last = (RESERVED_BLOCKS..LOGICAL_BLOCKS)
            .rev()
            .find(|logical| has_data(*logical))
            .unwrap_or(0);
        let mut mapping = vec![None; BLOCKS as usize];
        for logical in 0..LOGICAL_BLOCKS {
            let physical = RESERVED_BLOCKS + logical;
            if physical >= BLOCKS {
                break;
            }
            // The reserved range holds loader1, not logical data.
            let used = logical == 0 || (logical >= RESERVED_BLOCKS && logical <= last);
            if used {
                mapping[physical as usize] = Some(logical);
            }
        }
        Self {
            image,
            mapping,
            written: HashMap::new(),
            erased: HashSet::new(),
        }
    }

    fn image_bytes(&self, offset: usize, out: &mut [u8]) {
        for (index, byte) in out.iter_mut().enumerate() {
            *byte = self.image.get(offset + index).copied().unwrap_or(0xFF);
        }
    }

    /// Reads the page at `row`, block << 6 | page.
    pub fn read(&self, row: u32) -> Page {
        if let Some(page) = self.written.get(&row) {
            return page.clone();
        }
        let block = row / PAGES_PER_BLOCK;
        let index = row % PAGES_PER_BLOCK;
        if block >= BLOCKS || self.erased.contains(&block) {
            return Page::erased();
        }
        if block < RESERVED_BLOCKS {
            let mut data = vec![0xFF; PAGE_SIZE];
            self.image_bytes(row as usize * PAGE_SIZE, &mut data);
            let programmed = data.iter().any(|b| *b != 0xFF);
            return Page {
                data,
                meta: [0xFF; META_SIZE],
                programmed,
            };
        }
        let Some(logical) = self.mapping[block as usize] else {
            return Page::erased();
        };
        let mut data = vec![0xFF; PAGE_SIZE];
        if logical >= RESERVED_BLOCKS {
            let offset = logical as usize * BLOCK_SIZE + index as usize * PAGE_SIZE;
            self.image_bytes(offset, &mut data);
        } else if logical == 0 && index == 0 {
            data[..SECTOR_SIZE].copy_from_slice(&master_boot_record());
        }
        let mut meta = [0xFF; META_SIZE];
        if index == 0 {
            meta[..4].copy_from_slice(&[0, (logical >> 8) as u8, logical as u8, 0]);
        }
        Page {
            data,
            meta,
            programmed: true,
        }
    }

    /// Page data from physical byte `offset` on, spare areas left out. The
    /// boot ROM reads loader1 this way, from the blocks outside the FTL.
    pub fn read_bytes(&self, offset: usize, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut at = offset;
        while out.len() < len {
            let row = (at / PAGE_SIZE) as u32;
            let inner = at % PAGE_SIZE;
            let take = (PAGE_SIZE - inner).min(len - out.len());
            out.extend_from_slice(&self.read(row).data[inner..inner + take]);
            at += take;
        }
        out
    }

    /// Programs a page. Programming only clears bits.
    pub fn program(&mut self, row: u32, data: &[u8], meta: &[u8; META_SIZE]) {
        let mut page = self.read(row);
        for (cell, byte) in page.data.iter_mut().zip(data) {
            *cell &= *byte;
        }
        for (cell, byte) in page.meta.iter_mut().zip(meta) {
            *cell &= *byte;
        }
        page.programmed = true;
        self.written.insert(row, page);
    }

    /// Pages programmed and blocks erased since power-on, for a saved
    /// machine. The image itself isn't included.
    pub fn save_overlay(&self) -> Vec<u8> {
        let mut written: Vec<(&u32, &Page)> = self.written.iter().collect();
        written.sort_unstable_by_key(|(row, _)| **row);
        let mut erased: Vec<u32> = self.erased.iter().copied().collect();
        erased.sort_unstable();
        novem_core::state::encode(&(written, erased)).unwrap_or_default()
    }

    /// The logical block each physical block holds, by the FTL tag in its
    /// first page. When two blocks claim one logical block, the later
    /// sequence number wins, counted modulo 256.
    pub fn logical_blocks(&self) -> HashMap<u32, u32> {
        let mut found: HashMap<u32, (u32, u8)> = HashMap::new();
        for physical in RESERVED_BLOCKS..BLOCKS {
            let page = self.read(physical * PAGES_PER_BLOCK);
            let tag = page.meta;
            if !page.programmed || tag[0] != 0 {
                continue;
            }
            let logical = u32::from(tag[1]) << 8 | u32::from(tag[2]);
            if logical >= LOGICAL_BLOCKS {
                continue;
            }
            let newer = found
                .get(&logical)
                .is_none_or(|&(_, sequence)| tag[3].wrapping_sub(sequence) as i8 > 0);
            if newer {
                found.insert(logical, (physical, tag[3]));
            }
        }
        found
            .into_iter()
            .map(|(logical, (physical, _))| (logical, physical))
            .collect()
    }

    /// Bytes of the FTL's logical space from `offset` on, unmapped blocks
    /// reading as all ones.
    pub fn read_logical(&self, blocks: &HashMap<u32, u32>, offset: usize, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let at = offset + done;
            let inner = at % PAGE_SIZE;
            let take = (PAGE_SIZE - inner).min(out.len() - done);
            let chunk = &mut out[done..done + take];
            let logical = (at / BLOCK_SIZE) as u32;
            let index = (at % BLOCK_SIZE / PAGE_SIZE) as u32;
            match blocks.get(&logical) {
                Some(physical) => {
                    let page = self.read(physical * PAGES_PER_BLOCK + index);
                    chunk.copy_from_slice(&page.data[inner..inner + take]);
                }
                None => chunk.fill(0xFF),
            }
            done += take;
        }
    }

    /// The array read by flash address, the way an installed image is laid
    /// out: loader1's blocks as they are, and partition 0 of the FTL from
    /// flash address 0x80000 on, wherever its master boot record puts it.
    /// A firmware update writes a record of its own, with partition 0 at
    /// sector 0x100. `None` without a valid record.
    pub fn flash_view(&self) -> Option<FlashView<'_>> {
        let blocks = self.logical_blocks();
        let mut mbr = [0u8; SECTOR_SIZE];
        self.read_logical(&blocks, 0, &mut mbr);
        if mbr[0x1FE..] != [0x55, 0xAA] {
            return None;
        }
        let sector = u32::from_le_bytes(mbr[0x1C6..0x1CA].try_into().ok()?);
        Some(FlashView {
            nand: self,
            blocks,
            start: sector as usize * SECTOR_SIZE,
        })
    }

    /// The whole array as an installed flash image, see
    /// [`NandArray::flash_view`].
    pub fn export_image(&self) -> Option<Vec<u8>> {
        let view = self.flash_view()?;
        let end = LOGICAL_BLOCKS as usize * BLOCK_SIZE;
        let len = (FLASH_BASE + end)
            .saturating_sub(view.start)
            .min(crate::install::FLASH_LEN);
        let mut image = vec![0xFF; len];
        view.read(0, &mut image);
        Some(image)
    }

    /// Restores [`NandArray::save_overlay`] over the same image.
    pub fn load_overlay(&mut self, bytes: &[u8]) -> novem_core::StateResult<()> {
        let (written, erased): (Vec<(u32, Page)>, Vec<u32>) = novem_core::state::decode(bytes)?;
        self.written = written.into_iter().collect();
        self.erased = erased.into_iter().collect();
        Ok(())
    }

    pub fn erase(&mut self, block: u32) {
        let first = block * PAGES_PER_BLOCK;
        for row in first..first + PAGES_PER_BLOCK {
            self.written.remove(&row);
        }
        self.erased.insert(block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        // Loader1 in block 0, data in logical blocks 4 and 6.
        let mut image = vec![0xFF; BLOCK_SIZE * 8];
        image[..16].fill(0x11);
        image[4 * BLOCK_SIZE + 5] = 0x44;
        image[6 * BLOCK_SIZE + PAGE_SIZE] = 0x66;
        image
    }

    #[test]
    fn logical_blocks_carry_ftl_tags() {
        let nand = NandArray::from_image(image());
        let loader = nand.read(0);
        assert_eq!(loader.data[0], 0x11);
        let page = nand.read((RESERVED_BLOCKS + 4) * PAGES_PER_BLOCK);
        assert_eq!(page.data[5], 0x44);
        assert_eq!(page.meta[..4], [0, 0, 4, 0]);
        let next = nand.read((RESERVED_BLOCKS + 6) * PAGES_PER_BLOCK + 1);
        assert_eq!(next.data[0], 0x66);
        assert_eq!(next.meta, [0xFF; META_SIZE]);
        assert!(next.programmed);
        assert_eq!(next.raw_spare()[0], 0xFF, "good-block marker");
        assert_ne!(next.raw_spare(), [0xFF; SPARE_SIZE]);
    }

    #[test]
    fn blank_blocks_inside_the_image_are_mapped_and_the_rest_free() {
        let nand = NandArray::from_image(image());
        let blank = nand.read((RESERVED_BLOCKS + 5) * PAGES_PER_BLOCK);
        assert!(blank.programmed);
        assert_eq!(blank.meta[..4], [0, 0, 5, 0]);
        assert!(blank.data.iter().all(|b| *b == 0xFF));
        let free = nand.read((RESERVED_BLOCKS + 7) * PAGES_PER_BLOCK + 1);
        assert!(!free.programmed);
        assert_eq!(free.raw_spare(), [0xFF; SPARE_SIZE]);
    }

    #[test]
    fn logical_sector_zero_is_the_mbr() {
        let nand = NandArray::from_image(image());
        let page = nand.read(RESERVED_BLOCKS * PAGES_PER_BLOCK);
        assert_eq!(page.meta[..4], [0, 0, 0, 0]);
        assert_eq!(page.data[0x1FE..0x200], [0x55, 0xAA]);
        assert_eq!(page.data[0x1C2], 0x0B);
        let start = u32::from_le_bytes(page.data[0x1C6..0x1CA].try_into().unwrap());
        assert_eq!(start, PROGRAM_PARTITION_SECTOR);
        // Partition sector 0x16600 is flash address 0x2D40000, compress_pr.
        assert_eq!((start + 0x16600) as usize * SECTOR_SIZE, 0x2D4_0000);
    }

    #[test]
    fn an_untouched_array_exports_its_image() {
        let mut flash = vec![0xFF; BLOCK_SIZE * 12];
        flash[..16].fill(0x11);
        flash[0x80000 + 7] = 0x44;
        flash[9 * BLOCK_SIZE + PAGE_SIZE + 3] = 0x99;
        let nand = NandArray::from_image(flash.clone());
        let exported = nand.export_image().unwrap();
        assert_eq!(exported[..flash.len()], flash[..]);
        assert!(exported[flash.len()..].iter().all(|b| *b == 0xFF));
    }

    #[test]
    fn export_follows_the_newest_copy_and_the_record() {
        let mut nand = NandArray::from_image(image());
        // Logical block 6 copied to a free block with a later sequence,
        // and a record that starts partition 0 at sector 0x100.
        let free = 100;
        let mut first = vec![0u8; PAGE_SIZE];
        first[0] = 0xAB;
        nand.program(free * PAGES_PER_BLOCK, &first, &[0, 0, 6, 1, 0, 0, 0, 0]);
        let mut mbr = master_boot_record();
        mbr[0x1C6..0x1CA].copy_from_slice(&0x100u32.to_le_bytes());
        let mut page = vec![0xFF; PAGE_SIZE];
        page[..SECTOR_SIZE].copy_from_slice(&mbr);
        nand.erase(RESERVED_BLOCKS);
        nand.program(
            RESERVED_BLOCKS * PAGES_PER_BLOCK,
            &page,
            &[0, 0, 0, 0, 0, 0, 0, 0],
        );
        let blocks = nand.logical_blocks();
        assert_eq!(blocks[&6], free);
        let exported = nand.export_image().unwrap();
        assert_eq!(exported[..16], [0x11; 16], "loader1 as it was");
        let mut piece = [0u8; 4];
        nand.flash_view()
            .unwrap()
            .read(0x80000 + 4 * BLOCK_SIZE - 0x20000 + 3, &mut piece);
        assert_eq!(piece, [0xFF, 0xFF, 0x44, 0xFF], "unaligned reads");
        // Flash address 0x80000 is partition byte 0, logical 0x20000.
        let at = |logical: usize| 0x80000 + logical - 0x20000;
        assert_eq!(exported[at(6 * BLOCK_SIZE)], 0xAB);
        assert_eq!(exported[at(4 * BLOCK_SIZE) + 5], 0x44);
    }

    #[test]
    fn raw_bytes_span_pages() {
        let mut nand = NandArray::from_image(image());
        nand.program(1, &[0x22; PAGE_SIZE], &[0; META_SIZE]);
        let bytes = nand.read_bytes(PAGE_SIZE - 2, 4);
        assert_eq!(bytes, [0xFF, 0xFF, 0x22, 0x22]);
        assert_eq!(nand.read_bytes(0, 16), [0x11; 16]);
    }

    #[test]
    fn program_and_erase() {
        let mut nand = NandArray::from_image(image());
        let row = (RESERVED_BLOCKS + 10) * PAGES_PER_BLOCK;
        nand.program(row, &[0x0F; PAGE_SIZE], &[1, 2, 3, 4, 5, 6, 7, 8]);
        let page = nand.read(row);
        assert_eq!(page.data[0], 0x0F);
        assert_eq!(page.meta[0], 1);
        nand.erase(RESERVED_BLOCKS + 10);
        assert!(!nand.read(row).programmed);
        nand.erase(RESERVED_BLOCKS + 4);
        assert!(
            !nand
                .read((RESERVED_BLOCKS + 4) * PAGES_PER_BLOCK)
                .programmed
        );
    }
}

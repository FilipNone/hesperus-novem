// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use crate::bus::AccessSize;
use crate::state::{Blob, StateError, StateResult};

const CHUNK_SHIFT: u32 = 20;
const CHUNK_LEN: usize = 1 << CHUNK_SHIFT;

/// Little-endian load of 1, 2, 4 or 8 bytes, without a variable-length
/// copy.
#[inline(always)]
fn load_le(bytes: &[u8]) -> u64 {
    match bytes.len() {
        1 => u64::from(bytes[0]),
        2 => u64::from(u16::from_le_bytes([bytes[0], bytes[1]])),
        4 => u64::from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        _ => u64::from_le_bytes(bytes[..8].try_into().expect("eight bytes")),
    }
}

#[inline(always)]
fn store_le(out: &mut [u8], value: u64) {
    match out.len() {
        1 => out[0] = value as u8,
        2 => out.copy_from_slice(&(value as u16).to_le_bytes()),
        4 => out.copy_from_slice(&(value as u32).to_le_bytes()),
        _ => out[..8].copy_from_slice(&value.to_le_bytes()),
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Backing {
    Flat(Vec<u8>),
    /// Chunks are allocated on first touch, so a multi-gigabyte DRAM window
    /// costs nothing until firmware actually uses it.
    Sparse(Vec<Option<Box<[u8]>>>),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Memory {
    backing: Backing,
    len: usize,
    writable: bool,
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory")
            .field("len", &self.len)
            .field("writable", &self.writable)
            .field("sparse", &matches!(self.backing, Backing::Sparse(_)))
            .finish()
    }
}

impl Memory {
    pub fn ram(len: usize) -> Self {
        Self {
            backing: Backing::Flat(vec![0; len]),
            len,
            writable: true,
        }
    }

    /// Large RAM that only materialises the chunks firmware touches.
    pub fn sparse_ram(len: usize) -> Self {
        let chunks = len.div_ceil(CHUNK_LEN);
        Self {
            backing: Backing::Sparse(vec![None; chunks]),
            len,
            writable: true,
        }
    }

    pub fn rom(data: Vec<u8>) -> Self {
        Self {
            len: data.len(),
            backing: Backing::Flat(data),
            writable: false,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    fn span(&self, offset: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len)?;
        (end <= self.len).then_some(start..end)
    }

    fn byte(&self, offset: usize) -> u8 {
        match &self.backing {
            Backing::Flat(data) => data[offset],
            Backing::Sparse(chunks) => chunks[offset >> CHUNK_SHIFT]
                .as_ref()
                .map_or(0, |chunk| chunk[offset & (CHUNK_LEN - 1)]),
        }
    }

    fn byte_mut(&mut self, offset: usize) -> &mut u8 {
        match &mut self.backing {
            Backing::Flat(data) => &mut data[offset],
            Backing::Sparse(chunks) => {
                let chunk = &mut chunks[offset >> CHUNK_SHIFT];
                if chunk.is_none() {
                    *chunk = Some(vec![0; CHUNK_LEN].into_boxed_slice());
                }
                &mut chunk.as_mut().expect("chunk allocated")[offset & (CHUNK_LEN - 1)]
            }
        }
    }

    /// The bytes at `start..start + len` when they sit in one allocation.
    #[inline]
    fn contiguous(&self, start: usize, len: usize) -> Option<&[u8]> {
        match &self.backing {
            Backing::Flat(data) => data.get(start..start + len),
            Backing::Sparse(chunks) => {
                let inner = start & (CHUNK_LEN - 1);
                if inner + len > CHUNK_LEN {
                    return None;
                }
                chunks[start >> CHUNK_SHIFT]
                    .as_deref()
                    .map(|chunk| &chunk[inner..inner + len])
            }
        }
    }

    #[inline]
    pub fn read(&self, offset: u64, size: AccessSize) -> Option<u64> {
        let len = size.bytes();
        let span = self.span(offset, len)?;
        if let Some(bytes) = self.contiguous(span.start, len) {
            return Some(load_le(bytes));
        }
        if let Backing::Sparse(chunks) = &self.backing {
            let inner = span.start & (CHUNK_LEN - 1);
            if inner + len <= CHUNK_LEN && chunks[span.start >> CHUNK_SHIFT].is_none() {
                return Some(0);
            }
        }
        let mut value = 0u64;
        for (i, at) in span.enumerate() {
            value |= u64::from(self.byte(at)) << (8 * i);
        }
        Some(value)
    }

    /// Returns false for ROM or out-of-range writes.
    pub fn write(&mut self, offset: u64, size: AccessSize, value: u64) -> bool {
        if !self.writable {
            return false;
        }
        let len = size.bytes();
        let Some(span) = self.span(offset, len) else {
            return false;
        };
        let bytes = value.to_le_bytes();
        let start = span.start;
        let fast = match &mut self.backing {
            Backing::Flat(data) => {
                store_le(&mut data[start..start + len], value);
                true
            }
            Backing::Sparse(chunks) => {
                let inner = start & (CHUNK_LEN - 1);
                match chunks[start >> CHUNK_SHIFT].as_deref_mut() {
                    Some(chunk) if inner + len <= CHUNK_LEN => {
                        store_le(&mut chunk[inner..inner + len], value);
                        true
                    }
                    _ => false,
                }
            }
        };
        if !fast {
            for (i, at) in span.enumerate() {
                *self.byte_mut(at) = bytes[i];
            }
        }
        true
    }

    /// Copies bytes in even if the memory is read-only. Used for loading dumps.
    pub fn load(&mut self, offset: u64, bytes: &[u8]) -> bool {
        let Some(span) = self.span(offset, bytes.len()) else {
            return false;
        };
        match &mut self.backing {
            Backing::Flat(data) => data[span].copy_from_slice(bytes),
            Backing::Sparse(chunks) => {
                let mut at = span.start;
                let mut rest = bytes;
                while !rest.is_empty() {
                    let inner = at & (CHUNK_LEN - 1);
                    let take = rest.len().min(CHUNK_LEN - inner);
                    let (head, tail) = rest.split_at(take);
                    let chunk = chunks[at >> CHUNK_SHIFT]
                        .get_or_insert_with(|| vec![0; CHUNK_LEN].into_boxed_slice());
                    chunk[inner..inner + take].copy_from_slice(head);
                    at += take;
                    rest = tail;
                }
            }
        }
        true
    }

    /// Copies `out.len()` bytes at `offset` into `out`. False if the range
    /// is out of bounds.
    pub fn read_into(&self, offset: u64, out: &mut [u8]) -> bool {
        let Some(span) = self.span(offset, out.len()) else {
            return false;
        };
        match &self.backing {
            Backing::Flat(data) => out.copy_from_slice(&data[span]),
            Backing::Sparse(chunks) => {
                let mut at = span.start;
                let mut rest = &mut out[..];
                while !rest.is_empty() {
                    let inner = at & (CHUNK_LEN - 1);
                    let take = rest.len().min(CHUNK_LEN - inner);
                    let (head, tail) = rest.split_at_mut(take);
                    match &chunks[at >> CHUNK_SHIFT] {
                        Some(chunk) => head.copy_from_slice(&chunk[inner..inner + take]),
                        None => head.fill(0),
                    }
                    at += take;
                    rest = tail;
                }
            }
        }
        true
    }

    /// The host address of the 4 KiB page at `offset`, allocating a sparse
    /// chunk if needed. `None` if the page isn't page-aligned and in range.
    pub fn page_ptr(&mut self, offset: u64) -> Option<*mut u8> {
        if offset & 0xFFF != 0 {
            return None;
        }
        let span = self.span(offset, 0x1000)?;
        let start = span.start;
        match &mut self.backing {
            Backing::Flat(data) => Some(data[start..start + 0x1000].as_mut_ptr()),
            Backing::Sparse(chunks) => {
                let chunk = &mut chunks[start >> CHUNK_SHIFT];
                let chunk = chunk.get_or_insert_with(|| vec![0; CHUNK_LEN].into_boxed_slice());
                let inner = start & (CHUNK_LEN - 1);
                Some(chunk[inner..inner + 0x1000].as_mut_ptr())
            }
        }
    }

    /// Copies a range out. Useful for dumps and for tests.
    pub fn read_bytes(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let span = self.span(offset, len)?;
        Some(span.map(|at| self.byte(at)).collect())
    }

    /// The pages that aren't all zeros, for a saved state.
    pub fn image(&self) -> MemoryImage {
        let mut image = MemoryImage {
            len: self.len as u64,
            pages: Vec::new(),
            data: Blob(Vec::new()),
        };
        let mut add = |first: usize, bytes: &[u8]| {
            for (index, page) in bytes.chunks(IMAGE_PAGE).enumerate() {
                if page.iter().any(|b| *b != 0) {
                    image.pages.push((first + index) as u32);
                    image.data.0.extend_from_slice(page);
                    image.data.0.resize(image.pages.len() * IMAGE_PAGE, 0);
                }
            }
        };
        match &self.backing {
            Backing::Flat(data) => add(0, data),
            Backing::Sparse(chunks) => {
                for (index, chunk) in chunks.iter().enumerate() {
                    if let Some(chunk) = chunk {
                        add(index * (CHUNK_LEN / IMAGE_PAGE), chunk);
                    }
                }
            }
        }
        image
    }

    /// Sets every byte to zero and gives sparse chunks back. Pointers from
    /// [`Memory::page_ptr`] dangle afterwards.
    pub fn clear(&mut self) {
        match &mut self.backing {
            Backing::Flat(data) => data.fill(0),
            Backing::Sparse(chunks) => chunks.iter_mut().for_each(|chunk| *chunk = None),
        }
    }

    /// Replaces the whole contents with a saved image of the same size.
    pub fn restore(&mut self, image: &MemoryImage) -> StateResult<()> {
        if image.len != self.len as u64 || image.data.0.len() != image.pages.len() * IMAGE_PAGE {
            return Err(StateError::Mismatch(format!(
                "memory of {:#x} bytes, saved {:#x}",
                self.len, image.len
            )));
        }
        self.clear();
        for (page, bytes) in image.pages.iter().zip(image.data.0.chunks(IMAGE_PAGE)) {
            let offset = *page as usize * IMAGE_PAGE;
            let len = bytes.len().min(self.len.saturating_sub(offset));
            if !self.load(offset as u64, &bytes[..len]) {
                return Err(StateError::Format(format!("page {page} out of range")));
            }
        }
        Ok(())
    }
}

/// Granule of [`MemoryImage`].
const IMAGE_PAGE: usize = 0x1000;

/// A memory's contents as a saved state holds them: the non-zero 4 KiB
/// pages, back to back.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemoryImage {
    len: u64,
    pages: Vec<u32>,
    data: Blob,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_round_trips_little_endian() {
        let mut ram = Memory::ram(16);
        assert!(ram.write(4, AccessSize::Word, 0x1122_3344));
        assert_eq!(ram.read_bytes(4, 4), Some(vec![0x44, 0x33, 0x22, 0x11]));
        assert_eq!(ram.read(4, AccessSize::Word), Some(0x1122_3344));
        assert_eq!(ram.read(4, AccessSize::Half), Some(0x3344));
        assert_eq!(ram.read(7, AccessSize::Byte), Some(0x11));
    }

    #[test]
    fn rom_rejects_writes_but_accepts_loads() {
        let mut rom = Memory::rom(vec![0xAA; 8]);
        assert!(!rom.write(0, AccessSize::Byte, 0));
        assert!(rom.load(0, &[1, 2]));
        assert_eq!(rom.read(0, AccessSize::Half), Some(0x0201));
    }

    #[test]
    fn out_of_range_access_fails() {
        let mut ram = Memory::ram(4);
        assert_eq!(ram.read(2, AccessSize::Word), None);
        assert!(!ram.write(4, AccessSize::Byte, 0));
        assert_eq!(ram.read(u64::MAX, AccessSize::Byte), None);
    }

    #[test]
    fn sparse_ram_starts_zero_and_allocates_on_write() {
        let mut ram = Memory::sparse_ram(4 * CHUNK_LEN);
        assert_eq!(ram.read(CHUNK_LEN as u64 * 2, AccessSize::Double), Some(0));
        assert!(ram.write(
            CHUNK_LEN as u64 * 2 + 3,
            AccessSize::Double,
            0xDEAD_BEEF_CAFE_1234
        ));
        assert_eq!(
            ram.read(CHUNK_LEN as u64 * 2 + 3, AccessSize::Double),
            Some(0xDEAD_BEEF_CAFE_1234)
        );
        // The chunk before the boundary is untouched.
        assert_eq!(ram.read(0, AccessSize::Double), Some(0));
    }

    #[test]
    fn sparse_ram_handles_chunk_boundaries() {
        let mut ram = Memory::sparse_ram(3 * CHUNK_LEN);
        let edge = CHUNK_LEN as u64 - 4;
        assert!(ram.write(edge, AccessSize::Double, 0x0102_0304_0506_0708));
        assert_eq!(
            ram.read(edge, AccessSize::Double),
            Some(0x0102_0304_0506_0708)
        );
        assert_eq!(ram.read(edge + 4, AccessSize::Word), Some(0x0102_0304));
        assert!(ram.load(edge, &[9, 9, 9, 9, 9, 9, 9, 9]));
        assert_eq!(
            ram.read(edge, AccessSize::Double),
            Some(0x0909_0909_0909_0909)
        );
        assert_eq!(ram.read_bytes(edge, 8).unwrap().len(), 8);
    }

    #[test]
    fn images_keep_only_non_zero_pages() {
        for mut ram in [Memory::sparse_ram(4 * CHUNK_LEN), Memory::ram(0x5800)] {
            assert!(ram.write(0x1004, AccessSize::Word, 0xAABB_CCDD));
            assert!(ram.write(0x5000, AccessSize::Byte, 7));
            let image = ram.image();
            assert_eq!(image.pages, [1, 5]);
            let mut other = if ram.len() > 0x5800 {
                Memory::sparse_ram(4 * CHUNK_LEN)
            } else {
                Memory::ram(0x5800)
            };
            assert!(other.write(0x3000, AccessSize::Byte, 1));
            other.restore(&image).unwrap();
            assert_eq!(other.read(0x1004, AccessSize::Word), Some(0xAABB_CCDD));
            assert_eq!(other.read(0x5000, AccessSize::Byte), Some(7));
            assert_eq!(other.read(0x3000, AccessSize::Byte), Some(0), "cleared");
            assert!(Memory::ram(0x1000).restore(&image).is_err());
        }
    }

    #[test]
    fn clearing_zeroes_both_kinds() {
        for mut ram in [Memory::sparse_ram(2 * CHUNK_LEN), Memory::ram(0x2000)] {
            assert!(ram.write(0x1008, AccessSize::Double, u64::MAX));
            ram.clear();
            assert_eq!(ram.read(0x1008, AccessSize::Double), Some(0));
            assert!(ram.image().pages.is_empty());
        }
    }

    #[test]
    fn sparse_ram_bounds_are_enforced() {
        let mut ram = Memory::sparse_ram(CHUNK_LEN + 8);
        assert_eq!(ram.read(CHUNK_LEN as u64 + 4, AccessSize::Double), None);
        assert!(!ram.write(CHUNK_LEN as u64 + 8, AccessSize::Byte, 1));
        assert_eq!(ram.read_bytes(CHUNK_LEN as u64, 9), None);
    }
}

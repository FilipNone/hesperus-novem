// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use crate::bus::AccessSize;

const CHUNK_SHIFT: u32 = 20;
const CHUNK_LEN: usize = 1 << CHUNK_SHIFT;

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

    pub fn read(&self, offset: u64, size: AccessSize) -> Option<u64> {
        let span = self.span(offset, size.bytes())?;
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
        let Some(span) = self.span(offset, size.bytes()) else {
            return false;
        };
        let bytes = value.to_le_bytes();
        for (i, at) in span.enumerate() {
            *self.byte_mut(at) = bytes[i];
        }
        true
    }

    /// Copies bytes in even if the memory is read-only. Used for loading dumps.
    pub fn load(&mut self, offset: u64, bytes: &[u8]) -> bool {
        let Some(span) = self.span(offset, bytes.len()) else {
            return false;
        };
        for (at, byte) in span.zip(bytes) {
            *self.byte_mut(at) = *byte;
        }
        true
    }

    /// Copies a range out. Useful for dumps and for tests.
    pub fn read_bytes(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let span = self.span(offset, len)?;
        Some(span.map(|at| self.byte(at)).collect())
    }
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
    fn sparse_ram_bounds_are_enforced() {
        let mut ram = Memory::sparse_ram(CHUNK_LEN + 8);
        assert_eq!(ram.read(CHUNK_LEN as u64 + 4, AccessSize::Double), None);
        assert!(!ram.write(CHUNK_LEN as u64 + 8, AccessSize::Byte, 1));
        assert_eq!(ram.read_bytes(CHUNK_LEN as u64, 9), None);
    }
}

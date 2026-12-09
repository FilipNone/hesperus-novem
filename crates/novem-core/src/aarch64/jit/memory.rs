// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Code memory that packs blocks back to back.
//!
//! Cranelift's own providers start a new page for every finalize, and the
//! translator finalizes every block on its own, so each block would sit on
//! a page of its own and every jump between blocks would cost an
//! instruction TLB miss. Here each kind of memory is one reserved range
//! filled from the front. Pages being written are made writable and not
//! executable, then flipped back on finalize, so no page is ever both.
//! Nothing runs while a block is being written: every core and its
//! translator live on one thread.

use std::io;

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider};
use cranelift_module::{ModuleError, ModuleResult};
use region::Protection;

fn allocation_error(error: impl std::fmt::Display) -> ModuleError {
    ModuleError::Allocation {
        err: io::Error::other(error.to_string()),
    }
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// One reserved range and the pages of it being written.
struct Range {
    allocation: Option<region::Allocation>,
    base: *mut u8,
    size: usize,
    used: usize,
    /// Page-aligned span made writable since the last finalize.
    open: Option<(usize, usize)>,
    target: Protection,
}

impl Range {
    fn new(size: usize, target: Protection) -> io::Result<Self> {
        let size = align_up(size, region::page::size());
        let mut allocation = region::alloc(size, Protection::NONE).map_err(io::Error::other)?;
        let base = allocation.as_mut_ptr::<u8>();
        Ok(Self {
            allocation: Some(allocation),
            base,
            size,
            used: 0,
            open: None,
            target,
        })
    }

    fn allocate(&mut self, size: usize, align: usize) -> io::Result<*mut u8> {
        if self.allocation.is_none() {
            return Err(io::Error::other("code memory was freed"));
        }
        let page = region::page::size();
        let start = align_up(self.used, align.max(1));
        let end = start
            .checked_add(size)
            .filter(|&end| end <= self.size)
            .ok_or_else(|| io::Error::other("code memory is full"))?;
        let first = start & !(page - 1);
        let last = align_up(end.max(start + 1), page);
        let (from, to) = match self.open {
            Some((from, to)) if first >= from => (to.max(first), last.max(to)),
            _ => (first, last),
        };
        if to > from {
            // SAFETY: inside the reservation, which this range owns.
            unsafe {
                region::protect(self.base.add(from), to - from, Protection::READ_WRITE)
                    .map_err(io::Error::other)?;
            }
        }
        self.open = Some(match self.open {
            Some((open_from, open_to)) if first >= open_from => (open_from, open_to.max(last)),
            _ => (first, last),
        });
        self.used = end;
        // SAFETY: `start` is inside the reservation.
        Ok(unsafe { self.base.add(start) })
    }

    fn finalize(&mut self) -> io::Result<()> {
        let Some((from, to)) = self.open.take() else {
            return Ok(());
        };
        // SAFETY: the span was handed out from this reservation.
        let start = unsafe { self.base.add(from) };
        if self.target == Protection::READ_EXECUTE {
            // SAFETY: as above; the span holds code just written.
            unsafe {
                wasmtime_internal_jit_icache_coherence::clear_cache(start.cast(), to - from)
                    .map_err(io::Error::other)?;
            }
        }
        // SAFETY: as above.
        unsafe {
            region::protect(start, to - from, self.target).map_err(io::Error::other)?;
        }
        Ok(())
    }
}

pub(super) struct PackedMemory {
    code: Range,
    writable: Range,
    read_only: Range,
}

// SAFETY: the ranges are owned here and only touched by the thread that
// owns the translator.
unsafe impl Send for PackedMemory {}

impl PackedMemory {
    pub(super) fn new(code_bytes: usize) -> io::Result<Self> {
        Ok(Self {
            code: Range::new(code_bytes, Protection::READ_EXECUTE)?,
            writable: Range::new(1 << 20, Protection::READ_WRITE)?,
            read_only: Range::new(1 << 20, Protection::READ)?,
        })
    }
}

impl JITMemoryProvider for PackedMemory {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        let align = usize::try_from(align).map_err(io::Error::other)?;
        match kind {
            JITMemoryKind::Executable => self.code.allocate(size, align),
            JITMemoryKind::Writable => self.writable.allocate(size, align),
            JITMemoryKind::ReadOnly => self.read_only.allocate(size, align),
        }
    }

    unsafe fn free_memory(&mut self) {
        for range in [&mut self.code, &mut self.writable, &mut self.read_only] {
            range.allocation = None;
            range.open = None;
        }
    }

    fn finalize(&mut self, _branch_protection: BranchProtection) -> ModuleResult<()> {
        self.read_only.finalize().map_err(allocation_error)?;
        self.writable.open = None;
        self.code.finalize().map_err(allocation_error)?;
        wasmtime_internal_jit_icache_coherence::pipeline_flush_mt().map_err(allocation_error)?;
        Ok(())
    }
}

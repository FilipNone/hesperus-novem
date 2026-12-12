// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Host pointers for recently used guest pages, so loads, stores and
//! instruction fetches to RAM skip translation and the bus.
//!
//! An entry is filled only after a full translation at the same exception
//! level allowed that kind of access, and the whole map is dropped when the
//! TLB generation or the bus generation moves. Faults, devices and
//! page-crossing accesses all take the slow path.

use crate::bus::Bus;

const PAGES: usize = 1024;

/// The table layout translated code reads directly. Entry `n` covers pages
/// with `(vaddr >> 12) % PAGES == n` and is `1 << ENTRY_SHIFT` bytes long:
/// three tags (read, write, execute), then the addend. A tag is the page's
/// virtual address with the exception level in bits 4 and 5. Translated
/// code probes with the page of an access's last byte, so one that crosses
/// a page never matches. The host
/// address is the virtual address plus the addend; all three kinds of
/// access to a page share it, so an entry only ever holds one page.
pub(crate) const TABLE_PAGES: u64 = PAGES as u64;
pub(crate) const ENTRY_SHIFT: i64 = 5;
pub(crate) const TAG_OFFSET: [i32; 3] = [0, 8, 16];
pub(crate) const ADDEND_OFFSET: i32 = 24;
pub(crate) const TAG_EL_SHIFT: i64 = 4;
/// Never matches a probe: bit 3 is set.
const EMPTY: u64 = u64::MAX;

#[derive(Clone, Copy)]
#[repr(C, align(32))]
struct Page {
    tags: [u64; 3],
    addend: usize,
}

const BLANK: Page = Page {
    tags: [EMPTY; 3],
    addend: 0,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read = 0,
    Write = 1,
    Exec = 2,
}

pub(crate) struct FastMap {
    pages: Box<[Page]>,
    tlb_generation: u64,
    bus_generation: u64,
}

// SAFETY: the addresses point into the bus's RAM and are only used while
// the bus generation they were taken under is current, by the thread that
// holds the bus mutably.
unsafe impl Send for FastMap {}

impl std::fmt::Debug for FastMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastMap").finish_non_exhaustive()
    }
}

#[inline(always)]
fn tag(vaddr: u64, el: u8) -> u64 {
    (vaddr & !0xFFF) | (u64::from(el) << TAG_EL_SHIFT)
}

#[inline(always)]
fn slot(vaddr: u64) -> usize {
    (vaddr >> 12) as usize & (PAGES - 1)
}

impl FastMap {
    pub(crate) fn new() -> Self {
        Self {
            pages: vec![BLANK; PAGES].into_boxed_slice(),
            tlb_generation: u64::MAX,
            bus_generation: 0,
        }
    }

    /// The entry table, for translated code. Valid while this map lives.
    pub(crate) fn table(&mut self) -> *mut u8 {
        self.pages.as_mut_ptr().cast()
    }

    #[inline(always)]
    pub(crate) fn sync(&mut self, tlb_generation: u64, bus: &Bus) {
        let bus_generation = bus.generation();
        if self.tlb_generation != tlb_generation || self.bus_generation != bus_generation {
            self.pages.fill(BLANK);
            self.tlb_generation = tlb_generation;
            self.bus_generation = bus_generation;
        }
    }

    /// The host address of `vaddr` if its page is cached for `kind`.
    #[inline(always)]
    fn lookup(
        &mut self,
        tlb_generation: u64,
        bus: &Bus,
        vaddr: u64,
        el: u8,
        kind: Kind,
    ) -> Option<*mut u8> {
        self.sync(tlb_generation, bus);
        let page = &self.pages[slot(vaddr)];
        let kind = kind as usize;
        if page.tags[kind] != tag(vaddr, el) {
            return None;
        }
        let address = page.addend.wrapping_add(vaddr as usize);
        Some(std::ptr::with_exposed_provenance_mut(address))
    }

    /// Caches the page behind a translation that just succeeded.
    fn fill(
        &mut self,
        bus: &mut Bus,
        vaddr: u64,
        el: u8,
        kind: Kind,
        paddr: u64,
    ) -> Option<*mut u8> {
        let base = bus.host_page(paddr & !0xFFF, kind == Kind::Write)?;
        let page = &mut self.pages[slot(vaddr)];
        let wanted = tag(vaddr, el);
        // Another page's tags would read through this page's addend.
        for tag in &mut page.tags {
            if *tag != wanted {
                *tag = EMPTY;
            }
        }
        page.tags[kind as usize] = wanted;
        page.addend = base
            .expose_provenance()
            .wrapping_sub((vaddr & !0xFFF) as usize);
        // SAFETY: the offset is below the page size.
        Some(unsafe { base.add((vaddr & 0xFFF) as usize) })
    }
}

impl FastMap {
    /// Reads `len` (1, 2, 4 or 8) bytes at `vaddr` if its page is cached.
    #[inline(always)]
    pub(crate) fn read(
        &mut self,
        tlb_generation: u64,
        bus: &Bus,
        vaddr: u64,
        el: u8,
        kind: Kind,
        len: usize,
    ) -> Option<u64> {
        if !fits(vaddr, len) {
            return None;
        }
        let ptr = self.lookup(tlb_generation, bus, vaddr, el, kind)?;
        // SAFETY: the page is live for this bus generation and the access
        // stays inside it.
        Some(unsafe { load(ptr, len) })
    }

    /// Writes `len` bytes at `vaddr` if its page is cached for writing.
    #[inline(always)]
    pub(crate) fn write(
        &mut self,
        tlb_generation: u64,
        bus: &Bus,
        vaddr: u64,
        el: u8,
        len: usize,
        value: u64,
    ) -> bool {
        if !fits(vaddr, len) {
            return false;
        }
        let Some(ptr) = self.lookup(tlb_generation, bus, vaddr, el, Kind::Write) else {
            return false;
        };
        // SAFETY: as in `read`, and the page is writable RAM.
        unsafe { store(ptr, len, value) };
        true
    }

    /// Caches the page behind a translation that just succeeded, then
    /// reads through it. `None` if the page isn't RAM or ROM.
    pub(crate) fn fill_read(
        &mut self,
        bus: &mut Bus,
        vaddr: u64,
        el: u8,
        kind: Kind,
        paddr: u64,
        len: usize,
    ) -> Option<u64> {
        if !fits(vaddr, len) {
            return None;
        }
        let ptr = self.fill(bus, vaddr, el, kind, paddr)?;
        // SAFETY: just handed out by the bus for this page.
        Some(unsafe { load(ptr, len) })
    }

    /// Caches a writable page and stores through it. False if the page
    /// isn't writable RAM.
    pub(crate) fn fill_write(
        &mut self,
        bus: &mut Bus,
        vaddr: u64,
        el: u8,
        paddr: u64,
        len: usize,
        value: u64,
    ) -> bool {
        if !fits(vaddr, len) {
            return false;
        }
        let Some(ptr) = self.fill(bus, vaddr, el, Kind::Write, paddr) else {
            return false;
        };
        // SAFETY: as in `fill_read`.
        unsafe { store(ptr, len, value) };
        true
    }
}

impl FastMap {
    /// The host address of the instruction at `vaddr`, as a number that
    /// tells copies of the same code apart, if its page is cached.
    #[inline(always)]
    pub(crate) fn exec_identity(
        &mut self,
        tlb_generation: u64,
        bus: &Bus,
        vaddr: u64,
        el: u8,
    ) -> Option<usize> {
        self.lookup(tlb_generation, bus, vaddr, el, Kind::Exec)
            .map(|ptr| ptr as usize)
    }

    /// Copies instruction words from `vaddr` up to the end of its page into
    /// `out`, if the page is cached for execution. Returns how many.
    pub(crate) fn copy_code(
        &mut self,
        tlb_generation: u64,
        bus: &Bus,
        vaddr: u64,
        el: u8,
        out: &mut [u32],
    ) -> usize {
        if vaddr & 3 != 0 {
            return 0;
        }
        let Some(ptr) = self.lookup(tlb_generation, bus, vaddr, el, Kind::Exec) else {
            return 0;
        };
        let left = ((0x1000 - (vaddr & 0xFFF)) / 4) as usize;
        let count = left.min(out.len());
        for (index, word) in out.iter_mut().take(count).enumerate() {
            // SAFETY: the page is live and `index` stays inside it.
            *word = unsafe { load(ptr.add(index * 4), 4) } as u32;
        }
        count
    }
}

#[inline(always)]
fn fits(vaddr: u64, len: usize) -> bool {
    (vaddr & 0xFFF) as usize + len <= 0x1000
}

/// Little-endian load of 1, 2, 4 or 8 bytes.
///
/// # Safety
/// `ptr` must be valid for `len` bytes.
#[inline(always)]
unsafe fn load(ptr: *const u8, len: usize) -> u64 {
    // SAFETY: the caller guarantees `len` readable bytes.
    unsafe {
        match len {
            1 => u64::from(*ptr),
            2 => u64::from(u16::from_le(ptr.cast::<u16>().read_unaligned())),
            4 => u64::from(u32::from_le(ptr.cast::<u32>().read_unaligned())),
            _ => u64::from_le(ptr.cast::<u64>().read_unaligned()),
        }
    }
}

/// Little-endian store of 1, 2, 4 or 8 bytes.
///
/// # Safety
/// `ptr` must be valid for `len` bytes.
#[inline(always)]
unsafe fn store(ptr: *mut u8, len: usize, value: u64) {
    // SAFETY: the caller guarantees `len` writable bytes.
    unsafe {
        match len {
            1 => *ptr = value as u8,
            2 => ptr.cast::<u16>().write_unaligned((value as u16).to_le()),
            4 => ptr.cast::<u32>().write_unaligned((value as u32).to_le()),
            _ => ptr.cast::<u64>().write_unaligned(value.to_le()),
        }
    }
}

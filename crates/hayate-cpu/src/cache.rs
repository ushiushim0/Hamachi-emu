//! The code cache: one memfd mapped twice, a read-execute view that translated code runs from and a
//! read-write view the translator writes through. No mprotect ever: writing a trace or patching a
//! chained branch costs a store and the cache maintenance below (W^X without the switch cost).
//!
//! Allocation is a bump pointer; when the cache fills, the dispatcher drops every translation
//! (`reset`) and starts over, which keeps chaining and site bookkeeping trivially consistent.

#[cfg(unix)]
use std::io;

/// Make `len` bytes just written through `rw` visible to instruction fetch at `rx`.
///
/// Follows CTR_EL0: with IDC set the data cache needs no clean to the point of unification, with
/// DIC set the instruction cache needs no invalidation (Oryon and recent Cortex cores set both,
/// making this a DSB and an ISB). Cleans go through the written alias, invalidations through the
/// executed one.
#[cfg(target_arch = "aarch64")]
pub unsafe fn sync_icache(rw: usize, rx: usize, len: usize) {
    use std::arch::asm;
    let ctr: u64;
    asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
    let idc = (ctr >> 28) & 1 == 1;
    let dic = (ctr >> 29) & 1 == 1;
    if !idc {
        let line = 4usize << ((ctr >> 16) & 0xf);
        let mut a = rw & !(line - 1);
        while a < rw + len {
            asm!("dc cvau, {}", in(reg) a, options(nostack));
            a += line;
        }
    }
    asm!("dsb ish", options(nostack));
    if !dic {
        let line = 4usize << (ctr & 0xf);
        let mut a = rx & !(line - 1);
        while a < rx + len {
            asm!("ic ivau, {}", in(reg) a, options(nostack));
            a += line;
        }
        asm!("dsb ish", options(nostack));
    }
    asm!("isb", options(nostack));
}

#[cfg(not(target_arch = "aarch64"))]
pub unsafe fn sync_icache(_rw: usize, _rx: usize, _len: usize) {}

pub struct CodeCache {
    rx: usize,
    rw: usize,
    size: usize,
    used: usize,
    /// Optional 4 KB runtime island at the cache midpoint (used when `size > 128 MB` so every
    /// trace in `[0, size)` stays within AArch64's `±128 MB` direct-branch range of `rt.*`).
    rt_base: usize,
    rt_used: usize,
    /// Times the cache filled and was reset.
    pub resets: u64,
}

const RT_ISLAND: usize = 4096;

fn rt_island_offset(size: usize) -> usize {
    if size > (128 << 20) {
        (size / 2) & !(RT_ISLAND - 1)
    } else {
        0
    }
}

unsafe impl Send for CodeCache {}

#[cfg(unix)]
impl CodeCache {
    pub fn new(size: usize) -> io::Result<Self> {
        unsafe {
            let fd = libc::memfd_create(c"hayate-code".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ftruncate(fd, size as libc::off_t) != 0 {
                let e = io::Error::last_os_error();
                libc::close(fd);
                return Err(e);
            }
            let rx = libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_EXEC, libc::MAP_SHARED, fd, 0);
            let rw = libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
            libc::close(fd);
            if rx == libc::MAP_FAILED || rw == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { rx: rx as usize, rw: rw as usize, size, used: 0, rt_base: rt_island_offset(size), rt_used: 0, resets: 0 })
        }
    }
}

impl CodeCache {
    /// A cache in ordinary memory (one view, not executable): for translating without running,
    /// in tests and tools.
    pub fn in_memory(size: usize) -> Self {
        let mem = Box::leak(vec![0u32; size / 4].into_boxed_slice());
        let a = mem.as_mut_ptr() as usize;
        Self { rx: a, rw: a, size, used: 0, rt_base: rt_island_offset(size), rt_used: 0, resets: 0 }
    }

    /// Where the next allocation will start (its executable address).
    pub fn cursor(&self) -> usize {
        self.rx + self.used
    }

    pub fn free(&self) -> usize {
        self.size - self.used
    }

    pub fn contains(&self, rx: usize) -> bool {
        rx >= self.rx && rx < self.rx + self.size
    }

    /// Ensure the bump cursor does not overlap the midpoint runtime island and has `len` bytes.
    pub fn ensure_room(&mut self, len: usize) -> bool {
        if self.rt_base != 0 && self.used < self.rt_base + RT_ISLAND && self.used + len > self.rt_base {
            self.used = self.rt_base + RT_ISLAND;
        }
        len <= self.free()
    }

    /// Push a runtime helper: into the midpoint island when `size > 128 MB`, else at `cursor`.
    pub fn push_rt(&mut self, words: &[u32]) -> Option<usize> {
        if self.rt_base == 0 {
            return self.push(words);
        }
        let len = words.len() * 4;
        if self.rt_used + len > RT_ISLAND {
            return None;
        }
        let at = self.rt_base + self.rt_used;
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr(), (self.rw + at) as *mut u32, words.len());
            sync_icache(self.rw + at, self.rx + at, len);
        }
        self.rt_used += (len + 15) & !15;
        Some(self.rx + at)
    }

    /// Copy `words` in at the cursor and return their executable address; `None` when full.
    pub fn push(&mut self, words: &[u32]) -> Option<usize> {
        let len = words.len() * 4;
        if !self.ensure_room(len) {
            return None;
        }
        let at = self.used;
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr(), (self.rw + at) as *mut u32, words.len());
            sync_icache(self.rw + at, self.rx + at, len);
        }
        self.used += (len + 15) & !15;
        Some(self.rx + at)
    }

    /// Skip ahead so that byte `offset` of the next allocation lands on an `align`-byte boundary
    /// (a power of two, multiple of 16); false (nothing skipped) if that leaves no room for `len`.
    pub fn align_next(&mut self, align: usize, offset: usize, len: usize) -> bool {
        let at = self.rx + self.used + offset;
        let pad = (align - at % align) % align;
        if !self.ensure_room(pad + len) {
            return false;
        }
        let at = self.rx + self.used + offset;
        let pad = (align - at % align) % align;
        if self.used + pad + len > self.size {
            return false;
        }
        self.used += pad;
        true
    }

    /// Read the instruction at executable address `rx`.
    pub fn read(&self, rx: usize) -> u32 {
        debug_assert!(self.contains(rx));
        unsafe { *((rx - self.rx + self.rw) as *const u32) }
    }

    /// Rewrite one instruction (chaining a branch). A single aligned 32-bit store, so a thread
    /// executing the old word sees either the old or the new instruction (the architecture's
    /// concurrent-modification guarantee for B/NOP/BL and the like).
    pub fn patch(&mut self, rx: usize, word: u32) {
        assert!(self.contains(rx) && rx % 4 == 0);
        let rw = rx - self.rx + self.rw;
        unsafe {
            std::ptr::write_volatile(rw as *mut u32, word);
            sync_icache(rw, rx, 4);
        }
    }

    /// Drop everything: the dispatcher has forgotten every translation first.
    pub fn reset(&mut self) {
        self.used = 0;
        self.rt_used = 0;
        self.resets += 1;
    }

    pub fn range(&self) -> (usize, usize) {
        (self.rx, self.rx + self.size)
    }
}

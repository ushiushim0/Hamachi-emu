//! Guest memory seen contiguously: the guest's pages of an object (a buffer, a texture's backing, a
//! surface) lie scattered in guest RAM, and the GPU wants them in one range. pvg_metal.m maps them
//! again with `vm_remap`; here guest RAM is a memfd (devices/vmapple.c, `HV_RAM_FILE=memfd`) and each
//! page's piece of it is mapped again in order, so the guest's writes and the GPU's (through the
//! runtime, which copies where the device cannot import host memory) meet in the same pages.

use crate::lite::Lite;
use hayate_mem::window::EXTERNAL_VMAS;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

pub const PAGE: usize = 0x4000;

unsafe extern "C" {
    static hv_android_ram_fd: i32;
    static hv_android_ram_base: *mut u8;
    static hv_android_ram_size: u64;
}

/// Guest RAM as a file, if it is one.
pub fn ram() -> Option<(i32, *mut u8, u64)> {
    let (fd, base, size) = unsafe { (hv_android_ram_fd, hv_android_ram_base, hv_android_ram_size) };
    (fd >= 0 && !base.is_null()).then_some((fd, base, size))
}

/// Pages mapped once more, contiguously; unmapped when dropped.
pub struct Mapping {
    pub base: NonNull<u8>,
    pub len: usize,
    /// The host VMAs it takes (counted in `hayate_mem::window::EXTERNAL_VMAS`).
    vmas: usize,
    /// Gathered (non-empty): the guest's pages, which `base` does not alias. A view of scattered
    /// pages costs a VMA per run of them (a 4K surface ~2000), and the kernel allows 65530 per
    /// process: such an object's GPU copy is filled from and written back to the pages themselves
    /// (`objects::copy_in`/`copy_out`), and `base` is only a snapshot for debugging ([`Mapping::snapshot`]).
    pub pages: Vec<Option<*mut u8>>,
}

/// Objects whose view would take more VMAs than this are gathered instead of mapped.
const GATHER_OVER_VMAS: usize = 16;

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
        EXTERNAL_VMAS.fetch_sub(self.vmas, Ordering::Relaxed);
    }
}

/// `mmap`, retried while the kernel is out of VMAs (ENOMEM): the vCPU's windows shrink to make
/// room for [`EXTERNAL_VMAS`] at their next fill, within milliseconds of a running guest.
fn mmap_retrying(at: *mut libc::c_void, len: usize, prot: i32, flags: i32, fd: i32, off: libc::off_t) -> *mut libc::c_void {
    for _ in 0..200 {
        let p = unsafe { libc::mmap(at, len, prot, flags, fd, off) };
        if p != libc::MAP_FAILED || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM) {
            return p;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    libc::MAP_FAILED
}

impl Mapping {
    /// Maps each page (a host pointer into guest RAM, or `None` for a hole, left zero) in order.
    pub fn of_pages(pages: &[Option<*mut u8>]) -> Option<Mapping> {
        let (fd, ram, size) = ram()?;
        let len = pages.len().max(1) * PAGE;
        let offset_of = |p: Option<*mut u8>| {
            let p = p? as usize;
            let r = ram as usize;
            (p >= r && p + PAGE <= r + size as usize).then_some(p - r)
        };
        // One VMA per run of consecutive guest pages and per stretch of holes between them: told to
        // the windows before mapping, so they make room first.
        let mut vmas = 0;
        let mut prev: Option<Option<usize>> = None;
        for &p in pages {
            let o = offset_of(p);
            let joins = match (prev, o) {
                (Some(Some(q)), Some(o)) => o == q + PAGE,
                (Some(None), None) => true,
                _ => false,
            };
            if !joins {
                vmas += 1;
            }
            prev = Some(o);
        }
        let vmas = vmas.max(1);
        if vmas > GATHER_OVER_VMAS {
            // One reservation that nothing touches until a debug snapshot: no RAM, one VMA.
            let base = mmap_retrying(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0);
            if base == libc::MAP_FAILED {
                return None;
            }
            EXTERNAL_VMAS.fetch_add(1, Ordering::Relaxed);
            let pages = pages.iter().map(|&p| offset_of(p).map(|o| unsafe { ram.add(o) })).collect();
            return Some(Mapping { base: NonNull::new(base.cast::<u8>())?, len, vmas: 1, pages });
        }
        EXTERNAL_VMAS.fetch_add(vmas, Ordering::Relaxed);
        let base = mmap_retrying(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
        if base == libc::MAP_FAILED {
            EXTERNAL_VMAS.fetch_sub(vmas, Ordering::Relaxed);
            return None;
        }
        let base = base.cast::<u8>();
        let mut i = 0;
        while i < pages.len() {
            let Some(first) = offset_of(pages[i]) else {
                i += 1;
                continue;
            };
            let mut run = 1;
            while i + run < pages.len() && offset_of(pages[i + run]) == Some(first + run * PAGE) {
                run += 1;
            }
            let to = unsafe { base.add(i * PAGE) };
            let got = mmap_retrying(to.cast(), run * PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, fd, first as libc::off_t);
            if got == libc::MAP_FAILED {
                unsafe { libc::munmap(base.cast(), len) };
                EXTERNAL_VMAS.fetch_sub(vmas, Ordering::Relaxed);
                return None;
            }
            i += run;
        }
        Some(Mapping { base: NonNull::new(base)?, len, vmas, pages: Vec::new() })
    }

    /// A task's pages from `vpage` on (`hv_pvg_lite_task_pages`), and the page numbers it found.
    pub fn of_task(lite: &Lite, task: u32, vpage: u64, length: u64) -> Option<(Mapping, Vec<u32>)> {
        let n = length.div_ceil(PAGE as u64) as usize;
        let numbers = lite.task_pages(task, vpage, n);
        let ptrs: Vec<Option<*mut u8>> = numbers.iter().map(|&pg| if pg == 0 { None } else { lite.page(pg) }).collect();
        Some((Mapping::of_pages(&ptrs)?, numbers))
    }

    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    /// Writes `bytes` at `off` into the guest's pages (through the view, or page by page when
    /// gathered: then into the snapshot too, for its debugging readers).
    pub fn write(&self, off: usize, bytes: &[u8]) {
        if off + bytes.len() > self.len {
            return;
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.as_ptr().add(off), bytes.len()) };
        let mut done = 0;
        while done < bytes.len() && self.gathered() {
            let at = off + done;
            let (page, within) = (at / PAGE, at % PAGE);
            let k = (PAGE - within).min(bytes.len() - done);
            if let Some(Some(p)) = self.pages.get(page) {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(done), p.add(within), k) };
            }
            done += k;
        }
    }

    /// Whether the object's pages are gathered rather than mapped (see `pages`).
    pub fn gathered(&self) -> bool {
        !self.pages.is_empty()
    }

    /// For debugging readers of `base`: a gathered object's pages copied into it now (a mapped
    /// one is the pages already).
    pub fn snapshot(&self) -> *mut u8 {
        for (i, p) in self.pages.iter().enumerate() {
            let to = unsafe { self.base.as_ptr().add(i * PAGE) };
            match p {
                Some(p) => unsafe { std::ptr::copy_nonoverlapping(*p, to, PAGE) },
                None => unsafe { std::ptr::write_bytes(to, 0, PAGE) },
            }
        }
        self.base.as_ptr()
    }
}

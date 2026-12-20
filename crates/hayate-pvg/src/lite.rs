//! The C side: devices/pvg_lite.c's accessors (pvg_lite.h) that the replayer calls, as pvg_metal.m does.

use std::ffi::c_void;

/// `HvPvgLite *`, opaque.
#[repr(C)]
pub struct HvPvgLite {
    _private: [u8; 0],
}

unsafe extern "C" {
    pub fn hv_pvg_lite_task_read(p: *mut HvPvgLite, task: u32, offset: u64, to: *mut c_void, length: u32) -> i32;
    pub fn hv_pvg_lite_task_page(p: *mut HvPvgLite, task: u32, offset: u64) -> u32;
    pub fn hv_pvg_lite_task_pages(p: *mut HvPvgLite, task: u32, first: u64, n: u64, out: *mut u32);
    pub fn hv_pvg_lite_page(p: *mut HvPvgLite, guest_page: u32) -> *mut u8;
    pub fn hv_pvg_lite_phys(p: *mut HvPvgLite, pa: u64, length: u64) -> *mut c_void;
    pub fn hv_pvg_lite_task_objects(p: *mut HvPvgLite, task: u32) -> u64;
    pub fn hv_pvg_lite_surface(p: *mut HvPvgLite, mapping: u32) -> *const u8;
    pub fn hv_pvg_lite_display_page(p: *mut HvPvgLite) -> *mut u8;
    pub fn hv_pvg_lite_command(p: *mut HvPvgLite, command: *const u32, length: u32);
    pub fn hv_pvg_lite_complete(p: *mut HvPvgLite, channel: u32, stamp: u32);
}

/// The device, handed between threads. pvg_lite's accessors read guest memory and are called from
/// pvg_metal.m's worker queue and completion handlers alike.
#[derive(Clone, Copy)]
pub struct Lite(pub *mut HvPvgLite);
unsafe impl Send for Lite {}
unsafe impl Sync for Lite {}

impl Lite {
    /// `length` bytes at a task's offset, or `None` where a page of them is not mapped.
    pub fn task_read(&self, task: u32, offset: u64, length: usize) -> Option<Vec<u8>> {
        let mut v = vec![0u8; length];
        let r = unsafe { hv_pvg_lite_task_read(self.0, task, offset, v.as_mut_ptr().cast(), length as u32) };
        (r == 0).then_some(v)
    }

    pub fn task_read_into(&self, task: u32, offset: u64, to: &mut [u8]) -> bool {
        unsafe { hv_pvg_lite_task_read(self.0, task, offset, to.as_mut_ptr().cast(), to.len() as u32) == 0 }
    }

    /// Writes `bytes` at a task's offset; false (and nothing written past there) where a page is not mapped.
    pub fn task_write(&self, task: u32, offset: u64, bytes: &[u8]) -> bool {
        const PAGE: u64 = 1 << 14;
        let mut done = 0;
        while done < bytes.len() {
            let at = offset + done as u64;
            let inside = (at % PAGE) as usize;
            let n = (PAGE as usize - inside).min(bytes.len() - done);
            let page = unsafe { hv_pvg_lite_task_page(self.0, task, at) };
            let Some(to) = (page != 0).then(|| self.page(page)).flatten() else { return false };
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(done), to.add(inside), n) };
            done += n;
        }
        true
    }

    pub fn task_objects(&self, task: u32) -> u64 {
        unsafe { hv_pvg_lite_task_objects(self.0, task) }
    }

    /// The guest page numbers of `n` task pages from `first` on, 0 where unmapped.
    pub fn task_pages(&self, task: u32, first: u64, n: usize) -> Vec<u32> {
        let mut out = vec![0u32; n];
        unsafe { hv_pvg_lite_task_pages(self.0, task, first, n as u64, out.as_mut_ptr()) };
        out
    }

    pub fn task_pages_into(&self, task: u32, first: u64, n: usize, out: &mut Vec<u32>) {
        out.resize(n, 0);
        if n > 0 {
            unsafe { hv_pvg_lite_task_pages(self.0, task, first, n as u64, out.as_mut_ptr()) };
        }
    }

    /// A guest page (16 KB) in host memory.
    pub fn page(&self, guest_page: u32) -> Option<*mut u8> {
        let p = unsafe { hv_pvg_lite_page(self.0, guest_page) };
        (!p.is_null()).then_some(p)
    }

    /// Guest physical memory in host memory.
    pub fn phys(&self, pa: u64, length: u64) -> Option<*mut u8> {
        let p = unsafe { hv_pvg_lite_phys(self.0, pa, length) };
        (!p.is_null()).then_some(p.cast())
    }

    /// A surface's descriptor (1 KB), or `None`.
    pub fn surface(&self, mapping: u32) -> Option<&'static [u8]> {
        let p = unsafe { hv_pvg_lite_surface(self.0, mapping) };
        (!p.is_null()).then(|| unsafe { std::slice::from_raw_parts(p, 0x400) })
    }

    /// Where the guest has its pointer, in display pixels (the display page's word at 0xe00), if it has one.
    pub fn pointer(&self) -> Option<(i32, i32)> {
        let page = unsafe { hv_pvg_lite_display_page(self.0) };
        if page.is_null() {
            return None;
        }
        let at = unsafe { std::ptr::read_volatile(page.add(0xe00) as *const u32) };
        (at != 0xffff_ffff).then_some(((at & 0xffff) as i32, (at >> 16) as i32))
    }

    /// The display page's own "pointer shown" byte (0xe04), which the guest sets as well as, or instead
    /// of, op 5 (pvg_metal.m shows the pointer when either says so).
    pub fn pointer_flag(&self) -> bool {
        let page = unsafe { hv_pvg_lite_display_page(self.0) };
        !page.is_null() && unsafe { std::ptr::read_volatile(page.add(0xe04)) } != 0
    }

    pub fn command(&self, words: &[u32]) {
        unsafe { hv_pvg_lite_command(self.0, words.as_ptr(), (words.len() * 4) as u32) }
    }

    pub fn complete(&self, channel: u32, stamp: u32) {
        unsafe { hv_pvg_lite_complete(self.0, channel, stamp) }
    }
}

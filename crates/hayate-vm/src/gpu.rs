//! The Mac's paravirtual GPU through reims-vgpu: a port of Henge's devices/pvg_reims.c, the shim
//! over the library's C ABI (reims_vgpu_qemu_abi.h, version 29) that QEMU's
//! hw/display/reims-vgpu-mmio.c also is.
//!
//! - The two register windows (gfx and the IOSurface mapper) forward to the library, each access
//!   and the work it hands over under one lock (QEMU's big lock): the library drains inside the
//!   doorbell write on the vCPU, as on QEMU's arm64 path.
//! - HostOps: guest-physical reads and writes, the RAM span (the memfd `VmRam` made), packed views
//!   of guest pages (the memfd mapped page by page into one reservation), guest kernel-VA reads and
//!   the publishing vCPU's X registers (the IOSurface mapper's handoff).
//! - Actions: interrupt pulses to the GIC; scanouts copied into a frame that a `FrameSink` shows
//!   (the app's ANativeWindow, or a file for the command line).
//! - A worker runs the drains the library schedules and refreshes the display at 60 Hz.
//!
//! libreims_vgpu.so is loaded at run time; without it the board has no GPU.

use crate::ram::{VmRam, RAM_PA};
use hayate_board::gic::Gic;
use hayate_board::Mmio;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

const ABI_VERSION: u32 = 29;
const PAGE: u64 = 16384;
const PAGE_SHIFT: u32 = 14;
const OK: c_int = 0;
const EMPTY: c_int = 4;
const MAX_DIM: u32 = 8192;
const ACTION_IRQ_GFX: u32 = 1;
const ACTION_IRQ_IOSFC: u32 = 2;
const ACTION_SCANOUT: u32 = 3;
const FEED_FIRMWARE: u32 = 0;
const FEED_EARLY: u32 = 1;
const MAP_FAIL_RESERVATION: u32 = 1;
const MAP_FAIL_ALIAS: u32 = 2;
const MAP_FAIL_INVALID: u32 = 3;
const RAM_ERR_NO_RAM: c_int = -2;

#[repr(C)]
struct RamRegion {
    gpa_base: u64,
    host_va: u64,
    len: u64,
}

#[repr(C)]
struct MapFailure {
    stage: u32,
    host_errno: i32,
    page_index: u64,
}

type Ctx = *mut c_void;

#[repr(C)]
struct HostOps {
    abi_version: u32,
    struct_size: u32,
    ctx: Ctx,
    read_gpa: Option<unsafe extern "C" fn(Ctx, u64, *mut u8, usize) -> c_int>,
    write_gpa: Option<unsafe extern "C" fn(Ctx, u64, *const u8, usize) -> c_int>,
    mono_ns: Option<unsafe extern "C" fn(Ctx) -> u64>,
    schedule_bh: Option<unsafe extern "C" fn(Ctx)>,
    read_kva: Option<unsafe extern "C" fn(Ctx, u64, *mut u8, usize) -> c_int>,
    read_xreg: Option<unsafe extern "C" fn(Ctx, u32, *mut u64) -> c_int>,
    map_pages: Option<unsafe extern "C" fn(Ctx, *const u64, usize, *mut *mut c_void, *mut MapFailure) -> c_int>,
    unmap_pages: Option<unsafe extern "C" fn(Ctx, *mut c_void, usize)>,
    is_ram_gpa: Option<unsafe extern "C" fn(Ctx, u64) -> c_int>,
    guest_ram_regions: Option<unsafe extern "C" fn(Ctx, *mut RamRegion, usize) -> c_int>,
    notify_actions: Option<unsafe extern "C" fn(Ctx)>,
    map_pages_stable: c_int,
    track_guest_writes: Option<unsafe extern "C" fn(Ctx, *const u64, usize, usize) -> u64>,
    untrack_guest_writes: Option<unsafe extern "C" fn(Ctx, u64)>,
    guest_write_gen: Option<unsafe extern "C" fn(Ctx, u64) -> u64>,
    guest_written_pages: Option<unsafe extern "C" fn(Ctx, u64, u64, *mut u64, usize) -> i64>,
    page_alias_census: Option<unsafe extern "C" fn(Ctx, *mut c_void) -> c_int>,
    harvests_settled: Option<unsafe extern "C" fn(Ctx) -> c_int>,
    irq_pulse: Option<unsafe extern "C" fn(Ctx, u32) -> c_int>,
    note_work_scope: Option<unsafe extern "C" fn(Ctx, u32)>,
    thread_attach: Option<unsafe extern "C" fn(Ctx)>,
    thread_detach: Option<unsafe extern "C" fn(Ctx)>,
    note_ring_tail: Option<unsafe extern "C" fn(Ctx, u32, u32)>,
    guest_write_sync_many: Option<unsafe extern "C" fn(Ctx, *const u64, usize)>,
    guest_write_sync_ahead: Option<unsafe extern "C" fn(Ctx, *const u64, usize)>,
    guest_write_rebase: Option<unsafe extern "C" fn(Ctx, u64, *const u64, usize)>,
    guest_fence_close: Option<unsafe extern "C" fn(Ctx, *const u64, usize, usize) -> u64>,
    guest_fence_open: Option<unsafe extern "C" fn(Ctx, u64)>,
}

#[repr(C)]
#[derive(Default)]
struct HostAction {
    kind: u32,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
}

#[repr(C)]
struct CreateInfo {
    abi_version: u32,
    struct_size: u32,
    host_ops: *const HostOps,
    guest_page_shift: u32,
}

#[repr(C)]
#[derive(Default)]
struct DeviceOut {
    abi_version: u32,
    struct_size: u32,
    handle: u64,
}

/// The library's entry points.
struct Lib {
    abi_version: unsafe extern "C" fn() -> u32,
    backend_name: unsafe extern "C" fn(*mut c_char, usize) -> c_int,
    device_create: unsafe extern "C" fn(*const CreateInfo, *mut DeviceOut) -> c_int,
    gfx_read: unsafe extern "C" fn(u64, u64, u32, *mut u64) -> c_int,
    gfx_write: unsafe extern "C" fn(u64, u64, u64, u32) -> c_int,
    iosfc_read: unsafe extern "C" fn(u64, u64, u32, *mut u64) -> c_int,
    iosfc_write: unsafe extern "C" fn(u64, u64, u64, u32) -> c_int,
    device_drain: unsafe extern "C" fn(u64) -> c_int,
    device_poll: unsafe extern "C" fn(u64) -> c_int,
    pop_action: unsafe extern "C" fn(u64, *mut HostAction) -> c_int,
    console_feed: unsafe extern "C" fn(u64, *mut u32, *mut u32, *mut u32, *mut u32, *mut u32) -> c_int,
    scanout_may_paint: unsafe extern "C" fn(u64, u32, *mut u32) -> c_int,
    scanout_copy: unsafe extern "C" fn(u64, u32, *mut u8, u32, u32, u32, u32) -> c_int,
    efi_console_copy: unsafe extern "C" fn(u64, *mut u8, u32, u32, u32) -> c_int,
}

fn load(path: &str) -> Result<Lib, String> {
    unsafe {
        let p = CString::new(path).unwrap();
        let h = libc::dlopen(p.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if h.is_null() {
            return Err(CStr::from_ptr(libc::dlerror()).to_string_lossy().into_owned());
        }
        let sym = |name: &str| -> Result<*mut c_void, String> {
            let n = CString::new(format!("reims_vgpu_qemu_{name}")).unwrap();
            let s = libc::dlsym(h, n.as_ptr());
            if s.is_null() {
                Err(format!("no reims_vgpu_qemu_{name} in the library"))
            } else {
                Ok(s)
            }
        };
        macro_rules! f {
            ($n:expr) => {
                std::mem::transmute::<*mut c_void, _>(sym($n)?)
            };
        }
        let lib = Lib {
            abi_version: f!("abi_version"),
            backend_name: f!("backend_name"),
            device_create: f!("device_create"),
            gfx_read: f!("gfx_read"),
            gfx_write: f!("gfx_write"),
            iosfc_read: f!("iosfc_read"),
            iosfc_write: f!("iosfc_write"),
            device_drain: f!("device_drain"),
            device_poll: f!("device_poll"),
            pop_action: f!("device_pop_action"),
            console_feed: f!("console_feed"),
            scanout_may_paint: f!("scanout_may_paint"),
            scanout_copy: f!("scanout_copy"),
            efi_console_copy: f!("efi_console_copy"),
        };
        let v = (lib.abi_version)();
        if v != ABI_VERSION {
            return Err(format!("ABI {v}, this shim speaks {ABI_VERSION}"));
        }
        Ok(lib)
    }
}

/// Where finished frames go: BGRA pixels, `width * 4` bytes a row.
pub type FrameSink = Box<dyn FnMut(&[u8], u32, u32) + Send>;

/// What the board gives the GPU about the vCPU: kernel VA -> PA through its current tables, and
/// its X registers (only on the vCPU thread, inside the MMIO access).
pub struct CpuView {
    pub kva_to_pa: Box<dyn Fn(u64) -> Option<u64> + Send + Sync>,
    pub xreg: Box<dyn Fn(u32) -> Option<u64> + Send + Sync>,
}

struct Frame {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    ready: bool,
    sink: Option<FrameSink>,
}

pub struct Gpu {
    lib: Lib,
    handle: u64,
    ram: Arc<VmRam>,
    gic: Arc<Gic>,
    gfx_intid: u32,
    iosfc_intid: u32,
    cpu: CpuView,
    /// QEMU's big lock: one access or drain at a time.
    big: Mutex<()>,
    wake: Mutex<(bool, bool)>, // (drain wanted, stop)
    wake_cv: Condvar,
    frame: Mutex<Frame>,
    ops: OnceLock<Box<HostOps>>,
    pub frames: AtomicU64,
    pub scanouts: AtomicU64,
    efi_frames: AtomicU64,
    log: bool,
}

unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

fn mono_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

unsafe fn gpu<'a>(ctx: Ctx) -> &'a Gpu {
    &*(ctx as *const Gpu)
}

unsafe extern "C" fn op_read_gpa(ctx: Ctx, gpa: u64, buf: *mut u8, len: usize) -> c_int {
    let g = gpu(ctx);
    if g.ram.read(gpa, std::slice::from_raw_parts_mut(buf, len)) {
        0
    } else {
        -1
    }
}

unsafe extern "C" fn op_write_gpa(ctx: Ctx, gpa: u64, buf: *const u8, len: usize) -> c_int {
    let g = gpu(ctx);
    if g.ram.write(gpa, std::slice::from_raw_parts(buf, len)) {
        0
    } else {
        -1
    }
}

unsafe extern "C" fn op_mono_ns(_: Ctx) -> u64 {
    mono_ns()
}

unsafe extern "C" fn op_schedule(ctx: Ctx) {
    gpu(ctx).wake_worker(true);
}

unsafe extern "C" fn op_read_kva(ctx: Ctx, kva: u64, buf: *mut u8, len: usize) -> c_int {
    let mut rc = read_kva(gpu(ctx), kva, buf, len);
    if rc == 0 && len == 8 {
        if let Some(v) = mapper15(gpu(ctx), kva) {
            *(buf as *mut u64) = v;
            rc = 0;
        }
    }
    if gpu(ctx).log {
        static N: AtomicU64 = AtomicU64::new(0);
        if N.fetch_add(1, Ordering::Relaxed) < 3000 {
            let mut v = 0u64;
            if rc == 0 {
                std::ptr::copy_nonoverlapping(buf, &mut v as *mut u64 as *mut u8, len.min(8));
            }
            eprintln!("hayate-vm: reims-vgpu: read_kva {kva:#x} len {len} rc {rc} = {v:#x} (pa {:?})", (gpu(ctx).cpu.kva_to_pa)(kva).map(|p| format!("{p:#x}")));
        }
        // The mapper's MappingInternal (its size word, 0x200, is at +0x40): dump it, and for every
        // kernel pointer in it the pointer's own first 0x100 bytes' kernel pointers.
        static D: AtomicU64 = AtomicU64::new(0);
        if rc == 0 && len == 4 && *(buf as *const u32) == 0x200 && D.fetch_add(1, Ordering::Relaxed) < 4 {
            let g = gpu(ctx);
            let q = |va: u64| -> Option<u64> {
                let mut v = 0u64;
                (read_kva(g, va, &mut v as *mut u64 as *mut u8, 8) == 0).then_some(v)
            };
            let base = kva - 0x40;
            for off in (0..0x200u64).step_by(8) {
                let Some(v) = q(base + off) else { continue };
                if v == 0 {
                    continue;
                }
                let mut line = format!("hayate-vm: reims-vgpu: internal {base:#x}+{off:#x} = {v:#x}");
                if v >> 40 == 0xfffffe {
                    for o2 in (0..0x100u64).step_by(8) {
                        if let Some(w) = q(v + o2) {
                            if w >> 40 == 0xfffffe {
                                line += &format!(" [+{o2:#x}]={w:#x}");
                            }
                        }
                    }
                }
                eprintln!("{line}");
            }
        }
    }
    rc
}

/// reims-vgpu reads the IOSurface mapper's MappingInternal with macOS 26's layout: the page
/// object at +0x48 (whose +0xb8 is the page table), a second at +0x50 (+0x28), the page count at
/// +0x70. macOS 15's AppleParavirtGPU has 16 more bytes before them (+0x58, +0x60, +0x80; seen on
/// 15.6.1, both chases reach the same table and 0x3f5 pages is a 1920x1080 8-byte surface). For a
/// read of one of the three words of an object that has 15's shape, the word from 15's place.
unsafe fn mapper15(g: &Gpu, kva: u64) -> Option<u64> {
    let off = [0x48u64, 0x50, 0x70].into_iter().find(|&o| {
        let base = kva.wrapping_sub(o);
        let mut size = 0u32;
        read_kva(g, base + 0x40, &mut size as *mut u32 as *mut u8, 4) == 0 && size == 0x200
    })?;
    let base = kva - off;
    let q = |o: u64| -> Option<u64> {
        let mut v = 0u64;
        (read_kva(g, base + o, &mut v as *mut u64 as *mut u8, 8) == 0).then_some(v)
    };
    let kernel = |v: u64| v >> 40 == 0xfffffe;
    // 15's shape: 26's three words empty, 15's two pointers set and a page count where 15 keeps it.
    if q(0x48)? != 0 || q(0x50)? != 0 || q(0x70)? != 0 {
        return None;
    }
    let (p58, p60, n80) = (q(0x58)?, q(0x60)?, q(0x80)?);
    if !kernel(p58) || !kernel(p60) || n80 == 0 || n80 > 1 << 20 || !kernel(q(0x18)?) {
        return None;
    }
    let v = match off {
        0x48 => p58,
        0x50 => p60,
        _ => n80,
    };
    if g.log {
        eprintln!("hayate-vm: reims-vgpu: MappingInternal {base:#x}: +{off:#x} read from macOS 15's place = {v:#x}");
    }
    Some(v)
}

unsafe fn read_kva(g: &Gpu, mut kva: u64, mut buf: *mut u8, mut len: usize) -> c_int {
    while len > 0 {
        let Some(pa) = (g.cpu.kva_to_pa)(kva) else {
            if g.log {
                eprintln!("hayate-vm: reims-vgpu: read_kva {kva:#x}: no mapping");
            }
            return -1;
        };
        let n = ((0x1000 - (kva & 0xfff)) as usize).min(len);
        if !g.ram.read(pa, std::slice::from_raw_parts_mut(buf, n)) {
            if g.log {
                eprintln!("hayate-vm: reims-vgpu: read_kva {kva:#x}: pa {pa:#x} not RAM");
            }
            return -1;
        }
        kva += n as u64;
        buf = buf.add(n);
        len -= n;
    }
    0
}

unsafe extern "C" fn op_read_xreg(ctx: Ctx, index: u32, out: *mut u64) -> c_int {
    let g = gpu(ctx);
    if out.is_null() || index >= 32 {
        return -1;
    }
    if index == 19 && std::env::var_os("HAYATE_REIMS_XDUMP").is_some() {
        let regs: Vec<String> = (0..31).map(|i| format!("x{i}={:#x}", (g.cpu.xreg)(i).unwrap_or(0))).collect();
        eprintln!("hayate-vm: reims-vgpu: xdump {}", regs.join(" "));
    }
    match handoff_reg(g, index).and_then(|i| (g.cpu.xreg)(i)) {
        Some(v) => {
            *out = v;
            if g.log {
                eprintln!("hayate-vm: reims-vgpu: x{index} = {v:#x}");
            }
            0
        }
        None => -1,
    }
}

/// reims-vgpu reads the mapper handoff (do_host_mapping_gated -> iosfc producer write) from x19
/// (mapper device), x21 (request type) and x22 (MappingInternal*). The AppleParavirtGPU of macOS
/// 26.6 (25G83) on arm64 allocates them one lower: request type in x20, MappingInternal in x21
/// (seen: x20 = 1, x21 = an object whose size word +0x40 is 0x200). Where that shape holds, the
/// read of x21/x22 is answered from x20/x21.
unsafe fn handoff_reg(g: &Gpu, index: u32) -> Option<u32> {
    if index != 21 && index != 22 {
        return Some(index);
    }
    let x = |i: u32| (g.cpu.xreg)(i);
    let (x20, x21, x22) = (x(20)?, x(21)?, x(22)?);
    let internal = |p: u64| {
        let mut size = 0u32;
        p >> 40 == 0xfffffe && read_kva(g, p + 0x40, &mut size as *mut u32 as *mut u8, 4) == 0 && size == 0x200
    };
    let shifted = matches!(x20, 1 | 2) && internal(x21) && !(matches!(x21, 1 | 2) && internal(x22));
    if shifted && g.log {
        eprintln!("hayate-vm: reims-vgpu: mapper handoff in x20/x21 (macOS 26.6 layout): x{index} read from x{}", index - 1);
    }
    Some(if shifted { index - 1 } else { index })
}

fn ram_gpa(g: &Gpu, gpa: u64, len: u64) -> bool {
    gpa >= RAM_PA && gpa.checked_add(len).is_some_and(|e| e <= RAM_PA + g.ram.ram_size)
}

unsafe extern "C" fn op_map_pages(ctx: Ctx, gpas: *const u64, count: usize, out: *mut *mut c_void, fail: *mut MapFailure) -> c_int {
    let g = gpu(ctx);
    let set = |stage: u32, idx: u64| {
        if !fail.is_null() {
            *fail = MapFailure { stage, host_errno: 0, page_index: idx };
        }
    };
    set(0, 0);
    if gpas.is_null() || count == 0 || out.is_null() || count > usize::MAX / PAGE as usize {
        set(MAP_FAIL_INVALID, u64::MAX);
        return -1;
    }
    let len = count * PAGE as usize;
    let view = libc::mmap(std::ptr::null_mut(), len, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
    if view == libc::MAP_FAILED {
        set(MAP_FAIL_RESERVATION, 0);
        return -1;
    }
    let pages = std::slice::from_raw_parts(gpas, count);
    for (i, &pa) in pages.iter().enumerate() {
        if pa & (PAGE - 1) != 0 || !ram_gpa(g, pa, PAGE) {
            libc::munmap(view, len);
            set(MAP_FAIL_INVALID, i as u64);
            return -1;
        }
        let off = (pa - RAM_PA) + crate::ram::ROM_SIZE;
        let at = (view as *mut u8).add(i * PAGE as usize) as *mut c_void;
        let r = libc::mmap(at, PAGE as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, g.ram.fd(), off as libc::off_t);
        if r == libc::MAP_FAILED {
            libc::munmap(view, len);
            set(MAP_FAIL_ALIAS, i as u64);
            return -1;
        }
    }
    *out = view;
    0
}

unsafe extern "C" fn op_unmap_pages(_: Ctx, ptr: *mut c_void, len: usize) {
    if !ptr.is_null() && len > 0 {
        libc::munmap(ptr, len);
    }
}

unsafe extern "C" fn op_is_ram_gpa(ctx: Ctx, gpa: u64) -> c_int {
    ram_gpa(gpu(ctx), gpa, 1) as c_int
}

unsafe extern "C" fn op_ram_regions(ctx: Ctx, out: *mut RamRegion, max: usize) -> c_int {
    let g = gpu(ctx);
    let Some(host) = g.ram.host(RAM_PA, g.ram.ram_size) else { return RAM_ERR_NO_RAM };
    if max >= 1 && !out.is_null() {
        *out = RamRegion { gpa_base: RAM_PA, host_va: host as u64, len: g.ram.ram_size };
    }
    1
}

unsafe extern "C" fn op_track(_: Ctx, _: *const u64, _: usize, _: usize) -> u64 {
    0 // not observed: the library assumes the pages written on every check
}
unsafe extern "C" fn op_untrack(_: Ctx, _: u64) {}
unsafe extern "C" fn op_write_gen(_: Ctx, _: u64) -> u64 {
    0
}
unsafe extern "C" fn op_written_pages(_: Ctx, _: u64, _: u64, _: *mut u64, _: usize) -> i64 {
    -1
}

impl Gpu {
    fn wake_worker(&self, drain: bool) {
        let mut w = self.wake.lock().unwrap();
        if drain {
            w.0 = true;
        }
        self.wake_cv.notify_one();
    }

    /// Under `big`: copy a finished present into the frame the worker shows.
    fn paint(&self, mapping: u32, w: u32, h: u32, generation: u32) {
        if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
            return;
        }
        let mut f = self.frame.lock().unwrap();
        let need = (w * h * 4) as usize;
        if f.width != w || f.height != h {
            f.pixels.clear();
            f.pixels.resize(need, 0);
        }
        f.width = w;
        f.height = h;
        let rc = unsafe { (self.lib.scanout_copy)(self.handle, mapping, f.pixels.as_mut_ptr(), w * 4, w, h, generation) };
        if rc == OK || rc == EMPTY {
            f.ready = true;
        } else if self.log {
            eprintln!("hayate-vm: reims-vgpu: scanout_copy mapping {mapping} {w}x{h}: {rc}");
        }
        let n = self.scanouts.fetch_add(1, Ordering::Relaxed);
        if n == 0 || (self.log && n < 200) {
            let nz = f.pixels.iter().filter(|&&b| b != 0).count();
            eprintln!("hayate-vm: reims-vgpu: scanout #{n} mapping {mapping} {w}x{h} gen {generation} rc {rc} nonzero bytes {nz}");
        }
    }

    /// Under `big`: before the first product present, the guest's EFI framebuffer (boot.efi's
    /// Apple logo / the kernel's verbose text, MMIO 0x1210). vmapple has no BAR1 GOP to fall back to.
    fn paint_firmware(&self) {
        let mut f = self.frame.lock().unwrap();
        let (w, h) = if f.width != 0 { (f.width, f.height) } else { (1920, 1080) };
        let need = (w * h * 4) as usize;
        if f.pixels.len() != need {
            f.pixels.clear();
            f.pixels.resize(need, 0);
        }
        f.width = w;
        f.height = h;
        let rc = unsafe { (self.lib.efi_console_copy)(self.handle, f.pixels.as_mut_ptr(), w * 4, w, h) };
        if rc == OK {
            f.ready = true;
            if self.efi_frames.fetch_add(1, Ordering::Relaxed) == 0 {
                eprintln!("hayate-vm: reims-vgpu: first EFI console frame, {w}x{h}");
            }
        }
    }

    /// Under `big`: the actions the library queued.
    fn deliver(&self) {
        let mut a = HostAction::default();
        while unsafe { (self.lib.pop_action)(self.handle, &mut a) } == OK {
            if self.log && a.kind >= ACTION_SCANOUT {
                eprintln!("hayate-vm: reims-vgpu: action {} a0 {:#x} a1 {:#x} a2 {:#x} a3 {:#x}", a.kind, a.a0, a.a1, a.a2, a.a3);
            }
            match a.kind {
                ACTION_IRQ_GFX => self.gic.pend_spi(self.gfx_intid),
                ACTION_IRQ_IOSFC => self.gic.pend_spi(self.iosfc_intid),
                ACTION_SCANOUT => {
                    let mut may = 0u32;
                    let rc = unsafe { (self.lib.scanout_may_paint)(self.handle, a.a0 as u32, &mut may) };
                    if self.log {
                        eprintln!("hayate-vm: reims-vgpu: may_paint mapping {} rc {rc} may {may}", a.a0);
                    }
                    if rc == OK && may != 0 {
                        self.paint(a.a0 as u32, a.a1 as u32, a.a2 as u32, a.a3 as u32);
                    }
                }
                _ => {} // cursor, the library's own window's input: the board has its own
            }
        }
    }

    /// The last frame to the sink, if a new one is ready.
    fn show(&self) {
        let mut f = self.frame.lock().unwrap();
        if !f.ready || f.width == 0 {
            return;
        }
        let Frame { pixels, width, height, sink, ready } = &mut *f;
        let Some(sink) = sink.as_mut() else { return };
        *ready = false;
        sink(pixels, *width, *height);
        if self.frames.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("hayate-vm: reims-vgpu: first frame shown, {width}x{height}");
        }
    }

    fn worker(self: Arc<Self>) {
        let mut next_refresh = mono_ns();
        let mut ticks = 0u64;
        loop {
            let (stop, drain) = {
                let mut w = self.wake.lock().unwrap();
                while !w.1 && !w.0 && mono_ns() < next_refresh {
                    let left = next_refresh.saturating_sub(mono_ns());
                    w = self.wake_cv.wait_timeout(w, Duration::from_nanos(left)).unwrap().0;
                }
                let r = (w.1, w.0);
                w.0 = false;
                r
            };
            if stop {
                break;
            }
            if drain {
                let _b = self.big.lock().unwrap();
                unsafe { (self.lib.device_drain)(self.handle) };
                self.deliver();
            }
            if mono_ns() >= next_refresh {
                next_refresh = mono_ns() + 16_666_667;
                {
                    let _b = self.big.lock().unwrap();
                    if unsafe { (self.lib.device_poll)(self.handle) } == OK {
                        self.deliver();
                    }
                    let (mut kind, mut mapping, mut w, mut h, mut gen) = (0u32, 0u32, 0u32, 0u32, 0u32);
                    if unsafe { (self.lib.console_feed)(self.handle, &mut kind, &mut mapping, &mut w, &mut h, &mut gen) } == OK {
                        if kind == FEED_EARLY {
                            self.paint(mapping, w, h, gen);
                        } else if kind == FEED_FIRMWARE {
                            // 4 Hz is enough for boot text, and a full-frame copy costs ~8 MB.
                            ticks += 1;
                            if ticks % 15 == 1 {
                                self.paint_firmware();
                            }
                        }
                    }
                }
                self.show();
            }
        }
    }

    /// Where frames go from now on (the last frame is shown again on the new sink).
    pub fn set_sink(&self, sink: Option<FrameSink>) {
        let mut f = self.frame.lock().unwrap();
        f.sink = sink;
        f.ready = f.width != 0;
    }

    /// The gfx and IOSurface register windows, for the bus.
    pub fn windows(self: &Arc<Self>) -> (Arc<dyn Mmio>, Arc<dyn Mmio>) {
        (Arc::new(Window { g: self.clone(), iosfc: false }), Arc::new(Window { g: self.clone(), iosfc: true }))
    }

    /// The device, or `None` where the library is missing or refuses.
    pub fn create(lib_path: &str, ram: Arc<VmRam>, gic: Arc<Gic>, gfx_intid: u32, iosfc_intid: u32, cpu: CpuView) -> Option<Arc<Gpu>> {
        let lib = match load(lib_path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("hayate-vm: reims-vgpu: {e}");
                return None;
            }
        };
        let g = Arc::new(Gpu {
            lib,
            handle: 0,
            ram,
            gic,
            gfx_intid,
            iosfc_intid,
            cpu,
            big: Mutex::new(()),
            wake: Mutex::new((false, false)),
            wake_cv: Condvar::new(),
            frame: Mutex::new(Frame { pixels: Vec::new(), width: 0, height: 0, ready: false, sink: None }),
            ops: OnceLock::new(),
            frames: AtomicU64::new(0),
            scanouts: AtomicU64::new(0),
            efi_frames: AtomicU64::new(0),
            log: std::env::var_os("HAYATE_REIMS_LOG").is_some(),
        });
        let ctx = Arc::as_ptr(&g) as Ctx;
        let ops = g.ops.get_or_init(|| {
            Box::new(HostOps {
                abi_version: ABI_VERSION,
                struct_size: std::mem::size_of::<HostOps>() as u32,
                ctx,
                read_gpa: Some(op_read_gpa),
                write_gpa: Some(op_write_gpa),
                mono_ns: Some(op_mono_ns),
                schedule_bh: Some(op_schedule),
                read_kva: Some(op_read_kva),
                read_xreg: Some(op_read_xreg),
                map_pages: Some(op_map_pages),
                unmap_pages: Some(op_unmap_pages),
                is_ram_gpa: Some(op_is_ram_gpa),
                guest_ram_regions: Some(op_ram_regions),
                notify_actions: Some(op_schedule),
                map_pages_stable: 0,
                track_guest_writes: Some(op_track),
                untrack_guest_writes: Some(op_untrack),
                guest_write_gen: Some(op_write_gen),
                guest_written_pages: Some(op_written_pages),
                page_alias_census: None,
                harvests_settled: None,
                irq_pulse: None,
                note_work_scope: None,
                thread_attach: None,
                thread_detach: None,
                note_ring_tail: None,
                guest_write_sync_many: None,
                guest_write_sync_ahead: None,
                guest_write_rebase: None,
                guest_fence_close: None,
                guest_fence_open: None,
            })
        });
        let info = CreateInfo { abi_version: ABI_VERSION, struct_size: std::mem::size_of::<CreateInfo>() as u32, host_ops: &**ops, guest_page_shift: PAGE_SHIFT };
        let mut out = DeviceOut::default();
        let rc = unsafe { (g.lib.device_create)(&info, &mut out) };
        if rc != OK || out.handle == 0 {
            eprintln!("hayate-vm: reims-vgpu: device_create: {rc}");
            return None;
        }
        // `handle` is set once, before any other thread or the bus sees the device.
        unsafe { (*(Arc::as_ptr(&g) as *mut Gpu)).handle = out.handle };
        let mut name = [0 as c_char; 32];
        unsafe { (g.lib.backend_name)(name.as_mut_ptr(), name.len()) };
        eprintln!("hayate-vm: the GPU is reims-vgpu ({})", unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy());
        let w = g.clone();
        std::thread::Builder::new().name("reims-vgpu".into()).spawn(move || w.worker()).expect("gpu worker");
        Some(g)
    }
}

struct Window {
    g: Arc<Gpu>,
    iosfc: bool,
}

impl Mmio for Window {
    fn read(&self, off: u64, size: u8) -> u64 {
        let g = &self.g;
        let mut v = 0u64;
        let _b = g.big.lock().unwrap();
        let f = if self.iosfc { g.lib.iosfc_read } else { g.lib.gfx_read };
        if unsafe { f(g.handle, off, size as u32, &mut v) } != OK {
            v = 0;
        }
        v
    }

    fn write(&self, off: u64, value: u64, size: u8) {
        let g = &self.g;
        let rc = {
            let _b = g.big.lock().unwrap();
            let f = if self.iosfc { g.lib.iosfc_write } else { g.lib.gfx_write };
            let rc = unsafe { f(g.handle, off, value, size as u32) };
            g.deliver();
            rc
        };
        if rc != OK && g.log {
            eprintln!("hayate-vm: reims-vgpu: {} write {off:#x} = {value:#x}: {rc}", if self.iosfc { "iosfc" } else { "gfx" });
        }
    }

    fn name(&self) -> &str {
        if self.iosfc {
            "iosurface (reims-vgpu)"
        } else {
            "gfx (reims-vgpu)"
        }
    }
}

/// A sink for the command line: every `every`-th frame as a PPM at `path`.
pub fn ppm_sink(path: String, every: u64) -> FrameSink {
    let mut n = 0u64;
    Box::new(move |px: &[u8], w: u32, h: u32| {
        n += 1;
        if n % every != 1 && every > 1 {
            return;
        }
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        out.reserve((w * h * 3) as usize);
        for p in px.chunks_exact(4) {
            out.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        let tmp = format!("{path}.tmp");
        if std::fs::write(&tmp, &out).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    })
}

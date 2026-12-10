//! The Mac's paravirtual GPU as Henge's own device: a port of devices/pvg_lite.c (henge-03, the
//! guest driver's view of Apple's AppleParavirtGPU device) with Henge for Android's replayer,
//! pvg-vk (crates/hayate-pvg), drawing what macOS sends on Vulkan through metal2vulkan.
//!
//! Why not reims-vgpu (gpu.rs): its arm64 rail only knows render targets in guest memory, and the
//! stock arm64 driver renders into GPU-private textures (object tag 9, `newTextureWithDescriptor:`);
//! pvg-vk keeps real device objects. See docs/SYSTEM.md "GPU".
//!
//! The device (register layout in pvg_lite.c's header comment):
//! - gfx: a root ring (task roots, device info) and per-channel rings of `{op, length, stamp}`
//!   commands. Each command goes to the replayer's worker in order; it gives the stamp back
//!   (`hv_pvg_lite_complete`), which raises the gfx interrupt. A command may first name
//!   `{channel, stamp}` barriers: everything up to that stamp is handed over first.
//! - iosurface mapper: map/unmap requests, completed at once (the replayer reads surface
//!   descriptors from the mapper's table when it needs them).
//! - display: a shared state page (modes, swap counter, pointer) the device fills in.
//!
//! Threads: MMIO accesses come from the vCPU; the replayer's worker calls the `hv_pvg_lite_*`
//! accessors (guest memory reads, completions, display commands). Registers, task tables and the
//! interrupt status are atomics; the rings' drain state is behind one lock.

#![allow(clippy::missing_safety_doc)]

use crate::ram::VmRam;
use hayate_board::gic::Gic;
use hayate_board::Mmio;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use pvg_vk::lite::HvPvgLite;
use pvg_vk::Replayer;

const MAX_CHANNELS: u32 = 16;
const TASKS: usize = 512;
const GPAGE: u64 = 0x4000;
/// macOS 14's driver keeps each task's object list here (it has no command 0x44).
const OLD_DRIVER_OBJECTS: u64 = 0x4000;
/// A channel waits this many retries for another channel's stamp, then goes on.
const BARRIER_RETRIES: u32 = 20000;

/// What the guest's GetDeviceInfo asks for, as ParavirtualizedGraphics.framework answers on an Apple GPU.
const DEVICE_INFO: [[u32; 2]; 39] = [
    [0x01, 4], [0x02, 0], [0x03, 0x400], [0x04, 0x400], [0x05, 0x400], [0x06, 0x8000], [0x07, 1],
    [0x08, 1], [0x09, 1], [0x0a, 8], [0x0b, 0x1ff], [0x0c, 1], [0x0d, 0x10], [0x0e, 1],
    [0x0f, 0x100], [0x10, 1], [0x11, 1], [0x12, 0x20007], [0x13, 1], [0x14, 2], [0x15, 1],
    [0x16, 2], [0x17, 1], [0x18, 1], [0x19, 1], [0x1a, 1], [0x1b, 1], [0x1c, 7],
    [0x21, 0xfff], [0x24, 0xffffffff], [0x1d, 0x400], [0x1e, 0x1f], [0x1f, 0x10000], [0x20, 0x10], [0x22, 5],
    [0x29, 7], [0x23, 0x800], [0x25, 0x3f1], [0x28, 0x10],
];

// Guest RAM as one file (pvg-vk's guest.rs maps a buffer's or surface's pages again from it).
#[no_mangle]
pub static hv_android_ram_fd: AtomicI32 = AtomicI32::new(-1);
#[no_mangle]
pub static hv_android_ram_base: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
#[no_mangle]
pub static hv_android_ram_size: AtomicU64 = AtomicU64::new(0);

/// The mode the display offers (macOS takes the size it is given at boot) and the panel's size in mm.
static DISPLAY: Mutex<(u32, u32, u32, u32)> = Mutex::new((1920, 1080, 0, 0));

/// Sets the display's one mode and, if known (non-zero), its physical size: macOS picks HiDPI for a dense panel.
pub fn set_display(width: u32, height: u32, width_mm: u32, height_mm: u32) {
    *DISPLAY.lock().unwrap() = (width.max(64), height.max(64), width_mm, height_mm);
}

/// The rings' drain state: touched by the vCPU (doorbells) and the poller, one at a time.
struct Rings {
    root_rp: u32,
    /// The last stamp handed to the replayer per channel.
    submitted: [u32; MAX_CHANNELS as usize],
    /// Channels being drained further up the stack (a barrier drains another channel first).
    draining: u32,
    barrier_waits: [u32; MAX_CHANNELS as usize],
    /// Channels that stopped at a barrier, for the next retry.
    chan_pending: u32,
    metal_tried: bool,
    barriers: u64,
    barrier_drains: u64,
    barrier_retries: u64,
    barrier_timeouts: u64,
}

pub struct PvgLite {
    ram: Arc<VmRam>,
    gic: Arc<Gic>,
    gfx_intid: u32,
    iosfc_intid: u32,
    log: bool,
    regs: [AtomicU32; 0x400],
    io_regs: [AtomicU64; 8],
    status: AtomicU32,
    display_pa: AtomicU64,
    swaps: AtomicU64,
    task_root: [AtomicU32; TASKS],
    task_objects: [AtomicU64; TASKS],
    task_objects_len: [AtomicU32; TASKS],
    old_driver: AtomicBool,
    rings: Mutex<Rings>,
    /// The replayer, once the first channel command made it (null: none, or not yet).
    metal: AtomicPtr<Replayer>,
    /// The app's ANativeWindow (0: none), handed to the replayer when it is made.
    window: Mutex<usize>,
    /// The poller: woken when a channel waits at a barrier.
    poll: (Mutex<bool>, Condvar),
}

unsafe impl Send for PvgLite {}
unsafe impl Sync for PvgLite {}

/// The device the board made, for the app (window, frame count).
pub static PVG: OnceLock<Arc<PvgLite>> = OnceLock::new();

/// The app's window, whether or not the device exists yet.
static APP_WINDOW: Mutex<usize> = Mutex::new(0);

/// The app's `ANativeWindow *` (0: none). When this returns, nothing draws to the window it replaces.
pub fn set_app_window(window: usize) {
    let mut w = APP_WINDOW.lock().unwrap();
    *w = window;
    if let Some(p) = PVG.get() {
        p.set_window(window);
    }
}

fn atomics<T, const N: usize>(f: impl Fn() -> T) -> [T; N] {
    std::array::from_fn(|_| f())
}

impl PvgLite {
    pub fn create(ram: Arc<VmRam>, gic: Arc<Gic>, gfx_intid: u32, iosfc_intid: u32) -> Arc<PvgLite> {
        let (base, total) = ram.file_span();
        hv_android_ram_fd.store(ram.fd(), Ordering::Release);
        hv_android_ram_base.store(base, Ordering::Release);
        hv_android_ram_size.store(total, Ordering::Release);
        let p = Arc::new(PvgLite {
            ram,
            gic,
            gfx_intid,
            iosfc_intid,
            log: std::env::var_os("HV_PVG_LITE_LOG").is_some(),
            regs: atomics(|| AtomicU32::new(0)),
            io_regs: atomics(|| AtomicU64::new(0)),
            status: AtomicU32::new(0),
            display_pa: AtomicU64::new(0),
            swaps: AtomicU64::new(0),
            task_root: atomics(|| AtomicU32::new(0)),
            task_objects: atomics(|| AtomicU64::new(0)),
            task_objects_len: atomics(|| AtomicU32::new(0)),
            old_driver: AtomicBool::new(false),
            rings: Mutex::new(Rings {
                root_rp: 0,
                submitted: [0; MAX_CHANNELS as usize],
                draining: 0,
                barrier_waits: [0; MAX_CHANNELS as usize],
                chan_pending: 0,
                metal_tried: false,
                barriers: 0,
                barrier_drains: 0,
                barrier_retries: 0,
                barrier_timeouts: 0,
            }),
            metal: AtomicPtr::new(std::ptr::null_mut()),
            window: Mutex::new(*APP_WINDOW.lock().unwrap()),
            poll: (Mutex::new(false), Condvar::new()),
        });
        let weak = Arc::downgrade(&p);
        let _ = std::thread::Builder::new().name("hayate-pvg-poll".into()).spawn(move || poller(weak));
        p
    }

    /// The two register windows: gfx and the IOSurface mapper.
    pub fn windows(self: &Arc<Self>) -> (Arc<dyn Mmio>, Arc<dyn Mmio>) {
        (Arc::new(Gfx(self.clone())), Arc::new(Iosfc(self.clone())))
    }

    fn lite(&self) -> *mut HvPvgLite {
        self as *const PvgLite as *mut HvPvgLite
    }

    fn metal(&self) -> *mut Replayer {
        self.metal.load(Ordering::Acquire)
    }

    /// The app's window (an `ANativeWindow *`, 0 for none): frames are drawn there.
    pub fn set_window(&self, window: usize) {
        let mut w = self.window.lock().unwrap();
        *w = window;
        let m = self.metal();
        if !m.is_null() {
            unsafe { pvg_vk::hv_pvg_metal_set_layer(m, window as *mut c_void) };
        }
    }

    /// Frames the replayer has shown.
    pub fn frames(&self) -> u64 {
        let m = self.metal();
        if m.is_null() {
            0
        } else {
            unsafe { pvg_vk::hv_pvg_metal_gpu_frames(m) }
        }
    }

    fn reg(&self, off: u64) -> u32 {
        self.regs[((off - 0x1000) / 4) as usize].load(Ordering::Acquire)
    }

    fn phys(&self, pa: u64, len: u64) -> *mut u8 {
        self.ram.host(pa, len).unwrap_or(std::ptr::null_mut())
    }

    fn guest32(&self, pa: u64) -> Option<&AtomicU32> {
        let p = self.phys(pa, 4);
        (!p.is_null() && pa & 3 == 0).then(|| unsafe { AtomicU32::from_ptr(p as *mut u32) })
    }

    fn read32(&self, pa: u64) -> u32 {
        self.guest32(pa).map_or(0, |w| w.load(Ordering::Relaxed))
    }

    fn pend_gfx(&self) {
        self.gic.pend_spi(self.gfx_intid);
    }

    // ---- The root ring ----

    fn do_root(&self, r: &mut Rings) {
        let buf = (self.reg(0x1030) as u64) << 14;
        let (off, size, wp) = (self.reg(0x1010), self.reg(0x1004), self.reg(0x1008));
        if buf == 0 || size <= off {
            return;
        }
        let ring = size - off;
        let at_word = |at: u32, k: u32| self.read32(buf + off as u64 + ((at + k) % ring) as u64);
        while r.root_rp != wp {
            let at = r.root_rp % ring;
            let hdr = [at_word(at, 0), at_word(at, 4), at_word(at, 8)];
            if hdr[1] < 12 || hdr[1] > ring {
                eprintln!("hayate-vm: pvg: bad root command {:x} length {:x}", hdr[0], hdr[1]);
                r.root_rp = wp;
                break;
            }
            if self.log {
                eprintln!("hayate-vm: pvg: root op {:x} len {:x} stamp {:x}", hdr[0], hdr[1], hdr[2]);
            }
            let op = hdr[0] & 0xffff;
            if op == 0x38 && hdr[1] >= 28 {
                let (id, page) = (at_word(at, 12), at_word(at, 24));
                if ((id >> 1) as usize) < TASKS {
                    self.task_root[(id >> 1) as usize].store(page, Ordering::Release);
                }
            }
            if op == 0x3a && hdr[1] >= 24 {
                let page = at_word(at, 20) as u64;
                let len = (DEVICE_INFO.len() * 8) as u64;
                let dst = self.phys(page << 14, len);
                if page != 0 && !dst.is_null() {
                    unsafe { std::ptr::copy_nonoverlapping(DEVICE_INFO.as_ptr() as *const u8, dst, len as usize) };
                    if self.log {
                        eprintln!("hayate-vm: pvg: device info: {} keys (asked {})", DEVICE_INFO.len(), at_word(at, 12));
                    }
                }
            }
            r.root_rp = r.root_rp.wrapping_add(hdr[1]);
            if let Some(s) = self.guest32(buf) {
                s.store(hdr[2], Ordering::Release);
            }
        }
    }

    // ---- Channels ----

    /// A command's bytes out of a ring of scattered 16 KB pages.
    fn ring_read(&self, table: &[u32], size: u32, at: u32, to: &mut [u8]) {
        let mut at = at;
        let mut d = 0usize;
        while d < to.len() {
            let o = at % size;
            let c = ((0x4000 - (o & 0x3fff)) as usize).min(to.len() - d);
            let q = self.phys(((table[(o >> 14) as usize] as u64) << 14) + (o & 0x3fff) as u64, c as u64);
            if q.is_null() {
                to[d..d + c].fill(0);
            } else {
                unsafe { std::ptr::copy_nonoverlapping(q, to[d..].as_mut_ptr(), c) };
            }
            d += c;
            at = at.wrapping_add(c as u32);
        }
    }

    fn ring_words(&self, table: &[u32], size: u32, at: u32, n: usize) -> Vec<u32> {
        let mut b = vec![0u8; n * 4];
        self.ring_read(table, size, at, &mut b);
        b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    /// The replayer, made at the first channel command (Vulkan comes up then, not at boot).
    fn ensure_metal(&self, r: &mut Rings) {
        if r.metal_tried {
            return;
        }
        r.metal_tried = true;
        if std::env::var_os("HV_PVG_NO_METAL").is_some() {
            return;
        }
        let m = pvg_vk::hv_pvg_metal_create(self.lite());
        if m.is_null() {
            eprintln!("hayate-vm: pvg: no replayer: commands complete undrawn");
            return;
        }
        let w = self.window.lock().unwrap();
        if *w != 0 {
            unsafe { pvg_vk::hv_pvg_metal_set_layer(m, *w as *mut c_void) };
        }
        self.metal.store(m, Ordering::Release);
    }

    /// What a command does on the device itself: task roots and object lists (and the display, when
    /// there is no replayer to do it in order).
    fn channel_command(&self, table: &[u32], size: u32, rd: u32, hdr: &[u32; 3]) {
        let op = hdr[0] & 0xffff;
        let skip = (hdr[0] >> 16) * 8;
        let n = hdr[1].saturating_sub(12 + skip).min(128) as usize / 4;
        let args = |k: usize| self.ring_words(table, size, rd + 12 + skip, k);
        match op {
            0x38 => {
                let a = args(4);
                if ((a[0] >> 1) as usize) < TASKS {
                    self.task_root[(a[0] >> 1) as usize].store(a[3], Ordering::Release);
                }
            }
            0x44 => {
                let a = args(7);
                if (a[0] as usize) < TASKS {
                    let t = a[0] as usize;
                    self.task_objects[t].store((a[2] as u64) << 32 | a[1] as u64, Ordering::Release);
                    self.task_objects_len[t].store(a[5], Ordering::Release);
                }
            }
            1 | 2 | 8 if self.metal().is_null() => {
                let mut a = self.ring_words(table, size, rd + 12 + skip, n);
                a.resize(32, 0);
                self.display_command(op, &a);
            }
            _ => {}
        }
    }

    fn do_channel(&self, r: &mut Rings, ch: u32) {
        let root = (self.reg(0x101c) as u64) << 14;
        let buf = (self.reg(0x1030) as u64) << 14;
        if root == 0 || buf == 0 || ch == 0 || ch >= MAX_CHANNELS {
            return;
        }
        let rec = self.phys(root + 0x400 + 0x14 * (ch as u64 - 1), 0x14) as *mut u32;
        if rec.is_null() || (rec as usize) & 3 != 0 {
            return;
        }
        let (wr_ptr, rd_ptr) = unsafe { (AtomicU32::from_ptr(rec), AtomicU32::from_ptr(rec.add(1))) };
        let table_page = unsafe { std::ptr::read_volatile(rec.add(4)) } as u64;
        let tp = self.phys(table_page << 14, GPAGE) as *const u32;
        if tp.is_null() {
            return;
        }
        let pages = (0..0x1000).take_while(|&i| unsafe { std::ptr::read_volatile(tp.add(i)) } != 0).count();
        if pages == 0 || r.draining & (1 << ch) != 0 {
            return;
        }
        let table: Vec<u32> = (0..pages).map(|i| unsafe { std::ptr::read_volatile(tp.add(i)) }).collect();
        r.draining |= 1 << ch;
        let size = (pages as u32) << 14;
        let wr = wr_ptr.load(Ordering::Acquire);
        let mut rd = rd_ptr.load(Ordering::Relaxed);
        let mut last = 0;
        let mut any = false;
        while rd != wr {
            let h = self.ring_words(&table, size, rd, 3);
            let hdr = [h[0], h[1], h[2]];
            if hdr[1] < 12 || hdr[1] > size {
                eprintln!("hayate-vm: pvg: channel {ch}: bad command {:x} length {:x} at {rd:x}", hdr[0], hdr[1]);
                rd = wr;
                break;
            }
            if self.log {
                eprintln!("hayate-vm: pvg: ch {ch} op {:x} len {:x} stamp {:x}", hdr[0], hdr[1], hdr[2]);
            }
            self.ensure_metal(r);
            let metal = self.metal();
            // {channel, stamp} barriers, as many as bits 31..16 say: that channel's work up to the stamp
            // is handed over first, or a swap could show a frame half drawn.
            let mut blocked = false;
            if !metal.is_null() {
                for k in 0..hdr[0] >> 16 {
                    let b = self.ring_words(&table, size, rd + 12 + 8 * k, 2);
                    if b[0] == 0 || b[0] >= MAX_CHANNELS || b[0] == ch {
                        continue;
                    }
                    r.barriers += 1;
                    if (r.submitted[b[0] as usize].wrapping_sub(b[1]) as i32) < 0 {
                        r.barrier_drains += 1;
                        self.do_channel(r, b[0]);
                    }
                    if (r.submitted[b[0] as usize].wrapping_sub(b[1]) as i32) < 0 {
                        r.barrier_waits[ch as usize] += 1;
                        if r.barrier_waits[ch as usize] < BARRIER_RETRIES {
                            r.barrier_retries += 1;
                            r.chan_pending |= 1 << ch;
                            blocked = true;
                            break;
                        }
                        r.barrier_timeouts += 1;
                        eprintln!(
                            "hayate-vm: pvg: channel {ch} gave up waiting for channel {} stamp {:x} (at {:x})",
                            b[0], b[1], r.submitted[b[0] as usize]
                        );
                    }
                    r.barrier_waits[ch as usize] = 0;
                }
            }
            if blocked {
                break;
            }
            if hdr[0] & 0xffff == 8 && std::env::var_os("HV_PVG_FRAME_LOG").is_some() {
                static N: AtomicU32 = AtomicU32::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 400 {
                    let bs: Vec<String> = (0..hdr[0] >> 16)
                        .map(|k| {
                            let b = self.ring_words(&table, size, rd + 12 + 8 * k, 2);
                            format!("{}:{:x}/{:x}", b[0], b[1], r.submitted.get(b[0] as usize).copied().unwrap_or(0))
                        })
                        .collect();
                    let sub: Vec<String> = r.submitted.iter().enumerate().filter(|(_, &v)| v != 0).map(|(c, v)| format!("{c}:{v:x}")).collect();
                    eprintln!("hayate-vm: pvg: present on ch {ch} stamp {:x}, barriers [{}], submitted [{}]", hdr[2], bs.join(" "), sub.join(" "));
                }
            }
            self.channel_command(&table, size, rd, &hdr);
            r.submitted[ch as usize] = hdr[2];
            if !metal.is_null() {
                // pvg-vk frees the copy with libc's free.
                let copy = unsafe { libc::malloc(hdr[1] as usize) } as *mut u8;
                if !copy.is_null() {
                    let s = unsafe { std::slice::from_raw_parts_mut(copy, hdr[1] as usize) };
                    self.ring_read(&table, size, rd, s);
                    unsafe { pvg_vk::hv_pvg_metal_submit(metal, self.lite(), ch, copy as *mut u32, hdr[1]) };
                }
            } else {
                last = hdr[2];
                any = true;
            }
            rd = rd.wrapping_add(hdr[1]);
        }
        rd_ptr.store(rd, Ordering::Release);
        r.draining &= !(1 << ch);
        if any {
            if let Some(s) = self.guest32(buf + 4 * ch as u64) {
                s.store(last, Ordering::Release);
            }
            self.status.fetch_or(1 << ch, Ordering::AcqRel);
        }
    }

    /// Channels a barrier stopped: tried again (after any doorbell, and by the poller).
    fn retry_pending(&self, r: &mut Rings) {
        let chans = std::mem::take(&mut r.chan_pending);
        if chans == 0 {
            return;
        }
        for ch in 1..MAX_CHANNELS {
            if chans & (1 << ch) != 0 {
                self.do_channel(r, ch);
            }
        }
        if self.status.load(Ordering::Acquire) != 0 {
            self.pend_gfx();
        }
    }

    fn after_doorbell(&self, r: &mut Rings) {
        self.retry_pending(r);
        if r.chan_pending != 0 {
            let (m, cv) = &self.poll;
            *m.lock().unwrap() = true;
            cv.notify_one();
        }
    }

    // ---- The display ----

    fn display_page(&self) -> *mut u8 {
        let pa = self.display_pa.load(Ordering::Acquire);
        if pa == 0 {
            std::ptr::null_mut()
        } else {
            self.phys(pa, GPAGE)
        }
    }

    fn display_command(&self, op: u32, a: &[u32]) {
        match op {
            1 if a.len() >= 2 => self.display_set_page((a[1] as u64) << 14),
            2 if a.len() >= 2 => self.display_ack(a[1]),
            8 if a.len() >= 10 => self.display_swap((a[3] as u64) << 32 | a[2] as u64, a),
            _ => {}
        }
    }

    fn display_set_page(&self, pa: u64) {
        let d = self.phys(pa, GPAGE);
        if d.is_null() {
            return;
        }
        self.display_pa.store(pa, Ordering::Release);
        let (w, h, mm_w, mm_h) = *DISPLAY.lock().unwrap();
        let put32 = |off: usize, v: u32| unsafe { std::ptr::write_unaligned(d.add(off) as *mut u32, v) };
        let putf = |off: usize, v: f32| unsafe { std::ptr::write_unaligned(d.add(off) as *mut f32, v) };
        put32(0x00, 1);
        // The same pixel density at any shape, unless the panel's size is known.
        let (wmm, hmm) = if mm_w != 0 && mm_h != 0 { (mm_w, mm_h) } else { (400, 400 * h / w) };
        put32(0x14, hmm << 16 | wmm);
        put32(0x18, 0x0100_0100);
        put32(0x1c, 0x400);
        put32(0x20, 3);
        putf(0x24, wmm as f32);
        putf(0x28, hmm as f32);
        put32(0x208, 1); // one mode:
        put32(0x210, h << 16 | w);
        let hz = std::env::var("HV_HZ").ok().and_then(|s| s.parse::<u32>().ok()).filter(|&r| r > 0).unwrap_or(60);
        put32(0x214, hz << 16);
        putf(0xa10, 1.0); // identity colour matrix
        putf(0xa24, 1.0);
        putf(0xa38, 1.0);
        unsafe { *d.add(0xa73) = 1 };
        put32(0x200, 1); // the mode list's sequence number, which the guest acks
        unsafe { *d.add(0xfa9) = 1 }; // ack pending
        put32(0xfc0, 1); // state: told the guest, waiting for the ack
        // Mode change: read when the guest sets its mask.
        unsafe { AtomicU32::from_ptr(d.add(0x100) as *mut u32) }.store(4, Ordering::Release);
    }

    fn display_ack(&self, seq: u32) {
        let d = self.display_page();
        if d.is_null() {
            return;
        }
        unsafe {
            std::ptr::write_unaligned(d.add(0xfbc) as *mut u32, seq);
            *d.add(0xfa9) = 0;
            std::ptr::write_unaligned(d.add(0xfc0) as *mut u32, 2);
        }
    }

    fn display_swap(&self, mapping: u64, a: &[u32]) {
        let d = self.display_page();
        if d.is_null() {
            return;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(a[4..8].as_ptr() as *const u8, d.add(0xf80), 16); // gamma table offset, length
            std::ptr::copy_nonoverlapping(a[8..10].as_ptr() as *const u8, d.add(0xf90), 8); // gamma entries, sum
        }
        let n = self.swaps.fetch_add(1, Ordering::Relaxed) + 1;
        unsafe {
            std::ptr::write_unaligned(d.add(0xf98) as *mut u32, n as u32);
            std::ptr::write_unaligned(d.add(0xfb0) as *mut u32, mapping as u32);
            AtomicU32::from_ptr(d.add(0x100) as *mut u32).fetch_or(2, Ordering::Release);
        }
        if self.log {
            eprintln!("hayate-vm: pvg: swap {n}: mapping {mapping}");
        }
    }

    // ---- Task memory: the root page holds {table page, depth}; each level has 4096 page numbers. ----

    fn task_leaf_page(&self, task: u32, off: u64) -> u32 {
        let Some(root_page) = self.task_root.get(task as usize).map(|r| r.load(Ordering::Acquire)).filter(|&p| p != 0) else {
            return 0;
        };
        let root = self.phys((root_page as u64) << 14, GPAGE) as *const u32;
        if root.is_null() {
            return 0;
        }
        let (mut page, depth) = unsafe { (std::ptr::read_volatile(root), std::ptr::read_volatile(root.add(1))) };
        if !(1..=3).contains(&depth) {
            return 0;
        }
        let vpn = off >> 14;
        for level in (0..depth).rev() {
            let t = if page != 0 { self.phys((page as u64) << 14, GPAGE) as *const u32 } else { std::ptr::null() };
            if t.is_null() {
                return 0;
            }
            page = unsafe { std::ptr::read_volatile(t.add(((vpn >> (12 * level)) & 0xfff) as usize)) } & 0x7fff_ffff; // bit 31 is a flag
        }
        page
    }

    fn task_read(&self, task: u32, mut off: u64, to: &mut [u8]) -> bool {
        let mut d = 0;
        while d < to.len() {
            let page = self.task_leaf_page(task, off);
            if page == 0 {
                return false;
            }
            let inp = off & 0x3fff;
            let c = ((GPAGE - inp) as usize).min(to.len() - d);
            let q = self.phys(((page as u64) << 14) + inp, c as u64);
            if q.is_null() {
                return false;
            }
            unsafe { std::ptr::copy_nonoverlapping(q, to[d..].as_mut_ptr(), c) };
            d += c;
            off += c as u64;
        }
        true
    }

    fn task_pages(&self, task: u32, first: u64, out: &mut [u32]) {
        out.fill(0);
        let Some(root_page) = self.task_root.get(task as usize).map(|r| r.load(Ordering::Acquire)).filter(|&p| p != 0) else {
            return;
        };
        let root = self.phys((root_page as u64) << 14, GPAGE) as *const u32;
        if root.is_null() {
            return;
        }
        let (top, depth) = unsafe { (std::ptr::read_volatile(root), std::ptr::read_volatile(root.add(1))) };
        if !(1..=3).contains(&depth) {
            return;
        }
        let n = out.len() as u64;
        let mut i = 0u64;
        while i < n {
            let vpn = first + i;
            let mut page = top;
            let mut level = depth - 1;
            while level >= 1 && page != 0 {
                let t = self.phys((page as u64) << 14, GPAGE) as *const u32;
                page = if t.is_null() { 0 } else { (unsafe { std::ptr::read_volatile(t.add(((vpn >> (12 * level)) & 0xfff) as usize)) }) & 0x7fff_ffff };
                level -= 1;
            }
            let leaf = if page != 0 { self.phys((page as u64) << 14, GPAGE) as *const u32 } else { std::ptr::null() };
            let inn = vpn & 0xfff;
            let run = (4096 - inn).min(n - i);
            if !leaf.is_null() {
                for k in 0..run {
                    out[(i + k) as usize] = unsafe { std::ptr::read_volatile(leaf.add((inn + k) as usize)) } & 0x7fff_ffff;
                }
            }
            i += run;
        }
    }

    // ---- The IOSurface mapper ----

    fn do_mapper(&self) {
        let m = self.metal();
        let (ring, size, want) = (self.io_regs[0].load(Ordering::Acquire), self.io_regs[1].load(Ordering::Acquire), self.io_regs[3].load(Ordering::Acquire));
        if !m.is_null() && size != 0 {
            let mut i = self.io_regs[4].load(Ordering::Acquire);
            while i < want {
                let e = self.phys(ring + (i % size) * 16, 16) as *const u32;
                if !e.is_null() && unsafe { std::ptr::read_volatile(e) } == 2 {
                    unsafe { pvg_vk::hv_pvg_metal_unmap(m, std::ptr::read_volatile(e.add(1))) };
                }
                i += 1;
            }
        }
        self.io_regs[4].store(want, Ordering::Release);
        self.gic.pend_spi(self.iosfc_intid);
    }

    /// A surface's descriptor (1 KB, or 0x200 from macOS 14's driver), from the mapper's table: a u32 per
    /// 16 KB of descriptors, physical address >> 12 with bit 0 meaning present.
    fn surface(&self, mapping: u32) -> *const u8 {
        let per: u32 = if self.old_driver.load(Ordering::Relaxed) { 32 } else { 16 };
        let size = 0x4000 / per;
        let table = self.io_regs[2].load(Ordering::Acquire);
        if table == 0 {
            return std::ptr::null();
        }
        let e = self.read32(table + (mapping / per) as u64 * 4);
        if e & 1 == 0 {
            return std::ptr::null();
        }
        self.phys((((e & !1) as u64) << 12) + (mapping % per) as u64 * size as u64, size as u64) as *const u8
    }
}

/// Retries channels stopped at a barrier, every millisecond while there are any.
fn poller(p: std::sync::Weak<PvgLite>) {
    loop {
        let Some(dev) = p.upgrade() else { return };
        {
            let (m, cv) = &dev.poll;
            let mut want = m.lock().unwrap();
            if !*want {
                let (w, _) = cv.wait_timeout(want, Duration::from_millis(100)).unwrap();
                want = w;
            }
            *want = false;
        }
        let mut r = dev.rings.lock().unwrap();
        dev.retry_pending(&mut r);
        let again = r.chan_pending != 0;
        drop(r);
        if again {
            *dev.poll.0.lock().unwrap() = true;
            drop(dev);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Gfx(Arc<PvgLite>);
struct Iosfc(Arc<PvgLite>);

impl Mmio for Gfx {
    fn read(&self, off: u64, _size: u8) -> u64 {
        let p = &self.0;
        match off {
            0x100c => {
                // The driver spins on this waiting for ring space.
                let mut r = p.rings.lock().unwrap();
                p.do_root(&mut r);
                r.root_rp as u64
            }
            0x1018 => {
                let s = p.status.swap(0, Ordering::AcqRel);
                if p.log && s != 0 {
                    eprintln!("hayate-vm: pvg: status read {s:#x}");
                }
                s as u64
            }
            0x122c => 1,
            0x1000..=0x1fff => p.regs[((off - 0x1000) / 4) as usize].load(Ordering::Acquire) as u64,
            _ => 0,
        }
    }

    fn write(&self, off: u64, v: u64, _size: u8) {
        let p = &self.0;
        if (0x1000..0x2000).contains(&off) {
            p.regs[((off - 0x1000) / 4) as usize].store(v as u32, Ordering::Release);
        }
        // Doorbells are answered here, on the vCPU that rang.
        match off {
            0x1008 => {
                let mut r = p.rings.lock().unwrap();
                p.do_root(&mut r);
                drop(r);
                p.pend_gfx();
            }
            0x1020 if v < MAX_CHANNELS as u64 => {
                let mut r = p.rings.lock().unwrap();
                p.do_channel(&mut r, v as u32);
                p.after_doorbell(&mut r);
                drop(r);
                if p.status.load(Ordering::Acquire) != 0 {
                    p.pend_gfx();
                }
            }
            0x1220 => {
                // The display's doorbell: the pointer moved.
                let m = p.metal();
                if !m.is_null() {
                    unsafe { pvg_vk::hv_pvg_metal_cursor_moved(m) };
                }
            }
            _ => {
                if p.log {
                    eprintln!("hayate-vm: pvg: write +{off:x} = {v:x}");
                }
            }
        }
    }

    fn name(&self) -> &str {
        "gfx"
    }
}

impl Mmio for Iosfc {
    fn read(&self, off: u64, _size: u8) -> u64 {
        match off {
            0x1028 => 1,
            0x1000..=0x103f => self.0.io_regs[((off - 0x1000) / 8) as usize].load(Ordering::Acquire),
            _ => 0,
        }
    }

    fn write(&self, off: u64, v: u64, _size: u8) {
        if (0x1000..0x1040).contains(&off) {
            self.0.io_regs[((off - 0x1000) / 8) as usize].store(v, Ordering::Release);
        }
        if self.0.log {
            eprintln!("hayate-vm: pvg: iosfc write +{off:x} = {v:x}");
        }
        if off == 0x1018 {
            self.0.do_mapper();
        }
    }

    fn name(&self) -> &str {
        "iosurface"
    }
}

// ---- What pvg-vk calls (pvg_lite.h's accessors) ----

unsafe fn dev<'a>(p: *mut HvPvgLite) -> &'a PvgLite {
    &*(p as *const PvgLite)
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_task_read(p: *mut HvPvgLite, task: u32, offset: u64, to: *mut c_void, length: u32) -> i32 {
    let s = std::slice::from_raw_parts_mut(to as *mut u8, length as usize);
    if dev(p).task_read(task, offset, s) {
        0
    } else {
        -1
    }
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_task_page(p: *mut HvPvgLite, task: u32, offset: u64) -> u32 {
    dev(p).task_leaf_page(task, offset)
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_task_pages(p: *mut HvPvgLite, task: u32, first: u64, n: u64, out: *mut u32) {
    dev(p).task_pages(task, first, std::slice::from_raw_parts_mut(out, n as usize));
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_page(p: *mut HvPvgLite, guest_page: u32) -> *mut u8 {
    dev(p).phys((guest_page as u64) << 14, GPAGE)
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_phys(p: *mut HvPvgLite, pa: u64, length: u64) -> *mut c_void {
    dev(p).phys(pa, length) as *mut c_void
}

/// A task's object list: where command 0x44 put it, or (macOS 14's driver, which never sends it) a fixed place.
#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_task_objects(p: *mut HvPvgLite, task: u32) -> u64 {
    let d = dev(p);
    if task as usize >= TASKS {
        return 0;
    }
    let o = d.task_objects[task as usize].load(Ordering::Acquire);
    if o == 0 && d.task_root[task as usize].load(Ordering::Acquire) != 0 {
        if !d.old_driver.swap(true, Ordering::Relaxed) {
            eprintln!("hayate-vm: pvg: an older guest GPU driver (no object list command): its own layouts");
        }
        return OLD_DRIVER_OBJECTS;
    }
    o
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_old_driver(p: *mut HvPvgLite) -> i32 {
    dev(p).old_driver.load(Ordering::Relaxed) as i32
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_task_objects_len(p: *mut HvPvgLite, task: u32) -> u32 {
    dev(p).task_objects_len.get(task as usize).map_or(0, |l| l.load(Ordering::Acquire))
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_surface(p: *mut HvPvgLite, mapping: u32) -> *const u8 {
    dev(p).surface(mapping)
}

#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_display_page(p: *mut HvPvgLite) -> *mut u8 {
    dev(p).display_page()
}

/// A display command (op 1 state page, 2 ack, 8 swap), in order on the replayer's worker.
#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_command(p: *mut HvPvgLite, cmd: *const u32, len: u32) {
    let w = std::slice::from_raw_parts(cmd, len as usize / 4);
    if w.is_empty() {
        return;
    }
    let op = w[0] & 0xffff;
    let skip = (w[0] >> 16) as usize * 2;
    let mut a = w.get(3 + skip..).unwrap_or(&[]).to_vec();
    let given = a.len();
    a.resize(a.len().max(32), 0);
    let need = match op {
        1 | 2 => 2,
        8 => 4,
        _ => return,
    };
    if given >= need {
        dev(p).display_command(op, &a);
    }
}

/// A stamp the replayer finished: the guest sees it, and the gfx interrupt goes now (from this thread:
/// the GIC wakes the vCPU), for the guest waits for this between the many batches of a frame.
#[no_mangle]
pub unsafe extern "C" fn hv_pvg_lite_complete(p: *mut HvPvgLite, ch: u32, stamp: u32) {
    let d = dev(p);
    let buf = (d.reg(0x1030) as u64) << 14;
    if buf != 0 {
        if let Some(s) = d.guest32(buf + 4 * ch as u64) {
            s.store(stamp, Ordering::Release);
        }
    }
    d.status.fetch_or(1 << ch, Ordering::AcqRel);
    d.pend_gfx();
    if d.log {
        eprintln!("hayate-vm: pvg: complete ch {ch} stamp {stamp:x} (buf {buf:#x})");
    }
}

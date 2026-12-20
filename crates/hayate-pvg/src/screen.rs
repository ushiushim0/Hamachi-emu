//! What the display shows: on a swap (op 8) the surface it names is read from guest memory, where the
//! runtime has written back what the GPU drew (pvg_metal.m's `present:`). With an Android window
//! (`hv_pvg_metal_set_layer`, an `ANativeWindow *` from the app) each frame goes to it with the
//! pointer drawn over it, as pvg_metal.m's `drawCursor` does. `HV_PVG_SHOT=PREFIX` keeps it as
//! PREFIX-NNNN.png every `HV_PVG_SHOT_SECS` seconds (5 by default) it has changed.

use crate::lite::Lite;
use crate::objects::Surface;
use std::ffi::c_void;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 'RGhA': RGBA half floats, 8 bytes a pixel; 'l10r': BGR10A2, 4 bytes; else BGRA, 4 bytes.
const RGHA: u32 = u32::from_be_bytes(*b"RGhA");
const L10R: u32 = u32::from_be_bytes(*b"l10r");

#[repr(C)]
struct NativeWindowBuffer {
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    bits: *mut c_void,
    reserved: [u32; 6],
}

#[cfg(target_os = "android")]
#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_setBuffersGeometry(window: *mut c_void, width: i32, height: i32, format: i32) -> i32;
    fn ANativeWindow_lock(window: *mut c_void, buffer: *mut NativeWindowBuffer, dirty: *mut ARect) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut c_void) -> i32;
}
#[cfg(not(target_os = "android"))]
unsafe fn ANativeWindow_setBuffersGeometry(_: *mut c_void, _: i32, _: i32, _: i32) -> i32 {
    -1
}
#[cfg(not(target_os = "android"))]
unsafe fn ANativeWindow_lock(_: *mut c_void, _: *mut NativeWindowBuffer, _: *mut ARect) -> i32 {
    -1
}
#[cfg(not(target_os = "android"))]
unsafe fn ANativeWindow_unlockAndPost(_: *mut c_void) -> i32 {
    -1
}

/// Android's `ARect`: a window lock's dirty bounds in, and on return what must be drawn (all of the
/// buffer where it could not keep the rest from the last one).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ARect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// `WINDOW_FORMAT_RGBA_8888`.
const RGBA_8888: i32 = 1;

/// The app's window, set and cleared from any thread; frames are written to it under the lock, so
/// once a clear has returned the app may release the window.
#[derive(Clone, Default)]
pub struct Window(pub Arc<Mutex<WindowState>>);

#[derive(Default)]
pub struct WindowState {
    pub window: usize,
    size: (u32, u32),
    /// What the window shows now (`draw`): a frame again with the pointer where it was is not
    /// drawn again, and a pointer's move redraws only the pointer's old and new boxes.
    drawn: Option<Drawn>,
    swapchain: Option<crate::swapchain::SwapchainPresenter>,
    swapchain_failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Drawn {
    serial: u64,
    cursor: Option<CursorAt>,
}

/// The pointer as drawn on a frame: its box (unclipped) and its picture's fingerprint and scale.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CursorAt {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    print: u64,
}

impl Window {
    /// Initializes direct Vulkan swapchain presentation on this window when supported.
    pub fn init_swapchain(&self, device: metal2vulkan_runtime::Device, queue: metal2vulkan_runtime::CommandQueue) {
        if std::env::var_os("HV_PVG_NO_SWAPCHAIN").is_some() {
            return;
        }
        match crate::swapchain::SwapchainPresenter::new(device, queue) {
            Ok(sc) => {
                let mut s = self.0.lock().unwrap();
                s.swapchain = Some(sc);
                s.swapchain_failed = false;
            }
            Err(e) => {
                eprintln!("hengevm: pvg-vk: swapchain unavailable ({e}); using ANativeWindow_lock");
            }
        }
    }

    /// A new window (or none): its buffers are sized again at the next frame.
    pub fn set(&self, window: usize) {
        let mut s = self.0.lock().unwrap();
        if s.window != window {
            if let Some(sc) = s.swapchain.as_mut() {
                sc.detach_window();
            }
            s.swapchain_failed = false;
        }
        s.window = window;
        s.size = (0, 0);
        s.drawn = None;
    }
}

fn half_to_f32(h: u16) -> f32 {
    let (sign, exp, frac) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as u32, (h & 0x3ff) as u32);
    let bits = match exp {
        0 if frac == 0 => sign << 31,
        0 => {
            let mut e: i32 = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            (sign << 31) | ((e as u32) << 23) | ((f & 0x3ff) << 13)
        }
        0x1f => (sign << 31) | 0x7f80_0000 | (frac << 13),
        _ => (sign << 31) | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(bits)
}

/// A half's display byte, the value passed through as pvg_metal.m's default (`HV_PVG_HALF=encoded`).
pub fn half_byte(h: u16) -> u8 {
    let v = half_to_f32(h);
    if v.is_nan() || v <= 0.0 { 0 } else if v >= 1.0 { 255 } else { (v * 255.0 + 0.5) as u8 }
}

/// `half_byte` of every half: a present converts a 1920x1080 RGBA16Float frame through it.
fn half_table() -> &'static [u8; 65536] {
    static T: std::sync::OnceLock<Box<[u8; 65536]>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0u8; 65536]);
        for (h, b) in t.iter_mut().enumerate() {
            *b = half_byte(h as u16);
        }
        t
    })
}

/// Time in `present` (the frame converted into `pixels`) and `show` (to the window), nanoseconds.
pub static PRESENT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SHOW_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// RGBA pixels (the window's order) as BGRA, for the PNG writers.
/// A frame's bytes (8-bit RGBA words): converted on the CPU into a `Vec`, or the GPU's buffer.
pub trait Bytes: Send + Sync {
    fn bytes(&self) -> &[u8];
    fn vk_buffer(&self) -> Option<(ash::vk::Buffer, u64)> {
        None
    }
}

impl Bytes for Vec<u8> {
    fn bytes(&self) -> &[u8] {
        self
    }
}

pub fn bgra_of(rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    for px in out.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    out
}

/// The pointer's picture: premultiplied BGRA.
pub(crate) struct Cursor {
    pub(crate) bits: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: u32,
    pub(crate) hot: (i32, i32),
    pub(crate) print: u64,
}

pub struct Screen {
    pub width: u32,
    pub height: u32,
    /// RGBA, alpha 255: the window's own order, so a show copies rows.
    /// The newest frame, shared with the display thread rather than copied to it.
    pub pixels: Arc<dyn Bytes>,
    /// The CPU's buffer `pixels` is, if it is one (it goes back to the spares after).
    own: Option<Arc<Vec<u8>>>,
    /// Frames' buffers for the next frames: one the display thread no longer holds is filled again.
    spare: Vec<Arc<Vec<u8>>>,
    pub frames: u64,
    pub window: Window,
    cursor: Option<Arc<Cursor>>,
    cursor_shown: bool,
    cursor_scale: i32,
    shot: Option<String>,
    every: f64,
    last_shot: Option<Instant>,
    shots: u32,
    shot_frame: u64,
    /// The display thread's frame, and the frame number last handed to it.
    display: Arc<Display>,
    published: u64,
    /// HV_PVG_FRAME_LOG: signatures of the last frames shown, to catch an older frame shown again.
    sigs: Option<std::collections::VecDeque<u64>>,
    repeats: u64,
    /// HV_PVG_FRAME_LOG: the surface each recent frame came from (`presenting` at the time), and
    /// the frame before the current one (HV_PVG_FRAME_DUMP=DIR writes both for the first repeats).
    pub presenting: u64,
    from_surfaces: std::collections::VecDeque<u64>,
    prev_pixels: Option<Arc<dyn Bytes>>,
}

impl Screen {
    pub fn new(window: Window) -> Screen {
        let shot = std::env::var("HV_PVG_SHOT").ok().filter(|s| !s.is_empty());
        let every = std::env::var("HV_PVG_SHOT_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5.0);
        let cursor_scale = std::env::var("HV_CURSOR_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(2).clamp(1, 4);
        let display = Arc::new(Display { frame: Mutex::new(Frame::default()), wake: std::sync::Condvar::new() });
        {
            let (display, window) = (display.clone(), window.clone());
            let _ = std::thread::Builder::new().name("hengevm.display".into()).spawn(move || display_thread(display, window));
        }
        Screen {
            width: 0,
            height: 0,
            pixels: Arc::new(Vec::new()),
            own: None,
            spare: Vec::new(),
            frames: 0,
            window,
            cursor: None,
            cursor_shown: false,
            cursor_scale,
            shot,
            every,
            last_shot: None,
            shots: 0,
            shot_frame: 0,
            display,
            published: 0,
            sigs: std::env::var_os("HV_PVG_FRAME_LOG").map(|_| Default::default()),
            repeats: 0,
            presenting: 0,
            from_surfaces: Default::default(),
            prev_pixels: None,
        }
    }

    /// A frame already converted (the GPU's 8-bit RGBA words, `w` x `h`), shown.
    pub fn present_rgba8(&mut self, rgba: &[u8], w: u32, h: u32, lite: &Lite) {
        let t = Instant::now();
        let mut v = self.buffer();
        v.clear();
        v.extend_from_slice(rgba);
        self.keep(v);
        self.width = w;
        self.height = h;
        self.frames += 1;
        crate::objects::spent(&PRESENT_NS, t);
        self.note_frame("rgba8");
        self.show(lite);
        self.maybe_shoot();
    }

    /// Reads a surface the guest swapped to, and shows it.
    pub fn present(&mut self, s: &Surface, lite: &Lite) {
        let (w, h, row) = (s.width as usize, s.height as usize, s.row as usize);
        let half = s.fourcc == RGHA;
        let l10r = s.fourcc == L10R;
        let bpp = if half { 8 } else { 4 };
        let need = s.first as usize + row * h.saturating_sub(1) + w * bpp;
        if w == 0 || h == 0 || need > s.mapping.len {
            return;
        }
        let t = Instant::now();
        // The GPU's copy: what the last exec drew, and what the guest's CPU drew synced in before it.
        let src = unsafe { std::slice::from_raw_parts(s.bytes().add(s.first as usize), need - s.first as usize) };
        let mut pixels = self.buffer();
        pixels.resize(w * h * 4, 0);
        let table = half_table();
        let band = h.div_ceil(4);
        let bands = h.div_ceil(band);
        let src_addr = src.as_ptr() as usize;
        let src_len = src.len();
        let dst_addr = pixels.as_mut_ptr() as usize;
        crate::objects::parallel_for_chunks(bands, |b| {
            let y0 = b * band;
            let y1 = ((b + 1) * band).min(h);
            let src_slice = unsafe { std::slice::from_raw_parts(src_addr as *const u8, src_len) };
            for y in y0..y1 {
                let out = unsafe { std::slice::from_raw_parts_mut((dst_addr as *mut u8).add(y * w * 4), w * 4) };
                let line = &src_slice[y * row..];
                if half {
                    for (x, o) in out.chunks_exact_mut(4).enumerate() {
                        let p = u64::from_le_bytes(line[x * 8..x * 8 + 8].try_into().unwrap());
                        o.copy_from_slice(&[table[p as u16 as usize], table[(p >> 16) as u16 as usize], table[(p >> 32) as u16 as usize], 255]);
                    }
                } else if l10r {
                    for (o, p) in out.chunks_exact_mut(4).zip(line[..w * 4].chunks_exact(4)) {
                        let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                        o.copy_from_slice(&[
                            (((v >> 20) & 0x3ff) * 255 / 1023) as u8,
                            (((v >> 10) & 0x3ff) * 255 / 1023) as u8,
                            ((v & 0x3ff) * 255 / 1023) as u8,
                            255,
                        ]);
                    }
                } else {
                    for (o, p) in out.chunks_exact_mut(4).zip(line[..w * 4].chunks_exact(4)) {
                        o.copy_from_slice(&[p[2], p[1], p[0], 255]);
                    }
                }
            }
        });
        self.keep(pixels);
        crate::objects::spent(&PRESENT_NS, t);
        self.width = w as u32;
        self.height = h as u32;
        self.frames += 1;
        self.note_frame("cpu");
        self.show(lite);
        self.maybe_shoot();
    }

    /// Op 4: a new pointer picture in the kernel task's memory, premultiplied BGRA:
    /// `{port, 0, u64 offset, mapped length, u64 stride, u16 width, height, hot x, hot y, sum}`.
    pub fn cursor_glyph(&mut self, a: &[u32], lite: &Lite) {
        if a.len() * 4 < 0x2c {
            return;
        }
        let b: Vec<u8> = a.iter().flat_map(|w| w.to_le_bytes()).collect();
        let u16_at = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let off = (a[3] as u64) << 32 | a[2] as u64;
        let stride = (a[7] as u64) << 32 | a[6] as u64;
        let (w, h, hx, hy) = (u16_at(0x20) as u32, u16_at(0x22) as u32, u16_at(0x24) as i32, u16_at(0x26) as i32);
        if w == 0 || h == 0 || w > 512 || h > 512 || stride < w as u64 * 4 || stride > 8192 {
            return;
        }
        match lite.task_read(0, off, (stride * h as u64) as usize) {
            Some(bits) => {
                if self.cursor.is_none() {
                    eprintln!("hengevm: pvg-vk: pointer picture {w}x{h}, hot spot {hx},{hy}");
                }
                let print = crate::objects::fingerprint(&bits);
                self.cursor = Some(Arc::new(Cursor { bits, width: w, height: h, stride: stride as u32, hot: (hx, hy), print }));
                self.show(lite);
            }
            None => eprintln!("hengevm: pvg-vk: pointer picture {w}x{h} at {off:#x} (stride {stride}) is not readable"),
        }
    }

    /// The pointer's picture and whether it shows, for a saved state (`state.rs`), behind their length.
    pub fn save_cursor(&self, out: &mut Vec<u8>) {
        let mut v = vec![self.cursor_shown as u8];
        if let Some(c) = &self.cursor {
            for x in [c.width, c.height, c.stride, c.hot.0 as u32, c.hot.1 as u32] {
                v.extend_from_slice(&x.to_le_bytes());
            }
            v.extend_from_slice(&c.bits);
        }
        out.extend_from_slice(&(v.len() as u64).to_le_bytes());
        out.extend_from_slice(&v);
    }

    pub fn load_cursor(&mut self, b: &[u8]) {
        self.cursor_shown = b.first().is_some_and(|&s| s != 0);
        if b.len() > 21 {
            let at = |i: usize| u32::from_le_bytes(b[1 + i * 4..5 + i * 4].try_into().unwrap());
            let (width, height, stride, bits) = (at(0), at(1), at(2), b[21..].to_vec());
            if stride as usize >= width as usize * 4 && bits.len() >= stride as usize * height as usize {
                let print = crate::objects::fingerprint(&bits);
                self.cursor = Some(Arc::new(Cursor { bits, width, height, stride, hot: (at(3) as i32, at(4) as i32), print }));
            }
        }
    }

    /// Op 5: `{.., shown}`.
    pub fn cursor_show(&mut self, shown: bool, lite: &Lite) {
        if shown != self.cursor_shown {
            eprintln!("hengevm: pvg-vk: pointer {} at {:?}", if shown { "shown" } else { "hidden" }, lite.pointer());
        }
        self.cursor_shown = shown;
        self.show(lite);
    }

    /// The frame (if a present made a new one since) and the pointer, handed to the display thread, which
    /// draws them to the window: a window's buffer is waited for there, not on the replay's thread.
    pub fn show(&mut self, lite: &Lite) {
        let mut f = self.display.frame.lock().unwrap();
        if self.published != self.frames {
            self.published = self.frames;
            f.pixels = self.pixels.clone();
            f.serial = self.frames;
            f.width = self.width;
            f.height = self.height;
        }
        f.cursor = self.cursor.clone();
        f.cursor_shown = self.cursor_shown;
        f.cursor_scale = self.cursor_scale;
        f.lite = Some(*lite);
        f.new = true;
        self.display.wake.notify_one();
    }

    /// A buffer for the next frame: a spare that neither the display thread nor its frame holds
    /// still, or a new one.
    fn buffer(&mut self) -> Vec<u8> {
        match self.spare.iter().position(|b| Arc::strong_count(b) == 1) {
            Some(i) => Arc::try_unwrap(self.spare.swap_remove(i)).unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// `v` is the newest frame; the one before it becomes a spare (at most four are kept).
    fn keep(&mut self, v: Vec<u8>) {
        let v = Arc::new(v);
        self.pixels = v.clone();
        if let Some(old) = self.own.replace(v) {
            if self.spare.len() < 2 {
                self.spare.push(old);
            }
        }
    }

    /// A frame the GPU converted, shown from its own buffer (no copy here).
    pub fn present_gpu(&mut self, frame: Arc<dyn Bytes>, w: u32, h: u32, lite: &Lite) {
        self.pixels = frame;
        if let Some(old) = self.own.take() {
            if self.spare.len() < 2 {
                self.spare.push(old);
            }
        }
        self.width = w;
        self.height = h;
        self.frames += 1;
        self.note_frame("gpu");
        self.show(lite);
        self.maybe_shoot();
    }

    /// HV_PVG_FRAME_LOG: a frame equal to one shown 2..16 frames before (but not to the last one)
    /// is a step back in time on the screen: logged, with where it came from.
    fn note_frame(&mut self, from: &str) {
        let Some(sigs) = self.sigs.as_mut() else { return };
        let px = self.pixels.bytes();
        let (w, h) = (self.width as usize, self.height as usize);
        if px.len() < w * h * 4 || w == 0 || h == 0 {
            return;
        }
        let mut sig = 0xcbf2_9ce4_8422_2325u64;
        for gy in 0..64 {
            let y = gy * h / 64;
            for gx in 0..64 {
                let x = gx * w / 64;
                let o = (y * w + x) * 4;
                sig = (sig ^ u32::from_le_bytes([px[o], px[o + 1], px[o + 2], px[o + 3]]) as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        let back = sigs.iter().rev().position(|&s| s == sig);
        self.from_surfaces.push_back(self.presenting);
        if self.from_surfaces.len() > 8 {
            self.from_surfaces.pop_front();
        }
        if let Some(k) = back.filter(|&k| k >= 1) {
            self.repeats += 1;
            if self.repeats <= 200 || self.repeats % 100 == 0 {
                let from_s: Vec<String> = self.from_surfaces.iter().map(|m| format!("{:x}", m & 0xffff_ffff)).collect();
                eprintln!("hengevm: pvg-vk: frame {} ({from}) repeats the frame {} back ({} repeats so far); surfaces {}", self.frames, k + 1, self.repeats, from_s.join(" "));
            }
            if self.repeats <= 6 {
                if let Some(dir) = std::env::var_os("HV_PVG_FRAME_DUMP") {
                    let dir = std::path::PathBuf::from(dir);
                    let (w32, h32) = (self.width, self.height);
                    let _ = write_png(&dir.join(format!("rep{}-cur.png", self.repeats)).to_string_lossy(), w32, h32, &bgra_of(self.pixels.bytes()));
                    if let Some(p) = self.prev_pixels.as_ref() {
                        let _ = write_png(&dir.join(format!("rep{}-prev.png", self.repeats)).to_string_lossy(), w32, h32, &bgra_of(p.bytes()));
                    }
                }
            }
        }
        let sigs = self.sigs.as_mut().unwrap();
        sigs.push_back(sig);
        if sigs.len() > 16 {
            sigs.pop_front();
        }
        if env_on!("HV_PVG_FRAME_DUMP") {
            self.prev_pixels = Some(self.pixels.clone());
        }
    }

    fn maybe_shoot(&mut self) {
        let Some(prefix) = self.shot.clone() else { return };
        let due = self.last_shot.is_none_or(|t| t.elapsed().as_secs_f64() >= self.every);
        if !due || self.frames == self.shot_frame {
            return;
        }
        self.last_shot = Some(Instant::now());
        self.shot_frame = self.frames;
        let path = format!("{prefix}-{:04}.png", self.shots);
        self.shots += 1;
        match write_png(&path, self.width, self.height, &bgra_of(self.pixels.bytes())) {
            Ok(()) => eprintln!("hengevm: pvg-vk: screen {}x{} written to {path}", self.width, self.height),
            Err(e) => eprintln!("hengevm: pvg-vk: {path}: {e}"),
        }
    }
}

/// What the display thread draws next: the newest frame and the pointer.
struct Frame {
    pixels: Arc<dyn Bytes>,
    /// The frame's number (`Screen::frames`): buffers are reused, so not their address.
    serial: u64,
    width: u32,
    height: u32,
    cursor: Option<Arc<Cursor>>,
    cursor_shown: bool,
    cursor_scale: i32,
    lite: Option<Lite>,
    /// Something to draw since the thread last took it.
    new: bool,
    quit: bool,
}

impl Default for Frame {
    fn default() -> Frame {
        Frame { pixels: Arc::new(Vec::new()), serial: 0, width: 0, height: 0, cursor: None, cursor_shown: false, cursor_scale: 0, lite: None, new: false, quit: false }
    }
}

struct Display {
    frame: Mutex<Frame>,
    wake: std::sync::Condvar,
}

/// The display thread: the newest frame to the window whenever one is handed over, frames in between
/// dropped (the window's buffers, which its lock waits for, pace it rather than the replay).
fn display_thread(display: Arc<Display>, window: Window) {
    let mut front = Frame::default();
    loop {
        {
            let mut f = display.frame.lock().unwrap();
            while !f.new && !f.quit {
                f = display.wake.wait(f).unwrap();
            }
            if f.quit {
                return;
            }
            f.new = false;
            front.pixels = f.pixels.clone();
            front.serial = f.serial;
            front.width = f.width;
            front.height = f.height;
            front.cursor = f.cursor.clone();
            front.cursor_shown = f.cursor_shown;
            front.cursor_scale = f.cursor_scale;
            front.lite = f.lite;
        }
        if let Some(lite) = front.lite {
            draw(&window, &front, &lite);
        }
        // Not kept while idle: the frame buffer goes back to the conversion's pool.
        front.pixels = Arc::new(Vec::new());
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.display.frame.lock().unwrap().quit = true;
        self.display.wake.notify_one();
    }
}

/// The frame with the pointer over it, to the app's window (if it has one): the display thread's work.
/// Only what changed is written: nothing when the window already shows this frame with the pointer
/// where it is now, and the pointer's old and new boxes alone when only the pointer changed (the
/// window keeps the rest from its last buffer, `ANativeWindow_lock`'s dirty bounds). A whole frame
/// is 7.6 MB of copying at 1456x1312 (`show` in the time line).
fn draw(window: &Window, f: &Frame, lite: &Lite) {
    let (w, h) = (f.width, f.height);
    if w == 0 || h == 0 {
        return;
    }
    let mut state = window.0.lock().unwrap();
    if state.window == 0 {
        return;
    }
    let win = state.window as *mut c_void;
    if state.size != (w, h) {
        unsafe { ANativeWindow_setBuffersGeometry(win, w as i32, h as i32, RGBA_8888) };
        state.size = (w, h);
        state.drawn = None;
    }
    // The pointer, where the display page says it is (pvg_metal.m's drawCursor), bigger than the guest draws it.
    let shown = f.cursor_shown || lite.pointer_flag();
    if env_on!("HV_PVG_POINTER_LOG") {
        static LAST: std::sync::Mutex<Option<(Instant, Option<(i32, i32)>)>> = std::sync::Mutex::new(None);
        let now = lite.pointer();
        let mut last = LAST.lock().unwrap();
        if last.is_none_or(|(t, at)| at != now && t.elapsed().as_millis() >= 500) {
            eprintln!("hengevm: pvg-vk: pointer {now:?} on a {w}x{h} frame");
            *last = Some((Instant::now(), now));
        }
    }
    let cursor = f.cursor.as_deref().filter(|_| shown);
    let at = cursor.zip(lite.pointer()).map(|(c, (px, py))| {
        let sc = f.cursor_scale;
        CursorAt {
            x: px - c.hot.0 * sc,
            y: py - c.hot.1 * sc,
            w: c.width as i32 * sc,
            h: c.height as i32 * sc,
            print: c.print ^ (sc as u64) << 56 ^ (c.stride as u64) << 40,
        }
    });
    let now = Drawn { serial: f.serial, cursor: at };
    if state.drawn == Some(now) {
        return;
    }
    if !state.swapchain_failed {
        let win_id = state.window;
        if let Some(sc) = state.swapchain.as_mut() {
            let t = Instant::now();
            let c_arg = cursor.zip(lite.pointer()).map(|(c, (px, py))| (c, px, py, f.cursor_scale));
            match sc.present(win_id, &f.pixels, w, h, c_arg) {
                Ok(()) => {
                    state.drawn = Some(now);
                    crate::objects::spent(&SHOW_NS, t);
                    return;
                }
                Err(e) => {
                    eprintln!("hengevm: pvg-vk: swapchain present failed ({e}); falling back to ANativeWindow_lock");
                    sc.detach_window();
                    state.swapchain_failed = true;
                }
            }
        }
    }
    let (fw, fh) = (w as i32, h as i32);
    let whole = ARect { left: 0, top: 0, right: fw, bottom: fh };
    let clip = |r: ARect| ARect { left: r.left.max(0), top: r.top.max(0), right: r.right.min(fw), bottom: r.bottom.min(fh) };
    let boxed = |c: Option<CursorAt>| c.map(|c| clip(ARect { left: c.x, top: c.y, right: c.x + c.w, bottom: c.y + c.h })).filter(|r| r.left < r.right && r.top < r.bottom);
    let mut dirty = match state.drawn {
        Some(d) if d.serial == f.serial => match (boxed(d.cursor), boxed(at)) {
            (Some(a), Some(b)) => ARect { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) },
            (Some(a), None) | (None, Some(a)) => a,
            // Off the frame before and now: nothing on the window changes.
            (None, None) => {
                state.drawn = Some(now);
                return;
            }
        },
        _ => whole,
    };
    let mut buf = NativeWindowBuffer { width: 0, height: 0, stride: 0, format: 0, bits: std::ptr::null_mut(), reserved: [0; 6] };
    if unsafe { ANativeWindow_lock(win, &mut buf, &mut dirty) } != 0 || buf.bits.is_null() {
        state.drawn = None;
        return;
    }
    let t = Instant::now();
    let (bw, bh) = ((buf.width as u32).min(w) as usize, (buf.height as u32).min(h) as usize);
    // What the lock says must be drawn (all of it where the window could not keep its last buffer).
    let (l, top) = (dirty.left.clamp(0, bw as i32) as usize, dirty.top.clamp(0, bh as i32) as usize);
    let (r, bottom) = (dirty.right.clamp(0, bw as i32) as usize, dirty.bottom.clamp(0, bh as i32) as usize);
    let dst = buf.bits as *mut u8;
    let px = f.pixels.bytes();
    if l < r {
        for y in top..bottom {
            let at = y * w as usize * 4;
            let Some(src) = px.get(at + l * 4..at + r * 4) else { break };
            let out = unsafe { std::slice::from_raw_parts_mut(dst.add((y * buf.stride as usize + l) * 4), (r - l) * 4) };
            out.copy_from_slice(src);
        }
    }
    if let (Some(c), Some(a)) = (cursor, at) {
        let sc = f.cursor_scale;
        for ty in a.y.max(top as i32)..(a.y + a.h).min(bottom as i32) {
            let row = &c.bits[((ty - a.y) / sc) as usize * c.stride as usize..];
            for tx in a.x.max(l as i32)..(a.x + a.w).min(r as i32) {
                let s = &row[((tx - a.x) / sc) as usize * 4..((tx - a.x) / sc) as usize * 4 + 4];
                let keep = 255 - s[3] as u32;
                let o = unsafe { std::slice::from_raw_parts_mut(dst.add(ty as usize * buf.stride as usize * 4 + tx as usize * 4), 4) };
                // window bytes are RGBA; the glyph is BGRA
                o[0] = (s[2] as u32 + (o[0] as u32 * keep + 127) / 255).min(255) as u8;
                o[1] = (s[1] as u32 + (o[1] as u32 * keep + 127) / 255).min(255) as u8;
                o[2] = (s[0] as u32 + (o[2] as u32 * keep + 127) / 255).min(255) as u8;
            }
        }
    }
    unsafe { ANativeWindow_unlockAndPost(win) };
    // A buffer smaller than the frame (a resize under way) showed only part of it: drawn whole again.
    state.drawn = (bw == w as usize && bh == h as usize).then_some(now);
    crate::objects::spent(&SHOW_NS, t);
}


fn crc32(data: &[u8], mut crc: u32) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..], 0);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// An RGB PNG of BGRA pixels, its image data in stored (uncompressed) deflate blocks.
pub fn write_png(path: &str, w: u32, h: u32, bgra: &[u8]) -> std::io::Result<()> {
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        for px in bgra[y * w as usize * 4..(y + 1) * w as usize * 4].chunks_exact(4) {
            raw.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        let len = block.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    std::fs::File::create(path)?.write_all(&png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_byte(0x3c00), 255);
        assert_eq!(half_byte(0x0000), 0);
        assert_eq!(half_byte(0x3800), 128);
    }

    #[test]
    fn png_crc() {
        assert_eq!(crc32(b"IEND", 0), 0xae42_6082);
    }
}

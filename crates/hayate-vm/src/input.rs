//! The Mac's keyboard and pointer, as the host sends them: the xHCI controller's USB keyboard and
//! its absolute pointing device (the touch screen; hayate-board's xhci.rs). macOS listens to these,
//! not to virtio-input (Henge found the same: typing worked only once a USB keyboard was there).
//!
//! The pointer is absolute: the host keeps its position in the Mac's screen pixels, so relative
//! movement (a trackpad, a mouse, the input FIFO's `m`) moves it from where it is, and a touch puts
//! it where the finger is.

use hayate_board::xhci::Xhci;
use std::sync::{Arc, Mutex, OnceLock};

/// The input devices, once the board made them.
pub static INPUT: OnceLock<Arc<Input>> = OnceLock::new();

/// The Mac's screen in pixels, for the pointer's range (set before the board starts; default 1920x1080).
static SCREEN: Mutex<(u32, u32)> = Mutex::new((1920, 1080));

pub fn set_screen(width: u32, height: u32) {
    *SCREEN.lock().unwrap() = (width.max(1), height.max(1));
}

pub fn screen() -> (u32, u32) {
    *SCREEN.lock().unwrap()
}

struct Pointer {
    x: i32,
    y: i32,
    buttons: u8,
}

pub struct Input {
    xhci: Arc<Xhci>,
    pointer: Mutex<Pointer>,
}

impl Input {
    pub fn new(xhci: Arc<Xhci>) -> Arc<Input> {
        let (w, h) = screen();
        Arc::new(Input { xhci, pointer: Mutex::new(Pointer { x: w as i32 / 2, y: h as i32 / 2, buttons: 0 }) })
    }

    pub fn xhci(&self) -> &Arc<Xhci> {
        &self.xhci
    }

    /// A key by its Linux input code (KEY_A = 30).
    pub fn key(&self, code: u16, down: bool) {
        self.xhci.key_linux(code, down);
    }

    fn send(&self, p: &Pointer) {
        let (w, h) = screen();
        let ax = (p.x.clamp(0, w as i32 - 1) as u64 * 32767 / (w as u64 - 1).max(1)) as u16;
        let ay = (p.y.clamp(0, h as i32 - 1) as u64 * 32767 / (h as u64 - 1).max(1)) as u16;
        static SENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 && std::env::var_os("HV_XHCI_LOG").is_some() {
            eprintln!("hayate: input: pointer ({}, {}) buttons {} -> tablet ({ax}, {ay})", p.x, p.y, p.buttons);
        }
        self.xhci.tablet(ax, ay, p.buttons);
    }

    /// The pointer to `(x, y)` of the Mac's screen.
    pub fn pointer_to(&self, x: i32, y: i32) {
        let (w, h) = screen();
        let mut p = self.pointer.lock().unwrap();
        p.x = x.clamp(0, w as i32 - 1);
        p.y = y.clamp(0, h as i32 - 1);
        self.send(&p);
    }

    /// The pointer moved by `(dx, dy)` of the Mac's pixels.
    pub fn pointer_by(&self, dx: i32, dy: i32) {
        let (w, h) = screen();
        let mut p = self.pointer.lock().unwrap();
        p.x = (p.x + dx).clamp(0, w as i32 - 1);
        p.y = (p.y + dy).clamp(0, h as i32 - 1);
        self.send(&p);
    }

    pub fn position(&self) -> (i32, i32) {
        let p = self.pointer.lock().unwrap();
        (p.x, p.y)
    }

    /// `button`: 0 left, 1 right, 2 middle.
    pub fn button(&self, button: u8, down: bool) {
        let bit = 1u8 << button.min(2);
        let mut p = self.pointer.lock().unwrap();
        if down {
            p.buttons |= bit;
        } else {
            p.buttons &= !bit;
        }
        self.send(&p);
    }

    /// Wheel steps: up and right positive.
    pub fn wheel(&self, mut vertical: i32, mut horizontal: i32) {
        while vertical != 0 || horizontal != 0 {
            let v = vertical.clamp(-127, 127);
            let h = horizontal.clamp(-127, 127);
            self.xhci.tablet_wheel(v as i8, h as i8);
            vertical -= v;
            horizontal -= h;
        }
    }
}

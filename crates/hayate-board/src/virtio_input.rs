//! Virtio-input keyboard and mouse devices (virtio device type 18), ported from Henge's
//! `devices/virtio_input.c`.
//!
//! Uses Linux evdev event codes as macOS's `AppleVirtIOInput` drivers expect:
//! - Keyboard: `EV_KEY` bits `1..0x100` (all keys, no mouse buttons)
//! - Mouse: `INPUT_PROP_POINTER`, `EV_KEY` left/right/middle buttons, `EV_REL` X/Y/wheel/hwheel
//!
//! Host UI threads inject events via [`VirtioInput::send`] (or the typed helpers `send_key`,
//! `send_rel_move`, `send_button`, `send_wheel`), and [`VirtioInput::poll`] delivers queued events
//! into the guest's `eventq` buffers.

use std::sync::{Arc, Mutex};

use crate::pcie::{PciFunction, PciIntx};
use crate::virtio::{PopResult, VirtioPci, VirtioState};
use crate::GuestMem;

/// Input device personality (matches Henge's `HV_VINPUT_KEYBOARD` / `HV_VINPUT_MOUSE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtioInputKind {
    Keyboard,
    Mouse,
}

/// Linux input event types and codes used by virtio-input.
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;

pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_HWHEEL: u16 = 6;
pub const REL_WHEEL: u16 = 8;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;

/// Number of events buffered between host UI injection and guest delivery.
pub const VINPUT_RING: usize = 4096;

const EVENTQ: usize = 0;
const STATUSQ: usize = 1;

// Config space selectors (virtio 1.x, section 5.8.4).
const CFG_ID_NAME: u8 = 0x01;
const CFG_ID_SERIAL: u8 = 0x02;
const CFG_ID_DEVIDS: u8 = 0x03;
const CFG_PROP_BITS: u8 = 0x10;
const CFG_EV_BITS: u8 = 0x11;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Default)]
struct InputEvent {
    ev_type: u16,
    code: u16,
    value: u32,
}

struct InputRing {
    buf: Vec<InputEvent>,
    head: u32,
    tail: u32,
    delivered: u64,
    dropped: u64,
}

impl InputRing {
    fn new() -> Self {
        Self {
            buf: vec![InputEvent::default(); VINPUT_RING],
            head: 0,
            tail: 0,
            delivered: 0,
            dropped: 0,
        }
    }

    fn push(&mut self, ev_type: u16, code: u16, value: i32) {
        if self.tail.wrapping_sub(self.head) == VINPUT_RING as u32 {
            self.head = self.head.wrapping_add(1); // full: drop oldest
            self.dropped += 1;
        }
        let idx = (self.tail as usize) % VINPUT_RING;
        self.tail = self.tail.wrapping_add(1);
        self.buf[idx] = InputEvent {
            ev_type,
            code,
            value: value as u32,
        };
    }
}

fn set_bit(bits: &mut [u8], n: usize) {
    bits[n / 8] |= 1u8 << (n % 8);
}

/// Fills `config[2]` (`size`) and `config[8..136]` (`data`) for the current `select`/`subsel`.
fn answer(s: &mut VirtioState, kind: VirtioInputKind) {
    let select = s.config[0];
    let subsel = s.config[1];
    s.config[2..2 + 6 + 128].fill(0);
    let data = &mut s.config[8..8 + 128];
    let kbd = kind == VirtioInputKind::Keyboard;
    let mut size: usize = 0;

    match select {
        CFG_ID_NAME => {
            let name: &[u8] = if kbd {
                b"HengeVM Keyboard"
            } else {
                b"HengeVM Mouse"
            };
            size = name.len();
            data[..size].copy_from_slice(name);
        }
        CFG_ID_SERIAL => {
            data[0] = b'0';
            size = 1;
        }
        CFG_ID_DEVIDS => {
            // bustype BUS_VIRTUAL (0x06), vendor 0x0627, product, version 1.
            let prod: u16 = if kbd {
                std::env::var("HV_KBD_PRODUCT")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1)
            } else {
                2
            };
            let ids: [u16; 4] = [0x06, 0x0627, prod, 1];
            for (i, id) in ids.iter().enumerate() {
                data[i * 2..i * 2 + 2].copy_from_slice(&id.to_le_bytes());
            }
            size = 8;
        }
        CFG_PROP_BITS => {
            if !kbd {
                data[0] = 1; // INPUT_PROP_POINTER
                size = 1;
            }
        }
        CFG_EV_BITS => {
            if kbd && subsel == EV_KEY as u8 {
                for k in 1..0x100 {
                    set_bit(data, k); // every key, no buttons
                }
                size = 0x100 / 8;
            } else if !kbd && subsel == EV_KEY as u8 {
                set_bit(data, BTN_LEFT as usize);
                set_bit(data, BTN_RIGHT as usize);
                set_bit(data, BTN_MIDDLE as usize);
                size = (BTN_MIDDLE as usize) / 8 + 1;
            } else if !kbd && subsel == EV_REL as u8 {
                set_bit(data, REL_X as usize);
                set_bit(data, REL_Y as usize);
                set_bit(data, REL_HWHEEL as usize);
                set_bit(data, REL_WHEEL as usize);
                size = 2;
            }
        }
        _ => {}
    }

    s.config[2] = size as u8;
}

/// Virtio-input PCI device (keyboard or mouse).
///
/// Implements [`PciFunction`] to attach to [`crate::pcie::Pcie`].
pub struct VirtioInput {
    vio: VirtioPci,
    kind: VirtioInputKind,
    ring: Mutex<InputRing>,
    wake: Mutex<Option<WakeFn>>,
}

impl VirtioInput {
    /// Creates a new virtio-input keyboard or mouse device.
    pub fn new(mem: Arc<dyn GuestMem>, kind: VirtioInputKind) -> Arc<Self> {
        // device_id = 18, class 0x098000 (input controller, "other" subclass), 2 queues.
        let vio = VirtioPci::new(mem, 18, 0x098000, 2, 0);
        vio.with_state(|s| {
            s.config_len = 8 + 128;
            answer(s, kind);
        });
        Arc::new(Self {
            vio,
            kind,
            ring: Mutex::new(InputRing::new()),
            wake: Mutex::new(None),
        })
    }

    /// Returns whether this device is a keyboard or mouse.
    pub fn kind(&self) -> VirtioInputKind {
        self.kind
    }

    /// Registers a wake hook invoked whenever an input event is queued from the host.
    pub fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        *self.wake.lock().unwrap() = Some(Arc::from(wake));
    }

    fn fire_wake(&self) {
        let cb = self.wake.lock().unwrap().clone();
        if let Some(f) = cb {
            f();
        }
    }

    /// Queues one raw Linux evdev event from any thread (call with `EV_SYN, 0, 0` after a group).
    pub fn send(&self, ev_type: u16, code: u16, value: i32) {
        self.ring.lock().unwrap().push(ev_type, code, value);
        self.fire_wake();
    }

    /// Queues a `SYN_REPORT` event terminator (`EV_SYN`, 0, 0).
    pub fn send_syn(&self) {
        self.send(EV_SYN, 0, 0);
    }

    /// Injects a key press or release followed by `EV_SYN`.
    pub fn send_key(&self, code: u16, pressed: bool) {
        {
            let mut ring = self.ring.lock().unwrap();
            ring.push(EV_KEY, code, i32::from(pressed));
            ring.push(EV_SYN, 0, 0);
        }
        self.fire_wake();
    }

    /// Injects a relative pointer motion `(dx, dy)` followed by `EV_SYN`.
    pub fn send_rel_move(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        {
            let mut ring = self.ring.lock().unwrap();
            if dx != 0 {
                ring.push(EV_REL, REL_X, dx);
            }
            if dy != 0 {
                ring.push(EV_REL, REL_Y, dy);
            }
            ring.push(EV_SYN, 0, 0);
        }
        self.fire_wake();
    }

    /// Injects a mouse button press or release (e.g. [`BTN_LEFT`]) followed by `EV_SYN`.
    pub fn send_button(&self, button: u16, pressed: bool) {
        {
            let mut ring = self.ring.lock().unwrap();
            ring.push(EV_KEY, button, i32::from(pressed));
            ring.push(EV_SYN, 0, 0);
        }
        self.fire_wake();
    }

    /// Injects vertical (`REL_WHEEL`) and/or horizontal (`REL_HWHEEL`) scroll events followed by `EV_SYN`.
    pub fn send_wheel(&self, vertical: i32, horizontal: i32) {
        if vertical == 0 && horizontal == 0 {
            return;
        }
        {
            let mut ring = self.ring.lock().unwrap();
            if vertical != 0 {
                ring.push(EV_REL, REL_WHEEL, vertical);
            }
            if horizontal != 0 {
                ring.push(EV_REL, REL_HWHEEL, horizontal);
            }
            ring.push(EV_SYN, 0, 0);
        }
        self.fire_wake();
    }

    /// Delivers queued host events into the guest's posted `eventq` buffers and raises INTx.
    pub fn poll(&self) {
        if !self.vio.is_queue_ready(EVENTQ) {
            return;
        }
        let mut any = false;
        {
            let mut ring = self.ring.lock().unwrap();
            while ring.head != ring.tail {
                let elem = match self.vio.virtq_pop(EVENTQ) {
                    PopResult::Ready(e) => e,
                    PopResult::Empty | PopResult::Broken(_) => break,
                };
                let idx = (ring.head as usize) % VINPUT_RING;
                ring.head = ring.head.wrapping_add(1);
                let ev = ring.buf[idx];
                let mut raw = [0u8; 8];
                raw[0..2].copy_from_slice(&ev.ev_type.to_le_bytes());
                raw[2..4].copy_from_slice(&ev.code.to_le_bytes());
                raw[4..8].copy_from_slice(&ev.value.to_le_bytes());
                self.vio.virtq_write(&elem, 0, &raw);
                self.vio.virtq_push(EVENTQ, elem.head, 8);
                ring.delivered += 1;
                any = true;
            }
        }
        if any {
            self.vio.interrupt();
        }
    }

    /// Total events delivered to the guest.
    pub fn delivered(&self) -> u64 {
        self.ring.lock().unwrap().delivered
    }

    /// Total events dropped due to ring overflow.
    pub fn dropped(&self) -> u64 {
        self.ring.lock().unwrap().dropped
    }

    fn notify(&self, q: usize) {
        // The status queue carries LED changes: hand the buffers straight back.
        if q != STATUSQ {
            return;
        }
        let mut any = false;
        while let PopResult::Ready(elem) = self.vio.virtq_pop(q) {
            self.vio.virtq_push(q, elem.head, 0);
            any = true;
        }
        if any {
            self.vio.interrupt();
        }
    }
}

impl PciFunction for VirtioInput {
    fn attach(&self, _slot: usize, intx: PciIntx) {
        self.vio.attach(intx);
    }

    fn config_read(&self, reg: usize, size: u8) -> u64 {
        self.vio.config_read(reg, size)
    }

    fn config_write(&self, reg: usize, value: u64, size: u8) {
        self.vio.config_write(reg, value, size);
    }

    fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)> {
        self.vio.bar_lookup(pa)
    }

    fn bar_read(&self, bar: usize, off: u64, size: u8) -> u64 {
        self.vio.bar_read(bar, off, size)
    }

    fn bar_write(&self, bar: usize, off: u64, value: u64, size: u8) {
        let kind = self.kind;
        self.vio.bar_write(
            bar,
            off,
            value,
            size,
            |s, cfg_off, val, sz| {
                for i in 0..(sz as usize) {
                    let pos = cfg_off as usize + i;
                    if pos >= 2 {
                        break;
                    }
                    s.config[pos] = (val >> (8 * i)) as u8;
                }
                answer(s, kind);
            },
            |q| self.notify(q),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcie::{Pcie, CMD_MEMORY, PCIE_ECAM_SIZE, PCIE_MMIO_SIZE, PCI_COMMAND};
    use crate::virtio::{BAR_COMMON, BAR_DEVICE, BAR_ISR, VIRTIO_STATUS_DRIVER_OK};
    use crate::{gic, vmapple, Bus};

    struct VecRam {
        base: u64,
        data: Mutex<Vec<u8>>,
    }

    impl VecRam {
        fn new(base: u64, size: usize) -> Arc<Self> {
            Arc::new(Self {
                base,
                data: Mutex::new(vec![0u8; size]),
            })
        }
    }

    impl GuestMem for VecRam {
        fn read(&self, pa: u64, buf: &mut [u8]) -> bool {
            let Some(off) = pa.checked_sub(self.base) else { return false };
            let off = off as usize;
            let data = self.data.lock().unwrap();
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            buf.copy_from_slice(&data[off..off + buf.len()]);
            true
        }

        fn write(&self, pa: u64, buf: &[u8]) -> bool {
            let Some(off) = pa.checked_sub(self.base) else { return false };
            let off = off as usize;
            let mut data = self.data.lock().unwrap();
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            data[off..off + buf.len()].copy_from_slice(buf);
            true
        }

        fn host_ptr(&self, _pa: u64, _len: u64) -> Option<*mut u8> {
            None
        }
    }

    fn ecam_addr(slot: u64, reg: u64) -> u64 {
        vmapple::PCIE_ECAM + (slot << 15) + reg
    }

    #[test]
    fn virtio_input_config_queries_and_event_delivery() {
        let gic = gic::Gic::new(1);
        let pcie = Pcie::new(
            Arc::clone(&gic),
            vmapple::INTID_PCIE,
            vmapple::PCIE_MMIO,
            PCIE_MMIO_SIZE,
        );
        let ram_base = vmapple::MEM;
        let mem = VecRam::new(ram_base, 0x10000);
        let kbd = VirtioInput::new(mem.clone(), VirtioInputKind::Keyboard);
        let mouse = VirtioInput::new(mem.clone(), VirtioInputKind::Mouse);
        let kbd_slot = pcie.attach(kbd.clone()).unwrap() as u64;
        let mouse_slot = pcie.attach(mouse.clone()).unwrap() as u64;

        let mut bus = Bus::default();
        bus.add(vmapple::PCIE_ECAM, PCIE_ECAM_SIZE, pcie.ecam());
        bus.add(vmapple::PCIE_MMIO, PCIE_MMIO_SIZE, pcie.window());

        // Map both BARs.
        let kbd_bar = vmapple::PCIE_MMIO + 0x4000;
        let mouse_bar = vmapple::PCIE_MMIO + 0x8000;
        for (slot, bar) in [(kbd_slot, kbd_bar), (mouse_slot, mouse_bar)] {
            assert_eq!(bus.read(ecam_addr(slot, 0x00), 4), Some(0x1052_1af4));
            assert!(bus.write(ecam_addr(slot, 0x20), bar, 4));
            assert!(bus.write(ecam_addr(slot, 0x24), 0, 4));
            assert!(bus.write(ecam_addr(slot, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));
        }

        // Query keyboard name and EV_KEY bitmap.
        assert!(bus.write(kbd_bar + BAR_DEVICE, CFG_ID_NAME as u64, 2));
        let name_len = bus.read(kbd_bar + BAR_DEVICE + 2, 1).unwrap() as usize;
        let mut name = vec![0u8; name_len];
        for (i, b) in name.iter_mut().enumerate() {
            *b = bus.read(kbd_bar + BAR_DEVICE + 8 + i as u64, 1).unwrap() as u8;
        }
        assert_eq!(&name, b"HengeVM Keyboard");

        // Query mouse REL bits (select = CFG_EV_BITS, subsel = EV_REL).
        let sel = (CFG_EV_BITS as u64) | ((EV_REL as u64) << 8);
        assert!(bus.write(mouse_bar + BAR_DEVICE, sel, 2));
        assert_eq!(bus.read(mouse_bar + BAR_DEVICE + 2, 1), Some(2));
        let rel_bits = bus.read(mouse_bar + BAR_DEVICE + 8, 2).unwrap();
        assert_ne!(rel_bits & (1 << REL_X), 0);
        assert_ne!(rel_bits & (1 << REL_Y), 0);
        assert_ne!(rel_bits & (1 << REL_WHEEL), 0);
        assert_ne!(rel_bits & (1 << REL_HWHEEL), 0);

        // Configure keyboard eventq (queue 0, size 8) and post 4 guest buffers.
        let desc_pa = ram_base + 0x1000;
        let avail_pa = ram_base + 0x2000;
        let used_pa = ram_base + 0x3000;
        let bufs_pa = ram_base + 0x4000;

        assert!(bus.write(kbd_bar + BAR_COMMON + 0x16, 0, 2));
        assert!(bus.write(kbd_bar + BAR_COMMON + 0x18, 8, 2));
        assert!(bus.write(kbd_bar + BAR_COMMON + 0x20, desc_pa, 8));
        assert!(bus.write(kbd_bar + BAR_COMMON + 0x28, avail_pa, 8));
        assert!(bus.write(kbd_bar + BAR_COMMON + 0x30, used_pa, 8));
        assert!(bus.write(kbd_bar + BAR_COMMON + 0x1c, 1, 2));
        assert!(bus.write(kbd_bar + BAR_COMMON + 0x14, VIRTIO_STATUS_DRIVER_OK as u64, 1));

        for i in 0..4u16 {
            let mut d = [0u8; 16];
            let buf_pa = bufs_pa + 8 * i as u64;
            d[0..8].copy_from_slice(&buf_pa.to_le_bytes());
            d[8..12].copy_from_slice(&8u32.to_le_bytes());
            d[12..14].copy_from_slice(&2u16.to_le_bytes()); // DESC_F_WRITE
            assert!(mem.write(desc_pa + 16 * i as u64, &d));
            assert!(mem.write(avail_pa + 4 + 2 * i as u64, &i.to_le_bytes()));
        }
        assert!(mem.write(avail_pa + 2, &4u16.to_le_bytes()));

        // Inject a key press (KEY_A = 30) and deliver via poll().
        kbd.send_key(30, true);
        kbd.poll();

        assert_eq!(kbd.delivered(), 2); // EV_KEY + EV_SYN
        assert_eq!(kbd.dropped(), 0);
        assert_eq!(bus.read(kbd_bar + BAR_ISR, 1), Some(1));

        let mut used_idx = [0u8; 2];
        assert!(mem.read(used_pa + 2, &mut used_idx));
        assert_eq!(u16::from_le_bytes(used_idx), 2);

        let mut ev0 = [0u8; 8];
        let mut ev1 = [0u8; 8];
        assert!(mem.read(bufs_pa, &mut ev0));
        assert!(mem.read(bufs_pa + 8, &mut ev1));
        assert_eq!(u16::from_le_bytes(ev0[0..2].try_into().unwrap()), EV_KEY);
        assert_eq!(u16::from_le_bytes(ev0[2..4].try_into().unwrap()), 30);
        assert_eq!(u32::from_le_bytes(ev0[4..8].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(ev1[0..2].try_into().unwrap()), EV_SYN);
        assert_eq!(u16::from_le_bytes(ev1[2..4].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(ev1[4..8].try_into().unwrap()), 0);

        // Exercise mouse relative move, button, and wheel injection into the ring.
        mouse.send_rel_move(10, -5);
        mouse.send_button(BTN_LEFT, true);
        mouse.send_wheel(1, -2);
        // Without DRIVER_OK/buffers, events stay buffered without being dropped.
        mouse.poll();
        assert_eq!(mouse.delivered(), 0);
        assert_eq!(mouse.dropped(), 0);
    }
}

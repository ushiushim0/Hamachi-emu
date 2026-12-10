//! xHCI 1.0 USB host controller with three virtual USB HID devices, ported from Henge's
//! `devices/xhci.c` and extended with an absolute pointing device ("tablet").
//!
//! Controller configuration:
//! - xHCI 1.0, 4 interrupters, 8 device slots, 3 root-hub ports, 32-byte contexts, legacy INTx
//! - 64-bit 16 KB BAR 0 (`0x4000` bytes): capabilities (`+0x00`), operational (`+0x40`), port
//!   registers (`+0x440`), extended capabilities (`+0x800`), runtime (`+0x1000`), doorbells (`+0x2000`)
//!
//! Attached root-hub devices:
//! - Port 1 (full-speed): USB HID 1.11 boot keyboard (`05ac:0220`, ANSI Apple keyboard so macOS
//!   knows its layout without the Keyboard Setup Assistant)
//! - Port 2 (high-speed): Apple Magic Trackpad 2 (`05ac:0265`) with real HID descriptors, sensor
//!   register handshake (feature reports 1/2), and multitouch report format (report ID 2)
//! - Port 3 (full-speed): USB HID absolute tablet (`0627:0001`, 3 buttons, 16-bit absolute X/Y
//!   in `0..=32767`, relative 8-bit vertical wheel and Consumer AC Pan horizontal scroll)
//!
//! Input events arrive from any host UI thread ([`Xhci::key_hid`], [`Xhci::key_linux`],
//! [`Xhci::touch`], [`Xhci::touch_frame`], [`Xhci::touch_button`], [`Xhci::tablet`],
//! [`Xhci::tablet_wheel`]); the device/poll thread delivers queued reports via [`Xhci::poll`];
//! guest vCPUs access PCI config space and BAR 0 concurrently through [`PciFunction`].

use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::pcie::{PciConfig, PciFunction, PciIntx};
use crate::GuestMem;

/// Number of xHCI device slots (`1..=XHCI_SLOTS`).
pub const XHCI_SLOTS: usize = 8;
/// Number of root-hub ports (port 1 keyboard, port 2 trackpad, port 3 tablet).
pub const XHCI_PORTS: usize = 3;
/// Number of attached USB devices.
pub const XHCI_DEVICES: usize = 3;
/// Number of interrupters and event rings (macOS's driver wants at least three).
pub const XHCI_INTRS: usize = 4;
/// Device context indices (`1..31`; index 0 is the slot context).
pub const XHCI_EPS: usize = 32;
/// Keyboard report queue depth.
pub const XHCI_REPORTS: usize = 256;
/// Tablet report queue depth.
pub const TAB_REPORTS: usize = 256;

/// Magic Trackpad 2 sensor width in native sensor units (~160 mm).
pub const TP_SENSOR_X: i32 = 8134;
/// Magic Trackpad 2 sensor height in native sensor units (~115 mm).
pub const TP_SENSOR_Y: i32 = 5206;

const TP_FINGERS: usize = 10;
const TP_REPORTS: usize = 64;
/// Report ID 2: 12-byte prefix + N x 9-byte finger records.
const TP_REPORT_LEN: usize = 12 + 9 * TP_FINGERS;
/// Magic Trackpad 2 physical surface in 0.01 mm (160.0 x 114.9 mm).
/// The guest driver reads this out of the sensor-surface register to scale touches into mm.
const TP_PHYS_X: u16 = 16000;
const TP_PHYS_Y: u16 = 11490;

// Register layout in BAR 0.
const CAPLENGTH: u64 = 0x40;
const OP: u64 = 0x40; // operational registers
const PORTREGS: u64 = 0x440; // OP + 0x400
const XECP: u64 = 0x800; // extended capabilities
const RT: u64 = 0x1000; // runtime registers
const DB: u64 = 0x2000; // doorbells
const BAR_SIZE: u64 = 0x4000;

// TRB types.
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const TRB_RESET_EP: u32 = 14;
const TRB_STOP_EP: u32 = 15;
const TRB_SET_TR_DEQUEUE: u32 = 16;
const TRB_RESET_DEVICE: u32 = 17;
const TRB_NOOP_CMD: u32 = 23;
const TRB_TRANSFER_EVENT: u32 = 32;
const TRB_CMD_COMPLETION: u32 = 33;
const TRB_PORT_STATUS: u32 = 34;

// Completion codes.
const CC_SUCCESS: u32 = 1;
const CC_TRB_ERROR: u32 = 5;
const CC_STALL: u32 = 6;
const CC_SLOTS_FULL: u32 = 9;
const CC_SLOT_NOT_ENABLED: u32 = 11;
const CC_SHORT_PACKET: u32 = 13;

// PORTSC bits.
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PLS_SHIFT: u32 = 5;
const PORT_PP: u32 = 1 << 9;
const PORT_SPEED_SHIFT: u32 = 10;
const PORT_LWS: u32 = 1 << 16;
const PORT_CSC: u32 = 1 << 17;
const PORT_PEC: u32 = 1 << 18;
const PORT_WRC: u32 = 1 << 19;
const PORT_OCC: u32 = 1 << 20;
const PORT_PRC: u32 = 1 << 21;
const PORT_PLC: u32 = 1 << 22;
const PORT_CEC: u32 = 1 << 23;
const PORT_CHANGES: u32 =
    PORT_CSC | PORT_PEC | PORT_WRC | PORT_OCC | PORT_PRC | PORT_PLC | PORT_CEC;
const SPEED_FULL: u32 = 1;
const SPEED_HIGH: u32 = 2;

// ---- Device descriptors ----

/// Port 1: USB HID 1.11 boot keyboard report descriptor.
const KBD_REPORT_DESC: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x26, 0xff, 0x00, 0x05, 0x07, 0x19, 0x00, 0x29, 0xff, 0x81, 0x00, 0xc0,
];

const KBD_DEVICE_DESC: [u8; 18] = [
    18, 1, 0x00, 0x02, 0, 0, 0, 64, // USB 2.0, class per interface, EP0 64 bytes
    0xac, 0x05, 0x20, 0x02, // vendor Apple, product 0x0220 (ANSI keyboard; avoids Keyboard Setup Assistant)
    0x00, 0x01, 1, 2, 3, 1, // bcdDevice 1.00, strings 1-3, one configuration
];

const KBD_CONFIG_DESC: [u8; 34] = [
    9, 2, 34, 0, 1, 1, 0, 0xa0, 50, // one interface, remote wakeup, 100 mA
    9, 4, 0, 0, 1, 3, 1, 1, 0, // interface 0: HID, boot, keyboard
    9, 0x21, 0x11, 0x01, 0, 1, 0x22, KBD_REPORT_DESC.len() as u8, 0, // HID 1.11, one report descriptor
    7, 5, 0x81, 3, 8, 0, 10, // EP1 IN, interrupt, 8 bytes, every 10 ms
];

const KBD_STRINGS: [&str; 4] = ["", "HengeVM", "HengeVM USB Keyboard", "1"];

/// Port 2: Apple Magic Trackpad 2 (`05ac:0265`) real HID report descriptor:
/// a boot-mouse face (report ID 2), a 16-byte vendor data channel (report `0x3f`), and a
/// 1387-byte vendor blob (report `0x44`). The multitouch report is not declared here: once
/// the guest writes feature report `{2, 1}`, the pad sends report ID 2 with a 12-byte prefix
/// and 9 bytes per finger, which the guest driver recognizes by VID/PID.
const TP_REPORT_DESC: &[u8] = &[
    // Boot-mouse face: what the pad looks like before the guest switches it to multitouch.
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, // usage page (generic desktop), usage (mouse), collection (application)
    0x09, 0x01, 0xa1, 0x00, // usage (pointer), collection (physical)
    0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, // buttons 1-3
    0x85, 0x02, // report ID 2
    0x95, 0x03, 0x75, 0x01, 0x81, 0x02,
    0x95, 0x01, 0x75, 0x05, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7f, // X, Y, -127..127
    0x75, 0x08, 0x95, 0x02, 0x81, 0x06,
    0x95, 0x04, 0x75, 0x08, 0x81, 0x01,
    0xc0, 0xc0,
    // 16-byte vendor data channel (report 0x3f).
    0x05, 0x0d, 0x09, 0x05, 0xa1, 0x01, // usage page (digitizer), usage (touch pad), collection (application)
    0x06, 0x00, 0xff, 0x09, 0x0c, // vendor page 0xff00, usage 0x0c
    0x15, 0x00, 0x26, 0xff, 0x00,
    0x75, 0x08, 0x95, 0x10,
    0x85, 0x3f,
    0x81, 0x22, // data, variable, volatile
    0xc0,
    // 1387-byte vendor blob (report 0x44).
    0x06, 0x00, 0xff, 0x09, 0x0c, // vendor page 0xff00, usage 0x0c
    0xa1, 0x01, // collection (application)
    0x06, 0x00, 0xff, 0x09, 0x0c, // usage 0x0c
    0x15, 0x00, 0x26, 0xff, 0x00,
    0x85, 0x44,
    0x75, 0x08, 0x96, 0x6b, 0x05, // 1387 bytes
    0x81, 0x00, // constant
    0xc0,
];

const TP_DEVICE_DESC: [u8; 18] = [
    18, 1, 0x00, 0x02, 0, 0, 0, 64, // USB 2.0, class per interface, EP0 64 bytes
    0xac, 0x05, 0x65, 0x02, // vendor Apple, product 0x0265 (Magic Trackpad 2)
    0x20, 0x02, 1, 2, 3, 1, // bcdDevice 2.20, strings 1-3, one configuration
];

const TP_CONFIG_DESC: [u8; 34] = [
    9, 2, 34, 0, 1, 1, 0, 0xa0, 50, // one interface, remote wakeup, 100 mA
    9, 4, 0, 0, 1, 3, 2, 1, 0, // interface 0: HID, boot, mouse
    9, 0x21, 0x11, 0x01, 0, 1, 0x22, TP_REPORT_DESC.len() as u8, 0, // HID 1.11, one report descriptor
    7, 5, 0x81, 3, 64, 0, 4, // EP1 IN, interrupt, 64 bytes, every 4 ms
];

const TP_STRINGS: [&str; 4] = ["", "Apple Inc.", "Magic Trackpad 2", "HengeVM"];

/// Port 3: USB HID absolute pointing device ("tablet"), compatible with macOS's generic HID driver.
/// Report format (7 bytes, no report ID): `[buttons, x_lo, x_hi, y_lo, y_hi, wheel, pan]`.
const TAB_REPORT_DESC: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x02, // Usage (Mouse)
    0xa1, 0x01, // Collection (Application)
    0x09, 0x01, //   Usage (Pointer)
    0xa1, 0x00, //   Collection (Physical)
    0x05, 0x09, //     Usage Page (Button)
    0x19, 0x01, //     Usage Minimum (1)
    0x29, 0x03, //     Usage Maximum (3)
    0x15, 0x00, //     Logical Minimum (0)
    0x25, 0x01, //     Logical Maximum (1)
    0x95, 0x03, //     Report Count (3)
    0x75, 0x01, //     Report Size (1)
    0x81, 0x02, //     Input (Data, Variable, Absolute)
    0x95, 0x01, //     Report Count (1)
    0x75, 0x05, //     Report Size (5)
    0x81, 0x01, //     Input (Constant) -- 5 bits padding
    0x05, 0x01, //     Usage Page (Generic Desktop)
    0x09, 0x30, //     Usage (X)
    0x09, 0x31, //     Usage (Y)
    0x15, 0x00, //     Logical Minimum (0)
    0x26, 0xff, 0x7f, // Logical Maximum (32767)
    0x75, 0x10, //     Report Size (16)
    0x95, 0x02, //     Report Count (2)
    0x81, 0x02, //     Input (Data, Variable, Absolute)
    0x09, 0x38, //     Usage (Wheel)
    0x15, 0x81, //     Logical Minimum (-127)
    0x25, 0x7f, //     Logical Maximum (127)
    0x75, 0x08, //     Report Size (8)
    0x95, 0x01, //     Report Count (1)
    0x81, 0x06, //     Input (Data, Variable, Relative)
    0x05, 0x0c, //     Usage Page (Consumer)
    0x0a, 0x38, 0x02, // Usage (AC Pan, 0x0238)
    0x81, 0x06, //     Input (Data, Variable, Relative)
    0xc0, //         End Collection (Physical)
    0xc0, //         End Collection (Application)
];

const TAB_DEVICE_DESC: [u8; 18] = [
    18, 1, 0x00, 0x02, 0, 0, 0, 64, // USB 2.0, class per interface, EP0 64 bytes
    0x27, 0x06, 0x01, 0x00, // vendor 0x0627 (QEMU), product 0x0001
    0x00, 0x01, 1, 2, 3, 1, // bcdDevice 1.00, strings 1-3, one configuration
];

const TAB_CONFIG_DESC: [u8; 34] = [
    9, 2, 34, 0, 1, 1, 0, 0xa0, 50, // one interface, remote wakeup, 100 mA
    9, 4, 0, 0, 1, 3, 0, 0, 0, // interface 0: HID, non-boot (subclass 0, protocol 0)
    9, 0x21, 0x11, 0x01, 0, 1, 0x22, TAB_REPORT_DESC.len() as u8, 0, // HID 1.11, one report descriptor
    7, 5, 0x81, 3, 8, 0, 4, // EP1 IN, interrupt, 8 bytes, every 4 ms (a touch follows the finger)
];

const TAB_STRINGS: [&str; 4] = ["", "Hayate", "Hayate Touch Screen", "1"];

struct UsbDevDesc {
    strings: &'static [&'static str; 4],
    device_desc: &'static [u8; 18],
    config_desc: &'static [u8; 34],
    report_desc: &'static [u8],
    speed: u32,
}

const DEVS: [UsbDevDesc; XHCI_DEVICES] = [
    UsbDevDesc {
        strings: &KBD_STRINGS,
        device_desc: &KBD_DEVICE_DESC,
        config_desc: &KBD_CONFIG_DESC,
        report_desc: KBD_REPORT_DESC,
        speed: SPEED_FULL,
    },
    UsbDevDesc {
        strings: &TP_STRINGS,
        device_desc: &TP_DEVICE_DESC,
        config_desc: &TP_CONFIG_DESC,
        report_desc: TP_REPORT_DESC,
        speed: SPEED_HIGH,
    },
    UsbDevDesc {
        strings: &TAB_STRINGS,
        device_desc: &TAB_DEVICE_DESC,
        config_desc: &TAB_CONFIG_DESC,
        report_desc: TAB_REPORT_DESC,
        speed: SPEED_FULL,
    },
];

/// Linux input key codes to HID keyboard usages (the same table macOS's virtio
/// keyboard driver uses), modifiers included. KEY_HANGEUL (122) and KEY_HANJA (123) are LANG1 and
/// LANG2: a JIS Mac's かな and 英数 keys.
const LINUX_TO_HID: [u8; 256] = [
    0x00, 0x29, 0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2d, 0x2e, 0x2a, 0x2b,
    0x14, 0x1a, 0x08, 0x15, 0x17, 0x1c, 0x18, 0x0c, 0x12, 0x13, 0x2f, 0x30, 0x28, 0xe0, 0x04, 0x16,
    0x07, 0x09, 0x0a, 0x0b, 0x0d, 0x0e, 0x0f, 0x33, 0x34, 0x35, 0xe1, 0x31, 0x1d, 0x1b, 0x06, 0x19,
    0x05, 0x11, 0x10, 0x36, 0x37, 0x38, 0xe5, 0x55, 0xe2, 0x2c, 0x39, 0x3a, 0x3b, 0x3c, 0x3d, 0x3e,
    0x3f, 0x40, 0x41, 0x42, 0x43, 0x53, 0x47, 0x5f, 0x60, 0x61, 0x56, 0x5c, 0x5d, 0x5e, 0x57, 0x59,
    0x5a, 0x5b, 0x62, 0x63, 0x00, 0x00, 0x00, 0x44, 0x45, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x58, 0xe4, 0x54, 0x00, 0xe6, 0x00, 0x4a, 0x52, 0x4b, 0x50, 0x4f, 0x4d, 0x51, 0x4e, 0x49, 0x4c,
    0x00, 0x7f, 0x81, 0x80, 0x66, 0x67, 0x00, 0x48, 0x00, 0x85, 0x90, 0x91, 0x00, 0xe3, 0xe7, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70,
    0x71, 0x72, 0x73, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

fn xlog() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HV_XHCI_LOG").is_some())
}

/// Monotonic millisecond clock fallback for trackpad physical button presses (which have no touch
/// sample timestamp).
fn tp_now_ms() -> u32 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u32
}

// ---- Guest memory helpers ----

fn mem_read(mem: &dyn GuestMem, pa: u64, buf: &mut [u8]) {
    if !mem.read(pa, buf) {
        buf.fill(0);
    }
}

fn mem_write(mem: &dyn GuestMem, pa: u64, buf: &[u8]) {
    let _ = mem.write(pa, buf);
}

fn mem_read_u32(mem: &dyn GuestMem, pa: u64) -> u32 {
    let mut b = [0u8; 4];
    mem_read(mem, pa, &mut b);
    u32::from_le_bytes(b)
}

fn mem_read_u64(mem: &dyn GuestMem, pa: u64) -> u64 {
    let mut b = [0u8; 8];
    mem_read(mem, pa, &mut b);
    u64::from_le_bytes(b)
}

fn mem_write_u32(mem: &dyn GuestMem, pa: u64, v: u32) {
    mem_write(mem, pa, &v.to_le_bytes());
}

fn mem_write_u64(mem: &dyn GuestMem, pa: u64, v: u64) {
    mem_write(mem, pa, &v.to_le_bytes());
}

#[inline]
fn load_u32_acquire(mem: &dyn GuestMem, pa: u64) -> Option<u32> {
    if let Some(ptr) = mem.host_ptr(pa, 4) {
        let v = if (ptr as usize) % std::mem::align_of::<AtomicU32>() == 0 {
            // SAFETY: host_ptr guarantees 4 readable, properly aligned bytes of guest RAM.
            unsafe { u32::from_le(AtomicU32::from_ptr(ptr.cast::<u32>()).load(Ordering::Acquire)) }
        } else {
            // SAFETY: host_ptr guarantees 4 readable bytes of guest RAM.
            let raw = unsafe { u32::from_le(ptr.cast::<u32>().read_unaligned()) };
            fence(Ordering::Acquire);
            raw
        };
        Some(v)
    } else {
        let mut b = [0u8; 4];
        if !mem.read(pa, &mut b) {
            return None;
        }
        fence(Ordering::Acquire);
        Some(u32::from_le_bytes(b))
    }
}

#[inline]
fn set64(field: &mut u64, off_in_reg: u64, v: u64, size: u8) {
    if size == 8 {
        *field = v;
    } else if off_in_reg != 0 {
        *field = (*field & 0xffff_ffff) | (v << 32);
    } else {
        *field = (*field & !0xffff_ffff) | ((v as u32) as u64);
    }
}

// ---- Trackpad sensor-configuration registers ----

/// Answers for the Magic Trackpad 2's sensor-configuration registers (as VoodooInput's simulator
/// provides them). Before the guest's multitouch driver uses the pad, it selects a register by
/// writing feature report 1, reads report 1 back for a 5-byte length header, then reads the
/// register itself. Returns the register's length (report ID first), or 0 if unknown.
fn tp_register(rid: u8, out: &mut [u8]) -> usize {
    let wl = (TP_PHYS_X & 0xff) as u8;
    let wh = (TP_PHYS_X >> 8) as u8;
    let hl = (TP_PHYS_Y & 0xff) as u8;
    let hh = (TP_PHYS_Y >> 8) as u8;

    const D1: [u8; 2] = [0xd1, 0x81]; // family ID
    const D3: [u8; 13] = [
        0xd3, 0x01, 0x16, 0x1e, 0x03, 0x95, 0x00, 0x14, 0x1e, 0x62, 0x05, 0x00, 0x00,
    ]; // sensor rows/columns
    const D0: [u8; 16] = [
        0xd0, 0x02, 0x01, 0x00, 0x14, 0x01, 0x00, 0x1e, 0x00, 0x02, 0x14, 0x02, 0x01, 0x0e, 0x02,
        0x00,
    ]; // sensor region
    const A1: [u8; 7] = [0xa1, 0x00, 0x00, 0x05, 0x00, 0xfc, 0x01]; // sensor region param
    const S7F: [u8; 5] = [0x7f, 0x00, 0x00, 0x00, 0x00];

    match rid {
        0xd1 => {
            out[..D1.len()].copy_from_slice(&D1);
            D1.len()
        }
        0xd3 => {
            out[..D3.len()].copy_from_slice(&D3);
            D3.len()
        }
        0xd0 => {
            out[..D0.len()].copy_from_slice(&D0);
            D0.len()
        }
        0xa1 => {
            out[..A1.len()].copy_from_slice(&A1);
            A1.len()
        }
        0x7f => {
            out[..S7F.len()].copy_from_slice(&S7F);
            S7F.len()
        }
        0xc8 => {
            out[0] = 0xc8;
            out[1] = 0x08;
            2
        }
        0xd9 => {
            // sensor surface: width and height, then a fixed calibration tail
            let d9 = [
                0xd9, wl, wh, 0, 0, hl, hh, 0, 0, 0x44, 0xe3, 0x52, 0xff, 0xbd, 0x1e, 0xe4, 0x26,
            ];
            out[..d9.len()].copy_from_slice(&d9);
            d9.len()
        }
        0xdb => {
            // whole sensor description: every register, length-prefixed
            let db = [
                0xdb, 0x01, 0x02, 0x00,
                0xd1, 0x81, 0x0d, 0x00,
                0xd3, 0x01, 0x16, 0x1e, 0x03, 0x95, 0x00, 0x14, 0x1e, 0x62, 0x05, 0x00, 0x00, 0x10, 0x00,
                0xd0, 0x02, 0x01, 0x00, 0x14, 0x01, 0x00, 0x1e, 0x00, 0x02, 0x14, 0x02, 0x01, 0x0e, 0x02, 0x00, 0x07, 0x00,
                0xa1, 0x00, 0x00, 0x05, 0x00, 0xfc, 0x01, 0x11, 0x00,
                0xd9, wl, wh, 0, 0, hl, hh, 0, 0, 0x44, 0xe3, 0x52, 0xff, 0xbd, 0x1e, 0xe4, 0x26,
                0x7f, 0x00, 0x00, 0x00, 0x00,
            ];
            out[..db.len()].copy_from_slice(&db);
            db.len()
        }
        _ => 0,
    }
}

// ---- Ring, interrupter, slot, and input queue state ----

#[derive(Clone, Copy, Default)]
struct XhciRing {
    dequeue: u64, // guest PA of the next TRB
    ccs: u32,     // consumer cycle state (0 or 1)
}

impl XhciRing {
    /// Returns the next TRB the guest owns on this ring, following link TRBs, or `None` if empty.
    fn peek(&mut self, mem: &dyn GuestMem) -> Option<([u32; 4], u64)> {
        for _ in 0..64 {
            // The guest writes the TRB, then its cycle bit, from another core:
            // read the control word first (acquire), then the rest.
            let c = load_u32_acquire(mem, self.dequeue.wrapping_add(12))?;
            if (c & 1) != self.ccs {
                return None;
            }
            let mut raw = [0u8; 12];
            mem_read(mem, self.dequeue, &mut raw);
            let trb = [
                u32::from_le_bytes(raw[0..4].try_into().unwrap()),
                u32::from_le_bytes(raw[4..8].try_into().unwrap()),
                u32::from_le_bytes(raw[8..12].try_into().unwrap()),
                c,
            ];
            if ((trb[3] >> 10) & 0x3f) == TRB_LINK {
                if (trb[3] & 2) != 0 {
                    self.ccs ^= 1; // toggle cycle
                }
                self.dequeue = (((trb[1] as u64) << 32) | (trb[0] as u64)) & !0xf;
                continue;
            }
            return Some((trb, self.dequeue));
        }
        None
    }

    #[inline]
    fn advance(&mut self) {
        self.dequeue = self.dequeue.wrapping_add(16);
    }
}

#[derive(Clone, Copy, Default)]
struct XhciIntr {
    iman: u32,
    imod: u32,
    erstsz: u32,
    erstba: u64,
    erdp: u64,
    seg_base: u64, // current event ring segment
    seg_size: u32,
    seg_index: u32,
    index: u32,
    pcs: u32, // producer cycle state
}

struct XhciSlot {
    dev: i32, // 0 keyboard, 1 trackpad, 2 tablet, -1 none
    configured: u8,
    ep: [XhciRing; XHCI_EPS],
    ep_running: [bool; XHCI_EPS],
    ep0_reply: [u8; 256],
    ep0_reply_len: Option<usize>,
}

impl XhciSlot {
    fn new() -> Self {
        Self {
            dev: -1,
            configured: 0,
            ep: [XhciRing::default(); XHCI_EPS],
            ep_running: [false; XHCI_EPS],
            ep0_reply: [0; 256],
            ep0_reply_len: None,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct TpFinger {
    active: bool,
    id: i32,   // report's 4-bit touch ID, 1..15
    x: i32,    // sensor coordinates, 0..TP_SENSOR_X
    y: i32,    // sensor coordinates, 0..TP_SENSOR_Y
    state: u8, // report's 3-bit state: 0 none, 3 near, 4 contact, 7 stop
}

/// Host-side input queues and device report state (locked by UI threads and drained on poll/DB).
struct InputState {
    // Keyboard (port 1, dev 0): 8-byte boot reports.
    kbd_reports: [[u8; 8]; XHCI_REPORTS],
    kbd_rhead: u32,
    kbd_rtail: u32,
    kbd_state: [u8; 8], // modifiers, reserved, six keys: the current report
    kbd_delivered: u64,

    // Magic Trackpad 2 (port 2, dev 1): fingers on the pad and Apple multitouch reports.
    tp_fingers: [TpFinger; TP_FINGERS],
    tp_button: u8, // pad's full press (report byte 1, bit 0)
    tp_ts: u32,    // report timestamp (ms), strictly increasing
    tp_reports: [[u8; TP_REPORT_LEN]; TP_REPORTS],
    tp_rlen: [u8; TP_REPORTS],
    tp_rhead: u32,
    tp_rtail: u32,
    tp_delivered: u64,
    tp_multi_logs: u32,

    // Absolute tablet (port 3, dev 2): 7-byte reports [buttons, x_lo, x_hi, y_lo, y_hi, wheel, pan].
    tab_reports: [[u8; 7]; TAB_REPORTS],
    tab_rhead: u32,
    tab_rtail: u32,
    tab_state: [u8; 7],
    /// Whether the newest queued tablet report differed from the previous state only in x/y
    /// (and had zero wheel/pan), so a subsequent x/y-only move may replace it in place.
    tab_tail_coalescable: bool,
    tab_delivered: u64,
}

impl InputState {
    fn new() -> Self {
        Self {
            kbd_reports: [[0; 8]; XHCI_REPORTS],
            kbd_rhead: 0,
            kbd_rtail: 0,
            kbd_state: [0; 8],
            kbd_delivered: 0,
            tp_fingers: [TpFinger::default(); TP_FINGERS],
            tp_button: 0,
            tp_ts: 0,
            tp_reports: [[0; TP_REPORT_LEN]; TP_REPORTS],
            tp_rlen: [0; TP_REPORTS],
            tp_rhead: 0,
            tp_rtail: 0,
            tp_delivered: 0,
            tp_multi_logs: 0,
            tab_reports: [[0; 7]; TAB_REPORTS],
            tab_rhead: 0,
            tab_rtail: 0,
            tab_state: [0; 7],
            tab_tail_coalescable: false,
            tab_delivered: 0,
        }
    }

    fn reset(&mut self) {
        self.kbd_reports = [[0; 8]; XHCI_REPORTS];
        self.kbd_rhead = 0;
        self.kbd_rtail = 0;
        self.kbd_state = [0; 8];
        self.tp_fingers = [TpFinger::default(); TP_FINGERS];
        self.tp_button = 0;
        self.tp_ts = 0;
        self.tp_rhead = 0;
        self.tp_rtail = 0;
        self.tp_delivered = 0;
        self.tp_multi_logs = 0;
        self.tab_reports = [[0; 7]; TAB_REPORTS];
        self.tab_rhead = 0;
        self.tab_rtail = 0;
        self.tab_state = [0; 7];
        self.tab_tail_coalescable = false;
        self.tab_delivered = 0;
    }

    fn has_pending(&self) -> bool {
        self.kbd_rhead != self.kbd_rtail
            || self.tp_rhead != self.tp_rtail
            || self.tab_rhead != self.tab_rtail
    }

    /// Builds the current Magic Trackpad 2 report into `out`: a 12-byte prefix (report ID 2,
    /// button press, flags, timestamp) plus 9 bytes per active finger. Finger X and Y are 13-bit
    /// signed values centered on the sensor with Y inverted; byte 3 holds finger type and 3-bit
    /// state (0 none, 3 near, 4 contact, 7 stop), followed by major/minor axes, size, pressure,
    /// and touch ID + angle.
    fn tp_build_report(&self, out: &mut [u8]) -> usize {
        let mut n = 0usize;
        out[..TP_REPORT_LEN].fill(0);
        out[0] = 0x02;
        out[1] = self.tp_button & 1;
        out[8] = 0x31;
        for f in &self.tp_fingers {
            if !f.active {
                continue;
            }
            let x_val = f.x.wrapping_sub(TP_SENSOR_X / 2) as i16 as u16;
            let y_val = f.y.wrapping_sub(TP_SENSOR_Y / 2).wrapping_neg() as i16 as u16;
            let off = f.state == 0 || f.state == 7; // none and stop carry no touch data
            let mut b = [0u8; 9];
            b[0] = (x_val & 0xff) as u8;
            // x's high five bits, then y's low three
            b[1] = (((x_val >> 8) & 0x1f) | ((y_val & 0x7) << 5)) as u8;
            b[2] = ((y_val >> 3) & 0xff) as u8;
            b[3] = (((y_val >> 11) & 0x3) as u8) | (if off { 0 } else { 2u8 << 2 }) | (f.state << 5);
            b[4] = if off { 0 } else { 20 }; // touch major
            b[5] = if off { 0 } else { 20 }; // touch minor
            b[6] = if off { 0 } else { 10 }; // size
            b[7] = if off {
                0
            } else if self.tp_button != 0 {
                120
            } else {
                5
            }; // pressure
            b[8] = ((f.id as u8) & 0xf) | (4u8 << 5); // angle: straight
            out[12 + 9 * n..12 + 9 * (n + 1)].copy_from_slice(&b);
            n += 1;
        }
        out[7] = if n > 0 || self.tp_button != 0 { 0x03 } else { 0x02 }; // touch active
        out[9] = ((self.tp_ts << 3) | 4) as u8;
        out[10] = ((self.tp_ts >> 5) & 0xff) as u8;
        out[11] = ((self.tp_ts >> 13) & 0xff) as u8;
        12 + 9 * n
    }

    /// Queues the current trackpad state as a report stamped with the touch sample's clock (ms);
    /// `ts_ms == 0` falls back to the monotonic host clock (used for the physical button).
    fn tp_queue(&mut self, ts_ms: u32) {
        // Strictly increasing: two frames with the same timestamp give the guest a zero time
        // delta (speed = distance / 0) and it can throw the frame away.
        let now = if ts_ms != 0 { ts_ms } else { tp_now_ms() };
        self.tp_ts = if now > self.tp_ts {
            now
        } else {
            self.tp_ts.wrapping_add(1)
        };
        let mut r = [0u8; TP_REPORT_LEN];
        let len = self.tp_build_report(&mut r);
        if self.tp_rtail.wrapping_sub(self.tp_rhead) < TP_REPORTS as u32 {
            let at = (self.tp_rtail as usize) % TP_REPORTS;
            self.tp_reports[at][..len].copy_from_slice(&r[..len]);
            self.tp_rlen[at] = len as u8;
            self.tp_rtail = self.tp_rtail.wrapping_add(1);
        }
    }
}

/// Controller register, ring, slot, and PCI config state (locked by vCPU MMIO and poll).
struct ControllerState {
    pci: PciConfig,
    usbcmd: u32,
    usbsts: u32,
    dnctrl: u32,
    config: u32,
    dcbaap: u64,
    cmd: XhciRing,
    cmd_running: bool,
    portsc: [u32; XHCI_PORTS],
    intr: [XhciIntr; XHCI_INTRS],
    slot_used: [bool; XHCI_SLOTS + 1],
    slots: [XhciSlot; XHCI_SLOTS + 1],
    // Trackpad control/handshake state
    tp_mt: bool, // guest switched us to multitouch mode (feature report 2)
    tp_reqs: u32,
    tp_db: u32,
    tp_f1: [u8; 8], // feature report 1: header for the selected sensor register
    tp_f1_len: usize,
}

impl ControllerState {
    fn new() -> Self {
        // QEMU's xHCI IDs. Class 0x0c0330 with revision 0: macOS's IOPCIClassMatch compares all 32 bits.
        let mut pci = PciConfig::new(0x1b36, 0x000d, 0x0c03_3000, 0x1af4, 0x1100);
        pci.add_bar(0, BAR_SIZE, true);
        pci.config_mut()[0x60] = 0x30; // SBRN: USB 3.0 controller
        pci.config_mut()[0x61] = 0x20; // FLADJ default

        let mut s = Self {
            pci,
            usbcmd: 0,
            usbsts: 1,
            dnctrl: 0,
            config: 0,
            dcbaap: 0,
            cmd: XhciRing::default(),
            cmd_running: false,
            portsc: [0; XHCI_PORTS],
            intr: [XhciIntr::default(); XHCI_INTRS],
            slot_used: [false; XHCI_SLOTS + 1],
            slots: std::array::from_fn(|_| XhciSlot::new()),
            tp_mt: false,
            tp_reqs: 0,
            tp_db: 0,
            tp_f1: [0; 8],
            tp_f1_len: 0,
        };
        s.reset_controller();
        s
    }

    fn reset_controller(&mut self) {
        self.usbcmd = 0;
        self.usbsts = 1; // halted
        self.dnctrl = 0;
        self.config = 0;
        self.dcbaap = 0;
        self.cmd = XhciRing::default();
        self.cmd_running = false;
        for it in &mut self.intr {
            *it = XhciIntr {
                pcs: 1,
                ..XhciIntr::default()
            };
        }
        self.slot_used.fill(false);
        for slot in &mut self.slots {
            *slot = XhciSlot::new();
        }
        self.tp_mt = false;
        self.tp_reqs = 0;
        self.tp_db = 0;
        self.tp_f1 = [0; 8];
        self.tp_f1_len = 0;
        for p in 0..XHCI_PORTS {
            self.portsc[p] = PORT_PP
                | PORT_CCS
                | PORT_CSC
                | (DEVS[p].speed << PORT_SPEED_SHIFT)
                | (7 << PORT_PLS_SHIFT);
        }
        self.update_irq();
    }

    fn reset(&mut self, input: &Mutex<InputState>) {
        self.reset_controller();
        input.lock().unwrap().reset();
    }

    // ---- Interrupts and event ring ----

    fn update_irq(&mut self) {
        let mut level = false;
        for it in &self.intr {
            // IP (bit 0) and IE (bit 1)
            if (it.iman & 1) != 0 && (it.iman & 2) != 0 {
                level = true;
            }
        }
        self.pci.set_intx(level && (self.usbcmd & 4) != 0); // INTE
    }

    fn load_segment(&mut self, mem: &dyn GuestMem, intr_idx: usize) {
        let it = &mut self.intr[intr_idx];
        let mut raw = [0u8; 16];
        mem_read(mem, it.erstba.wrapping_add(16 * it.seg_index as u64), &mut raw);
        let base = u64::from_le_bytes(raw[0..8].try_into().unwrap());
        let size = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        it.seg_base = base & !0x3f;
        it.seg_size = size & 0xffff;
        it.index = 0;
    }

    fn event_to(
        &mut self,
        mem: &dyn GuestMem,
        target: usize,
        param: u64,
        status: u32,
        control: u32,
    ) {
        let idx = if target < XHCI_INTRS { target } else { 0 };
        if self.intr[idx].erstsz == 0 || self.intr[idx].seg_size == 0 {
            return;
        }
        let (trb_pa, pcs) = {
            let it = &self.intr[idx];
            (it.seg_base.wrapping_add(16 * it.index as u64), it.pcs)
        };
        let mut payload = [0u8; 12];
        payload[0..4].copy_from_slice(&(param as u32).to_le_bytes());
        payload[4..8].copy_from_slice(&((param >> 32) as u32).to_le_bytes());
        payload[8..12].copy_from_slice(&status.to_le_bytes());
        let dw3 = (control & !1) | pcs;
        // Write TRB payload before publishing the cycle bit with release ordering.
        mem_write(mem, trb_pa, &payload);
        fence(Ordering::Release);
        mem_write_u32(mem, trb_pa.wrapping_add(12), dw3);

        let wrap = {
            let it = &mut self.intr[idx];
            it.index += 1;
            if it.index == it.seg_size {
                it.seg_index += 1;
                if it.seg_index >= it.erstsz {
                    it.seg_index = 0;
                    it.pcs ^= 1;
                }
                true
            } else {
                false
            }
        };
        if wrap {
            self.load_segment(mem, idx);
        }
        self.intr[idx].iman |= 1; // IP
        self.usbsts |= 1 << 3; // EINT
        self.update_irq();
    }

    fn event(&mut self, mem: &dyn GuestMem, param: u64, status: u32, control: u32) {
        self.event_to(mem, 0, param, status, control);
    }

    fn port_event(&mut self, mem: &dyn GuestMem, port: usize) {
        self.event(
            mem,
            ((port as u64) + 1) << 24,
            CC_SUCCESS << 24,
            TRB_PORT_STATUS << 10,
        );
    }

    fn cmd_completion(&mut self, mem: &dyn GuestMem, trb_pa: u64, cc: u32, slot: usize) {
        self.event(
            mem,
            trb_pa,
            cc << 24,
            (TRB_CMD_COMPLETION << 10) | ((slot as u32) << 24),
        );
    }

    fn transfer_event(
        &mut self,
        mem: &dyn GuestMem,
        trb_pa: u64,
        cc: u32,
        residual: u32,
        slot: usize,
        dci: usize,
    ) {
        // Each transfer TRB names its interrupter in DW2 bits 31:22.
        let dw2 = mem_read_u32(mem, trb_pa.wrapping_add(8));
        let target = (dw2 >> 22) as usize;
        self.event_to(
            mem,
            target,
            trb_pa,
            (cc << 24) | (residual & 0x00ff_ffff),
            (TRB_TRANSFER_EVENT << 10) | ((dci as u32) << 16) | ((slot as u32) << 24),
        );
    }

    // ---- Device contexts (32 bytes each; output context is at DCBAA[slot]) ----

    fn out_ctx(&self, mem: &dyn GuestMem, slot: usize) -> u64 {
        mem_read_u64(mem, self.dcbaap.wrapping_add(8 * slot as u64)) & !0x3f
    }

    fn set_ep_state(&self, mem: &dyn GuestMem, slot: usize, dci: usize, state: u32) {
        let ctx = self.out_ctx(mem, slot).wrapping_add(32 * dci as u64);
        let dw0 = (mem_read_u32(mem, ctx) & !7) | (state & 7);
        mem_write_u32(mem, ctx, dw0);
    }

    // ---- Endpoint 0: control requests ----

    /// Feature report 1 was written with a register ID: remember the 5-byte header the guest
    /// reads back next, telling it how long that register's answer is.
    fn tp_select(&mut self, reg: u8) {
        let mut scratch = [0u8; 80];
        let n = tp_register(reg, &mut scratch);
        if n == 0 {
            self.tp_f1_len = 0;
            return;
        }
        self.tp_f1[0] = 0x01;
        self.tp_f1[1] = reg;
        self.tp_f1[2] = 0x00;
        self.tp_f1[3] = ((n - 1) & 0xff) as u8;
        self.tp_f1[4] = (((n - 1) >> 8) & 0xff) as u8;
        self.tp_f1_len = 5;
    }

    /// Answers a SETUP on endpoint 0. Returns `Some(len)` (bytes written to `out` for IN
    /// requests, or `Some(0)` for accepted OUT/no-data requests), or `None` to stall.
    fn control(
        &mut self,
        input: &Mutex<InputState>,
        slot: usize,
        setup: &[u8; 8],
        out: &mut [u8],
        max: usize,
    ) -> Option<usize> {
        let dev = self.slots[slot].dev;
        if dev < 0 || (dev as usize) >= XHCI_DEVICES {
            return None;
        }
        let d = &DEVS[dev as usize];
        let bm_req = setup[0];
        let req = setup[1];
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let wlen = u16::from_le_bytes([setup[6], setup[7]]);

        if xlog() {
            eprintln!("xhci: request {bm_req:02x} {req:02x} value {value:04x} len {wlen}");
            if dev == 1 && self.tp_reqs < 80 {
                self.tp_reqs += 1;
                eprintln!(
                    "hayate: xhci: tp request {bm_req:02x} {req:02x} value {value:04x} index {index:04x} len {wlen}"
                );
            }
        }

        let mut tmp = [0u8; TP_REPORT_LEN + 8];
        let src: &[u8] = if bm_req == 0x80 && req == 6 {
            // GET_DESCRIPTOR (device)
            let dt = (value >> 8) as u8;
            let idx = (value & 0xff) as usize;
            match dt {
                1 => d.device_desc,
                2 => d.config_desc,
                3 => {
                    if idx == 0 {
                        tmp[0] = 4;
                        tmp[1] = 3;
                        tmp[2] = 0x09;
                        tmp[3] = 0x04; // English (US)
                        &tmp[..4]
                    } else if idx < 4 {
                        let s = d.strings[idx].as_bytes();
                        let len = 2 + 2 * s.len();
                        tmp[0] = len as u8;
                        tmp[1] = 3;
                        for (i, &ch) in s.iter().enumerate() {
                            tmp[2 + 2 * i] = ch;
                            tmp[3 + 2 * i] = 0;
                        }
                        &tmp[..len]
                    } else {
                        return None;
                    }
                }
                _ => return None, // no device qualifier
            }
        } else if bm_req == 0x81 && req == 6 {
            // GET_DESCRIPTOR (interface): HID, report
            match (value >> 8) as u8 {
                0x22 => d.report_desc,
                0x21 => &d.config_desc[18..27],
                _ => return None,
            }
        } else if (bm_req == 0x80 || bm_req == 0x81 || bm_req == 0x82) && req == 0 {
            // GET_STATUS
            tmp[0] = 0;
            tmp[1] = 0;
            &tmp[..2]
        } else if bm_req == 0x80 && req == 8 {
            // GET_CONFIGURATION
            tmp[0] = self.slots[slot].configured;
            &tmp[..1]
        } else if bm_req == 0x00 && req == 9 {
            // SET_CONFIGURATION
            self.slots[slot].configured = (value & 0xff) as u8;
            return Some(0);
        } else if bm_req == 0x81 && req == 10 {
            // GET_INTERFACE
            tmp[0] = 0;
            &tmp[..1]
        } else if bm_req == 0xa1 && req == 1 {
            // GET_REPORT: wValue is (type << 8) | report ID
            if dev == 0 {
                let st = input.lock().unwrap().kbd_state;
                tmp[..8].copy_from_slice(&st);
                &tmp[..8]
            } else if dev == 2 {
                let st = input.lock().unwrap().tab_state;
                tmp[..7].copy_from_slice(&st);
                &tmp[..7]
            } else {
                let rtype = (value >> 8) as u8;
                let rid = (value & 0xff) as u8;
                if rtype == 3 {
                    // feature: sensor-configuration registers
                    if rid == 0x01 {
                        // header for the register just selected
                        if self.tp_f1_len == 0 {
                            return None;
                        }
                        let n = self.tp_f1_len;
                        tmp[..n].copy_from_slice(&self.tp_f1[..n]);
                        &tmp[..n]
                    } else if rid == 0x00 {
                        tmp[0] = 0x00;
                        tmp[1] = 0x01;
                        &tmp[..2]
                    } else if rid == 0x02 {
                        // multitouch mode: on
                        tmp[0] = 0x02;
                        tmp[1] = 0x01;
                        &tmp[..2]
                    } else {
                        let n = tp_register(rid, &mut tmp);
                        if n == 0 {
                            return None;
                        }
                        &tmp[..n]
                    }
                } else if rid == 0x02 {
                    // input: current touch state
                    let n = input.lock().unwrap().tp_build_report(&mut tmp);
                    &tmp[..n]
                } else if rid == 0x3f {
                    // vendor data channel: nothing on it
                    tmp[..16].fill(0);
                    &tmp[..16]
                } else {
                    // 0x44 is a constant report: zeros
                    out[..max].fill(0);
                    return Some(max);
                }
            }
        } else if bm_req == 0xa1 && (req == 2 || req == 3) {
            // GET_IDLE, GET_PROTOCOL
            tmp[0] = if req == 3 { 1 } else { 0 };
            &tmp[..1]
        } else if (bm_req & 0x60) == 0x20
            || (bm_req == 0x00 && (req == 1 || req == 3))
            || (bm_req == 0x01 && req == 11)
            || (bm_req == 0x02 && (req == 1 || req == 3))
            || ((bm_req & 0x60) == 0x40 && dev == 1)
        {
            // SET_IDLE, SET_PROTOCOL, SET_REPORT (trackpad multitouch switch and friends), and
            // vendor requests to the trackpad: accepted.
            return Some(0);
        } else {
            if xlog() {
                eprintln!(
                    "hayate: xhci: unhandled request {bm_req:02x} {req:02x} value {value:04x} (slot {slot}, device {dev})"
                );
            }
            return None;
        };

        let len = src.len().min(max);
        out[..len].copy_from_slice(&src[..len]);
        Some(len)
    }

    /// Runs the control transfers queued on `slot`'s endpoint 0 (DCI 1).
    fn run_ep0(&mut self, mem: &dyn GuestMem, input: &Mutex<InputState>, slot: usize) {
        while let Some((trb, at)) = self.slots[slot].ep[1].peek(mem) {
            let trb_type = (trb[3] >> 10) & 0x3f;
            let ioc = ((trb[3] >> 5) & 1) != 0;
            match trb_type {
                TRB_SETUP => {
                    let mut setup = [0u8; 8];
                    setup[0..4].copy_from_slice(&trb[0].to_le_bytes());
                    setup[4..8].copy_from_slice(&trb[1].to_le_bytes());
                    let wlen = u16::from_le_bytes([setup[6], setup[7]]) as usize;
                    let mut reply = [0u8; 256];
                    let max = wlen.min(reply.len());
                    let res = self.control(input, slot, &setup, &mut reply, max);
                    self.slots[slot].ep0_reply = reply;
                    self.slots[slot].ep0_reply_len = res;
                    self.slots[slot].ep[1].advance();
                    if res.is_none() {
                        self.transfer_event(mem, at, CC_STALL, 0, slot, 1);
                        self.set_ep_state(mem, slot, 1, 2); // halted
                        self.slots[slot].ep_running[1] = false;
                        return;
                    }
                    if ioc {
                        self.transfer_event(mem, at, CC_SUCCESS, 0, slot, 1);
                    }
                }
                TRB_DATA => {
                    let buf = ((trb[1] as u64) << 32) | (trb[0] as u64);
                    let want = trb[2] & 0x1_ffff;
                    let dir_in = ((trb[3] >> 16) & 1) != 0;
                    let n: u32;
                    if dir_in {
                        let rlen = self.slots[slot].ep0_reply_len.unwrap_or(0) as u32;
                        n = rlen.min(want);
                        if n > 0 {
                            mem_write(mem, buf, &self.slots[slot].ep0_reply[..n as usize]);
                        }
                    } else {
                        n = want; // SET_REPORT and friends: consume data
                        if self.slots[slot].dev == 1 && want >= 2 {
                            let mut data = [0u8; 2];
                            mem_read(mem, buf, &mut data);
                            if data[0] == 0x02 && (data[1] & 1) != 0 {
                                self.tp_mt = true; // guest switched pad to multitouch
                                if xlog() {
                                    eprintln!("hayate: xhci: trackpad: multitouch on");
                                }
                            } else if data[0] == 0x01 {
                                self.tp_select(data[1]); // guest selected a sensor register
                                if xlog() {
                                    let rlen = if self.tp_f1_len != 0 {
                                        self.tp_f1[3]
                                    } else {
                                        0
                                    };
                                    eprintln!(
                                        "hayate: xhci: trackpad: select register {:02x} ({rlen} bytes)",
                                        data[1]
                                    );
                                }
                            } else if xlog() {
                                eprintln!(
                                    "hayate: xhci: trackpad: set report {:02x} {:02x}",
                                    data[0], data[1]
                                );
                            }
                        }
                    }
                    self.slots[slot].ep[1].advance();
                    let isp = ((trb[3] >> 2) & 1) != 0;
                    if ioc || (isp && n < want) {
                        let cc = if n < want { CC_SHORT_PACKET } else { CC_SUCCESS };
                        self.transfer_event(mem, at, cc, want - n, slot, 1);
                    }
                }
                TRB_STATUS | _ => {
                    self.slots[slot].ep[1].advance();
                    if ioc {
                        self.transfer_event(mem, at, CC_SUCCESS, 0, slot, 1);
                    }
                }
            }
        }
    }

    /// Delivers waiting reports for `slot`'s device into its interrupt IN endpoint's posted TRBs.
    fn run_ep_in(&mut self, mem: &dyn GuestMem, input: &Mutex<InputState>, slot: usize) {
        let dev = self.slots[slot].dev;
        if dev < 0 {
            return;
        }
        let Some(dci) = (2..XHCI_EPS).find(|&d| self.slots[slot].ep_running[d]) else {
            return;
        };

        let mut inp = input.lock().unwrap();
        match dev {
            0 => {
                // Keyboard (8-byte boot reports).
                while inp.kbd_rhead != inp.kbd_rtail {
                    let Some((trb, at)) = self.slots[slot].ep[dci].peek(mem) else {
                        break;
                    };
                    let trb_type = (trb[3] >> 10) & 0x3f;
                    self.slots[slot].ep[dci].advance();
                    if trb_type != TRB_NORMAL {
                        continue;
                    }
                    let buf = ((trb[1] as u64) << 32) | (trb[0] as u64);
                    let want = trb[2] & 0x1_ffff;
                    let n = want.min(8);
                    let rep = inp.kbd_reports[(inp.kbd_rhead as usize) % XHCI_REPORTS];
                    mem_write(mem, buf, &rep[..n as usize]);
                    inp.kbd_rhead = inp.kbd_rhead.wrapping_add(1);
                    inp.kbd_delivered += 1;
                    let cc = if n < want { CC_SHORT_PACKET } else { CC_SUCCESS };
                    self.transfer_event(mem, at, cc, want - n, slot, dci);
                }
            }
            1 => {
                // Magic Trackpad 2 (variable-length multitouch reports).
                while inp.tp_rhead != inp.tp_rtail {
                    let Some((trb, at)) = self.slots[slot].ep[dci].peek(mem) else {
                        break;
                    };
                    let trb_type = (trb[3] >> 10) & 0x3f;
                    self.slots[slot].ep[dci].advance();
                    if trb_type != TRB_NORMAL {
                        continue;
                    }
                    let buf = ((trb[1] as u64) << 32) | (trb[0] as u64);
                    let want = trb[2] & 0x1_ffff;
                    let idx = (inp.tp_rhead as usize) % TP_REPORTS;
                    let len = inp.tp_rlen[idx] as u32;
                    let n = want.min(len);
                    let rep = inp.tp_reports[idx];
                    mem_write(mem, buf, &rep[..n as usize]);
                    inp.tp_rhead = inp.tp_rhead.wrapping_add(1);
                    inp.tp_delivered += 1;
                    if xlog() {
                        if inp.tp_delivered <= 16 {
                            eprintln!(
                                "hayate: xhci: trackpad: {n} bytes to guest (delivered {})",
                                inp.tp_delivered
                            );
                        }
                        if len >= 30 && inp.tp_multi_logs < 40 {
                            inp.tp_multi_logs += 1;
                            let nf = ((len - 12) / 9) as usize;
                            let mut line = format!("hayate: xhci: trackpad: {nf} fingers:");
                            for i in 0..nf {
                                let b = &rep[12 + 9 * i..12 + 9 * (i + 1)];
                                let mut xc = (b[0] as i32) | (((b[1] & 0x1f) as i32) << 8);
                                if (xc & 0x1000) != 0 {
                                    xc -= 0x2000;
                                }
                                let mut yc = (((b[1] >> 5) & 0x7) as i32)
                                    | ((b[2] as i32) << 3)
                                    | (((b[3] & 0x3) as i32) << 11);
                                if (yc & 0x1000) != 0 {
                                    yc -= 0x2000;
                                }
                                line.push_str(&format!(
                                    " [id{} x{xc} y{yc} s{}]",
                                    b[8] & 0xf,
                                    (b[3] >> 5) & 7
                                ));
                            }
                            eprintln!("{line}");
                        }
                    }
                    let cc = if n < want { CC_SHORT_PACKET } else { CC_SUCCESS };
                    self.transfer_event(mem, at, cc, want - n, slot, dci);
                }
            }
            2 => {
                // Absolute tablet (7-byte reports).
                while inp.tab_rhead != inp.tab_rtail {
                    let Some((trb, at)) = self.slots[slot].ep[dci].peek(mem) else {
                        break;
                    };
                    let trb_type = (trb[3] >> 10) & 0x3f;
                    self.slots[slot].ep[dci].advance();
                    if trb_type != TRB_NORMAL {
                        continue;
                    }
                    let buf = ((trb[1] as u64) << 32) | (trb[0] as u64);
                    let want = trb[2] & 0x1_ffff;
                    let n = want.min(7);
                    let rep = inp.tab_reports[(inp.tab_rhead as usize) % TAB_REPORTS];
                    mem_write(mem, buf, &rep[..n as usize]);
                    inp.tab_rhead = inp.tab_rhead.wrapping_add(1);
                    if inp.tab_rhead == inp.tab_rtail {
                        inp.tab_tail_coalescable = false;
                    }
                    inp.tab_delivered += 1;
                    if xlog() && inp.tab_delivered <= 24 {
                        eprintln!("hayate: xhci: tablet: {:02x?} to guest (delivered {})", &rep[..n as usize], inp.tab_delivered);
                    }
                    let cc = if n < want { CC_SHORT_PACKET } else { CC_SUCCESS };
                    self.transfer_event(mem, at, cc, want - n, slot, dci);
                }
            }
            _ => {}
        }
    }

    // ---- Commands ----

    fn init_ring_from_ctx(&mut self, mem: &dyn GuestMem, slot: usize, dci: usize) {
        let ctx = self.out_ctx(mem, slot).wrapping_add(32 * dci as u64);
        let deq = mem_read_u64(mem, ctx.wrapping_add(8));
        self.slots[slot].ep[dci].dequeue = deq & !0xf;
        self.slots[slot].ep[dci].ccs = (deq & 1) as u32;
        self.slots[slot].ep_running[dci] = true;
    }

    fn address_device(&mut self, mem: &dyn GuestMem, slot: usize, input: u64, bsr: bool) -> u32 {
        let out = self.out_ctx(mem, slot);
        let mut slot_ctx = [0u8; 32];
        let mut ep0 = [0u8; 32];
        mem_read(mem, input.wrapping_add(32), &mut slot_ctx);
        mem_read(mem, input.wrapping_add(64), &mut ep0);
        let port = slot_ctx[6] as i32; // root hub port number, DW1 bits 23:16
        let dev = port - 1;
        if dev < 0 || (dev as usize) >= XHCI_DEVICES {
            return CC_TRB_ERROR;
        }
        self.slots[slot].dev = dev;
        let dw3: u32 = ((if bsr { 1 } else { 2 }) << 27) | if bsr { 0 } else { slot as u32 };
        slot_ctx[12..16].copy_from_slice(&dw3.to_le_bytes());
        let mut e0 = u32::from_le_bytes(ep0[0..4].try_into().unwrap());
        e0 = (e0 & !7) | 1; // running
        ep0[0..4].copy_from_slice(&e0.to_le_bytes());
        mem_write(mem, out, &slot_ctx);
        mem_write(mem, out.wrapping_add(32), &ep0);
        self.init_ring_from_ctx(mem, slot, 1);
        CC_SUCCESS
    }

    fn configure_endpoints(
        &mut self,
        mem: &dyn GuestMem,
        slot: usize,
        input: u64,
        deconfigure: bool,
    ) -> u32 {
        let out = self.out_ctx(mem, slot);
        if deconfigure {
            for dci in 2..XHCI_EPS {
                self.slots[slot].ep_running[dci] = false;
            }
            return CC_SUCCESS;
        }
        let drop = mem_read_u32(mem, input);
        let add = mem_read_u32(mem, input.wrapping_add(4));
        for dci in 2..XHCI_EPS {
            if (drop & (1u32 << dci)) != 0 {
                self.slots[slot].ep_running[dci] = false;
                let zero = [0u8; 32];
                mem_write(mem, out.wrapping_add(32 * dci as u64), &zero);
            }
            if (add & (1u32 << dci)) != 0 {
                let mut ep = [0u8; 32];
                mem_read(mem, input.wrapping_add(32 * (dci as u64 + 1)), &mut ep);
                let mut e0 = u32::from_le_bytes(ep[0..4].try_into().unwrap());
                e0 = (e0 & !7) | 1;
                ep[0..4].copy_from_slice(&e0.to_le_bytes());
                mem_write(mem, out.wrapping_add(32 * dci as u64), &ep);
                self.init_ring_from_ctx(mem, slot, dci);
            }
        }
        let dw3: u32 = (3 << 27) | (slot as u32); // configured
        if (add & 1) != 0 {
            let mut slot_ctx = [0u8; 32];
            mem_read(mem, input.wrapping_add(32), &mut slot_ctx);
            slot_ctx[12..16].copy_from_slice(&dw3.to_le_bytes());
            mem_write(mem, out, &slot_ctx);
        } else {
            mem_write_u32(mem, out.wrapping_add(12), dw3);
        }
        CC_SUCCESS
    }

    fn run_commands(&mut self, mem: &dyn GuestMem) {
        while let Some((trb, at)) = self.cmd.peek(mem) {
            self.cmd.advance();
            let trb_type = (trb[3] >> 10) & 0x3f;
            let slot = (trb[3] >> 24) as usize;
            let ptr = (((trb[1] as u64) << 32) | (trb[0] as u64)) & !0xf;
            let mut cc = CC_SUCCESS;
            if xlog() {
                eprintln!(
                    "xhci: command {trb_type} slot {slot} ptr {ptr:x} dw3 {:08x}",
                    trb[3]
                );
            }
            // The slot ID is guest-supplied (8 bits): every command except ENABLE_SLOT and
            // NOOP_CMD indexes `self.slots` with it.
            if trb_type != TRB_ENABLE_SLOT
                && trb_type != TRB_NOOP_CMD
                && !(1..=XHCI_SLOTS).contains(&slot)
            {
                self.cmd_completion(mem, at, CC_SLOT_NOT_ENABLED, slot);
                continue;
            }
            match trb_type {
                TRB_ENABLE_SLOT => {
                    if let Some(s) = (1..=XHCI_SLOTS).find(|&s| !self.slot_used[s]) {
                        self.slot_used[s] = true;
                        self.cmd_completion(mem, at, CC_SUCCESS, s);
                    } else {
                        self.cmd_completion(mem, at, CC_SLOTS_FULL, 0);
                    }
                    continue;
                }
                TRB_DISABLE_SLOT => {
                    if (1..=XHCI_SLOTS).contains(&slot) {
                        self.slot_used[slot] = false;
                        self.slots[slot].dev = -1;
                        self.slots[slot].ep_running.fill(false);
                    }
                }
                TRB_ADDRESS_DEVICE => {
                    cc = self.address_device(mem, slot, ptr, ((trb[3] >> 9) & 1) != 0);
                }
                TRB_CONFIGURE_EP => {
                    cc = self.configure_endpoints(mem, slot, ptr, ((trb[3] >> 9) & 1) != 0);
                }
                TRB_EVALUATE_CTX => {
                    // EP0 max packet size, slot fields: copy what was added.
                    let add = mem_read_u32(mem, ptr.wrapping_add(4));
                    let out = self.out_ctx(mem, slot);
                    if (add & 2) != 0 {
                        let dw1 = mem_read_u32(mem, ptr.wrapping_add(64 + 4));
                        mem_write_u32(mem, out.wrapping_add(32 + 4), dw1);
                    }
                }
                TRB_RESET_EP => {
                    let dci = ((trb[3] >> 16) & 0x1f) as usize;
                    self.set_ep_state(mem, slot, dci, 3); // stopped
                }
                TRB_STOP_EP => {
                    let dci = ((trb[3] >> 16) & 0x1f) as usize;
                    self.slots[slot].ep_running[dci] = false;
                    self.set_ep_state(mem, slot, dci, 3);
                    // Write the dequeue pointer back into the output context for the driver.
                    let deq =
                        self.slots[slot].ep[dci].dequeue | (self.slots[slot].ep[dci].ccs as u64);
                    let out = self.out_ctx(mem, slot);
                    mem_write_u64(mem, out.wrapping_add(32 * dci as u64 + 8), deq);
                }
                TRB_SET_TR_DEQUEUE => {
                    let dci = ((trb[3] >> 16) & 0x1f) as usize;
                    let p = ((trb[1] as u64) << 32) | (trb[0] as u64);
                    self.slots[slot].ep[dci].dequeue = p & !0xf;
                    self.slots[slot].ep[dci].ccs = (p & 1) as u32;
                    let out = self.out_ctx(mem, slot);
                    mem_write_u64(mem, out.wrapping_add(32 * dci as u64 + 8), p);
                }
                TRB_RESET_DEVICE => {
                    for dci in 2..XHCI_EPS {
                        self.slots[slot].ep_running[dci] = false;
                    }
                    let dw3: u32 = 1 << 27; // default state, address 0
                    let out = self.out_ctx(mem, slot);
                    mem_write_u32(mem, out.wrapping_add(12), dw3);
                    self.slots[slot].configured = 0;
                }
                TRB_NOOP_CMD => {}
                _ => {
                    if xlog() {
                        eprintln!("hayate: xhci: unhandled command TRB type {trb_type}");
                    }
                    cc = CC_TRB_ERROR;
                }
            }
            self.cmd_completion(mem, at, cc, slot);
        }
    }

    // ---- Root-hub ports ----

    /// Connects all three built-in devices with their respective USB speeds (port 1 full-speed
    /// keyboard, port 2 high-speed Magic Trackpad 2, port 3 full-speed tablet).
    fn port_connect(&mut self, mem: &dyn GuestMem) {
        for p in 0..XHCI_PORTS {
            self.portsc[p] = PORT_PP
                | PORT_CCS
                | PORT_CSC
                | (DEVS[p].speed << PORT_SPEED_SHIFT)
                | (7 << PORT_PLS_SHIFT);
            self.port_event(mem, p);
        }
    }

    fn port_write(&mut self, mem: &dyn GuestMem, p: usize, v: u32) {
        if xlog() {
            eprintln!("xhci: portsc write {v:08x} (was {:08x})", self.portsc[p]);
        }
        let mut s = self.portsc[p];
        s &= !(v & PORT_CHANGES); // write 1 to clear
        if (v & PORT_PED) != 0 {
            s &= !PORT_PED;
        }
        if (v & PORT_PR) != 0 {
            // Reset: enabled, in U0.
            s = (s & !(0xf << PORT_PLS_SHIFT)) | PORT_PED | PORT_PRC;
            self.portsc[p] = s;
            self.port_event(mem, p);
            return;
        }
        if (v & PORT_LWS) != 0 && (s & PORT_CCS) != 0 {
            let pls = (v >> PORT_PLS_SHIFT) & 0xf;
            s = (s & !(0xf << PORT_PLS_SHIFT)) | (pls << PORT_PLS_SHIFT);
            if pls == 0 || pls == 15 {
                // U0 or resume: report link state change.
                s = (s & !(0xf << PORT_PLS_SHIFT)) | PORT_PLC;
                self.portsc[p] = s;
                self.port_event(mem, p);
                return;
            }
        }
        s = (s & !PORT_PP) | (v & PORT_PP);
        self.portsc[p] = s;
    }

    // ---- BAR 0 MMIO ----

    fn bar_read(&self, bar: usize, off: u64, size: u8) -> u64 {
        if bar != 0 {
            return 0;
        }
        if xlog() {
            static READ_LOGS: AtomicU32 = AtomicU32::new(0);
            if READ_LOGS.fetch_add(1, Ordering::Relaxed) < 60 {
                eprintln!("xhci: read +{off:x} ({size})");
            }
        }
        let mut v: u64 = 0;
        if off < CAPLENGTH {
            const CAP: [u32; 8] = [
                (CAPLENGTH as u32) | (0x0100u32 << 16), // CAPLENGTH, HCIVERSION 1.0
                (XHCI_SLOTS as u32) | ((XHCI_INTRS as u32) << 8) | ((XHCI_PORTS as u32) << 24),
                1u32 << 4, // ERST max 2 segments
                0,
                1u32 | (((XECP / 4) as u32) << 16), // 64-bit addressing, extended caps
                DB as u32,
                RT as u32,
                0,
            ];
            let i = (off / 4) as usize;
            if i < CAP.len() {
                v = CAP[i] as u64;
                if size == 8 && i + 1 < CAP.len() {
                    v |= (CAP[i + 1] as u64) << 32;
                }
                v >>= 8 * (off & 3);
            }
        } else if (XECP..XECP + 16).contains(&off) {
            // Supported Protocol Capability: USB 2.0 on all ports (offset 1, count XHCI_PORTS).
            const EXT: [u32; 4] = [
                2u32 | (0x0200u32 << 16),
                0x2042_5355, // "USB "
                1u32 | ((XHCI_PORTS as u32) << 8),
                0,
            ];
            let i = ((off - XECP) / 4) as usize;
            v = EXT[i] as u64;
            if size == 8 && i + 1 < EXT.len() {
                v |= (EXT[i + 1] as u64) << 32;
            }
            v >>= 8 * ((off - XECP) & 3);
        } else if (OP..PORTREGS).contains(&off) {
            v = match off - OP {
                0x00 => self.usbcmd as u64,
                0x04 => self.usbsts as u64,
                0x08 => 1, // 4 KB pages
                0x14 => self.dnctrl as u64,
                0x18 => {
                    if self.cmd_running {
                        8
                    } else {
                        0
                    }
                } // CRCR reads CRR only
                0x1c => 0,
                0x30 => {
                    if size == 8 {
                        self.dcbaap
                    } else {
                        (self.dcbaap as u32) as u64
                    }
                }
                0x34 => self.dcbaap >> 32,
                0x38 => self.config as u64,
                _ => 0,
            };
        } else if off >= PORTREGS && off < PORTREGS + 16 * XHCI_PORTS as u64 {
            let p = ((off - PORTREGS) / 16) as usize;
            v = if (off - PORTREGS) % 16 == 0 {
                self.portsc[p] as u64
            } else {
                0
            };
        } else if off >= RT && off < RT + 0x20 + 32 * XHCI_INTRS as u64 {
            if off - RT < 0x20 {
                return 0; // MFINDEX
            }
            let it = &self.intr[((off - RT - 0x20) / 32) as usize];
            v = match (off - RT - 0x20) % 32 {
                0x00 => it.iman as u64,
                0x04 => it.imod as u64,
                0x08 => it.erstsz as u64,
                0x10 => {
                    if size == 8 {
                        it.erstba
                    } else {
                        (it.erstba as u32) as u64
                    }
                }
                0x14 => it.erstba >> 32,
                0x18 => it.erdp,
                0x1c => it.erdp >> 32,
                _ => 0,
            };
        }
        if size > 0 && size < 8 {
            v &= (1u64 << (size as u32 * 8)) - 1;
        }
        v
    }

    fn bar_write(
        &mut self,
        mem: &dyn GuestMem,
        input: &Mutex<InputState>,
        bar: usize,
        off: u64,
        v: u64,
        size: u8,
    ) {
        if bar != 0 {
            return;
        }
        if xlog() && off < DB {
            eprintln!("xhci: write +{off:x} = {v:x} ({size})");
        }
        if (OP..PORTREGS).contains(&off) {
            let r = off - OP;
            match r {
                0x00 => {
                    if (v & 2) != 0 {
                        // HCRST
                        self.reset(input);
                        self.port_connect(mem);
                        self.usbsts |= 1;
                        return;
                    }
                    if (v & 1) != 0 && (self.usbcmd & 1) == 0 {
                        // Run
                        self.usbcmd = v as u32;
                        self.usbsts &= !1;
                        for p in 0..XHCI_PORTS {
                            if (self.portsc[p] & PORT_CSC) != 0 {
                                self.port_event(mem, p);
                            }
                        }
                    } else if (v & 1) == 0 {
                        self.usbcmd = v as u32;
                        self.usbsts |= 1;
                    } else {
                        self.usbcmd = v as u32;
                    }
                    self.update_irq();
                }
                0x04 => {
                    // HSE, EINT, PCD, SRE: write 1 to clear
                    self.usbsts &= !((v as u32) & ((1 << 2) | (1 << 3) | (1 << 4) | (1 << 10)));
                }
                0x14 => self.dnctrl = v as u32,
                0x18 | 0x1c => {
                    if r == 0x18 && size == 4 {
                        // Low half: pointer low bits and RCS
                        self.cmd.dequeue =
                            (self.cmd.dequeue & !0xffff_ffff) | (((v as u32) & !0x3f) as u64);
                        self.cmd.ccs = (v & 1) as u32;
                    } else if r == 0x1c {
                        self.cmd.dequeue = (self.cmd.dequeue & 0xffff_ffff) | (v << 32);
                    } else {
                        self.cmd.dequeue = v & !0x3f;
                        self.cmd.ccs = (v & 1) as u32;
                    }
                }
                0x30 | 0x34 => {
                    set64(&mut self.dcbaap, r - 0x30, v, size);
                    self.dcbaap &= !0x3f;
                }
                0x38 => self.config = v as u32,
                _ => {}
            }
        } else if off >= PORTREGS && off < PORTREGS + 16 * XHCI_PORTS as u64 {
            if (off - PORTREGS) % 16 == 0 {
                let p = ((off - PORTREGS) / 16) as usize;
                self.port_write(mem, p, v as u32);
            }
        } else if off >= RT + 0x20 && off < RT + 0x20 + 32 * XHCI_INTRS as u64 {
            let intr_idx = ((off - RT - 0x20) / 32) as usize;
            let r = (off - RT - 0x20) % 32;
            match r {
                0x00 => {
                    let it = &mut self.intr[intr_idx];
                    if (v & 1) != 0 {
                        it.iman &= !1; // IP: write 1 to clear
                    }
                    it.iman = (it.iman & 1) | ((v as u32) & 2);
                    self.update_irq();
                }
                0x04 => self.intr[intr_idx].imod = v as u32,
                0x08 => self.intr[intr_idx].erstsz = (v as u32) & 0xffff,
                0x10 | 0x14 => {
                    set64(&mut self.intr[intr_idx].erstba, r - 0x10, v, size);
                    if r == 0x14 || size == 8 {
                        // The high half (or full 64-bit value) is written last.
                        let it = &mut self.intr[intr_idx];
                        it.erstba &= !0x3f;
                        it.seg_index = 0;
                        it.pcs = 1;
                        self.load_segment(mem, intr_idx);
                    }
                }
                0x18 | 0x1c => {
                    let it = &mut self.intr[intr_idx];
                    set64(&mut it.erdp, r - 0x18, v, size);
                    if r == 0x18 && (v & 8) != 0 {
                        it.erdp &= !8; // EHB: write 1 to clear
                    }
                }
                _ => {}
            }
        } else if off >= DB && off < DB + 4 * (XHCI_SLOTS as u64 + 1) {
            let slot = ((off - DB) / 4) as usize;
            if slot == 0 {
                self.cmd_running = true;
                self.run_commands(mem);
            } else if slot <= XHCI_SLOTS && self.slots[slot].dev >= 0 {
                let dci = (v & 0xff) as usize;
                if !(1..XHCI_EPS).contains(&dci) {
                    return;
                }
                if xlog() && self.slots[slot].dev == 1 && self.tp_db < 8 {
                    self.tp_db += 1;
                    eprintln!("hayate: xhci: trackpad: doorbell dci {dci}");
                }
                // A doorbell restarts a stopped endpoint (a halted one waits for Reset Endpoint).
                let ep_pa = self.out_ctx(mem, slot).wrapping_add(32 * dci as u64);
                let state = mem_read_u32(mem, ep_pa) & 7;
                if state == 2 {
                    return;
                }
                if state != 1 {
                    self.set_ep_state(mem, slot, dci, 1);
                }
                self.slots[slot].ep_running[dci] = true;
                if dci == 1 {
                    self.run_ep0(mem, input, slot);
                } else {
                    self.run_ep_in(mem, input, slot);
                }
            }
        }
    }
}

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// xHCI 1.0 PCI host controller with built-in USB HID keyboard (port 1), Magic Trackpad 2
/// (port 2), and absolute tablet (port 3).
///
/// Implements [`PciFunction`] to attach to [`crate::pcie::Pcie`]. All mutable state is
/// synchronized internally so host UI threads, the poll thread, and vCPU MMIO threads can call
/// into it concurrently.
pub struct Xhci {
    mem: Arc<dyn GuestMem>,
    ctrl: Mutex<ControllerState>,
    input: Mutex<InputState>,
    wake: Mutex<Option<WakeFn>>,
}

impl Xhci {
    /// Creates a new xHCI controller backed by `mem` for guest DMA (rings, contexts, buffers).
    pub fn new(mem: Arc<dyn GuestMem>) -> Arc<Self> {
        Arc::new(Self {
            mem,
            ctrl: Mutex::new(ControllerState::new()),
            input: Mutex::new(InputState::new()),
            wake: Mutex::new(None),
        })
    }

    /// Registers a wake hook invoked whenever host input is queued (mirrors `VirtioInput::set_wake`).
    pub fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        *self.wake.lock().unwrap() = Some(Arc::from(wake));
    }

    fn fire_wake(&self) {
        let cb = self.wake.lock().unwrap().clone();
        if let Some(f) = cb {
            f();
        }
    }

    /// Any thread: a key went down or up (HID usage page 7 usage, e.g. 4 = A; `0xe0..=0xe7` are
    /// modifiers).
    pub fn key_hid(&self, usage: u8, down: bool) {
        if usage == 0 {
            return;
        }
        {
            let mut inp = self.input.lock().unwrap();
            let s = &mut inp.kbd_state;
            if (0xe0..=0xe7).contains(&usage) {
                // Modifiers live in byte 0.
                let bit = 1u8 << (usage - 0xe0);
                if down {
                    s[0] |= bit;
                } else {
                    s[0] &= !bit;
                }
            } else {
                let pos = s[2..8].iter().position(|&u| u == usage).map(|i| i + 2);
                if down && pos.is_none() {
                    // Not held yet: take a free slot.
                    if let Some(free) = s[2..8].iter().position(|&u| u == 0).map(|i| i + 2) {
                        s[free] = usage;
                    }
                } else if !down {
                    if let Some(i) = pos {
                        // Released: close the gap.
                        s.copy_within(i + 1..8, i);
                        s[7] = 0;
                    }
                }
            }
            let report = *s;
            if inp.kbd_rtail.wrapping_sub(inp.kbd_rhead) < XHCI_REPORTS as u32 {
                let at = (inp.kbd_rtail as usize) % XHCI_REPORTS;
                inp.kbd_reports[at] = report;
                inp.kbd_rtail = inp.kbd_rtail.wrapping_add(1);
            }
        }
        self.fire_wake();
    }

    /// Any thread: key down or up by Linux input key code (what the host UI produces).
    pub fn key_linux(&self, code: u16, down: bool) {
        if (code as usize) < LINUX_TO_HID.len() {
            self.key_hid(LINUX_TO_HID[code as usize], down);
        }
    }

    /// Any thread: a Magic Trackpad 2 touch.
    ///
    /// `phase`: 0 down, 1 move, 2 up; `id`: stable `1..=15` for this touch; `x`, `y` in sensor
    /// units `0..TP_SENSOR_X` / `0..TP_SENSOR_Y`. Down and up report at once; a move only updates
    /// the finger and [`Xhci::touch_frame`] commits one report for all fingers that moved together.
    /// `ts_ms` is the touch sample's own clock in milliseconds so the guest computes accurate
    /// finger velocity.
    pub fn touch(&self, id: i32, phase: i32, x: i32, y: i32, ts_ms: u32) {
        if !(1..=15).contains(&id) {
            return;
        }
        {
            let mut inp = self.input.lock().unwrap();
            if phase == 0 {
                if let Some(f) = inp.tp_fingers.iter_mut().find(|f| !f.active) {
                    f.active = true;
                    f.id = id;
                    f.x = x;
                    f.y = y;
                    f.state = 4; // contact: a touch, not a hover, so the guest tracks it at once
                    inp.tp_queue(ts_ms);
                }
            } else if let Some(idx) = inp.tp_fingers.iter().position(|f| f.active && f.id == id) {
                if phase == 1 {
                    let f = &mut inp.tp_fingers[idx];
                    f.x = x;
                    f.y = y;
                    if f.state == 3 {
                        f.state = 4;
                    }
                    // No report yet: caller commits a move batch with touch_frame().
                } else {
                    inp.tp_fingers[idx].state = 7; // stop
                    inp.tp_queue(ts_ms);
                    inp.tp_fingers[idx].active = false;
                    inp.tp_fingers[idx].state = 0; // none
                    inp.tp_queue(ts_ms);
                }
            }
        }
        self.fire_wake();
    }

    /// Any thread: commits one trackpad frame with every finger's current state (ends a move
    /// batch), stamped with the touch sample's own clock (`ts_ms`, in milliseconds).
    pub fn touch_frame(&self, ts_ms: u32) {
        {
            let mut inp = self.input.lock().unwrap();
            inp.tp_queue(ts_ms);
        }
        self.fire_wake();
    }

    /// Any thread: Magic Trackpad 2 physical click button, down or up.
    pub fn touch_button(&self, down: bool) {
        {
            let mut inp = self.input.lock().unwrap();
            let b = u8::from(down);
            if inp.tp_button != b {
                inp.tp_button = b;
                inp.tp_queue(0);
            }
        }
        self.fire_wake();
    }

    /// Any thread: absolute tablet pointer state.
    ///
    /// `x`, `y` in `0..=32767`; `buttons` bit 0 left, bit 1 right, bit 2 middle.
    /// If the newest queued report differs from the previous state only in `x`/`y` (no button
    /// change and no wheel/pan), it is replaced in place instead of appended, preserving ordering
    /// of button transitions.
    pub fn tablet(&self, x: u16, y: u16, buttons: u8) {
        let x = x.min(32767);
        let y = y.min(32767);
        let b = buttons & 0x07;
        let rep = [
            b,
            (x & 0xff) as u8,
            (x >> 8) as u8,
            (y & 0xff) as u8,
            (y >> 8) as u8,
            0,
            0,
        ];
        {
            let mut inp = self.input.lock().unwrap();
            let prev_buttons = inp.tab_state[0];
            inp.tab_state = rep;
            let same_buttons = b == prev_buttons;
            if inp.tab_rhead != inp.tab_rtail && inp.tab_tail_coalescable && same_buttons {
                // Replace the newest queued move-only report in place.
                let last = (inp.tab_rtail.wrapping_sub(1) as usize) % TAB_REPORTS;
                inp.tab_reports[last] = rep;
            } else if inp.tab_rtail.wrapping_sub(inp.tab_rhead) < TAB_REPORTS as u32 {
                let at = (inp.tab_rtail as usize) % TAB_REPORTS;
                inp.tab_reports[at] = rep;
                inp.tab_rtail = inp.tab_rtail.wrapping_add(1);
                inp.tab_tail_coalescable = same_buttons;
            } else if xlog() {
                eprintln!("hayate: xhci: tablet: queue full, report dropped");
            }
        }
        self.fire_wake();
    }

    /// Any thread: absolute tablet vertical wheel and horizontal AC Pan scroll impulses (`-127..=127`).
    pub fn tablet_wheel(&self, vertical: i8, horizontal: i8) {
        if vertical == 0 && horizontal == 0 {
            return;
        }
        let v = vertical.clamp(-127, 127) as u8;
        let h = horizontal.clamp(-127, 127) as u8;
        {
            let mut inp = self.input.lock().unwrap();
            let mut rep = inp.tab_state;
            rep[5] = v;
            rep[6] = h;
            if inp.tab_rtail.wrapping_sub(inp.tab_rhead) < TAB_REPORTS as u32 {
                let at = (inp.tab_rtail as usize) % TAB_REPORTS;
                inp.tab_reports[at] = rep;
                inp.tab_rtail = inp.tab_rtail.wrapping_add(1);
                inp.tab_tail_coalescable = false;
            }
        }
        self.fire_wake();
    }

    /// Device / poll thread: hands waiting reports for all addressed devices to posted guest IN
    /// transfer TRBs.
    pub fn poll(&self) {
        if !self.input.lock().unwrap().has_pending() {
            return;
        }
        let mut ctrl = self.ctrl.lock().unwrap();
        for slot in 1..=XHCI_SLOTS {
            if ctrl.slots[slot].dev >= 0 {
                ctrl.run_ep_in(self.mem.as_ref(), &self.input, slot);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn queued_kbd_reports(&self) -> Vec<[u8; 8]> {
        let inp = self.input.lock().unwrap();
        let mut out = Vec::new();
        let mut h = inp.kbd_rhead;
        while h != inp.kbd_rtail {
            out.push(inp.kbd_reports[(h as usize) % XHCI_REPORTS]);
            h = h.wrapping_add(1);
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn queued_tablet_reports(&self) -> Vec<[u8; 7]> {
        let inp = self.input.lock().unwrap();
        let mut out = Vec::new();
        let mut h = inp.tab_rhead;
        while h != inp.tab_rtail {
            out.push(inp.tab_reports[(h as usize) % TAB_REPORTS]);
            h = h.wrapping_add(1);
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn queued_tp_reports(&self) -> Vec<Vec<u8>> {
        let inp = self.input.lock().unwrap();
        let mut out = Vec::new();
        let mut h = inp.tp_rhead;
        while h != inp.tp_rtail {
            let idx = (h as usize) % TP_REPORTS;
            let len = inp.tp_rlen[idx] as usize;
            out.push(inp.tp_reports[idx][..len].to_vec());
            h = h.wrapping_add(1);
        }
        out
    }
}

impl PciFunction for Xhci {
    fn attach(&self, _slot: usize, intx: PciIntx) {
        self.ctrl.lock().unwrap().pci.attach_intx(intx);
    }

    fn config_read(&self, reg: usize, size: u8) -> u64 {
        self.ctrl.lock().unwrap().pci.read(reg, size)
    }

    fn config_write(&self, reg: usize, value: u64, size: u8) {
        self.ctrl.lock().unwrap().pci.write(reg, value, size);
    }

    fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)> {
        self.ctrl.lock().unwrap().pci.bar_lookup(pa)
    }

    fn bar_read(&self, bar: usize, off: u64, size: u8) -> u64 {
        self.ctrl.lock().unwrap().bar_read(bar, off, size)
    }

    fn bar_write(&self, bar: usize, off: u64, value: u64, size: u8) {
        self.ctrl
            .lock()
            .unwrap()
            .bar_write(self.mem.as_ref(), &self.input, bar, off, value, size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcie::{Pcie, CMD_MEMORY, PCIE_ECAM_SIZE, PCIE_MMIO_SIZE, PCI_COMMAND};
    use crate::{gic, vmapple, Bus};
    use std::sync::atomic::AtomicUsize;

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

        fn write_trb(&self, pa: u64, dw0: u32, dw1: u32, dw2: u32, dw3: u32) {
            let mut raw = [0u8; 16];
            raw[0..4].copy_from_slice(&dw0.to_le_bytes());
            raw[4..8].copy_from_slice(&dw1.to_le_bytes());
            raw[8..12].copy_from_slice(&dw2.to_le_bytes());
            raw[12..16].copy_from_slice(&dw3.to_le_bytes());
            assert!(self.write(pa, &raw));
        }

        fn read_trb(&self, pa: u64) -> [u32; 4] {
            let mut raw = [0u8; 16];
            assert!(self.read(pa, &mut raw));
            [
                u32::from_le_bytes(raw[0..4].try_into().unwrap()),
                u32::from_le_bytes(raw[4..8].try_into().unwrap()),
                u32::from_le_bytes(raw[8..12].try_into().unwrap()),
                u32::from_le_bytes(raw[12..16].try_into().unwrap()),
            ]
        }
    }

    impl GuestMem for VecRam {
        fn read(&self, pa: u64, buf: &mut [u8]) -> bool {
            let Some(off) = pa.checked_sub(self.base) else {
                return false;
            };
            let off = off as usize;
            let data = self.data.lock().unwrap();
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            buf.copy_from_slice(&data[off..off + buf.len()]);
            true
        }

        fn write(&self, pa: u64, buf: &[u8]) -> bool {
            let Some(off) = pa.checked_sub(self.base) else {
                return false;
            };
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

    fn setup_bus_and_xhci() -> (Arc<VecRam>, Arc<gic::Gic>, Bus, Arc<Xhci>, u64, u64) {
        let gic = gic::Gic::new(1);
        let pcie = Pcie::new(
            Arc::clone(&gic),
            vmapple::INTID_PCIE,
            vmapple::PCIE_MMIO,
            PCIE_MMIO_SIZE,
        );
        let ram = VecRam::new(vmapple::MEM, 0x40000);
        let xhci = Xhci::new(ram.clone());
        let slot = pcie.attach(xhci.clone()).unwrap() as u64;

        let mut bus = Bus::default();
        bus.add(vmapple::PCIE_ECAM, PCIE_ECAM_SIZE, pcie.ecam());
        bus.add(vmapple::PCIE_MMIO, PCIE_MMIO_SIZE, pcie.window());

        let bar_pa = vmapple::PCIE_MMIO + 0x1_0000;
        (ram, gic, bus, xhci, slot, bar_pa)
    }

    #[test]
    fn xhci_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Xhci>();
    }

    #[test]
    fn pci_config_and_bar0_sizing() {
        let (_ram, _gic, bus, _xhci, slot, bar_pa) = setup_bus_and_xhci();

        // Vendor 0x1b36, device 0x000d, class 0x0c0330 rev 0, subsys 0x1af4:0x1100.
        assert_eq!(bus.read(ecam_addr(slot, 0x00), 2), Some(0x1b36));
        assert_eq!(bus.read(ecam_addr(slot, 0x02), 2), Some(0x000d));
        assert_eq!(bus.read(ecam_addr(slot, 0x08), 4), Some(0x0c03_3000));
        assert_eq!(bus.read(ecam_addr(slot, 0x2c), 2), Some(0x1af4));
        assert_eq!(bus.read(ecam_addr(slot, 0x2e), 2), Some(0x1100));
        assert_eq!(bus.read(ecam_addr(slot, 0x60), 1), Some(0x30)); // SBRN
        assert_eq!(bus.read(ecam_addr(slot, 0x61), 1), Some(0x20)); // FLADJ

        // 64-bit BAR0 sizing: 0x4000 bytes -> mask 0xffff_c004 / 0xffff_ffff.
        assert_eq!(bus.read(ecam_addr(slot, 0x10), 4), Some(0x0000_0004));
        assert!(bus.write(ecam_addr(slot, 0x10), 0xffff_ffff, 4));
        assert!(bus.write(ecam_addr(slot, 0x14), 0xffff_ffff, 4));
        assert_eq!(bus.read(ecam_addr(slot, 0x10), 4), Some(0xffff_c004));
        assert_eq!(bus.read(ecam_addr(slot, 0x14), 4), Some(0xffff_ffff));

        // Program BAR0 and enable memory decoding, then check capability registers.
        assert!(bus.write(ecam_addr(slot, 0x10), bar_pa, 4));
        assert!(bus.write(ecam_addr(slot, 0x14), bar_pa >> 32, 4));
        assert!(bus.write(ecam_addr(slot, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));

        assert_eq!(bus.read(bar_pa + 0x00, 1), Some(CAPLENGTH));
        assert_eq!(bus.read(bar_pa + 0x02, 2), Some(0x0100)); // xHCI 1.0
        assert_eq!(
            bus.read(bar_pa + 0x04, 4),
            Some((XHCI_SLOTS as u64) | ((XHCI_INTRS as u64) << 8) | ((XHCI_PORTS as u64) << 24))
        );
        // Supported Protocol extended capability: USB 2.0 covering 3 ports starting at port 1.
        assert_eq!(bus.read(bar_pa + XECP, 4), Some(0x0200_0002));
        assert_eq!(bus.read(bar_pa + XECP + 4, 4), Some(0x2042_5355));
        assert_eq!(bus.read(bar_pa + XECP + 8, 4), Some(0x0000_0301));
    }

    #[test]
    fn hcreset_and_run_reports_all_three_ports_with_speeds() {
        let (ram, _gic, bus, _xhci, slot, bar_pa) = setup_bus_and_xhci();

        assert!(bus.write(ecam_addr(slot, 0x10), bar_pa, 4));
        assert!(bus.write(ecam_addr(slot, 0x14), bar_pa >> 32, 4));
        assert!(bus.write(ecam_addr(slot, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));

        // Issue HCRST.
        assert!(bus.write(bar_pa + OP, 2, 4));
        // Halted after reset, HCRST bit self-clears.
        assert_eq!(bus.read(bar_pa + OP, 4), Some(0));
        assert_eq!(bus.read(bar_pa + OP + 4, 4), Some(1));

        // Configure event ring 0 so port status change events are recorded when run starts.
        let erst_pa = vmapple::MEM + 0x1000;
        let evring_pa = vmapple::MEM + 0x2000;
        assert!(ram.write(erst_pa, &evring_pa.to_le_bytes()));
        assert!(ram.write(erst_pa + 8, &64u32.to_le_bytes()));
        assert!(bus.write(bar_pa + RT + 0x20 + 0x08, 1, 4)); // ERSTSZ = 1
        assert!(bus.write(bar_pa + RT + 0x20 + 0x10, erst_pa, 8)); // ERSTBA
        assert!(bus.write(bar_pa + RT + 0x20 + 0x00, 2, 4)); // IMAN.IE

        // Start controller (R/S | INTE).
        assert!(bus.write(bar_pa + OP, 1 | 4, 4));
        assert_eq!(bus.read(bar_pa + OP + 4, 4).unwrap() & 1, 0); // running

        let expected_speeds = [SPEED_FULL, SPEED_HIGH, SPEED_FULL];
        for (p, &speed) in expected_speeds.iter().enumerate() {
            let portsc = bus.read(bar_pa + PORTREGS + 16 * p as u64, 4).unwrap() as u32;
            assert_ne!(portsc & PORT_CCS, 0, "port {} missing CCS", p + 1);
            assert_ne!(portsc & PORT_PP, 0, "port {} missing PP", p + 1);
            assert_eq!(
                (portsc >> PORT_SPEED_SHIFT) & 0xf,
                speed,
                "port {} speed mismatch",
                p + 1
            );
            // Verify Port Status Change Event TRB was emitted for this port.
            let ev = ram.read_trb(evring_pa + 16 * p as u64);
            assert_eq!(ev[0] >> 24, (p + 1) as u32);
            assert_eq!((ev[3] >> 10) & 0x3f, TRB_PORT_STATUS);
            assert_eq!(ev[3] & 1, 1); // PCS = 1
        }
    }

    #[test]
    fn key_linux_a_produces_expected_hid_report() {
        let ram = VecRam::new(vmapple::MEM, 0x1000);
        let xhci = Xhci::new(ram);
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        xhci.set_wake(Box::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));

        // KEY_A = 30 -> HID usage 4
        xhci.key_linux(30, true);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(xhci.queued_kbd_reports(), vec![[0, 0, 4, 0, 0, 0, 0, 0]]);

        // Left Shift (KEY_LEFTSHIFT = 42 -> HID 0xe1 -> bit 1) while A held, then release A.
        xhci.key_linux(42, true);
        xhci.key_linux(30, false);
        assert_eq!(
            xhci.queued_kbd_reports(),
            vec![
                [0, 0, 4, 0, 0, 0, 0, 0],
                [2, 0, 4, 0, 0, 0, 0, 0],
                [2, 0, 0, 0, 0, 0, 0, 0],
            ]
        );
    }

    #[test]
    fn tablet_reports_coalescing_and_wheel() {
        let ram = VecRam::new(vmapple::MEM, 0x1000);
        let xhci = Xhci::new(ram);

        // Requirement 4 check: tablet(16384, 0, 1) -> [1, 0x00, 0x40, 0, 0, 0, 0].
        xhci.tablet(16384, 0, 1);
        assert_eq!(
            xhci.queued_tablet_reports(),
            vec![[1, 0x00, 0x40, 0, 0, 0, 0]]
        );

        // Two subsequent drag moves with the same button coalesce into one move report,
        // without clobbering the initial button-down position (16384, 0).
        xhci.tablet(17000, 100, 1);
        xhci.tablet(18000, 200, 1);
        // Button release preserves ordering.
        xhci.tablet(18000, 200, 0);
        // Wheel scroll is never coalesced with a subsequent move.
        xhci.tablet_wheel(3, -2);
        xhci.tablet(1000, 2000, 0);
        xhci.tablet(1500, 2500, 0);

        assert_eq!(
            xhci.queued_tablet_reports(),
            vec![
                [1, 0x00, 0x40, 0, 0, 0, 0],
                [1, (18000u16 & 0xff) as u8, (18000u16 >> 8) as u8, 200, 0, 0, 0],
                [0, (18000u16 & 0xff) as u8, (18000u16 >> 8) as u8, 200, 0, 0, 0],
                [0, (18000u16 & 0xff) as u8, (18000u16 >> 8) as u8, 200, 0, 3, (-2i8) as u8],
                [0, (1500u16 & 0xff) as u8, (1500u16 >> 8) as u8, (2500u16 & 0xff) as u8, (2500u16 >> 8) as u8, 0, 0],
            ]
        );
    }

    #[test]
    fn command_ring_control_and_tablet_in_delivery() {
        let (ram, _gic, bus, xhci, slot, bar_pa) = setup_bus_and_xhci();

        assert!(bus.write(ecam_addr(slot, 0x10), bar_pa, 4));
        assert!(bus.write(ecam_addr(slot, 0x14), bar_pa >> 32, 4));
        assert!(bus.write(ecam_addr(slot, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));

        // Reset controller.
        assert!(bus.write(bar_pa + OP, 2, 4));

        // Memory layout in guest RAM.
        let dcbaa_pa = vmapple::MEM + 0x1000;
        let cmd_pa = vmapple::MEM + 0x2000;
        let erst_pa = vmapple::MEM + 0x3000;
        let ev_pa = vmapple::MEM + 0x4000;
        let out_ctx_pa = vmapple::MEM + 0x5000;
        let in_ctx_pa = vmapple::MEM + 0x6000;
        let ep0_pa = vmapple::MEM + 0x7000;
        let ep1_pa = vmapple::MEM + 0x8000;
        let data_pa = vmapple::MEM + 0x9000;

        assert!(bus.write(bar_pa + OP + 0x30, dcbaa_pa, 8)); // DCBAAP
        assert!(bus.write(bar_pa + OP + 0x18, cmd_pa | 1, 8)); // CRCR, RCS=1
        assert!(ram.write(erst_pa, &ev_pa.to_le_bytes()));
        assert!(ram.write(erst_pa + 8, &64u32.to_le_bytes()));
        assert!(bus.write(bar_pa + RT + 0x20 + 0x08, 1, 4));
        assert!(bus.write(bar_pa + RT + 0x20 + 0x10, erst_pa, 8));
        assert!(bus.write(bar_pa + RT + 0x20 + 0x00, 2, 4));
        assert!(bus.write(bar_pa + OP, 1 | 4, 4)); // Run + INTE

        // Enable Slot (command TRB 0) -> returns slot 1 (event index 3, after 3 port events).
        ram.write_trb(cmd_pa, 0, 0, 0, (TRB_ENABLE_SLOT << 10) | 1);
        assert!(bus.write(bar_pa + DB, 0, 4));
        let ev_enable = ram.read_trb(ev_pa + 16 * 3);
        assert_eq!((ev_enable[3] >> 10) & 0x3f, TRB_CMD_COMPLETION);
        assert_eq!(ev_enable[2] >> 24, CC_SUCCESS);
        let usb_slot = (ev_enable[3] >> 24) as u64;
        assert_eq!(usb_slot, 1);

        // Point DCBAA[1] to out_ctx_pa, build input context for port 3 (tablet), Address Device.
        assert!(ram.write(dcbaa_pa + 8 * usb_slot, &out_ctx_pa.to_le_bytes()));
        assert!(ram.write(in_ctx_pa + 32 + 6, &[3u8])); // root hub port 3
        assert!(ram.write(in_ctx_pa + 64 + 8, &(ep0_pa | 1).to_le_bytes())); // EP0 ring
        ram.write_trb(
            cmd_pa + 16,
            in_ctx_pa as u32,
            (in_ctx_pa >> 32) as u32,
            0,
            (TRB_ADDRESS_DEVICE << 10) | ((usb_slot as u32) << 24) | 1,
        );
        assert!(bus.write(bar_pa + DB, 0, 4));
        let ev_addr = ram.read_trb(ev_pa + 16 * 4);
        assert_eq!(ev_addr[2] >> 24, CC_SUCCESS);

        // Control transfer on EP0: GET_DESCRIPTOR (device, 18 bytes).
        let setup_dw0 = u32::from_le_bytes([0x80, 0x06, 0x00, 0x01]);
        let setup_dw1 = u32::from_le_bytes([0x00, 0x00, 18, 0x00]);
        ram.write_trb(ep0_pa, setup_dw0, setup_dw1, 8, (TRB_SETUP << 10) | 1);
        ram.write_trb(
            ep0_pa + 16,
            data_pa as u32,
            (data_pa >> 32) as u32,
            18,
            (TRB_DATA << 10) | (1 << 16) | 1,
        );
        ram.write_trb(ep0_pa + 32, 0, 0, 0, (TRB_STATUS << 10) | (1 << 5) | 1);
        assert!(bus.write(bar_pa + DB + 4 * usb_slot, 1, 4));

        let mut dev_desc = [0u8; 18];
        assert!(ram.read(data_pa, &mut dev_desc));
        assert_eq!(dev_desc, TAB_DEVICE_DESC);

        // Configure EP1 IN (DCI = 3).
        assert!(ram.write(in_ctx_pa + 4, &((1u32 << 3) | 1).to_le_bytes())); // add slot + DCI 3
        assert!(ram.write(in_ctx_pa + 32 * 4 + 8, &(ep1_pa | 1).to_le_bytes()));
        ram.write_trb(
            cmd_pa + 32,
            in_ctx_pa as u32,
            (in_ctx_pa >> 32) as u32,
            0,
            (TRB_CONFIGURE_EP << 10) | ((usb_slot as u32) << 24) | 1,
        );
        assert!(bus.write(bar_pa + DB, 0, 4));

        // Post an IN Normal TRB on EP1 IN (DCI 3) for 8 bytes.
        let rep_buf = data_pa + 0x100;
        ram.write_trb(
            ep1_pa,
            rep_buf as u32,
            (rep_buf >> 32) as u32,
            8,
            (TRB_NORMAL << 10) | (1 << 5) | 1,
        );

        // Queue tablet report and poll() to deliver it into guest RAM.
        xhci.tablet(16384, 0, 1);
        xhci.poll();

        let mut got = [0u8; 7];
        assert!(ram.read(rep_buf, &mut got));
        assert_eq!(got, [1, 0x00, 0x40, 0, 0, 0, 0]);
        assert!(xhci.queued_tablet_reports().is_empty());

        // Verify trackpad touch down/move/frame/up queues valid MT2 reports.
        xhci.touch(1, 0, TP_SENSOR_X / 2, TP_SENSOR_Y / 2, 100);
        xhci.touch(1, 1, TP_SENSOR_X / 2 + 50, TP_SENSOR_Y / 2, 110);
        xhci.touch_frame(110);
        xhci.touch(1, 2, TP_SENSOR_X / 2 + 50, TP_SENSOR_Y / 2, 120);
        let tp_reps = xhci.queued_tp_reports();
        assert_eq!(tp_reps.len(), 4); // down, frame, stop, none
        assert_eq!(tp_reps[0].len(), 12 + 9);
        assert_eq!(tp_reps[0][0], 0x02); // report ID 2
        assert_eq!(tp_reps[3].len(), 12); // no active fingers after lift
    }
}

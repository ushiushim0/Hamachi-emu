//! Virtio 1.x modern PCI transport and split virtqueues, ported from Henge's `devices/virtio.c`.
//!
//! Modern-only (no legacy I/O BAR), single 64-bit 16 KB BAR 4 laid out as QEMU's `virtio-pci`:
//! - `+0x0000`: common configuration (`0x38` bytes, PCI cap at `0x40`, type 1)
//! - `+0x1000`: ISR status (`1` byte, PCI cap at `0x50`, type 3)
//! - `+0x2000`: device-specific configuration (`0x100` bytes, PCI cap at `0x60`, type 4)
//! - `+0x3000`: queue notifications (`4 * VIRTQ_MAX` bytes, PCI cap at `0x70`, type 2, mult 4)

use std::sync::atomic::{fence, AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::pcie::{PciConfig, PciIntx, PCI_STATUS, STATUS_CAPS};
use crate::GuestMem;

/// Maximum virtqueues per virtio device.
pub const VIRTQ_MAX: usize = 4;

/// Maximum ring size (power of two) per virtqueue.
pub const VIRTQ_MAX_SIZE: u16 = 1024;

/// Maximum descriptor chain length per virtqueue element.
pub const VIRTQ_MAX_SEGS: usize = 128;

/// Mandatory virtio 1.0+ feature bit.
pub const VIRTIO_F_VERSION_1: u64 = 1u64 << 32;

/// Device status bit indicating the driver is ready to run queues.
pub const VIRTIO_STATUS_DRIVER_OK: u8 = 4;

/// BAR index and size (64-bit BAR 4, 16 KB).
pub const VIRTIO_BAR: usize = 4;
pub const VIRTIO_BAR_SIZE: u64 = 0x4000;

/// Offsets inside BAR 4 for each virtio capability region.
pub const BAR_COMMON: u64 = 0x0000;
pub const BAR_ISR: u64 = 0x1000;
pub const BAR_DEVICE: u64 = 0x2000;
pub const BAR_NOTIFY: u64 = 0x3000;
pub const NOTIFY_MULT: u64 = 4;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;
const DESC_F_INDIRECT: u16 = 4;

/// One guest-memory buffer segment in a popped virtqueue descriptor chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtqSeg {
    pub addr: u64,
    pub len: u32,
    /// `true` if device-writable (driver-readable), `false` if device-readable.
    pub write: bool,
}

/// A descriptor chain popped from a split virtqueue.
#[derive(Debug, Clone)]
pub struct VirtqElem {
    pub head: u16,
    pub segs: Vec<VirtqSeg>,
}

impl VirtqElem {
    /// Total bytes across all device-writable segments.
    pub fn writable_len(&self) -> u32 {
        self.segs
            .iter()
            .filter(|s| s.write)
            .fold(0u32, |acc, s| acc.wrapping_add(s.len))
    }

    /// Total bytes across all device-readable segments.
    pub fn readable_len(&self) -> u32 {
        self.segs
            .iter()
            .filter(|s| !s.write)
            .fold(0u32, |acc, s| acc.wrapping_add(s.len))
    }
}

/// Result of popping one descriptor chain from a split virtqueue.
pub enum PopResult {
    /// No available descriptor chain ready (or ring not yet configured).
    Empty,
    /// Valid descriptor chain popped and marked outstanding.
    Ready(VirtqElem),
    /// Head was taken from the available ring, but the descriptor chain was malformed or out of RAM.
    /// The caller must still complete `head` so the guest does not leak the descriptor slot.
    Broken(VirtqElem),
}

struct Virtq {
    size: u16,
    enabled: u16,
    last_avail: u16,
    desc: u64,
    avail: u64,
    used: u64,
    /// Heads taken and not yet completed (completing a head twice corrupts the driver's free list).
    out: [bool; VIRTQ_MAX_SIZE as usize],
}

impl Virtq {
    fn reset_default() -> Self {
        Self {
            size: VIRTQ_MAX_SIZE,
            enabled: 0,
            last_avail: 0,
            desc: 0,
            avail: 0,
            used: 0,
            out: [false; VIRTQ_MAX_SIZE as usize],
        }
    }
}

/// Mutable state of a virtio 1.x PCI transport (protected by [`VirtioPci`]'s `Mutex`).
pub struct VirtioState {
    pub pci: PciConfig,
    pub features: u64,
    pub driver_features: u64,
    dfsel: u32,
    gfsel: u32,
    pub status: u8,
    pub isr: u8,
    pub config_gen: u8,
    qsel: u16,
    nq: u16,
    q: [Virtq; VIRTQ_MAX],
    pub config: [u8; 256],
    pub config_len: usize,
}

impl VirtioState {
    fn new(device_id: u16, class_code: u32, nq: usize, features: u64) -> Self {
        assert!(nq <= VIRTQ_MAX, "virtio queue count {nq} exceeds VIRTQ_MAX ({VIRTQ_MAX})");
        let mut pci = PciConfig::new(
            0x1af4,
            0x1040 + device_id,
            (class_code << 8) | 1,
            0x1af4,
            device_id,
        );
        pci.add_bar(VIRTIO_BAR, VIRTIO_BAR_SIZE, true);
        pci.config_mut()[PCI_STATUS] |= STATUS_CAPS as u8;
        pci.config_mut()[0x34] = 0x40;
        add_cap(&mut pci, 0x40, 0x50, 1, BAR_COMMON as u32, 0x38);
        add_cap(&mut pci, 0x50, 0x60, 3, BAR_ISR as u32, 1);
        add_cap(&mut pci, 0x60, 0x70, 4, BAR_DEVICE as u32, 0x100);
        add_cap(
            &mut pci,
            0x70,
            0x00,
            2,
            BAR_NOTIFY as u32,
            (NOTIFY_MULT as u32) * (VIRTQ_MAX as u32),
        );

        let mut state = Self {
            pci,
            features: features | VIRTIO_F_VERSION_1,
            driver_features: 0,
            dfsel: 0,
            gfsel: 0,
            status: 0,
            isr: 0,
            config_gen: 0,
            qsel: 0,
            nq: nq as u16,
            q: std::array::from_fn(|_| Virtq::reset_default()),
            config: [0; 256],
            config_len: 0,
        };
        state.reset();
        state
    }

    fn reset(&mut self) {
        self.driver_features = 0;
        self.dfsel = 0;
        self.gfsel = 0;
        self.status = 0;
        self.isr = 0;
        self.qsel = 0;
        for i in 0..(self.nq as usize) {
            self.q[i] = Virtq::reset_default();
        }
        self.pci.set_intx(false);
    }

    fn common_read(&self, off: u64, size: u8) -> u64 {
        let q = (self.qsel < self.nq).then(|| &self.q[self.qsel as usize]);
        match off {
            0x00 => self.dfsel as u64,
            0x04 => {
                if self.dfsel < 2 {
                    ((self.features >> (32 * self.dfsel)) as u32) as u64
                } else {
                    0
                }
            }
            0x08 => self.gfsel as u64,
            0x0c => {
                if self.gfsel < 2 {
                    ((self.driver_features >> (32 * self.gfsel)) as u32) as u64
                } else {
                    0
                }
            }
            0x10 => 0xffff, // config_msix_vector: no MSI-X
            0x12 => self.nq as u64,
            0x14 => self.status as u64,
            0x15 => self.config_gen as u64,
            0x16 => self.qsel as u64,
            0x18 => q.map_or(0, |q| q.size as u64),
            0x1a => 0xffff, // queue_msix_vector: no MSI-X
            0x1c => q.map_or(0, |q| q.enabled as u64),
            0x1e => self.qsel as u64, // queue_notify_off = queue index
            0x20 => q.map_or(0, |q| if size == 8 { q.desc } else { (q.desc as u32) as u64 }),
            0x24 => q.map_or(0, |q| q.desc >> 32),
            0x28 => q.map_or(0, |q| if size == 8 { q.avail } else { (q.avail as u32) as u64 }),
            0x2c => q.map_or(0, |q| q.avail >> 32),
            0x30 => q.map_or(0, |q| if size == 8 { q.used } else { (q.used as u32) as u64 }),
            0x34 => q.map_or(0, |q| q.used >> 32),
            _ => 0,
        }
    }

    fn common_write(&mut self, off: u64, val: u64, size: u8) {
        let qsel = self.qsel as usize;
        let has_q = self.qsel < self.nq;
        match off {
            0x00 => self.dfsel = val as u32,
            0x08 => self.gfsel = val as u32,
            0x0c => {
                if self.gfsel < 2 {
                    let shift = 32 * self.gfsel;
                    let mask = 0xffff_ffffu64 << shift;
                    let bits = (((val as u32) as u64) << shift) & self.features;
                    self.driver_features = (self.driver_features & !mask) | bits;
                }
            }
            0x14 => {
                if (val as u8) == 0 {
                    self.reset();
                } else {
                    self.status = val as u8;
                }
            }
            0x16 => self.qsel = val as u16,
            0x18 => {
                if has_q {
                    if val != 0 && val <= VIRTQ_MAX_SIZE as u64 && (val & (val - 1)) == 0 {
                        self.q[qsel].size = val as u16;
                    } else {
                        let dev_id = self.pci.read_u16(2);
                        eprintln!(
                            "virtio {dev_id:04x}: queue {} size {val} refused (max {VIRTQ_MAX_SIZE})",
                            self.qsel
                        );
                    }
                }
            }
            0x1c => {
                if has_q {
                    self.q[qsel].enabled = (val & 1) as u16;
                }
            }
            0x20 | 0x24 => {
                if has_q {
                    set64(&mut self.q[qsel].desc, off, val, size);
                }
            }
            0x28 | 0x2c => {
                if has_q {
                    set64(&mut self.q[qsel].avail, off, val, size);
                }
            }
            0x30 | 0x34 => {
                if has_q {
                    set64(&mut self.q[qsel].used, off, val, size);
                }
            }
            _ => {}
        }
    }
}

fn add_cap(pci: &mut PciConfig, at: usize, next: u8, cfg_type: u8, off: u32, len: u32) {
    let c = &mut pci.config_mut()[at..at + 20];
    c[0] = 0x09; // vendor-specific capability
    c[1] = next;
    c[2] = if cfg_type == 2 { 20 } else { 16 };
    c[3] = cfg_type;
    c[4] = VIRTIO_BAR as u8;
    c[8..12].copy_from_slice(&off.to_le_bytes());
    c[12..16].copy_from_slice(&len.to_le_bytes());
    if cfg_type == 2 {
        c[16..20].copy_from_slice(&(NOTIFY_MULT as u32).to_le_bytes());
    }
}

#[inline]
fn set64(field: &mut u64, off: u64, v: u64, size: u8) {
    if size == 8 {
        *field = v;
    } else if (off & 4) != 0 {
        *field = (*field & 0xffff_ffff) | (v << 32);
    } else {
        *field = (*field & !0xffff_ffff) | ((v as u32) as u64);
    }
}

/// Thread-safe virtio 1.x PCI transport embedded by concrete virtio devices (`VirtioBlk`,
/// `VirtioInput`, etc.).
pub struct VirtioPci {
    mem: Arc<dyn GuestMem>,
    state: Mutex<VirtioState>,
}

impl VirtioPci {
    /// Initializes a modern virtio PCI transport.
    ///
    /// PCI vendor/device IDs default to `0x1af4:(0x1040 + device_id)` and may be customized via
    /// [`VirtioPci::with_state`] before attaching to [`crate::pcie::Pcie`].
    pub fn new(
        mem: Arc<dyn GuestMem>,
        device_id: u16,
        class_code: u32,
        nq: usize,
        features: u64,
    ) -> Self {
        Self {
            mem,
            state: Mutex::new(VirtioState::new(device_id, class_code, nq, features)),
        }
    }

    /// Guest RAM used for virtqueue rings and descriptor buffers.
    pub fn mem(&self) -> &Arc<dyn GuestMem> {
        &self.mem
    }

    /// Locks the transport state for configuration or inspection.
    pub fn with_state<R>(&self, f: impl FnOnce(&mut VirtioState) -> R) -> R {
        let mut s = self.state.lock().unwrap();
        f(&mut s)
    }

    /// Binds this device's PCI INTx line (called from [`crate::pcie::PciFunction::attach`]).
    pub fn attach(&self, intx: PciIntx) {
        self.state.lock().unwrap().pci.attach_intx(intx);
    }

    /// ECAM config-space read.
    pub fn config_read(&self, reg: usize, size: u8) -> u64 {
        self.state.lock().unwrap().pci.read(reg, size)
    }

    /// ECAM config-space write.
    pub fn config_write(&self, reg: usize, value: u64, size: u8) {
        self.state.lock().unwrap().pci.write(reg, value, size);
    }

    /// BAR address lookup against programmed BAR 4.
    pub fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)> {
        self.state.lock().unwrap().pci.bar_lookup(pa)
    }

    /// Handles a read from BAR 4 (common config, ISR status, or device-specific config).
    pub fn bar_read(&self, bar: usize, off: u64, size: u8) -> u64 {
        if bar != VIRTIO_BAR {
            return u64::MAX;
        }
        let mut s = self.state.lock().unwrap();
        if off < BAR_ISR {
            return s.common_read(off, size);
        }
        if off < BAR_DEVICE {
            // ISR status: reading clears it and drops INTx.
            let isr = s.isr;
            s.isr = 0;
            s.pci.set_intx(false);
            return isr as u64;
        }
        if off < BAR_NOTIFY {
            let o = (off - BAR_DEVICE) as usize;
            let mut buf = [0u8; 8];
            if o < s.config_len {
                let n = (size as usize).min(s.config_len - o).min(8);
                buf[..n].copy_from_slice(&s.config[o..o + n]);
            }
            return u64::from_le_bytes(buf);
        }
        0
    }

    /// Handles a write to BAR 4 (common config, device-specific config, or queue notify).
    ///
    /// `on_config_write` runs while holding the transport lock so device config updates are atomic
    /// with concurrent config reads. `on_notify` runs *after* releasing the transport lock so the
    /// device can freely pop/push queues and interact with worker threads without deadlocking.
    pub fn bar_write(
        &self,
        bar: usize,
        off: u64,
        val: u64,
        size: u8,
        on_config_write: impl FnOnce(&mut VirtioState, u32, u64, u8),
        on_notify: impl FnOnce(usize),
    ) {
        if bar != VIRTIO_BAR {
            return;
        }
        let notify_q = {
            let mut s = self.state.lock().unwrap();
            if off < BAR_ISR {
                s.common_write(off, val, size);
                None
            } else if (BAR_DEVICE..BAR_NOTIFY).contains(&off) {
                on_config_write(&mut s, (off - BAR_DEVICE) as u32, val, size);
                None
            } else if off >= BAR_NOTIFY {
                let q = ((off - BAR_NOTIFY) / NOTIFY_MULT) as usize;
                if q < s.nq as usize
                    && s.q[q].enabled != 0
                    && (s.status & VIRTIO_STATUS_DRIVER_OK) != 0
                {
                    Some(q)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(q) = notify_q {
            on_notify(q);
        }
    }

    /// Returns `true` if `DRIVER_OK` is set and queue `qi` is enabled.
    pub fn is_queue_ready(&self, qi: usize) -> bool {
        let s = self.state.lock().unwrap();
        (s.status & VIRTIO_STATUS_DRIVER_OK) != 0 && qi < s.nq as usize && s.q[qi].enabled != 0
    }

    /// Raises a used-buffer interrupt (ISR bit 0 + PCI INTx).
    pub fn interrupt(&self) {
        let mut s = self.state.lock().unwrap();
        s.isr |= 1;
        s.pci.set_intx(true);
    }

    /// Signals a device-configuration change (increments `config_gen`, sets ISR bit 1 + PCI INTx).
    pub fn config_changed(&self) {
        let mut s = self.state.lock().unwrap();
        s.config_gen = s.config_gen.wrapping_add(1);
        s.isr |= 2;
        s.pci.set_intx(true);
    }

    /// Pops one available descriptor chain from queue `qi` (matches Henge's `hv_virtq_pop`).
    pub fn virtq_pop(&self, qi: usize) -> PopResult {
        let mut s = self.state.lock().unwrap();
        if qi >= s.nq as usize {
            return PopResult::Empty;
        }
        let dev_id = s.pci.read_u16(2);
        let q = &mut s.q[qi];
        if q.size == 0 {
            return PopResult::Empty;
        }

        let ring_bytes = 4 + 2 * (q.size as u64);
        let (idx, head) = if let Some(ptr) = self.mem.host_ptr(q.avail, ring_bytes) {
            // Fast path: direct guest RAM pointer with acquire barrier before reading ring entry.
            let idx = unsafe { load_u16_acquire(ptr.add(2)) };
            if q.last_avail == idx {
                return PopResult::Empty;
            }
            let slot = (q.last_avail % q.size) as usize;
            let head = unsafe { load_u16_relaxed(ptr.add(4 + 2 * slot)) };
            (idx, head)
        } else {
            let mut idx_bytes = [0u8; 2];
            if !self.mem.read(q.avail + 2, &mut idx_bytes) {
                return PopResult::Empty;
            }
            fence(Ordering::Acquire);
            let idx = u16::from_le_bytes(idx_bytes);
            if q.last_avail == idx {
                return PopResult::Empty;
            }
            let slot = (q.last_avail % q.size) as u64;
            let mut head_bytes = [0u8; 2];
            if !self.mem.read(q.avail + 4 + 2 * slot, &mut head_bytes) {
                return PopResult::Empty;
            }
            (idx, u16::from_le_bytes(head_bytes))
        };

        if head >= q.size {
            // Not written yet as far as this core can see (driver leaves unused entries at 0xffff).
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 10 {
                eprintln!(
                    "virtio {dev_id:04x}: avail entry {} not ready (head {head}, idx {idx}); retrying later",
                    q.last_avail
                );
            }
            return PopResult::Empty;
        }

        q.last_avail = q.last_avail.wrapping_add(1);
        if q.out[head as usize] {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 10 {
                eprintln!("virtio {dev_id:04x} q{qi}: head {head} taken again while still outstanding");
            }
        }
        q.out[head as usize] = true;

        let mut elem = VirtqElem {
            head,
            segs: Vec::with_capacity(4),
        };
        let mut table = q.desc;
        let mut count = q.size as u32;
        let mut i = head;
        for _ in 0..VIRTQ_MAX_SEGS {
            if (i as u32) >= count {
                return PopResult::Broken(elem);
            }
            let desc_pa = table.wrapping_add(16 * (i as u64));
            let mut raw = [0u8; 16];
            if let Some(ptr) = self.mem.host_ptr(desc_pa, 16) {
                // SAFETY: host_ptr guarantees 16 readable bytes of guest RAM.
                unsafe { std::ptr::copy_nonoverlapping(ptr, raw.as_mut_ptr(), 16) };
            } else if !self.mem.read(desc_pa, &mut raw) {
                return PopResult::Broken(elem);
            }
            let addr = u64::from_le_bytes(raw[0..8].try_into().unwrap());
            let len = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            let flags = u16::from_le_bytes(raw[12..14].try_into().unwrap());
            let next = u16::from_le_bytes(raw[14..16].try_into().unwrap());
            if (flags & DESC_F_INDIRECT) != 0 {
                table = addr;
                count = len / 16;
                i = 0;
                continue;
            }
            if elem.segs.len() == VIRTQ_MAX_SEGS {
                return PopResult::Broken(elem);
            }
            elem.segs.push(VirtqSeg {
                addr,
                len,
                write: (flags & DESC_F_WRITE) != 0,
            });
            if (flags & DESC_F_NEXT) == 0 {
                return PopResult::Ready(elem);
            }
            i = next;
        }
        PopResult::Broken(elem)
    }

    /// Completes descriptor `head` on queue `qi` with `written` bytes written (matches Henge's
    /// `hv_virtq_push`).
    pub fn virtq_push(&self, qi: usize, head: u16, written: u32) {
        let mut s = self.state.lock().unwrap();
        if qi >= s.nq as usize {
            return;
        }
        let dev_id = s.pci.read_u16(2);
        let q = &mut s.q[qi];
        if head >= q.size || !q.out[head as usize] {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 10 {
                eprintln!(
                    "virtio {dev_id:04x} q{qi}: completion of head {head} that is not outstanding (dropped)"
                );
            }
            return;
        }
        q.out[head as usize] = false;

        let ring_bytes = 4 + 8 * (q.size as u64);
        let id = head as u32;
        if let Some(ptr) = self.mem.host_ptr(q.used, ring_bytes) {
            unsafe {
                let idx = load_u16_relaxed(ptr.add(2));
                let slot = (idx % q.size) as usize;
                let entry = ptr.add(4 + 8 * slot);
                std::ptr::copy_nonoverlapping(id.to_le_bytes().as_ptr(), entry, 4);
                std::ptr::copy_nonoverlapping(written.to_le_bytes().as_ptr(), entry.add(4), 4);
                store_u16_release(ptr.add(2), idx.wrapping_add(1));
            }
        } else {
            let mut idx_bytes = [0u8; 2];
            if !self.mem.read(q.used + 2, &mut idx_bytes) {
                return;
            }
            let idx = u16::from_le_bytes(idx_bytes);
            let slot = (idx % q.size) as u64;
            let mut entry = [0u8; 8];
            entry[0..4].copy_from_slice(&id.to_le_bytes());
            entry[4..8].copy_from_slice(&written.to_le_bytes());
            if !self.mem.write(q.used + 4 + 8 * slot, &entry) {
                return;
            }
            fence(Ordering::Release);
            let _ = self.mem.write(q.used + 2, &idx.wrapping_add(1).to_le_bytes());
        }
    }

    /// Copies from `elem`'s device-readable segments starting at `off` into `buf`.
    pub fn virtq_read(&self, elem: &VirtqElem, off: u32, buf: &mut [u8]) -> u32 {
        virtq_read(self.mem.as_ref(), elem, off, buf)
    }

    /// Copies `buf` into `elem`'s device-writable segments starting at `off`.
    pub fn virtq_write(&self, elem: &VirtqElem, off: u32, buf: &[u8]) -> u32 {
        virtq_write(self.mem.as_ref(), elem, off, buf)
    }
}

/// Copies from `elem`'s device-readable segments starting at `off` into `buf`. Returns bytes copied.
pub fn virtq_read(mem: &dyn GuestMem, elem: &VirtqElem, mut off: u32, buf: &mut [u8]) -> u32 {
    let mut done = 0usize;
    let len = buf.len();
    for seg in &elem.segs {
        if done >= len {
            break;
        }
        if seg.write {
            continue;
        }
        if off >= seg.len {
            off -= seg.len;
            continue;
        }
        let n = ((seg.len - off) as usize).min(len - done);
        let pa = seg.addr.wrapping_add(off as u64);
        if let Some(ptr) = mem.host_ptr(pa, n as u64) {
            // SAFETY: host_ptr guarantees `n` readable bytes of guest RAM.
            unsafe { std::ptr::copy_nonoverlapping(ptr, buf[done..].as_mut_ptr(), n) };
        } else if !mem.read(pa, &mut buf[done..done + n]) {
            break;
        }
        done += n;
        off = 0;
    }
    done as u32
}

/// Copies `buf` into `elem`'s device-writable segments starting at `off`. Returns bytes copied.
pub fn virtq_write(mem: &dyn GuestMem, elem: &VirtqElem, mut off: u32, buf: &[u8]) -> u32 {
    let mut done = 0usize;
    let len = buf.len();
    for seg in &elem.segs {
        if done >= len {
            break;
        }
        if !seg.write {
            continue;
        }
        if off >= seg.len {
            off -= seg.len;
            continue;
        }
        let n = ((seg.len - off) as usize).min(len - done);
        let pa = seg.addr.wrapping_add(off as u64);
        if let Some(ptr) = mem.host_ptr(pa, n as u64) {
            // SAFETY: host_ptr guarantees `n` writable bytes of guest RAM.
            unsafe { std::ptr::copy_nonoverlapping(buf[done..].as_ptr(), ptr, n) };
        } else if !mem.write(pa, &buf[done..done + n]) {
            break;
        }
        done += n;
        off = 0;
    }
    done as u32
}

#[inline]
unsafe fn load_u16_acquire(ptr: *mut u8) -> u16 {
    if (ptr as usize) % std::mem::align_of::<AtomicU16>() == 0 {
        u16::from_le(AtomicU16::from_ptr(ptr.cast::<u16>()).load(Ordering::Acquire))
    } else {
        fence(Ordering::Acquire);
        u16::from_le(ptr.cast::<u16>().read_unaligned())
    }
}

#[inline]
unsafe fn load_u16_relaxed(ptr: *mut u8) -> u16 {
    if (ptr as usize) % std::mem::align_of::<AtomicU16>() == 0 {
        u16::from_le(AtomicU16::from_ptr(ptr.cast::<u16>()).load(Ordering::Relaxed))
    } else {
        u16::from_le(ptr.cast::<u16>().read_unaligned())
    }
}

#[inline]
unsafe fn store_u16_release(ptr: *mut u8, val: u16) {
    let le = val.to_le();
    if (ptr as usize) % std::mem::align_of::<AtomicU16>() == 0 {
        AtomicU16::from_ptr(ptr.cast::<u16>()).store(le, Ordering::Release);
    } else {
        fence(Ordering::Release);
        ptr.cast::<u16>().write_unaligned(le);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcie::{Pcie, PciFunction, CMD_MEMORY, PCIE_ECAM_SIZE, PCIE_MMIO_SIZE, PCI_COMMAND};
    use crate::{gic, vmapple, Bus};

    struct VecMem {
        base: u64,
        data: Mutex<Vec<u8>>,
    }

    impl VecMem {
        fn new(base: u64, size: usize) -> Arc<Self> {
            Arc::new(Self {
                base,
                data: Mutex::new(vec![0u8; size]),
            })
        }
    }

    impl GuestMem for VecMem {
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

    struct EchoDev {
        vio: VirtioPci,
    }

    impl EchoDev {
        fn new(mem: Arc<dyn GuestMem>) -> Arc<Self> {
            let vio = VirtioPci::new(mem, 99, 0x000000, 1, 1 << 5);
            vio.with_state(|s| {
                s.config[0..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
                s.config_len = 4;
            });
            Arc::new(Self { vio })
        }
    }

    impl PciFunction for EchoDev {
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
            self.vio.bar_write(
                bar,
                off,
                value,
                size,
                |_, _, _, _| {},
                |q| {
                    while let PopResult::Ready(elem) = self.vio.virtq_pop(q) {
                        let mut buf = vec![0u8; elem.readable_len() as usize];
                        let n = self.vio.virtq_read(&elem, 0, &mut buf);
                        let w = self.vio.virtq_write(&elem, 0, &buf[..n as usize]);
                        self.vio.virtq_push(q, elem.head, w);
                        self.vio.interrupt();
                    }
                },
            );
        }
    }

    fn ecam_addr(slot: u64, reg: u64) -> u64 {
        vmapple::PCIE_ECAM + (slot << 15) + reg
    }

    #[test]
    fn virtio_pci_caps_features_and_split_virtqueue_roundtrip() {
        let gic = gic::Gic::new(1);
        let pcie = Pcie::new(
            Arc::clone(&gic),
            vmapple::INTID_PCIE,
            vmapple::PCIE_MMIO,
            PCIE_MMIO_SIZE,
        );
        let ram_base = vmapple::MEM;
        let mem = VecMem::new(ram_base, 0x10000);
        let dev = EchoDev::new(mem.clone());
        let slot = pcie.attach(dev).unwrap() as u64;
        assert_eq!(slot, 1);

        let mut bus = Bus::default();
        bus.add(vmapple::PCIE_ECAM, PCIE_ECAM_SIZE, pcie.ecam());
        bus.add(vmapple::PCIE_MMIO, PCIE_MMIO_SIZE, pcie.window());

        // Walk the 4 virtio PCI capabilities: common(1), isr(3), device(4), notify(2).
        let mut cap = bus.read(ecam_addr(slot, 0x34), 1).unwrap();
        let mut seen = Vec::new();
        while cap != 0 {
            let cap_id = bus.read(ecam_addr(slot, cap), 1).unwrap();
            let next = bus.read(ecam_addr(slot, cap + 1), 1).unwrap();
            let cfg_type = bus.read(ecam_addr(slot, cap + 3), 1).unwrap();
            let bar = bus.read(ecam_addr(slot, cap + 4), 1).unwrap();
            let off = bus.read(ecam_addr(slot, cap + 8), 4).unwrap();
            let len = bus.read(ecam_addr(slot, cap + 12), 4).unwrap();
            assert_eq!(cap_id, 0x09);
            assert_eq!(bar, VIRTIO_BAR as u64);
            seen.push((cfg_type, off, len));
            cap = next;
        }
        assert_eq!(
            seen,
            vec![
                (1, BAR_COMMON, 0x38),
                (3, BAR_ISR, 1),
                (4, BAR_DEVICE, 0x100),
                (2, BAR_NOTIFY, NOTIFY_MULT * VIRTQ_MAX as u64),
            ]
        );

        // Assign BAR 4 and enable memory decoding.
        let bar_pa = vmapple::PCIE_MMIO + 0x4000;
        assert!(bus.write(ecam_addr(slot, 0x20), bar_pa, 4));
        assert!(bus.write(ecam_addr(slot, 0x24), 0, 4));
        assert!(bus.write(ecam_addr(slot, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));

        // Feature negotiation & device config read.
        assert!(bus.write(bar_pa + BAR_COMMON + 0x00, 0, 4));
        assert_eq!(bus.read(bar_pa + BAR_COMMON + 0x04, 4), Some(1 << 5));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x00, 1, 4));
        assert_eq!(bus.read(bar_pa + BAR_COMMON + 0x04, 4), Some(1)); // VIRTIO_F_VERSION_1
        assert_eq!(bus.read(bar_pa + BAR_DEVICE, 4), Some(0x1234_5678));

        // Set up queue 0 (size 16) in VecMem.
        let desc_pa = ram_base + 0x1000;
        let avail_pa = ram_base + 0x2000;
        let used_pa = ram_base + 0x3000;
        let in_pa = ram_base + 0x4000;
        let out_pa = ram_base + 0x5000;

        assert!(bus.write(bar_pa + BAR_COMMON + 0x16, 0, 2)); // qsel = 0
        assert!(bus.write(bar_pa + BAR_COMMON + 0x18, 16, 2)); // qsize = 16
        assert!(bus.write(bar_pa + BAR_COMMON + 0x20, desc_pa, 8));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x28, avail_pa, 8));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x30, used_pa, 8));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x1c, 1, 2)); // queue_enable = 1
        assert!(bus.write(bar_pa + BAR_COMMON + 0x14, VIRTIO_STATUS_DRIVER_OK as u64, 1));

        // Populate descriptor 0 (readable) -> descriptor 1 (writable).
        let msg = b"hello virtio";
        assert!(mem.write(in_pa, msg));
        let mut d0 = [0u8; 16];
        d0[0..8].copy_from_slice(&in_pa.to_le_bytes());
        d0[8..12].copy_from_slice(&(msg.len() as u32).to_le_bytes());
        d0[12..14].copy_from_slice(&DESC_F_NEXT.to_le_bytes());
        d0[14..16].copy_from_slice(&1u16.to_le_bytes());
        assert!(mem.write(desc_pa, &d0));

        let mut d1 = [0u8; 16];
        d1[0..8].copy_from_slice(&out_pa.to_le_bytes());
        d1[8..12].copy_from_slice(&(msg.len() as u32).to_le_bytes());
        d1[12..14].copy_from_slice(&DESC_F_WRITE.to_le_bytes());
        assert!(mem.write(desc_pa + 16, &d1));

        // Publish head 0 in avail ring and notify queue 0.
        assert!(mem.write(avail_pa + 4, &0u16.to_le_bytes()));
        assert!(mem.write(avail_pa + 2, &1u16.to_le_bytes()));
        assert!(bus.write(bar_pa + BAR_NOTIFY, 0, 2));

        // Verify used ring, echoed payload, and ISR clear-on-read.
        let mut used_idx = [0u8; 2];
        assert!(mem.read(used_pa + 2, &mut used_idx));
        assert_eq!(u16::from_le_bytes(used_idx), 1);
        let mut used_entry = [0u8; 8];
        assert!(mem.read(used_pa + 4, &mut used_entry));
        assert_eq!(u32::from_le_bytes(used_entry[0..4].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(used_entry[4..8].try_into().unwrap()), msg.len() as u32);

        let mut got = vec![0u8; msg.len()];
        assert!(mem.read(out_pa, &mut got));
        assert_eq!(&got, msg);

        assert_eq!(bus.read(bar_pa + BAR_ISR, 1), Some(1));
        assert_eq!(bus.read(bar_pa + BAR_ISR, 1), Some(0));
    }
}

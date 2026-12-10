//! Virtio-blk block device (including Apple's vmapple `Root` and `Aux` variants), ported from
//! Henge's `devices/virtio_blk.c`.
//!
//! Requests are popped on the vCPU thread (`notify`), executed concurrently by a 4-thread worker
//! pool (with `T_FLUSH` / `T_APPLE_BARRIER` acting as ordering fences), and published back to the
//! guest's used ring when [`VirtioBlk::poll`] is called.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::pcie::{PciFunction, PciIntx};
use crate::virtio::{virtq_read, virtq_write, PopResult, VirtioPci, VirtqElem, VIRTQ_MAX_SEGS};
use crate::{BlockDevice, GuestMem};

/// Virtio-blk variant (matches Henge's `HV_VBLK_PLAIN` / `HV_VBLK_ROOT` / `HV_VBLK_AUX`).
///
/// The Apple variants (`Root`, `Aux`, matching QEMU's `vmapple-virtio-blk-pci`) override the PCI
/// vendor/device IDs to `106b:1a00`, put the role in `max_secure_erase_sectors` (`config + 60`),
/// and chain an Apple vendor-data PCI capability marking the disk as unencrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum VirtioBlkVariant {
    Plain = 0,
    Root = 1,
    Aux = 2,
}

const F_SEG_MAX: u64 = 1 << 2;
const F_RO: u64 = 1 << 5;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const T_APPLE_BARRIER: u32 = 0x10000;

const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

const VBLK_RING: usize = 256;
const VBLK_WORKERS: usize = 4;
const FALLBACK_CHUNK: usize = 64 * 1024;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct VblkSlot {
    elem: Option<VirtqElem>,
    head: u16,
    q: usize,
    is_fence: bool,
    written: u32,
    done: bool,
    pushed: bool,
}

struct RingState {
    slots: Vec<VblkSlot>,
    submitted: u32,
    claimed: u32,
    completed: u32,
    published: u32,
    inflight: usize,
    fence: bool,
    shutdown: bool,
}

impl RingState {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(VBLK_RING);
        for _ in 0..VBLK_RING {
            slots.push(VblkSlot::default());
        }
        Self {
            slots,
            submitted: 0,
            claimed: 0,
            completed: 0,
            published: 0,
            inflight: 0,
            fence: false,
            shutdown: false,
        }
    }
}

struct VirtioBlkInner {
    vio: VirtioPci,
    disk: Arc<dyn BlockDevice>,
    variant: VirtioBlkVariant,
    readonly: bool,
    /// Serializes `notify` (vCPU thread) and `poll` (board poll thread) without holding `ring`
    /// while accessing `vio`. Lock order is strictly `io_mu -> vio` and `io_mu -> ring`.
    io_mu: Mutex<()>,
    ring: Mutex<RingState>,
    cv: Condvar,
    done_cv: Condvar,
    wake: Mutex<Option<WakeFn>>,
    requests: AtomicU64,
    errors: AtomicU64,
}

impl VirtioBlkInner {
    fn fire_wake(&self) {
        let cb = self.wake.lock().unwrap().clone();
        if let Some(f) = cb {
            f();
        }
    }

    fn label(&self) -> &'static str {
        match self.variant {
            VirtioBlkVariant::Aux => "aux",
            VirtioBlkVariant::Root => "root",
            VirtioBlkVariant::Plain => "plain",
        }
    }

    /// Disk I/O straight between `self.disk` and `elem`'s guest RAM segments.
    fn seg_io(
        &self,
        elem: &VirtqElem,
        writable: bool,
        mut off: u32,
        mut disk_off: u64,
        mut len: u32,
    ) -> bool {
        let mem = self.vio.mem().as_ref();
        for seg in &elem.segs {
            if len == 0 {
                break;
            }
            if seg.write != writable {
                continue;
            }
            if off >= seg.len {
                off -= seg.len;
                continue;
            }
            let n = (seg.len - off).min(len);
            let pa = seg.addr.wrapping_add(off as u64);
            let ok = if let Some(ptr) = mem.host_ptr(pa, n as u64) {
                // SAFETY: GuestMem::host_ptr guarantees `n` contiguous bytes of guest RAM.
                if writable {
                    let slice = unsafe { std::slice::from_raw_parts_mut(ptr, n as usize) };
                    self.disk.read(disk_off, slice)
                } else {
                    let slice = unsafe { std::slice::from_raw_parts(ptr, n as usize) };
                    self.disk.write(disk_off, slice)
                }
            } else {
                self.seg_io_fallback(mem, writable, pa, disk_off, n as usize)
            };
            if !ok {
                return false;
            }
            let Some(next_off) = disk_off.checked_add(n as u64) else {
                return false;
            };
            disk_off = next_off;
            len -= n;
            off = 0;
        }
        len == 0
    }

    fn seg_io_fallback(
        &self,
        mem: &dyn GuestMem,
        writable: bool,
        pa: u64,
        disk_off: u64,
        len: usize,
    ) -> bool {
        let mut buf = vec![0u8; len.min(FALLBACK_CHUNK)];
        let mut done = 0usize;
        while done < len {
            let n = (len - done).min(buf.len());
            let gpa = pa.wrapping_add(done as u64);
            let Some(doff) = disk_off.checked_add(done as u64) else {
                return false;
            };
            if writable {
                if !self.disk.read(doff, &mut buf[..n]) || !mem.write(gpa, &buf[..n]) {
                    return false;
                }
            } else if !mem.read(gpa, &mut buf[..n]) || !self.disk.write(doff, &buf[..n]) {
                return false;
            }
            done += n;
        }
        true
    }

    /// Executes one virtio-blk request on a worker thread. Returns bytes written to writable buffers.
    fn handle(&self, elem: &VirtqElem) -> u32 {
        let mem = self.vio.mem().as_ref();
        let wlen = elem.writable_len();
        let mut hdr = [0u8; 16];
        if wlen < 1 || virtq_read(mem, elem, 0, &mut hdr) != 16 {
            return 0;
        }
        let req_type = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let data = wlen - 1; // status byte is the last writable byte
        let mut written = 0u32;
        let mut status = S_OK;

        match req_type {
            T_IN => {
                let ok = sector
                    .checked_mul(512)
                    .is_some_and(|off| self.seg_io(elem, true, 0, off, data));
                if ok {
                    written = data;
                } else {
                    status = S_IOERR;
                }
            }
            T_OUT => {
                let rlen = elem.readable_len();
                let ok = !self.readonly
                    && rlen >= 16
                    && sector
                        .checked_mul(512)
                        .is_some_and(|off| self.seg_io(elem, false, 16, off, rlen - 16));
                if !ok {
                    status = S_IOERR;
                }
            }
            // BlockDevice has no flush method; treat flush as success (still serialized by fence).
            T_FLUSH => {}
            T_GET_ID => {
                let mut id = [0u8; 20];
                let tag = b"hengevm-disk";
                id[..tag.len()].copy_from_slice(tag);
                let n = data.min(20);
                virtq_write(mem, elem, 0, &id[..n as usize]);
                written = n;
            }
            // No-op here, as in QEMU/Henge: fenced so earlier requests complete first.
            T_APPLE_BARRIER => {}
            _ => {
                status = S_UNSUPP;
            }
        }

        if status != S_OK {
            self.errors.fetch_add(1, Ordering::Relaxed);
            static REPORTED: AtomicU32 = AtomicU32::new(0);
            if REPORTED.fetch_add(1, Ordering::Relaxed) < 20 {
                eprintln!(
                    "virtio-blk {}: request type {req_type:#x} sector {sector} ({data} bytes) -> status {status}",
                    self.label()
                );
            }
        }
        virtq_write(mem, elem, data, &[status]);
        written + 1
    }

    fn worker_loop(self: Arc<Self>) {
        loop {
            let (idx, elem, is_fence) = {
                let mut r = self.ring.lock().unwrap();
                while !r.shutdown && (r.fence || r.claimed == r.submitted) {
                    r = self.cv.wait(r).unwrap();
                }
                if r.shutdown {
                    return;
                }
                let idx = (r.claimed as usize) % VBLK_RING;
                let elem = r.slots[idx].elem.take().expect("submitted slot missing elem");
                let is_fence = r.slots[idx].is_fence;
                r.claimed = r.claimed.wrapping_add(1);
                if is_fence {
                    r.fence = true;
                    while r.inflight > 0 {
                        r = self.done_cv.wait(r).unwrap();
                    }
                }
                r.inflight += 1;
                (idx, elem, is_fence)
            };

            let written = self.handle(&elem);

            {
                let mut r = self.ring.lock().unwrap();
                r.slots[idx].written = written;
                r.slots[idx].done = true;
                r.inflight -= 1;
                if is_fence {
                    r.fence = false;
                }
                r.completed = r.completed.wrapping_add(1);
                self.done_cv.notify_all();
                if is_fence {
                    self.cv.notify_all();
                }
            }
            // Publish the completed descriptor and raise the PCIe IRQ immediately rather than
            // waiting up to 1 ms for the board polling thread's sleep loop. Lock order stays
            // strictly `io_mu -> ring` because `ring` was just dropped above.
            self.poll();
            self.fire_wake();
        }
    }

    /// Pops available requests from queue `q` into the worker ring while room remains.
    /// Caller must hold `self.io_mu`.
    fn notify_locked(&self, q: usize) {
        let mut any = false;
        loop {
            let has_room = {
                let r = self.ring.lock().unwrap();
                r.submitted.wrapping_sub(r.published) < VBLK_RING as u32
            };
            if !has_room {
                break;
            }
            match self.vio.virtq_pop(q) {
                PopResult::Empty => break,
                PopResult::Broken(elem) => {
                    eprintln!(
                        "virtio-blk: broken request chain ({} segments seen), failing it",
                        elem.segs.len()
                    );
                    let wlen = elem.writable_len();
                    if wlen > 0 {
                        self.vio.virtq_write(&elem, wlen - 1, &[S_IOERR]);
                    }
                    self.vio.virtq_push(q, elem.head, 1);
                    self.vio.interrupt();
                }
                PopResult::Ready(elem) => {
                    let mut type_bytes = [0u8; 4];
                    let is_fence = if self.vio.virtq_read(&elem, 0, &mut type_bytes) == 4 {
                        let req_type = u32::from_le_bytes(type_bytes);
                        req_type == T_FLUSH || req_type == T_APPLE_BARRIER
                    } else {
                        false
                    };
                    let head = elem.head;
                    let mut r = self.ring.lock().unwrap();
                    let idx = (r.submitted as usize) % VBLK_RING;
                    r.slots[idx] = VblkSlot {
                        elem: Some(elem),
                        head,
                        q,
                        is_fence,
                        written: 0,
                        done: false,
                        pushed: false,
                    };
                    r.submitted = r.submitted.wrapping_add(1);
                    any = true;
                }
            }
        }
        if any {
            self.cv.notify_all();
        }
    }

    fn notify(&self, q: usize) {
        let _guard = self.io_mu.lock().unwrap();
        self.notify_locked(q);
    }

    fn poll(&self) {
        let _guard = self.io_mu.lock().unwrap();
        let mut finished: Vec<(usize, u16, u32)> = Vec::new();
        {
            let mut r = self.ring.lock().unwrap();
            let mut i = r.published;
            while i != r.submitted {
                let slot = &mut r.slots[(i as usize) % VBLK_RING];
                if !slot.pushed && slot.done {
                    finished.push((slot.q, slot.head, slot.written));
                    slot.pushed = true;
                }
                i = i.wrapping_add(1);
            }
            while r.published != r.submitted {
                let idx = (r.published as usize) % VBLK_RING;
                if !r.slots[idx].pushed {
                    break;
                }
                r.slots[idx].pushed = false;
                r.slots[idx].done = false;
                r.published = r.published.wrapping_add(1);
            }
        }
        if finished.is_empty() {
            return;
        }
        let mut last_q = 0usize;
        for (q, head, written) in finished {
            self.vio.virtq_push(q, head, written);
            last_q = q;
            self.requests.fetch_add(1, Ordering::Relaxed);
        }
        self.vio.interrupt();
        // Pick up any descriptors that waited for room in the worker ring.
        self.notify_locked(last_q);
    }

    fn drain(&self) {
        loop {
            {
                let mut r = self.ring.lock().unwrap();
                while r.completed != r.submitted {
                    r = self.done_cv.wait(r).unwrap();
                }
            }
            self.poll();
            let r = self.ring.lock().unwrap();
            if r.completed == r.submitted && r.published == r.submitted {
                break;
            }
        }
    }
}

/// Virtio-blk PCI device.
///
/// Implements [`PciFunction`] to attach to [`crate::pcie::Pcie`]. Call [`VirtioBlk::poll`]
/// periodically from the board tick (or another thread) to publish completed disk requests.
pub struct VirtioBlk {
    inner: Arc<VirtioBlkInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl VirtioBlk {
    /// Creates a read-write virtio-blk device backed by `disk`.
    pub fn new(
        mem: Arc<dyn GuestMem>,
        disk: Arc<dyn BlockDevice>,
        variant: VirtioBlkVariant,
    ) -> Arc<Self> {
        Self::with_readonly(mem, disk, variant, false)
    }

    /// Creates a virtio-blk device with explicit read-only configuration (`VIRTIO_BLK_F_RO`).
    pub fn with_readonly(
        mem: Arc<dyn GuestMem>,
        disk: Arc<dyn BlockDevice>,
        variant: VirtioBlkVariant,
        readonly: bool,
    ) -> Arc<Self> {
        let features = F_SEG_MAX | F_BLK_SIZE | F_FLUSH | if readonly { F_RO } else { 0 };
        let vio = VirtioPci::new(mem, 2, 0x010000, 1, features);

        let capacity = disk.size() / 512;
        // Apple's driver takes one descriptor per segment from a 256-entry queue without indirect
        // tables; default seg_max = 8 avoids APFS ENOMEM on macOS boot (matches Henge).
        let seg_max: u32 = std::env::var("HV_BLK_SEG_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&v| v >= 1 && v <= (VIRTQ_MAX_SEGS - 2) as u32)
            .unwrap_or(8);
        let blk_size: u32 = 512;
        let num_queues: u16 = 1;
        let apple_type: u32 = variant as u32;

        vio.with_state(|s| {
            s.config[0..8].copy_from_slice(&capacity.to_le_bytes());
            s.config[12..16].copy_from_slice(&seg_max.to_le_bytes());
            s.config[20..24].copy_from_slice(&blk_size.to_le_bytes());
            s.config[34..36].copy_from_slice(&num_queues.to_le_bytes());
            s.config[60..64].copy_from_slice(&apple_type.to_le_bytes());
            s.config_len = 96;

            if variant != VirtioBlkVariant::Plain {
                // Apple's identifiers (106b:1a00) + virtio 1.2 vendor-data capability (cfg_type 9)
                // with byte 0 bit 0 set so AppleVirtIOStorageDevice knows the disk is not
                // AES-XTS inline-encrypted.
                let vendor: u16 = 0x106b;
                let device: u16 = 0x1a00;
                s.pci.write_u16(0x00, vendor);
                s.pci.write_u16(0x02, device);
                let cfg = s.pci.config_mut();
                cfg[0x71] = 0x88; // chain after notify capability at 0x70
                let cap = &mut cfg[0x88..0x88 + 14];
                cap[0] = 0x09;
                cap[1] = 0x00;
                cap[2] = 6 + 8;
                cap[3] = 9;
                cap[4..6].copy_from_slice(&vendor.to_le_bytes());
                cap[6..14].fill(0);
                cap[6] = 1; // not inline-encrypted
            }
        });

        let inner = Arc::new(VirtioBlkInner {
            vio,
            disk,
            variant,
            readonly,
            io_mu: Mutex::new(()),
            ring: Mutex::new(RingState::new()),
            cv: Condvar::new(),
            done_cv: Condvar::new(),
            wake: Mutex::new(None),
            requests: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        });

        let mut workers = Vec::with_capacity(VBLK_WORKERS);
        for i in 0..VBLK_WORKERS {
            let shared = Arc::clone(&inner);
            let handle = thread::Builder::new()
                .name(format!("virtio-blk-{}-{i}", inner.label()))
                .spawn(move || shared.worker_loop())
                .expect("failed to spawn virtio-blk worker thread");
            workers.push(handle);
        }

        Arc::new(Self {
            inner,
            workers: Mutex::new(workers),
        })
    }

    /// Registers a wake hook invoked whenever a worker completes a request.
    pub fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        *self.inner.wake.lock().unwrap() = Some(Arc::from(wake));
    }

    /// Publishes finished requests to the used ring and raises the virtio interrupt.
    pub fn poll(&self) {
        self.inner.poll();
    }

    /// Waits for all submitted requests to finish on the worker threads, then publishes them.
    pub fn drain(&self) {
        self.inner.drain();
    }

    /// Total completed requests published to the guest.
    pub fn requests(&self) -> u64 {
        self.inner.requests.load(Ordering::Relaxed)
    }

    /// Total requests that returned a non-OK status.
    pub fn errors(&self) -> u64 {
        self.inner.errors.load(Ordering::Relaxed)
    }
}

impl Drop for VirtioBlk {
    fn drop(&mut self) {
        {
            let mut r = self.inner.ring.lock().unwrap();
            r.shutdown = true;
            self.inner.cv.notify_all();
            self.inner.done_cv.notify_all();
        }
        for h in self.workers.get_mut().unwrap().drain(..) {
            let _ = h.join();
        }
    }
}

impl PciFunction for VirtioBlk {
    fn attach(&self, _slot: usize, intx: PciIntx) {
        self.inner.vio.attach(intx);
    }

    fn config_read(&self, reg: usize, size: u8) -> u64 {
        self.inner.vio.config_read(reg, size)
    }

    fn config_write(&self, reg: usize, value: u64, size: u8) {
        self.inner.vio.config_write(reg, value, size);
    }

    fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)> {
        self.inner.vio.bar_lookup(pa)
    }

    fn bar_read(&self, bar: usize, off: u64, size: u8) -> u64 {
        self.inner.vio.bar_read(bar, off, size)
    }

    fn bar_write(&self, bar: usize, off: u64, value: u64, size: u8) {
        self.inner
            .vio
            .bar_write(bar, off, value, size, |_, _, _, _| {}, |q| self.inner.notify(q));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcie::{Pcie, CMD_MEMORY, PCIE_ECAM_SIZE, PCIE_MMIO_SIZE, PCI_COMMAND};
    use crate::virtio::{BAR_COMMON, BAR_DEVICE, BAR_ISR, BAR_NOTIFY, VIRTIO_STATUS_DRIVER_OK};
    use crate::{gic, vmapple, Bus};

    struct VecDisk(Mutex<Vec<u8>>);

    impl VecDisk {
        fn new(size: usize) -> Arc<Self> {
            let mut data = vec![0u8; size];
            for (i, b) in data.iter_mut().enumerate() {
                *b = ((i / 512) * 13 + (i % 251)) as u8;
            }
            Arc::new(Self(Mutex::new(data)))
        }
    }

    impl BlockDevice for VecDisk {
        fn size(&self) -> u64 {
            self.0.lock().unwrap().len() as u64
        }

        fn read(&self, offset: u64, buf: &mut [u8]) -> bool {
            let data = self.0.lock().unwrap();
            let off = offset as usize;
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            buf.copy_from_slice(&data[off..off + buf.len()]);
            true
        }

        fn write(&self, offset: u64, buf: &[u8]) -> bool {
            let mut data = self.0.lock().unwrap();
            let off = offset as usize;
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            data[off..off + buf.len()].copy_from_slice(buf);
            true
        }
    }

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

    fn write_desc(mem: &dyn GuestMem, desc_pa: u64, idx: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let mut d = [0u8; 16];
        d[0..8].copy_from_slice(&addr.to_le_bytes());
        d[8..12].copy_from_slice(&len.to_le_bytes());
        d[12..14].copy_from_slice(&flags.to_le_bytes());
        d[14..16].copy_from_slice(&next.to_le_bytes());
        assert!(mem.write(desc_pa + 16 * idx as u64, &d));
    }

    fn ecam_addr(slot: u64, reg: u64) -> u64 {
        vmapple::PCIE_ECAM + (slot << 15) + reg
    }

    #[test]
    fn virtio_blk_apple_variant_read_write_flush_and_id() {
        let gic = gic::Gic::new(1);
        let pcie = Pcie::new(
            Arc::clone(&gic),
            vmapple::INTID_PCIE,
            vmapple::PCIE_MMIO,
            PCIE_MMIO_SIZE,
        );
        let ram_base = vmapple::MEM;
        let mem = VecRam::new(ram_base, 0x20000);
        let disk = VecDisk::new(64 * 1024);
        let blk = VirtioBlk::new(mem.clone(), disk.clone(), VirtioBlkVariant::Root);
        let slot = pcie.attach(blk.clone()).unwrap() as u64;
        assert_eq!(slot, 1);

        let mut bus = Bus::default();
        bus.add(vmapple::GIC_DIST, gic::DIST_SIZE, gic.distributor());
        bus.add(vmapple::PCIE_ECAM, PCIE_ECAM_SIZE, pcie.ecam());
        bus.add(vmapple::PCIE_MMIO, PCIE_MMIO_SIZE, pcie.window());

        // Check Apple Root PCI IDs and chained vendor-data capability (0x88).
        assert_eq!(bus.read(ecam_addr(slot, 0x00), 2), Some(0x106b));
        assert_eq!(bus.read(ecam_addr(slot, 0x02), 2), Some(0x1a00));
        assert_eq!(bus.read(ecam_addr(slot, 0x71), 1), Some(0x88));
        assert_eq!(bus.read(ecam_addr(slot, 0x88), 1), Some(0x09));
        assert_eq!(bus.read(ecam_addr(slot, 0x8b), 1), Some(9));
        assert_eq!(bus.read(ecam_addr(slot, 0x8c), 2), Some(0x106b));
        assert_eq!(bus.read(ecam_addr(slot, 0x8e), 1), Some(1)); // not inline-encrypted

        // Assign BAR 4 and enable memory decoding.
        let bar_pa = vmapple::PCIE_MMIO + 0x4000;
        assert!(bus.write(ecam_addr(slot, 0x20), bar_pa, 4));
        assert!(bus.write(ecam_addr(slot, 0x24), 0, 4));
        assert!(bus.write(ecam_addr(slot, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));

        // Verify device config fields: capacity, blk_size, apple variant role.
        assert_eq!(bus.read(bar_pa + BAR_DEVICE + 0, 8), Some(64 * 1024 / 512));
        assert_eq!(bus.read(bar_pa + BAR_DEVICE + 20, 4), Some(512));
        assert_eq!(bus.read(bar_pa + BAR_DEVICE + 60, 4), Some(VirtioBlkVariant::Root as u64));

        // Configure queue 0 (size 16).
        let desc_pa = ram_base + 0x1000;
        let avail_pa = ram_base + 0x2000;
        let used_pa = ram_base + 0x3000;
        let hdr_pa = ram_base + 0x4000;
        let data_pa = ram_base + 0x5000;
        let status_pa = ram_base + 0x6000;

        assert!(bus.write(bar_pa + BAR_COMMON + 0x16, 0, 2));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x18, 16, 2));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x20, desc_pa, 8));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x28, avail_pa, 8));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x30, used_pa, 8));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x1c, 1, 2));
        assert!(bus.write(bar_pa + BAR_COMMON + 0x14, VIRTIO_STATUS_DRIVER_OK as u64, 1));

        // 1) Read 1024 bytes starting at sector 2.
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(&T_IN.to_le_bytes());
        hdr[8..16].copy_from_slice(&2u64.to_le_bytes());
        assert!(mem.write(hdr_pa, &hdr));
        assert!(mem.write(status_pa, &[0xee]));

        write_desc(&*mem, desc_pa, 0, hdr_pa, 16, 1, 1); // NEXT, readable
        write_desc(&*mem, desc_pa, 1, data_pa, 1024, 1 | 2, 2); // NEXT | WRITE
        write_desc(&*mem, desc_pa, 2, status_pa, 1, 2, 0); // WRITE

        assert!(mem.write(avail_pa + 4, &0u16.to_le_bytes()));
        assert!(mem.write(avail_pa + 2, &1u16.to_le_bytes()));
        assert!(bus.write(bar_pa + BAR_NOTIFY, 0, 2));
        blk.drain();

        let mut st = [0u8; 1];
        assert!(mem.read(status_pa, &mut st));
        assert_eq!(st[0], S_OK);
        let mut got = vec![0u8; 1024];
        let mut want = vec![0u8; 1024];
        assert!(mem.read(data_pa, &mut got));
        assert!(disk.read(2 * 512, &mut want));
        assert_eq!(got, want);
        assert_eq!(bus.read(bar_pa + BAR_ISR, 1), Some(1));

        // 2) Write 512 bytes to sector 4 and verify on backing BlockDevice.
        hdr[0..4].copy_from_slice(&T_OUT.to_le_bytes());
        hdr[8..16].copy_from_slice(&4u64.to_le_bytes());
        assert!(mem.write(hdr_pa, &hdr));
        let pattern: Vec<u8> = (0..512).map(|i| (i ^ 0xa5) as u8).collect();
        assert!(mem.write(data_pa, &pattern));
        assert!(mem.write(status_pa, &[0xee]));

        write_desc(&*mem, desc_pa, 3, hdr_pa, 16, 1, 4); // NEXT, readable
        write_desc(&*mem, desc_pa, 4, data_pa, 512, 1, 5); // NEXT, readable
        write_desc(&*mem, desc_pa, 5, status_pa, 1, 2, 0); // WRITE

        assert!(mem.write(avail_pa + 6, &3u16.to_le_bytes()));
        assert!(mem.write(avail_pa + 2, &2u16.to_le_bytes()));
        assert!(bus.write(bar_pa + BAR_NOTIFY, 0, 2));
        blk.drain();

        assert!(mem.read(status_pa, &mut st));
        assert_eq!(st[0], S_OK);
        let mut on_disk = vec![0u8; 512];
        assert!(disk.read(4 * 512, &mut on_disk));
        assert_eq!(on_disk, pattern);
        assert_eq!(bus.read(bar_pa + BAR_ISR, 1), Some(1));

        // 3) Flush (treated as success) and GET_ID.
        hdr[0..4].copy_from_slice(&T_FLUSH.to_le_bytes());
        hdr[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert!(mem.write(hdr_pa, &hdr));
        assert!(mem.write(status_pa, &[0xee]));
        write_desc(&*mem, desc_pa, 6, hdr_pa, 16, 1, 7);
        write_desc(&*mem, desc_pa, 7, status_pa, 1, 2, 0);
        assert!(mem.write(avail_pa + 8, &6u16.to_le_bytes()));
        assert!(mem.write(avail_pa + 2, &3u16.to_le_bytes()));
        assert!(bus.write(bar_pa + BAR_NOTIFY, 0, 2));
        blk.drain();
        assert!(mem.read(status_pa, &mut st));
        assert_eq!(st[0], S_OK);

        hdr[0..4].copy_from_slice(&T_GET_ID.to_le_bytes());
        assert!(mem.write(hdr_pa, &hdr));
        assert!(mem.write(status_pa, &[0xee]));
        write_desc(&*mem, desc_pa, 8, hdr_pa, 16, 1, 9);
        write_desc(&*mem, desc_pa, 9, data_pa, 20, 1 | 2, 10);
        write_desc(&*mem, desc_pa, 10, status_pa, 1, 2, 0);
        assert!(mem.write(avail_pa + 10, &8u16.to_le_bytes()));
        assert!(mem.write(avail_pa + 2, &4u16.to_le_bytes()));
        assert!(bus.write(bar_pa + BAR_NOTIFY, 0, 2));
        blk.drain();
        assert!(mem.read(status_pa, &mut st));
        assert_eq!(st[0], S_OK);
        let mut id = [0u8; 20];
        assert!(mem.read(data_pa, &mut id));
        assert_eq!(&id[..12], b"hengevm-disk");
        assert_eq!(blk.requests(), 4);
        assert_eq!(blk.errors(), 0);
    }
}

//! vmapple backdoor/boot device interface (`bdif`), ported from Henge's `devices/bdif.c`
//! (QEMU `hw/vmapple/bdif.c`).
//!
//! Exposes the root (`DEVID_ROOT = 0x0000_0000`) and aux (`DEVID_AUX = 0x0001_0000`) block
//! storage channels that AVPBooter/iBoot read (and macOS 27 iBSS writes) before PCIe/virtio
//! drivers come up.

use std::sync::Arc;

use crate::{BlockDevice, GuestMem, Mmio};

/// MMIO window size (2 MB, at `0x3000_0000` on vmapple).
pub const BDIF_SIZE: u64 = 0x20_0000;

const DEVID_MASK: u32 = 0xffff_0000;
const DEVID_ROOT: u32 = 0x0000_0000;
const DEVID_AUX: u32 = 0x0001_0000;

const REG_STATUS: u64 = 0x0;
const REG_CFG: u64 = 0x4;
const REG_UNK1: u64 = 0x8;
const REG_BUSY: u64 = 0x10;
const REG_UNK2: u64 = 0x400;
const REG_CMD: u64 = 0x408;
const REG_NEXT_DEVICE: u64 = 0x420;
const REG_UNK3: u64 = 0x434;

/// Data buffer written by device: disk read into guest RAM.
const DATA_FLAGS_READ: u32 = 0x0003_0001;
/// Data buffer read by device: guest RAM write to disk (macOS 27 iBSS writes aux sector 32768).
const DATA_FLAGS_WRITE: u32 = 0x0001_0001;

const CHUNK_SIZE: usize = 1024 * 1024;

#[derive(Clone, Copy)]
struct ReqCmd {
    addr: u64,
    len: u32,
    flags: u32,
}

impl ReqCmd {
    fn parse(bytes: &[u8]) -> Self {
        Self {
            addr: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            len: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            flags: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        }
    }
}

/// vmapple backdoor block device interface (`0x3000_0000`, 2 MB).
pub struct Bdif {
    mem: Arc<dyn GuestMem>,
    root: Option<Arc<dyn BlockDevice>>,
    aux: Option<Arc<dyn BlockDevice>>,
}

impl Bdif {
    /// Creates a `bdif` device backed by optional `root` and `aux` block devices.
    pub fn new(
        mem: Arc<dyn GuestMem>,
        root: Option<Arc<dyn BlockDevice>>,
        aux: Option<Arc<dyn BlockDevice>>,
    ) -> Arc<Self> {
        Arc::new(Self { mem, root, aux })
    }

    fn execute_command(&self, disk: Option<&Arc<dyn BlockDevice>>, req_pa: u64) {
        let mut raw_req = [0u8; 48];
        if !self.mem.read(req_pa, &mut raw_req) {
            return;
        }
        let req = [
            ReqCmd::parse(&raw_req[0..16]),
            ReqCmd::parse(&raw_req[16..32]),
            ReqCmd::parse(&raw_req[32..48]),
        ];

        let mut ret = 1u8; // failed
        if let Some(disk) = disk {
            if req[0].len == 16 {
                let mut raw_sec = [0u8; 16];
                if self.mem.read(req[0].addr, &mut raw_sec) {
                    let sector2 = u32::from_le_bytes(raw_sec[8..12].try_into().unwrap());
                    let at = (sector2 as u64) * 512;
                    let data_pa = req[1].addr;
                    let data_len = req[1].len as usize;
                    let flags = req[1].flags;

                    let ok = match flags {
                        DATA_FLAGS_READ => self.xfer_read(disk.as_ref(), at, data_pa, data_len),
                        DATA_FLAGS_WRITE => self.xfer_write(disk.as_ref(), at, data_pa, data_len),
                        _ => false,
                    };
                    if ok {
                        ret = 0;
                    }
                }
            }
        }
        if std::env::var_os("HAYATE_MMIO_TRACE").is_some() || ret != 0 {
            let mut raw_sec = [0u8; 16];
            let _ = self.mem.read(req[0].addr, &mut raw_sec);
            let sector = u32::from_le_bytes(raw_sec[8..12].try_into().unwrap());
            eprintln!("bdif: sector {sector} len {} flags {:x} data {:#x} -> {}", req[1].len, req[1].flags, req[1].addr, if ret == 0 { "ok" } else { "failed" });
        }
        let _ = self.mem.write(req[2].addr, &[ret]);
    }

    fn xfer_read(&self, disk: &dyn BlockDevice, disk_off: u64, data_pa: u64, len: usize) -> bool {
        if len == 0 {
            return self.mem.host_ptr(data_pa, 0).is_some() || self.mem.read(data_pa, &mut []);
        }
        if let Some(ptr) = self.mem.host_ptr(data_pa, len as u64) {
            // SAFETY: GuestMem::host_ptr guarantees `len` contiguous writable bytes of guest RAM.
            let slice = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
            return disk.read(disk_off, slice);
        }
        // Fallback for non-contiguous / mock GuestMem: validate bounds before reading from disk.
        let mut probe = [0u8; 1];
        if !self.mem.read(data_pa, &mut probe)
            || !self.mem.read(data_pa + (len as u64) - 1, &mut probe)
        {
            return false;
        }
        let mut buf = vec![0u8; len.min(CHUNK_SIZE)];
        let mut done = 0usize;
        while done < len {
            let n = (len - done).min(buf.len());
            if !disk.read(disk_off + done as u64, &mut buf[..n]) {
                return false;
            }
            if !self.mem.write(data_pa + done as u64, &buf[..n]) {
                return false;
            }
            done += n;
        }
        true
    }

    fn xfer_write(&self, disk: &dyn BlockDevice, disk_off: u64, data_pa: u64, len: usize) -> bool {
        if len == 0 {
            return self.mem.host_ptr(data_pa, 0).is_some() || self.mem.read(data_pa, &mut []);
        }
        if let Some(ptr) = self.mem.host_ptr(data_pa, len as u64) {
            // SAFETY: GuestMem::host_ptr guarantees `len` contiguous readable bytes of guest RAM.
            let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
            return disk.write(disk_off, slice);
        }
        let mut probe = [0u8; 1];
        if !self.mem.read(data_pa, &mut probe)
            || !self.mem.read(data_pa + (len as u64) - 1, &mut probe)
        {
            return false;
        }
        let mut buf = vec![0u8; len.min(CHUNK_SIZE)];
        let mut done = 0usize;
        while done < len {
            let n = (len - done).min(buf.len());
            if !self.mem.read(data_pa + done as u64, &mut buf[..n]) {
                return false;
            }
            if !disk.write(disk_off + done as u64, &buf[..n]) {
                return false;
            }
            done += n;
        }
        true
    }
}

impl Mmio for Bdif {
    fn read(&self, off: u64, _size: u8) -> u64 {
        let devid = (off as u32) & DEVID_MASK;
        match off & !(DEVID_MASK as u64) {
            REG_STATUS => 1, // active
            REG_CFG => 2,    // active
            REG_UNK1 => 0x420,
            REG_BUSY => 1, // ready
            REG_UNK2 => 1,
            REG_UNK3 => 0,
            REG_NEXT_DEVICE => match devid {
                DEVID_ROOT => self.root.as_ref().map_or(0, |d| d.size() / 512),
                DEVID_AUX => self.aux.as_ref().map_or(0, |d| d.size() / 512),
                _ => u64::MAX,
            },
            _ => u64::MAX,
        }
    }

    fn write(&self, off: u64, value: u64, _size: u8) {
        if (off & !(DEVID_MASK as u64)) != REG_CMD {
            return;
        }
        let devid = (off as u32) & DEVID_MASK;
        match devid {
            DEVID_ROOT => self.execute_command(self.root.as_ref(), value),
            DEVID_AUX => self.execute_command(self.aux.as_ref(), value),
            _ => {}
        }
    }

    fn name(&self) -> &str {
        "bdif"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MemDisk(Mutex<Vec<u8>>);

    impl MemDisk {
        fn seeded(size: usize, salt: u8) -> Arc<Self> {
            let mut data = vec![0u8; size];
            for (i, b) in data.iter_mut().enumerate() {
                *b = ((i / 512) * 7 + (i % 4096) + salt as usize) as u8;
            }
            Arc::new(Self(Mutex::new(data)))
        }
    }

    impl BlockDevice for MemDisk {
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

    struct TestRam {
        base: u64,
        data: Mutex<Vec<u8>>,
    }

    impl TestRam {
        fn new(base: u64, size: usize) -> Arc<Self> {
            Arc::new(Self {
                base,
                data: Mutex::new(vec![0u8; size]),
            })
        }
    }

    impl GuestMem for TestRam {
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

    fn write_req(mem: &dyn GuestMem, req_pa: u64, sec_pa: u64, data_pa: u64, data_len: u32, flags: u32, ret_pa: u64) {
        let mut r = [0u8; 48];
        r[0..8].copy_from_slice(&sec_pa.to_le_bytes());
        r[8..12].copy_from_slice(&16u32.to_le_bytes());
        r[16..24].copy_from_slice(&data_pa.to_le_bytes());
        r[24..28].copy_from_slice(&data_len.to_le_bytes());
        r[28..32].copy_from_slice(&flags.to_le_bytes());
        r[32..40].copy_from_slice(&ret_pa.to_le_bytes());
        r[40..44].copy_from_slice(&1u32.to_le_bytes());
        assert!(mem.write(req_pa, &r));
    }

    #[test]
    fn registers_read_write_and_bounds_checks() {
        let base = 0x7000_0000u64;
        let mem = TestRam::new(base, 0x20000);
        let root = MemDisk::seeded(64 * 1024, 1);
        let aux = MemDisk::seeded(32 * 1024, 2);
        let bdif = Bdif::new(mem.clone(), Some(root.clone()), Some(aux.clone()));

        assert_eq!(bdif.read(REG_STATUS, 4), 1);
        assert_eq!(bdif.read(REG_CFG, 4), 2);
        assert_eq!(bdif.read(REG_UNK1, 4), 0x420);
        assert_eq!(bdif.read(REG_BUSY, 4), 1);
        assert_eq!(bdif.read(REG_UNK2, 4), 1);
        assert_eq!(bdif.read(REG_UNK3, 4), 0);
        assert_eq!(bdif.read(REG_NEXT_DEVICE, 4), 64 * 1024 / 512);
        assert_eq!(bdif.read(DEVID_AUX as u64 + REG_NEXT_DEVICE, 4), 32 * 1024 / 512);
        assert_eq!(bdif.read(0x0002_0000 + REG_NEXT_DEVICE, 4), u64::MAX);

        let req = base + 0x1000;
        let sec = base + 0x2000;
        let data = base + 0x3000;
        let ret = base + 0x4000;

        // Read 1024 bytes starting at sector 3 from both root and aux.
        let mut sec_buf = [0u8; 16];
        sec_buf[8..12].copy_from_slice(&3u32.to_le_bytes());
        mem.write(sec, &sec_buf);
        write_req(&*mem, req, sec, data, 1024, DATA_FLAGS_READ, ret);

        for (which, disk) in [(DEVID_ROOT, &root), (DEVID_AUX, &aux)] {
            mem.write(ret, &[0xee]);
            bdif.write(which as u64 + REG_CMD, req, 8);
            let mut status = [0u8; 1];
            mem.read(ret, &mut status);
            assert_eq!(status[0], 0);

            let mut got = vec![0u8; 1024];
            let mut want = vec![0u8; 1024];
            mem.read(data, &mut got);
            assert!(disk.read(3 * 512, &mut want));
            assert_eq!(got, want);
        }

        // Write 512 bytes to aux sector 5 and verify on the backing BlockDevice.
        sec_buf[8..12].copy_from_slice(&5u32.to_le_bytes());
        mem.write(sec, &sec_buf);
        let pattern: Vec<u8> = (0..512).map(|i| (i ^ 0x5a) as u8).collect();
        mem.write(data, &pattern);
        write_req(&*mem, req, sec, data, 512, DATA_FLAGS_WRITE, ret);
        mem.write(ret, &[0xee]);
        bdif.write(DEVID_AUX as u64 + REG_CMD, req, 8);
        let mut status = [0u8; 1];
        mem.read(ret, &mut status);
        assert_eq!(status[0], 0);
        let mut on_disk = vec![0u8; 512];
        assert!(aux.read(5 * 512, &mut on_disk));
        assert_eq!(on_disk, pattern);

        // Reject data buffer outside guest RAM.
        write_req(&*mem, req, sec, base + 0x20000 - 256, 1024, DATA_FLAGS_READ, ret);
        mem.write(ret, &[0xee]);
        bdif.write(DEVID_ROOT as u64 + REG_CMD, req, 8);
        mem.read(ret, &mut status);
        assert_eq!(status[0], 1);
    }

    #[test]
    fn zero_copy_host_ptr_read_and_write() {
        use std::cell::UnsafeCell;

        struct DirectRam {
            base: u64,
            data: UnsafeCell<Vec<u8>>,
        }
        // SAFETY: single-threaded test; accesses are non-overlapping.
        unsafe impl Sync for DirectRam {}

        impl GuestMem for DirectRam {
            fn read(&self, pa: u64, buf: &mut [u8]) -> bool {
                let Some(off) = pa.checked_sub(self.base) else { return false };
                let off = off as usize;
                let data = unsafe { &*self.data.get() };
                if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                    return false;
                }
                buf.copy_from_slice(&data[off..off + buf.len()]);
                true
            }
            fn write(&self, pa: u64, buf: &[u8]) -> bool {
                let Some(off) = pa.checked_sub(self.base) else { return false };
                let off = off as usize;
                let data = unsafe { &mut *self.data.get() };
                if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                    return false;
                }
                data[off..off + buf.len()].copy_from_slice(buf);
                true
            }
            fn host_ptr(&self, pa: u64, len: u64) -> Option<*mut u8> {
                let off = pa.checked_sub(self.base)? as usize;
                let data = unsafe { &mut *self.data.get() };
                if off.checked_add(len as usize).is_none_or(|end| end > data.len()) {
                    return None;
                }
                Some(unsafe { data.as_mut_ptr().add(off) })
            }
        }

        let base = 0x7000_0000u64;
        let mem = Arc::new(DirectRam {
            base,
            data: UnsafeCell::new(vec![0u8; 0x10000]),
        });
        let root = MemDisk::seeded(32 * 1024, 9);
        let bdif = Bdif::new(mem.clone(), Some(root.clone()), None);

        let req = base + 0x1000;
        let sec = base + 0x2000;
        let data = base + 0x3000;
        let ret = base + 0x4000;
        let mut sec_buf = [0u8; 16];
        sec_buf[8..12].copy_from_slice(&2u32.to_le_bytes());
        mem.write(sec, &sec_buf);
        write_req(&*mem, req, sec, data, 2048, DATA_FLAGS_READ, ret);
        mem.write(ret, &[0xee]);
        bdif.write(REG_CMD, req, 8);

        let mut status = [0u8; 1];
        mem.read(ret, &mut status);
        assert_eq!(status[0], 0);
        let mut got = vec![0u8; 2048];
        let mut want = vec![0u8; 2048];
        mem.read(data, &mut got);
        assert!(root.read(2 * 512, &mut want));
        assert_eq!(got, want);
    }
}

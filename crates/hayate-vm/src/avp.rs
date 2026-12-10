//! Small vmapple devices Henge adds in its board file (devices/vmapple.c): pvpanic, the RTC
//! selector / AppleVirtualPlatformRTC window, and macOS 27's avp-ctrr and avp-sealed-registers.

use hayate_board::Mmio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// pvpanic: reads give the events supported (panicked, crash loaded); a write reports one.
pub struct PvPanic {
    pub events: AtomicU64,
}

impl Mmio for PvPanic {
    fn read(&self, _off: u64, _size: u8) -> u64 {
        3
    }
    fn write(&self, _off: u64, value: u64, _size: u8) {
        self.events.store(value, Ordering::Release);
        eprintln!("hayate-vm: guest reported a panic (pvpanic event {value:#x})");
    }
    fn name(&self) -> &str {
        "pvpanic"
    }
}

/// iBootStage2 reads +0x40 and uses its PL031 driver if it is 0xf001. The kernel's
/// AppleVirtualPlatformRTC: +0 a 64-bit microsecond counter (Unix time), +0x08..0x38 storage.
pub struct RtcSelect {
    regs: Mutex<[u64; 8]>,
}

impl RtcSelect {
    pub fn new() -> Self {
        RtcSelect { regs: Mutex::new([0; 8]) }
    }
}

impl Mmio for RtcSelect {
    fn read(&self, off: u64, size: u8) -> u64 {
        if off == 0x40 {
            return 0xf001;
        }
        if off == 0 || off == 4 {
            let us = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
            return if off == 4 {
                us >> 32
            } else if size == 4 {
                us & 0xffff_ffff
            } else {
                us
            };
        }
        if off < 0x40 && off & 7 == 0 {
            return self.regs.lock().unwrap()[(off / 8) as usize];
        }
        0
    }
    fn write(&self, off: u64, value: u64, _size: u8) {
        if off != 0 && off < 0x40 && off & 7 == 0 {
            self.regs.lock().unwrap()[(off / 8) as usize] = value;
        }
    }
    fn name(&self) -> &str {
        "rtc-select"
    }
}

/// Plain registers that keep what is written (avp-ctrr, avp-sealed-registers).
pub struct AvpRegs {
    name: &'static str,
    regs: Mutex<Vec<u8>>,
}

impl AvpRegs {
    pub fn new(name: &'static str) -> Self {
        AvpRegs { name, regs: Mutex::new(vec![0; 0x10000]) }
    }

    fn put(&self, off: usize, v: u64, size: usize) {
        self.regs.lock().unwrap()[off..off + size].copy_from_slice(&v.to_le_bytes()[..size]);
    }

    /// avp-ctrr with the information block iBEC checks (see Henge's vmapple.c).
    pub fn ctrr(ram_pa: u64, ram_size: u64) -> Self {
        let r = AvpRegs::new("avp-ctrr");
        r.put(0x00, 0x6374_7272, 4);
        r.put(0x04, 1, 4);
        r.put(0x0c, 14, 4);
        r.put(0x10, 14, 4);
        r.put(0x20, ram_pa, 8);
        r.put(0x28, ram_pa + ram_size, 8);
        r.put(0x50, 7, 8);
        r.put(0x70, 7, 8);
        r
    }
}

impl Mmio for AvpRegs {
    fn read(&self, off: u64, size: u8) -> u64 {
        let r = self.regs.lock().unwrap();
        let (off, size) = (off as usize, size as usize);
        if off + size > r.len() {
            return 0;
        }
        let mut b = [0u8; 8];
        b[..size].copy_from_slice(&r[off..off + size]);
        u64::from_le_bytes(b)
    }
    fn write(&self, off: u64, value: u64, size: u8) {
        let (off, size) = (off as usize, size as usize);
        let mut r = self.regs.lock().unwrap();
        if off + size <= r.len() {
            r[off..off + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
    }
    fn name(&self) -> &str {
        self.name
    }
}

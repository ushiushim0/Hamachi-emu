//! ARM PrimeCell PL031 real-time clock, ported from Henge's `devices/pl031.c`.
//!
//! Reports seconds since the Unix epoch (host wall clock plus a guest-writable offset) and
//! supports the single match/alarm interrupt.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Irq, Mmio};

/// MMIO window size (4 KB).
pub const PL031_SIZE: u64 = 0x1000;

const PL031_ID: [u8; 8] = [0x31, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

#[derive(Default)]
struct Pl031State {
    offset: i64,
    mr: u32,
    imsc: u32,
    ris: u32,
}

type ClockFn = Box<dyn Fn() -> i64 + Send + Sync>;

fn host_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// PL031 real-time clock device.
pub struct Pl031 {
    irq: Arc<dyn Irq>,
    clock: ClockFn,
    state: Mutex<Pl031State>,
}

impl Pl031 {
    /// Creates a PL031 backed by host `SystemTime::now()`.
    pub fn new(irq: Arc<dyn Irq>) -> Arc<Self> {
        Self::with_clock(irq, Box::new(host_unix_secs))
    }

    /// Creates a PL031 with a custom wall-clock source returning Unix seconds (useful for tests).
    pub fn with_clock(irq: Arc<dyn Irq>, clock: ClockFn) -> Arc<Self> {
        Arc::new(Self {
            irq,
            clock,
            state: Mutex::new(Pl031State::default()),
        })
    }

    #[inline]
    fn now_secs(&self, s: &Pl031State) -> u32 {
        (self.clock)().wrapping_add(s.offset) as u32
    }

    fn check_alarm(&self, s: &mut Pl031State) {
        if s.mr != 0 && self.now_secs(s) >= s.mr && (s.ris & 1) == 0 {
            s.ris |= 1;
            self.irq.set((s.ris & s.imsc) != 0);
        }
    }

    /// Checks whether the match register time has been reached and raises the alarm interrupt.
    pub fn tick(&self) {
        let mut s = self.state.lock().unwrap();
        self.check_alarm(&mut s);
    }
}

impl Mmio for Pl031 {
    fn read(&self, off: u64, _size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        match off {
            0x00 => self.now_secs(&s) as u64, // DR
            0x04 => s.mr as u64,              // MR
            0x08 => self.now_secs(&s) as u64, // LR reads back current value
            0x0c => 1,                        // CR: always enabled
            0x10 => s.imsc as u64,            // IMSC
            0x14 => s.ris as u64,             // RIS
            0x18 => (s.ris & s.imsc) as u64,  // MIS
            0xfe0..0x1000 => PL031_ID[((off - 0xfe0) >> 2) as usize] as u64,
            _ => 0,
        }
    }

    fn write(&self, off: u64, value: u64, _size: u8) {
        let mut s = self.state.lock().unwrap();
        match off {
            0x04 => {
                // MR
                s.mr = value as u32;
                self.check_alarm(&mut s);
            }
            0x08 => {
                // LR
                let host = (self.clock)();
                s.offset = (value as u32 as i64).wrapping_sub(host);
            }
            0x10 => s.imsc = (value as u32) & 1, // IMSC
            0x1c => s.ris &= !((value as u32) & 1), // ICR
            _ => {}
        }
        self.irq.set((s.ris & s.imsc) != 0);
    }

    fn name(&self) -> &str {
        "pl031"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::Gic;
    use std::sync::atomic::{AtomicI64, Ordering};

    #[test]
    fn reads_host_time_and_ids() {
        let gic = Gic::new(1);
        let rtc = Pl031::new(gic.line(34));

        let host = host_unix_secs();
        let guest = rtc.read(0x00, 4) as i64;
        assert!((guest - host).abs() <= 2, "RTC {guest} should be within 2s of host {host}");
        assert_eq!(rtc.read(0x0c, 4), 1, "CR always enabled");
        for (i, &want) in PL031_ID.iter().enumerate() {
            assert_eq!(rtc.read(0xfe0 + (i as u64) * 4, 4), want as u64);
        }
    }

    #[test]
    fn load_register_and_alarm_interrupt() {
        let gic = Gic::new(1);
        let now = Arc::new(AtomicI64::new(1_700_000_000));
        let clk = Arc::clone(&now);
        let rtc = Pl031::with_clock(gic.line(34), Box::new(move || clk.load(Ordering::SeqCst)));

        assert_eq!(rtc.read(0x00, 4), 1_700_000_000);
        // Set guest clock to 1_000_000 via LR.
        rtc.write(0x08, 1_000_000, 4);
        assert_eq!(rtc.read(0x00, 4), 1_000_000);
        assert_eq!(rtc.read(0x08, 4), 1_000_000);

        // Enable alarm interrupt and schedule MR 5 seconds in the future.
        rtc.write(0x10, 1, 4);
        rtc.write(0x04, 1_000_005, 4);
        assert!(!gic.spi_level(34));

        // Advance host clock by 4s -> not due yet.
        now.fetch_add(4, Ordering::SeqCst);
        rtc.tick();
        assert!(!gic.spi_level(34));

        // Advance 1 more second -> alarm fires on SPI 34 (IRQ 2).
        now.fetch_add(1, Ordering::SeqCst);
        rtc.tick();
        assert!(gic.spi_level(34));
        assert_eq!(rtc.read(0x14, 4), 1);
        assert_eq!(rtc.read(0x18, 4), 1);

        // Clear via ICR -> line drops.
        rtc.write(0x1c, 1, 4);
        assert!(!gic.spi_level(34));
        assert_eq!(rtc.read(0x14, 4), 0);
    }
}

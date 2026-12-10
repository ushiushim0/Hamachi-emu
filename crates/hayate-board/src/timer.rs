//! ARM generic timer per vCPU, ported from Henge's `devices/timer.c` and `core/sysreg.c`.
//!
//! - Frequency: 24 MHz (`CNTFRQ = 24_000_000`), matching Apple Silicon / Henge.
//! - Virtual timer PPI: 27 (`PPI_VTIMER`).
//! - Physical timer PPI: 30 (`PPI_PTIMER`).
//! - `CNTPCT` tracks the host monotonic clock scaled to 24 MHz; `CNTVCT` subtracts `cntvoff`
//!   (captured at creation/reset, as Henge's `hv_vmapple_reset_cpu` does so macOS sees uptime
//!   starting near zero).

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::gic::{Gic, MAX_CPUS};
use crate::sysreg;

/// Guest generic timer frequency: 24 MHz (Apple Silicon / Henge `CNTFRQ`).
pub const CNTFRQ: u64 = 24_000_000;

/// Virtual timer PPI (matches Henge's `HV_PPI_VTIMER`).
pub const PPI_VTIMER: u32 = 27;

/// Physical timer PPI (matches Henge's `HV_PPI_PTIMER`).
pub const PPI_PTIMER: u32 = 30;

// Timer system register encodings packed as op0:op1:CRn:CRm:op2 (Henge's R() macro).
pub const CNTFRQ_EL0: u32 = sysreg(3, 3, 14, 0, 0);
pub const CNTPCT_EL0: u32 = sysreg(3, 3, 14, 0, 1);
pub const CNTVCT_EL0: u32 = sysreg(3, 3, 14, 0, 2);
pub const CNTPCTSS_EL0: u32 = sysreg(3, 3, 14, 0, 5);
pub const CNTVCTSS_EL0: u32 = sysreg(3, 3, 14, 0, 6);
pub const CNTP_TVAL_EL0: u32 = sysreg(3, 3, 14, 2, 0);
pub const CNTP_CTL_EL0: u32 = sysreg(3, 3, 14, 2, 1);
pub const CNTP_CVAL_EL0: u32 = sysreg(3, 3, 14, 2, 2);
pub const CNTV_TVAL_EL0: u32 = sysreg(3, 3, 14, 3, 0);
pub const CNTV_CTL_EL0: u32 = sysreg(3, 3, 14, 3, 1);
pub const CNTV_CVAL_EL0: u32 = sysreg(3, 3, 14, 3, 2);

/// The host's generic counter as the guest's clock, used when 24 MHz is exactly `mul / 65536` of
/// its frequency (19.2 MHz hosts: 81920; 24 MHz: 65536): guest ticks `(CNTVCT - base) * mul >> 16`.
/// Translated code reads the guest's CNTVCT from it without leaving (hayate_cpu `Cpu.cnt_*`), so
/// [`host_now_ns`] runs on it too: the timer device and those reads must agree to the tick.
/// `HAYATE_NO_HWCLOCK=1` turns it off (the clock is then `Instant`, and every read exits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counter {
    pub base: u64,
    pub mul: u64,
}

/// The [`Counter`] clock, if this host has one (fixed for the process).
pub fn counter() -> Option<Counter> {
    static C: OnceLock<Option<Counter>> = OnceLock::new();
    *C.get_or_init(|| {
        #[cfg(target_arch = "aarch64")]
        {
            if std::env::var_os("HAYATE_NO_HWCLOCK").is_some() {
                return None;
            }
            let frq: u64;
            unsafe { std::arch::asm!("mrs {}, cntfrq_el0", out(reg) frq) };
            let num = CNTFRQ as u128 * 65536;
            if frq == 0 || num % frq as u128 != 0 || num / frq as u128 > 1 << 20 {
                return None;
            }
            return Some(Counter { base: host_counter(), mul: (num / frq as u128) as u64 });
        }
        #[allow(unreachable_code)]
        None
    })
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn host_counter() -> u64 {
    let v: u64;
    unsafe { std::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v) };
    v
}

/// Returns monotonic host time in nanoseconds since an arbitrary process-wide epoch. On the
/// [`Counter`] clock it is the ceiling of the current tick's time, so `ns_to_ticks` of it gives
/// back exactly the tick translated code reads.
pub fn host_now_ns() -> u64 {
    #[cfg(target_arch = "aarch64")]
    if let Some(c) = counter() {
        let t = ((host_counter().wrapping_sub(c.base) as u128 * c.mul as u128) >> 16) as u64;
        return ticks_to_ns_ceil(t);
    }
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let origin = EPOCH.get_or_init(Instant::now);
    origin.elapsed().as_nanos() as u64
}

/// Returns current host time directly in 24 MHz guest counter ticks, avoiding the
/// ticks -> ns -> ticks 128-bit division round-trip on the hardware counter fast path.
#[inline]
pub fn host_now_ticks() -> u64 {
    #[cfg(target_arch = "aarch64")]
    if let Some(c) = counter() {
        return ((host_counter().wrapping_sub(c.base) as u128 * c.mul as u128) >> 16) as u64;
    }
    ns_to_ticks(host_now_ns())
}

/// Converts host nanoseconds to 24 MHz counter ticks (floor: `ns * 3 / 125`).
#[inline]
pub const fn ns_to_ticks(ns: u64) -> u64 {
    ((ns as u128) * 3 / 125) as u64
}

/// Converts 24 MHz counter ticks to host nanoseconds (ceiling: `ceil(ticks * 125 / 3)`),
/// saturating at `u64::MAX` so far-future CVAL values (e.g. `u64::MAX`) never wrap to the past.
#[inline]
pub const fn ticks_to_ns_ceil(ticks: u64) -> u64 {
    let ns = ((ticks as u128) * 125 + 2) / 3;
    if ns > u64::MAX as u128 {
        u64::MAX
    } else {
        ns as u64
    }
}

#[inline]
fn timer_ctl(ctl: u64, cval: u64, now_ticks: u64) -> u64 {
    let mut ctl = ctl & 3;
    if (ctl & 1) != 0 && now_ticks >= cval {
        ctl |= 4; // ISTATUS
    }
    ctl
}

#[derive(Clone, Copy, Default)]
struct CpuTimer {
    cntvoff: u64,
    cntv_ctl: u64,
    cntv_cval: u64,
    cntp_ctl: u64,
    cntp_cval: u64,
}

impl CpuTimer {
    fn one_state(ctl: u64, cval: u64, now_ticks: u64, offset: u64) -> (bool, Option<u64>) {
        let enabled = (ctl & 1) != 0 && (ctl & 2) == 0;
        let fired = enabled && now_ticks.wrapping_sub(offset) >= cval;
        let deadline_ns = if enabled && !fired {
            match cval.checked_add(offset) {
                Some(host_ticks) => Some(ticks_to_ns_ceil(host_ticks)),
                None => Some(u64::MAX),
            }
        } else {
            None
        };
        (fired, deadline_ns)
    }

    fn eval(&self, now_ns: u64) -> (bool, bool, Option<u64>) {
        let now_ticks = ns_to_ticks(now_ns);
        let (v_fired, v_dl) = Self::one_state(self.cntv_ctl, self.cntv_cval, now_ticks, self.cntvoff);
        let (p_fired, p_dl) = Self::one_state(self.cntp_ctl, self.cntp_cval, now_ticks, 0);
        let next = match (v_dl, p_dl) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        (v_fired, p_fired, next)
    }
}

/// Per-vCPU ARM generic timers wired to a [`Gic`].
pub struct Timers {
    ncpus: usize,
    gic: Arc<Gic>,
    cpus: [Mutex<CpuTimer>; MAX_CPUS],
}

impl Timers {
    /// Creates timers for `ncpus` vCPUs, setting `CNTVOFF` to the current host counter so the
    /// guest's virtual counter starts near zero (matching Henge's `hv_vmapple_reset_cpu`).
    pub fn new(ncpus: usize, gic: Arc<Gic>) -> Self {
        Self::new_at(ncpus, gic, host_now_ns())
    }

    /// Creates timers with `CNTVOFF` initialized from `start_ns` (useful for deterministic tests).
    pub fn new_at(ncpus: usize, gic: Arc<Gic>, start_ns: u64) -> Self {
        let ncpus = ncpus.clamp(1, MAX_CPUS);
        let cntvoff = ns_to_ticks(start_ns);
        Self {
            ncpus,
            gic,
            cpus: std::array::from_fn(|_| {
                Mutex::new(CpuTimer {
                    cntvoff,
                    ..CpuTimer::default()
                })
            }),
        }
    }

    /// Resets all vCPU timers and sets `CNTVOFF` to the current host counter.
    pub fn reset(&self) {
        self.reset_at(host_now_ns());
    }

    /// Resets all vCPU timers with `CNTVOFF` taken from `now_ns`, deasserting timer PPIs.
    pub fn reset_at(&self, now_ns: u64) {
        let cntvoff = ns_to_ticks(now_ns);
        for c in 0..self.ncpus {
            *self.cpus[c].lock().unwrap() = CpuTimer {
                cntvoff,
                ..CpuTimer::default()
            };
            self.gic.set_ppi(c, PPI_VTIMER, false);
            self.gic.set_ppi(c, PPI_PTIMER, false);
        }
    }

    /// Sets `CNTVOFF` (in 24 MHz ticks) for `cpu`.
    pub fn set_cntvoff(&self, cpu: usize, offset_ticks: u64) {
        if cpu < self.ncpus {
            self.cpus[cpu].lock().unwrap().cntvoff = offset_ticks;
        }
    }

    /// Reads `CNTVOFF` (in 24 MHz ticks) for `cpu`.
    pub fn cntvoff(&self, cpu: usize) -> u64 {
        if cpu < self.ncpus {
            self.cpus[cpu].lock().unwrap().cntvoff
        } else {
            0
        }
    }

    /// Returns the guest counter frequency (`24_000_000` Hz).
    pub const fn cntfrq(&self) -> u64 {
        CNTFRQ
    }

    /// Returns `CNTPCT_EL0` at `now_ns`.
    pub fn cntpct_at(&self, now_ns: u64) -> u64 {
        ns_to_ticks(now_ns)
    }

    /// Returns `CNTVCT_EL0` for `cpu` at `now_ns`.
    pub fn cntvct_at(&self, cpu: usize, now_ns: u64) -> u64 {
        if cpu >= self.ncpus {
            return 0;
        }
        ns_to_ticks(now_ns).wrapping_sub(self.cpus[cpu].lock().unwrap().cntvoff)
    }

    /// Evaluates both virtual and physical timers for `cpu` at `now_ns` (host nanoseconds),
    /// drives PPI 27 and PPI 30 on the GIC, and returns the next expiry deadline in host
    /// nanoseconds (or `None` if neither timer has a pending future expiry).
    pub fn update(&self, cpu: usize, now_ns: u64) -> Option<u64> {
        if cpu >= self.ncpus {
            return None;
        }
        let (v_fired, p_fired, next) = self.cpus[cpu].lock().unwrap().eval(now_ns);
        self.gic.set_ppi(cpu, PPI_VTIMER, v_fired);
        self.gic.set_ppi(cpu, PPI_PTIMER, p_fired);
        next
    }

    /// Returns the earliest future expiry deadline (in host nanoseconds) for `cpu`'s timers
    /// relative to `host_now_ns()`, or `None` if disabled/masked/already firing.
    pub fn deadline(&self, cpu: usize) -> Option<u64> {
        self.deadline_at(cpu, host_now_ns())
    }

    /// Deterministic variant of [`Self::deadline`] evaluated at `now_ns`.
    pub fn deadline_at(&self, cpu: usize, now_ns: u64) -> Option<u64> {
        if cpu >= self.ncpus {
            return None;
        }
        self.cpus[cpu].lock().unwrap().eval(now_ns).2
    }

    /// Reads a generic timer system register for `cpu` using [`host_now_ticks()`].
    /// Returns `None` if `sysreg` is not a generic timer register or `cpu` is out of range.
    pub fn sysreg_read(&self, cpu: usize, sysreg: u32) -> Option<u64> {
        self.sysreg_read_ticks(cpu, sysreg, host_now_ticks())
    }

    /// Deterministic variant of [`Self::sysreg_read`] evaluated at `now_ns`.
    pub fn sysreg_read_at(&self, cpu: usize, sysreg: u32, now_ns: u64) -> Option<u64> {
        self.sysreg_read_ticks(cpu, sysreg, ns_to_ticks(now_ns))
    }

    fn sysreg_read_ticks(&self, cpu: usize, sysreg: u32, now: u64) -> Option<u64> {
        if cpu >= self.ncpus {
            return None;
        }
        let t = self.cpus[cpu].lock().unwrap();
        let val = match sysreg {
            CNTFRQ_EL0 => CNTFRQ,
            CNTPCT_EL0 | CNTPCTSS_EL0 => now,
            CNTVCT_EL0 | CNTVCTSS_EL0 => now.wrapping_sub(t.cntvoff),
            CNTP_TVAL_EL0 => (t.cntp_cval.wrapping_sub(now) as u32) as u64,
            CNTP_CTL_EL0 => timer_ctl(t.cntp_ctl, t.cntp_cval, now),
            CNTP_CVAL_EL0 => t.cntp_cval,
            CNTV_TVAL_EL0 => (t.cntv_cval.wrapping_sub(now.wrapping_sub(t.cntvoff)) as u32) as u64,
            CNTV_CTL_EL0 => timer_ctl(t.cntv_ctl, t.cntv_cval, now.wrapping_sub(t.cntvoff)),
            CNTV_CVAL_EL0 => t.cntv_cval,
            _ => return None,
        };
        Some(val)
    }

    /// Writes a generic timer system register for `cpu` using [`host_now_ticks()`], and updates
    /// the GIC PPI lines immediately (matching Henge `core/sysreg.c`: masking or disarming a
    /// timer drops its line before EOI).
    /// Returns `false` if `sysreg` is not a writable generic timer register or `cpu` is out of range.
    pub fn sysreg_write(&self, cpu: usize, sysreg: u32, value: u64) -> bool {
        self.sysreg_write_ticks(cpu, sysreg, value, host_now_ticks())
    }

    /// Deterministic variant of [`Self::sysreg_write`] evaluated at `now_ns`.
    pub fn sysreg_write_at(&self, cpu: usize, sysreg: u32, value: u64, now_ns: u64) -> bool {
        self.sysreg_write_ticks(cpu, sysreg, value, ns_to_ticks(now_ns))
    }

    fn sysreg_write_ticks(&self, cpu: usize, sysreg: u32, value: u64, now: u64) -> bool {
        if cpu >= self.ncpus {
            return false;
        }
        let (v_fired, p_fired) = {
            let mut t = self.cpus[cpu].lock().unwrap();
            match sysreg {
                CNTP_TVAL_EL0 => t.cntp_cval = now.wrapping_add((value as i32 as i64) as u64),
                CNTP_CTL_EL0 => t.cntp_ctl = value & 3,
                CNTP_CVAL_EL0 => t.cntp_cval = value,
                CNTV_TVAL_EL0 => {
                    t.cntv_cval = now
                        .wrapping_sub(t.cntvoff)
                        .wrapping_add((value as i32 as i64) as u64);
                }
                CNTV_CTL_EL0 => t.cntv_ctl = value & 3,
                CNTV_CVAL_EL0 => t.cntv_cval = value,
                _ => return false,
            }
            let (vf, _) = CpuTimer::one_state(t.cntv_ctl, t.cntv_cval, now, t.cntvoff);
            let (pf, _) = CpuTimer::one_state(t.cntp_ctl, t.cntp_cval, now, 0);
            (vf, pf)
        };
        self.gic.set_ppi(cpu, PPI_VTIMER, v_fired);
        self.gic.set_ppi(cpu, PPI_PTIMER, p_fired);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::{ICC_EOIR1_EL1, ICC_IAR1_EL1, ICC_IGRPEN1_EL1, ICC_PMR_EL1};

    fn enable_ppi(gic: &Arc<Gic>, cpu: usize, ppi: u32) {
        let dist = gic.distributor();
        let redist = gic.redistributor();
        dist.write(0x0000, 3, 4);
        let base = (cpu as u64) * 0x20000 + 0x10000;
        redist.write(base + 0x080, 1 << ppi, 4);
        redist.write(base + 0x100, 1 << ppi, 4);
        gic.icc_write(cpu, ICC_PMR_EL1, 0xff);
        gic.icc_write(cpu, ICC_IGRPEN1_EL1, 1);
    }

    #[test]
    fn the_counter_clock_round_trips_to_the_tick() {
        // host_now_ns on the counter clock is ticks_to_ns_ceil(t): the device must see t again.
        for t in (0..2_000_000u64).chain((1u64 << 40)..(1u64 << 40) + 1000) {
            assert_eq!(ns_to_ticks(ticks_to_ns_ceil(t)), t);
        }
        if let Some(c) = counter() {
            eprintln!("counter clock: mul {}", c.mul);
            let mut last = host_now_ns();
            for _ in 0..100_000 {
                let now = host_now_ns();
                assert!(now >= last);
                last = now;
            }
        }
    }

    #[test]
    fn cntfrq_and_cntvoff_behave_like_henge() {
        let gic = Gic::new(2);
        // Start at host t = 10s (10_000_000_000 ns -> 240_000_000 ticks).
        let t0_ns = 10_000_000_000u64;
        let timers = Timers::new_at(2, Arc::clone(&gic), t0_ns);

        assert_eq!(timers.sysreg_read_at(0, CNTFRQ_EL0, t0_ns), Some(24_000_000));
        assert_eq!(timers.sysreg_read_at(0, CNTPCT_EL0, t0_ns), Some(240_000_000));
        assert_eq!(timers.sysreg_read_at(0, CNTPCTSS_EL0, t0_ns), Some(240_000_000));
        // Virtual counter starts at 0 at t0_ns because cntvoff = ns_to_ticks(t0_ns).
        assert_eq!(timers.sysreg_read_at(0, CNTVCT_EL0, t0_ns), Some(0));
        assert_eq!(timers.sysreg_read_at(0, CNTVCTSS_EL0, t0_ns), Some(0));

        // 1 ms later: +24_000 ticks.
        let t1_ns = t0_ns + 1_000_000;
        assert_eq!(timers.sysreg_read_at(0, CNTPCT_EL0, t1_ns), Some(240_024_000));
        assert_eq!(timers.sysreg_read_at(0, CNTVCT_EL0, t1_ns), Some(24_000));

        // Read-only registers reject writes.
        assert!(!timers.sysreg_write_at(0, CNTFRQ_EL0, 1, t1_ns));
        assert!(!timers.sysreg_write_at(0, CNTVCT_EL0, 1, t1_ns));
        assert!(!timers.sysreg_write_at(0, CNTPCT_EL0, 1, t1_ns));
    }

    #[test]
    fn vtimer_deadline_ppi_assertion_and_masking() {
        let gic = Gic::new(1);
        enable_ppi(&gic, 0, PPI_VTIMER);
        let t0_ns = 5_000_000_000u64;
        let timers = Timers::new_at(1, Arc::clone(&gic), t0_ns);

        // Disabled by default: no deadline, no IRQ.
        assert_eq!(timers.deadline_at(0, t0_ns), None);
        assert_eq!(timers.sysreg_read_at(0, CNTV_CTL_EL0, t0_ns), Some(0));

        // Program TVAL = +24_000 ticks (1 ms) and enable (ENABLE=1, IMASK=0).
        assert!(timers.sysreg_write_at(0, CNTV_TVAL_EL0, 24_000, t0_ns));
        assert_eq!(timers.sysreg_read_at(0, CNTV_CVAL_EL0, t0_ns), Some(24_000));
        assert!(timers.sysreg_write_at(0, CNTV_CTL_EL0, 1, t0_ns));

        // Before expiry: ISTATUS=0, deadline is t0 + 1 ms, PPI 27 not asserted.
        assert_eq!(timers.sysreg_read_at(0, CNTV_CTL_EL0, t0_ns), Some(1));
        assert_eq!(timers.deadline_at(0, t0_ns), Some(t0_ns + 1_000_000));
        assert!(!gic.irq_pending(0));

        // Halfway (0.5 ms): TVAL reads 12_000, still not expired.
        let half_ns = t0_ns + 500_000;
        assert_eq!(timers.sysreg_read_at(0, CNTV_TVAL_EL0, half_ns), Some(12_000));
        assert_eq!(timers.update(0, half_ns), Some(t0_ns + 1_000_000));
        assert!(!gic.irq_pending(0));

        // At exact deadline: update asserts PPI 27, ISTATUS=1, no future deadline.
        let due_ns = t0_ns + 1_000_000;
        assert_eq!(timers.update(0, due_ns), None);
        assert_eq!(timers.sysreg_read_at(0, CNTV_CTL_EL0, due_ns), Some(5)); // ENABLE|ISTATUS
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(PPI_VTIMER as u64));

        // Masking the timer (IMASK=1, CTL=3) drops the PPI immediately before EOI.
        assert!(timers.sysreg_write_at(0, CNTV_CTL_EL0, 3, due_ns));
        assert_eq!(timers.sysreg_read_at(0, CNTV_CTL_EL0, due_ns), Some(7)); // ENABLE|IMASK|ISTATUS
        gic.icc_write(0, ICC_EOIR1_EL1, PPI_VTIMER as u64);
        assert!(!gic.irq_pending(0));
    }

    #[test]
    fn ptimer_and_negative_tval_and_earliest_deadline() {
        let gic = Gic::new(1);
        enable_ppi(&gic, 0, PPI_VTIMER);
        enable_ppi(&gic, 0, PPI_PTIMER);
        let t0_ns = 1_000_000_000u64;
        let timers = Timers::new_at(1, Arc::clone(&gic), t0_ns);

        // VTIMER at +5 ms, PTIMER at +2 ms -> earliest deadline is +2 ms.
        timers.sysreg_write_at(0, CNTV_TVAL_EL0, 5 * 24_000, t0_ns);
        timers.sysreg_write_at(0, CNTV_CTL_EL0, 1, t0_ns);
        timers.sysreg_write_at(0, CNTP_TVAL_EL0, 2 * 24_000, t0_ns);
        timers.sysreg_write_at(0, CNTP_CTL_EL0, 1, t0_ns);
        assert_eq!(timers.deadline_at(0, t0_ns), Some(t0_ns + 2_000_000));

        // At +2 ms, PTIMER fires (PPI 30) and remaining deadline is VTIMER at +5 ms.
        let t2 = t0_ns + 2_000_000;
        assert_eq!(timers.update(0, t2), Some(t0_ns + 5_000_000));
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(PPI_PTIMER as u64));
        // Disable PTIMER and EOI.
        timers.sysreg_write_at(0, CNTP_CTL_EL0, 0, t2);
        gic.icc_write(0, ICC_EOIR1_EL1, PPI_PTIMER as u64);
        assert!(!gic.irq_pending(0));

        // Writing negative TVAL (-100) fires immediately on write.
        timers.sysreg_write_at(0, CNTP_TVAL_EL0, (-100i32 as u32) as u64, t2);
        timers.sysreg_write_at(0, CNTP_CTL_EL0, 1, t2);
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(PPI_PTIMER as u64));
        timers.sysreg_write_at(0, CNTP_CTL_EL0, 0, t2);
        gic.icc_write(0, ICC_EOIR1_EL1, PPI_PTIMER as u64);

        // CVAL = u64::MAX must not wrap deadline to the past.
        timers.sysreg_write_at(0, CNTV_CVAL_EL0, u64::MAX, t2);
        assert_eq!(timers.deadline_at(0, t2), Some(u64::MAX));
    }
}

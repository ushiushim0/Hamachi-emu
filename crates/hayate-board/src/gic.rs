//! GICv3 interrupt controller (single security state, DS=1, no LPIs/ITS), ported from
//! Henge's `devices/gicv3.c` and the vmapple MSI frame in `devices/vmapple.c`.
//!
//! Provides:
//! - Distributor (`Gic::distributor`), 64 KB MMIO window (`0x1000_0000` on vmapple)
//! - Per-CPU redistributors (`Gic::redistributor`), 128 KB stride per CPU (`0x1001_0000`)
//! - GICv2m-style MSI frame (`Gic::msi_frame`), 64 KB MMIO window (`0x1fff_0000`)
//! - CPU interface methods (`icc_read`, `icc_write`, `irq_pending`, `fiq_pending`)
//! - Device interrupt lines (`Gic::line(intid) -> Arc<dyn Irq>`) and wake/kick hooks (`Gic::set_kick`)

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::{sysreg, Irq, Mmio};

/// Maximum supported vCPUs (matches Henge's `HV_MAX_CPUS`).
pub const MAX_CPUS: usize = 8;

/// Total INTIDs: 0..16 SGIs, 16..32 PPIs, 32..288 SPIs (256 SPIs on vmapple).
pub const NUM_IRQS: usize = 256 + 32;

/// Spurious interrupt ID returned by IAR/HPPIR when no interrupt is pending.
pub const SPURIOUS: u32 = 1023;

/// Running priority when no interrupt is active (ICC_RPR_EL1 reports 0xff).
const IDLE_PRIORITY: u16 = 0x100;

/// MMIO window sizes matching Henge's `gicv3.c` and `vmapple.c`.
pub const DIST_SIZE: u64 = 0x10000;
pub const REDIST_SIZE: u64 = 0x400000;
pub const MSI_SIZE: u64 = 0x10000;

/// Default vmapple MSI frame base INTID and count (`VMAPPLE_MSI_BASE`, `VMAPPLE_MSI_COUNT`).
pub const MSI_BASE: u32 = 96;
pub const MSI_COUNT: u32 = 64;

const GICD_CTLR_EN_GRP0: u32 = 1;
const GICD_CTLR_EN_GRP1: u32 = 2;
const GICD_CTLR_ARE: u32 = 1 << 4;
const GICD_CTLR_DS: u32 = 1 << 6;

// ICC_*_EL1 system register encodings packed as op0:op1:CRn:CRm:op2 (Henge's R() macro).
pub const ICC_PMR_EL1: u32 = sysreg(3, 0, 4, 6, 0);
pub const ICC_IAR0_EL1: u32 = sysreg(3, 0, 12, 8, 0);
pub const ICC_EOIR0_EL1: u32 = sysreg(3, 0, 12, 8, 1);
pub const ICC_HPPIR0_EL1: u32 = sysreg(3, 0, 12, 8, 2);
pub const ICC_BPR0_EL1: u32 = sysreg(3, 0, 12, 8, 3);
pub const ICC_AP0R0_EL1: u32 = sysreg(3, 0, 12, 8, 4);
pub const ICC_AP1R0_EL1: u32 = sysreg(3, 0, 12, 9, 0);
pub const ICC_DIR_EL1: u32 = sysreg(3, 0, 12, 11, 1);
pub const ICC_RPR_EL1: u32 = sysreg(3, 0, 12, 11, 3);
pub const ICC_SGI1R_EL1: u32 = sysreg(3, 0, 12, 11, 5);
pub const ICC_ASGI1R_EL1: u32 = sysreg(3, 0, 12, 11, 6);
pub const ICC_SGI0R_EL1: u32 = sysreg(3, 0, 12, 11, 7);
pub const ICC_IAR1_EL1: u32 = sysreg(3, 0, 12, 12, 0);
pub const ICC_EOIR1_EL1: u32 = sysreg(3, 0, 12, 12, 1);
pub const ICC_HPPIR1_EL1: u32 = sysreg(3, 0, 12, 12, 2);
pub const ICC_BPR1_EL1: u32 = sysreg(3, 0, 12, 12, 3);
pub const ICC_CTLR_EL1: u32 = sysreg(3, 0, 12, 12, 4);
pub const ICC_SRE_EL1: u32 = sysreg(3, 0, 12, 12, 5);
pub const ICC_IGRPEN0_EL1: u32 = sysreg(3, 0, 12, 12, 6);
pub const ICC_IGRPEN1_EL1: u32 = sysreg(3, 0, 12, 12, 7);

/// Returns true if `reg` falls in the ICC_*_EL1 system register space handled by the GIC
/// (matches `core/sysreg.c`: `ICC_PMR_EL1` or `S3_0_C12_C8..C15_*`).
pub const fn is_icc_sysreg(reg: u32) -> bool {
    reg == ICC_PMR_EL1
        || ((reg >> 14) == 3
            && ((reg >> 11) & 7) == 0
            && ((reg >> 7) & 15) == 12
            && ((reg >> 3) & 15) >= 8)
}

#[derive(Clone, Copy, Default)]
struct Active {
    _intid: u16,
    prio: u8,
    _group: u8,
}

#[derive(Clone, Copy)]
struct GicCpu {
    group: [u8; 32],
    grpmod: [u8; 32],
    enabled: [u8; 32],
    latch: [u8; 32],
    level: [u8; 32],
    active: [u8; 32],
    priority: [u8; 32],
    edge: [u8; 32],
    waker: u32,
    pmr: u64,
    bpr0: u64,
    bpr1: u64,
    icc_ctlr: u64,
    igrpen0: u64,
    igrpen1: u64,
    ap0r: u64,
    ap1r: u64,
    stack: [Active; 32],
    depth: usize,
    irq_line: bool,
    fiq_line: bool,
}

impl Default for GicCpu {
    fn default() -> Self {
        let mut edge = [0u8; 32];
        // SGIs (0..16) are always edge-triggered.
        edge[..16].fill(1);
        Self {
            group: [0; 32],
            grpmod: [0; 32],
            enabled: [0; 32],
            latch: [0; 32],
            level: [0; 32],
            active: [0; 32],
            priority: [0; 32],
            edge,
            // ProcessorSleep (bit 1) and ChildrenAsleep (bit 2) set until the guest wakes it.
            waker: 6,
            pmr: 0,
            bpr0: 0,
            bpr1: 0,
            icc_ctlr: 0,
            igrpen0: 0,
            igrpen1: 0,
            ap0r: 0,
            ap1r: 0,
            stack: [Active::default(); 32],
            depth: 0,
            irq_line: false,
            fiq_line: false,
        }
    }
}

struct GicState {
    ncpus: usize,
    mpidr: [u64; MAX_CPUS],
    ctlr: u32,
    group: [u8; NUM_IRQS],
    grpmod: [u8; NUM_IRQS],
    enabled: [u8; NUM_IRQS],
    latch: [u8; NUM_IRQS],
    level: [u8; NUM_IRQS],
    active: [u8; NUM_IRQS],
    priority: [u8; NUM_IRQS],
    edge: [u8; NUM_IRQS],
    route: [u64; NUM_IRQS],
    spi_on: [u64; NUM_IRQS.div_ceil(64)],
    cpu: [GicCpu; MAX_CPUS],
}

impl GicState {
    fn new(ncpus: usize) -> Self {
        let ncpus = ncpus.clamp(1, MAX_CPUS);
        let mut mpidr = [0u64; MAX_CPUS];
        for (i, slot) in mpidr.iter_mut().enumerate() {
            // Aff0 = i, bit 31 RES1 (matches vmapple.c).
            *slot = 0x8000_0000 | (i as u64);
        }
        Self {
            ncpus,
            mpidr,
            ctlr: 0,
            group: [0; NUM_IRQS],
            grpmod: [0; NUM_IRQS],
            enabled: [0; NUM_IRQS],
            latch: [0; NUM_IRQS],
            level: [0; NUM_IRQS],
            active: [0; NUM_IRQS],
            priority: [0; NUM_IRQS],
            edge: [0; NUM_IRQS],
            route: [0; NUM_IRQS],
            spi_on: [0; NUM_IRQS.div_ceil(64)],
            cpu: [GicCpu::default(); MAX_CPUS],
        }
    }

    #[inline]
    fn get_group(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].group[i] } else { self.group[i] }
    }
    #[inline]
    fn set_group(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].group[i] = v; } else { self.group[i] = v; }
    }
    #[inline]
    fn get_grpmod(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].grpmod[i] } else { self.grpmod[i] }
    }
    #[inline]
    fn set_grpmod(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].grpmod[i] = v; } else { self.grpmod[i] = v; }
    }
    #[inline]
    fn get_enabled(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].enabled[i] } else { self.enabled[i] }
    }
    #[inline]
    fn set_enabled(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].enabled[i] = v; } else { self.enabled[i] = v; }
    }
    #[inline]
    fn get_latch(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].latch[i] } else { self.latch[i] }
    }
    #[inline]
    fn set_latch(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].latch[i] = v; } else { self.latch[i] = v; }
    }
    #[inline]
    fn get_level(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].level[i] } else { self.level[i] }
    }
    #[inline]
    fn get_active(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].active[i] } else { self.active[i] }
    }
    #[inline]
    fn set_active(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].active[i] = v; } else { self.active[i] = v; }
    }
    #[inline]
    fn get_priority(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].priority[i] } else { self.priority[i] }
    }
    #[inline]
    fn set_priority(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].priority[i] = v; } else { self.priority[i] = v; }
    }
    #[inline]
    fn get_edge(&self, c: usize, i: usize) -> u8 {
        if i < 32 { self.cpu[c].edge[i] } else { self.edge[i] }
    }
    #[inline]
    fn set_edge(&mut self, c: usize, i: usize, v: u8) {
        if i < 32 { self.cpu[c].edge[i] = v; } else { self.edge[i] = v; }
    }

    #[inline]
    fn pending(&self, c: usize, i: usize) -> bool {
        self.get_latch(c, i) != 0 || (self.get_edge(c, i) == 0 && self.get_level(c, i) != 0)
    }

    #[inline]
    fn group_enabled(&self, c: usize, grp: u8) -> bool {
        if grp != 0 {
            (self.ctlr & GICD_CTLR_EN_GRP1) != 0 && (self.cpu[c].igrpen1 & 1) != 0
        } else {
            (self.ctlr & GICD_CTLR_EN_GRP0) != 0 && (self.cpu[c].igrpen0 & 1) != 0
        }
    }

    #[inline]
    fn running_priority(&self, c: usize) -> u16 {
        let d = self.cpu[c].depth;
        if d > 0 {
            self.cpu[c].stack[d - 1].prio as u16
        } else {
            IDLE_PRIORITY
        }
    }

    /// Which CPU an SPI goes to: IROUTER's Aff0 (single cluster), or CPU 0 for IRM ("any").
    #[inline]
    fn target_of(&self, i: usize) -> usize {
        let r = self.route[i];
        if ((r >> 31) & 1) != 0 {
            return 0;
        }
        let c = (r & 0xff) as usize;
        if c < self.ncpus { c } else { 0 }
    }

    /// CPU `c`'s highest-priority pending interrupt; with `masked`, only one PMR and running
    /// priority allow through.
    fn hppi(&self, c: usize, masked: bool) -> u32 {
        let mut best = SPURIOUS;
        let mut best_prio: u16 = 0x100;

        for i in 0..32 {
            if self.cpu[c].enabled[i] == 0 || self.cpu[c].active[i] != 0 || !self.pending(c, i) {
                continue;
            }
            if !self.group_enabled(c, self.cpu[c].group[i]) {
                continue;
            }
            let prio = self.cpu[c].priority[i] as u16;
            if prio < best_prio {
                best = i as u32;
                best_prio = prio;
            }
        }

        for (w, &word) in self.spi_on.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let i = w * 64 + bit;
                if !(32..NUM_IRQS).contains(&i) {
                    continue;
                }
                if self.enabled[i] == 0 || self.active[i] != 0 || !self.pending(c, i) {
                    continue;
                }
                if self.target_of(i) != c {
                    continue;
                }
                if !self.group_enabled(c, self.group[i]) {
                    continue;
                }
                let prio = self.priority[i] as u16;
                if prio < best_prio {
                    best = i as u32;
                    best_prio = prio;
                }
            }
        }

        if best == SPURIOUS {
            return SPURIOUS;
        }
        if masked
            && (best_prio >= (self.cpu[c].pmr & 0xff) as u16
                || best_prio >= self.running_priority(c))
        {
            return SPURIOUS;
        }
        best
    }

    /// Recomputes every CPU's IRQ/FIQ lines, updates the atomic mirrors, and returns a bitmask
    /// of CPUs that newly transitioned an interrupt line from low to high.
    fn update_lines(&mut self, irq_mirror: &[AtomicBool; MAX_CPUS], fiq_mirror: &[AtomicBool; MAX_CPUS]) -> u32 {
        let mut kick_mask = 0u32;
        for c in 0..self.ncpus {
            let i = self.hppi(c, true);
            let irq = i != SPURIOUS && self.get_group(c, i as usize) == 1;
            let fiq = i != SPURIOUS && self.get_group(c, i as usize) == 0;
            let raised = (irq && !self.cpu[c].irq_line) || (fiq && !self.cpu[c].fiq_line);
            self.cpu[c].irq_line = irq;
            self.cpu[c].fiq_line = fiq;
            irq_mirror[c].store(irq, Ordering::Release);
            fiq_mirror[c].store(fiq, Ordering::Release);
            if raised {
                kick_mask |= 1u32 << c;
            }
        }
        kick_mask
    }

    fn acknowledge(
        &mut self,
        c: usize,
        grp: u8,
        irq_mirror: &[AtomicBool; MAX_CPUS],
        fiq_mirror: &[AtomicBool; MAX_CPUS],
    ) -> (u64, u32) {
        let i = self.hppi(c, true);
        if i == SPURIOUS || self.get_group(c, i as usize) != grp {
            return (SPURIOUS as u64, 0);
        }
        let idx = i as usize;
        self.set_active(c, idx, 1);
        self.set_latch(c, idx, 0);
        let prio = self.get_priority(c, idx);
        let d = self.cpu[c].depth;
        if d < 32 {
            self.cpu[c].stack[d] = Active {
                _intid: i as u16,
                prio,
                _group: grp,
            };
            self.cpu[c].depth = d + 1;
        }
        let kick = self.update_lines(irq_mirror, fiq_mirror);
        (i as u64, kick)
    }

    fn end_of_interrupt(&mut self, c: usize, intid: usize) {
        if intid >= NUM_IRQS {
            return;
        }
        if self.cpu[c].depth > 0 {
            self.cpu[c].depth -= 1;
        }
        if (self.cpu[c].icc_ctlr & 2) == 0 {
            // EOImode 0 also deactivates.
            self.set_active(c, intid, 0);
        }
    }

    fn bank_read(&self, c: usize, off: u32, first: usize, count: usize) -> u32 {
        let mut v = 0u32;
        if (0x400..0x800).contains(&off) {
            let base = first + (off - 0x400) as usize;
            for b in 0..4 {
                if base + b - first < count {
                    v |= (self.get_priority(c, base + b) as u32) << (b * 8);
                }
            }
            return v;
        }
        if (0xc00..0xd00).contains(&off) {
            let base = first + ((off - 0xc00) as usize) * 4;
            for b in 0..16 {
                if base + b - first < count && self.get_edge(c, base + b) != 0 {
                    v |= 2u32 << (b * 2);
                }
            }
            return v;
        }
        let reg = off & !0x7fu32;
        let idx = ((off & 0x7f) / 4) as usize;
        let base = first + idx * 32;
        for b in 0..32 {
            let i = base + b;
            if i - first >= count {
                break;
            }
            let bit: u8 = match reg {
                0x080 => self.get_group(c, i),
                0x100 | 0x180 => self.get_enabled(c, i),
                0x200 | 0x280 => u8::from(self.pending(c, i)),
                0x300 | 0x380 => self.get_active(c, i),
                0xd00 => self.get_grpmod(c, i),
                _ => 0,
            };
            v |= (bit as u32) << b;
        }
        v
    }

    #[allow(clippy::too_many_arguments)]
    fn bank_write(
        &mut self,
        c: usize,
        off: u32,
        v: u32,
        mask: u32,
        first: usize,
        count: usize,
        sgi_ppi: bool,
    ) {
        if (0x400..0x800).contains(&off) {
            let base = first + (off - 0x400) as usize;
            for b in 0..4 {
                if ((mask >> (b * 8)) & 0xff) != 0 && base + b - first < count {
                    self.set_priority(c, base + b, (v >> (b * 8)) as u8);
                }
            }
            return;
        }
        if (0xc00..0xd00).contains(&off) {
            let base = first + ((off - 0xc00) as usize) * 4;
            for b in 0..16 {
                let i = base + b;
                if i - first >= count || ((mask >> (b * 2)) & 3) == 0 {
                    continue;
                }
                if sgi_ppi && i < 16 {
                    // SGIs are always edge-triggered.
                    continue;
                }
                self.set_edge(c, i, ((v >> (b * 2 + 1)) & 1) as u8);
            }
            return;
        }
        let reg = off & !0x7fu32;
        let idx = ((off & 0x7f) / 4) as usize;
        let base = first + idx * 32;
        for b in 0..32 {
            let i = base + b;
            if i - first >= count {
                break;
            }
            if ((mask >> b) & 1) == 0 {
                continue;
            }
            let bit = ((v >> b) & 1) as u8;
            match reg {
                0x080 => self.set_group(c, i, bit),
                0x100 => {
                    if bit != 0 {
                        self.set_enabled(c, i, 1);
                        if i >= 32 {
                            self.spi_on[i / 64] |= 1u64 << (i % 64);
                        }
                    }
                }
                0x180 => {
                    if bit != 0 {
                        self.set_enabled(c, i, 0);
                        if i >= 32 {
                            self.spi_on[i / 64] &= !(1u64 << (i % 64));
                        }
                    }
                }
                0x200 => {
                    if bit != 0 {
                        self.set_latch(c, i, 1);
                    }
                }
                0x280 => {
                    if bit != 0 {
                        self.set_latch(c, i, 0);
                    }
                }
                0x300 => {
                    if bit != 0 {
                        self.set_active(c, i, 1);
                    }
                }
                0x380 => {
                    if bit != 0 {
                        self.set_active(c, i, 0);
                    }
                }
                0xd00 => self.set_grpmod(c, i, bit),
                _ => {}
            }
        }
    }
}

#[inline]
fn size_mask(off: u64, size: u8) -> u32 {
    let m = if size >= 4 {
        0xffff_ffffu32
    } else {
        (1u32 << (size as u32 * 8)) - 1
    };
    m.wrapping_shl(((off & 3) * 8) as u32)
}

/// Registers for INTIDs 0..31: reserved in the distributor (ARE=1), sole occupants of the
/// redistributor's SGI frame.
#[inline]
fn bank0(a: u32) -> bool {
    if (0x400..0x800).contains(&a) {
        return a < 0x420;
    }
    if (0xc00..0xd00).contains(&a) {
        return a < 0xc08;
    }
    (a & 0x7f) < 4
}

type KickFn = Arc<dyn Fn() + Send + Sync>;

/// GICv3 controller shared across vCPU threads and devices.
pub struct Gic {
    state: Mutex<GicState>,
    irq_lines: [AtomicBool; MAX_CPUS],
    fiq_lines: [AtomicBool; MAX_CPUS],
    /// Fast-path mirror of per-CPU PPI input levels so unchanged timer re-assertions skip the lock.
    ppi_levels: [[AtomicBool; 32]; MAX_CPUS],
    kicks: [Mutex<Option<KickFn>>; MAX_CPUS],
}

impl Gic {
    /// Creates a new GICv3 instance for `ncpus` vCPUs (clamped to `1..=MAX_CPUS`).
    pub fn new(ncpus: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GicState::new(ncpus)),
            irq_lines: std::array::from_fn(|_| AtomicBool::new(false)),
            fiq_lines: std::array::from_fn(|_| AtomicBool::new(false)),
            ppi_levels: std::array::from_fn(|_| std::array::from_fn(|_| AtomicBool::new(false))),
            kicks: std::array::from_fn(|_| Mutex::new(None)),
        })
    }

    /// Number of vCPUs configured on this GIC.
    pub fn ncpus(&self) -> usize {
        self.state.lock().unwrap().ncpus
    }

    /// Overrides a CPU's MPIDR_EL1 value (defaults to `0x8000_0000 | cpu`).
    pub fn set_mpidr(&self, cpu: usize, mpidr: u64) {
        let mut s = self.state.lock().unwrap();
        if cpu < s.ncpus {
            s.mpidr[cpu] = mpidr;
        }
    }

    /// Registers a wake hook invoked whenever an IRQ or FIQ transitions from inactive to pending
    /// for `cpu`, so a sleeping (WFI) or running vCPU can be kicked.
    pub fn set_kick(&self, cpu: usize, kick: Box<dyn Fn() + Send + Sync>) {
        if cpu < MAX_CPUS {
            *self.kicks[cpu].lock().unwrap() = Some(Arc::from(kick));
        }
    }

    fn fire_kicks(&self, mut mask: u32) {
        while mask != 0 {
            let c = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let cb = self.kicks[c].lock().unwrap().clone();
            if let Some(f) = cb {
                f();
            }
        }
    }

    /// Returns whether an IRQ (Group 1) is currently asserted for `cpu`.
    #[inline]
    pub fn irq_pending(&self, cpu: usize) -> bool {
        cpu < MAX_CPUS && self.irq_lines[cpu].load(Ordering::Acquire)
    }

    /// Where `cpu`'s IRQ and FIQ line mirrors live (one byte each, non-zero: asserted), for
    /// translated code that reads them directly. The GIC lives in an `Arc`: they do not move.
    pub fn line_mirrors(&self, cpu: usize) -> (usize, usize) {
        (self.irq_lines[cpu].as_ptr() as usize, self.fiq_lines[cpu].as_ptr() as usize)
    }

    /// Returns whether a FIQ (Group 0) is currently asserted for `cpu`.
    #[inline]
    pub fn fiq_pending(&self, cpu: usize) -> bool {
        cpu < MAX_CPUS && self.fiq_lines[cpu].load(Ordering::Acquire)
    }

    /// Drives an SPI's input line (`32..NUM_IRQS`).
    pub fn set_spi(&self, intid: u32, level: bool) {
        let i = intid as usize;
        if !(32..NUM_IRQS).contains(&i) {
            return;
        }
        let lvl = u8::from(level);
        let kick = {
            let mut s = self.state.lock().unwrap();
            if s.level[i] == lvl {
                return;
            }
            if s.edge[i] != 0 && level {
                s.latch[i] = 1;
            }
            s.level[i] = lvl;
            s.update_lines(&self.irq_lines, &self.fiq_lines)
        };
        self.fire_kicks(kick);
    }

    /// Latches an SPI pending (as an MSI write or edge pulse does).
    pub fn pend_spi(&self, intid: u32) {
        let i = intid as usize;
        if !(32..NUM_IRQS).contains(&i) {
            return;
        }
        let kick = {
            let mut s = self.state.lock().unwrap();
            s.latch[i] = 1;
            s.update_lines(&self.irq_lines, &self.fiq_lines)
        };
        self.fire_kicks(kick);
    }

    /// Drives one CPU's PPI input line (`16..32`).
    pub fn set_ppi(&self, cpu: usize, intid: u32, level: bool) {
        let i = intid as usize;
        if !(16..32).contains(&i) || cpu >= MAX_CPUS {
            return;
        }
        // Fast path: skip the shared lock when the level is unchanged (e.g. timer ticks).
        if self.ppi_levels[cpu][i].load(Ordering::Relaxed) == level {
            return;
        }
        let lvl = u8::from(level);
        let kick = {
            let mut s = self.state.lock().unwrap();
            if cpu >= s.ncpus || s.cpu[cpu].level[i] == lvl {
                return;
            }
            if s.cpu[cpu].edge[i] != 0 && level {
                s.cpu[cpu].latch[i] = 1;
            }
            s.cpu[cpu].level[i] = lvl;
            self.ppi_levels[cpu][i].store(level, Ordering::Relaxed);
            s.update_lines(&self.irq_lines, &self.fiq_lines)
        };
        self.fire_kicks(kick);
    }

    /// Returns an `Irq` handle driving SPI `intid` (`32..NUM_IRQS`).
    pub fn line(self: &Arc<Self>, intid: u32) -> Arc<dyn Irq> {
        Arc::new(GicLine {
            gic: Arc::clone(self),
            intid,
        })
    }

    /// Distributor MMIO window (`GICD_*`, 64 KB).
    pub fn distributor(self: &Arc<Self>) -> Arc<dyn Mmio> {
        Arc::new(GicDistributor(Arc::clone(self)))
    }

    /// Redistributor MMIO window (`GICR_*`, 128 KB per CPU).
    pub fn redistributor(self: &Arc<Self>) -> Arc<dyn Mmio> {
        Arc::new(GicRedistributor(Arc::clone(self)))
    }

    /// GICv2m-style MSI frame (`gic,vmapple1`, 64 KB) with vmapple's default base (96) and count (64).
    pub fn msi_frame(self: &Arc<Self>) -> Arc<dyn Mmio> {
        self.msi_frame_with(MSI_BASE, MSI_COUNT)
    }

    /// GICv2m-style MSI frame with custom base INTID and count.
    pub fn msi_frame_with(self: &Arc<Self>, base: u32, count: u32) -> Arc<dyn Mmio> {
        Arc::new(GicMsiFrame {
            gic: Arc::clone(self),
            base,
            count,
        })
    }

    /// Reads an `ICC_*_EL1` system register for `cpu`. Returns `None` if `sysreg` is not an ICC
    /// register or `cpu` is out of range.
    pub fn icc_read(&self, cpu: usize, sysreg: u32) -> Option<u64> {
        if !is_icc_sysreg(sysreg) {
            return None;
        }
        let (val, kick) = {
            let mut s = self.state.lock().unwrap();
            if cpu >= s.ncpus {
                return None;
            }
            match sysreg {
                ICC_PMR_EL1 => (s.cpu[cpu].pmr, 0),
                ICC_IAR1_EL1 => s.acknowledge(cpu, 1, &self.irq_lines, &self.fiq_lines),
                ICC_IAR0_EL1 => s.acknowledge(cpu, 0, &self.irq_lines, &self.fiq_lines),
                ICC_HPPIR1_EL1 => {
                    let h = s.hppi(cpu, false);
                    let v = if h != SPURIOUS && s.get_group(cpu, h as usize) == 1 {
                        h
                    } else {
                        SPURIOUS
                    };
                    (v as u64, 0)
                }
                ICC_HPPIR0_EL1 => {
                    let h = s.hppi(cpu, false);
                    let v = if h != SPURIOUS && s.get_group(cpu, h as usize) == 0 {
                        h
                    } else {
                        SPURIOUS
                    };
                    (v as u64, 0)
                }
                ICC_RPR_EL1 => {
                    let rp = s.running_priority(cpu);
                    (if rp == IDLE_PRIORITY { 0xff } else { rp as u64 }, 0)
                }
                ICC_BPR0_EL1 => (s.cpu[cpu].bpr0, 0),
                ICC_BPR1_EL1 => (s.cpu[cpu].bpr1, 0),
                // CTLR: 8 priority bits (PRIbits=7), 16-bit IDs, SEIS=0, RSS=1
                ICC_CTLR_EL1 => (s.cpu[cpu].icc_ctlr | (7u64 << 8) | (1u64 << 14), 0),
                // SRE: system register interface always enabled (SRE|DFB|DIB)
                ICC_SRE_EL1 => (7, 0),
                ICC_IGRPEN0_EL1 => (s.cpu[cpu].igrpen0, 0),
                ICC_IGRPEN1_EL1 => (s.cpu[cpu].igrpen1, 0),
                ICC_AP0R0_EL1 => ((s.cpu[cpu].ap0r as u32) as u64, 0),
                ICC_AP1R0_EL1 => ((s.cpu[cpu].ap1r as u32) as u64, 0),
                // AP*R1-3 and unimplemented ICC registers read as 0.
                _ => (0, 0),
            }
        };
        self.fire_kicks(kick);
        Some(val)
    }

    /// Writes an `ICC_*_EL1` system register for `cpu`. Returns `false` if `sysreg` is not an ICC
    /// register or `cpu` is out of range.
    pub fn icc_write(&self, cpu: usize, sysreg: u32, value: u64) -> bool {
        if !is_icc_sysreg(sysreg) {
            return false;
        }
        let kick = {
            let mut s = self.state.lock().unwrap();
            if cpu >= s.ncpus {
                return false;
            }
            match sysreg {
                ICC_PMR_EL1 => s.cpu[cpu].pmr = value & 0xff,
                ICC_EOIR1_EL1 | ICC_EOIR0_EL1 => {
                    let id = (value & 0xff_ffff) as usize;
                    s.end_of_interrupt(cpu, id);
                }
                ICC_DIR_EL1 => {
                    let id = (value & 0xff_ffff) as usize;
                    if id < NUM_IRQS {
                        s.set_active(cpu, id, 0);
                    }
                }
                ICC_BPR0_EL1 => s.cpu[cpu].bpr0 = value & 7,
                ICC_BPR1_EL1 => s.cpu[cpu].bpr1 = value & 7,
                ICC_CTLR_EL1 => s.cpu[cpu].icc_ctlr = value & 3,
                ICC_IGRPEN0_EL1 => s.cpu[cpu].igrpen0 = value & 1,
                ICC_IGRPEN1_EL1 => s.cpu[cpu].igrpen1 = value & 1,
                ICC_AP0R0_EL1 => s.cpu[cpu].ap0r = (value as u32) as u64,
                ICC_AP1R0_EL1 => s.cpu[cpu].ap1r = (value as u32) as u64,
                ICC_SGI1R_EL1 | ICC_ASGI1R_EL1 | ICC_SGI0R_EL1 => {
                    let intid = ((value >> 24) & 0xf) as usize;
                    let irm = ((value >> 40) & 1) != 0;
                    let aff = ((value >> 16) & 0xff)
                        | (((value >> 32) & 0xff) << 8)
                        | (((value >> 48) & 0xff) << 16);
                    let rs = ((value >> 44) & 0xf) as u32;
                    for t in 0..s.ncpus {
                        let mp = s.mpidr[t] & 0xff_ffff;
                        let hit = if irm {
                            t != cpu
                        } else {
                            aff == (mp >> 8)
                                && rs == ((mp & 0xff) >> 4) as u32
                                && ((value >> (mp & 0xf)) & 1) != 0
                        };
                        if hit {
                            s.cpu[t].latch[intid] = 1;
                        }
                    }
                }
                _ => {}
            }
            s.update_lines(&self.irq_lines, &self.fiq_lines)
        };
        self.fire_kicks(kick);
        true
    }

    /// Inspects an SPI's current input line level (useful for tests/diagnostics).
    pub fn spi_level(&self, intid: u32) -> bool {
        let i = intid as usize;
        if !(32..NUM_IRQS).contains(&i) {
            return false;
        }
        self.state.lock().unwrap().level[i] != 0
    }

    /// Inspects an SPI's pending latch bit (useful for tests/diagnostics).
    pub fn spi_latched(&self, intid: u32) -> bool {
        let i = intid as usize;
        if !(32..NUM_IRQS).contains(&i) {
            return false;
        }
        self.state.lock().unwrap().latch[i] != 0
    }

    fn dist_read(&self, off: u64, size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        // IROUTER<n> for n = 32..NUM_IRQS sits at 0x6100..0x6000 + 8 * NUM_IRQS.
        if off >= 0x6100 && off < 0x6000 + 8 * (NUM_IRQS as u64) {
            let v = s.route[((off - 0x6000) / 8) as usize];
            return if size == 8 {
                v
            } else {
                ((v >> ((off & 4) * 8)) as u32) as u64
            };
        }
        let a = (off as u32) & !3u32;
        let word = match a {
            0x0000 => s.ctlr | GICD_CTLR_ARE | GICD_CTLR_DS,
            0x0004 => ((NUM_IRQS / 32 - 1) as u32) | (15u32 << 19),
            0x0008 => 0x0300_043b,
            0xffe8 => 0x3b,
            _ if (0x80..0x1000).contains(&a) && !bank0(a) => s.bank_read(0, a, 0, NUM_IRQS),
            _ => 0,
        };
        let shift = ((off & 3) * 8) as u32;
        let mask = if size >= 4 {
            0xffff_ffffu32
        } else {
            (1u32 << (size as u32 * 8)) - 1
        };
        ((word >> shift) & mask) as u64
    }

    fn dist_write(&self, off: u64, value: u64, size: u8) {
        let kick = {
            let mut s = self.state.lock().unwrap();
            if off >= 0x6100 && off < 0x6000 + 8 * (NUM_IRQS as u64) {
                let idx = ((off - 0x6000) / 8) as usize;
                let r = &mut s.route[idx];
                if size == 8 {
                    *r = value;
                } else if (off & 4) != 0 {
                    *r = (*r & 0xffff_ffff) | (value << 32);
                } else {
                    *r = (*r & !0xffff_ffff) | ((value as u32) as u64);
                }
                s.update_lines(&self.irq_lines, &self.fiq_lines)
            } else {
                let a = (off as u32) & !3u32;
                let mask = size_mask(off, size);
                let word = (value as u32).wrapping_shl(((off & 3) * 8) as u32);
                if a == 0 {
                    s.ctlr = (s.ctlr & !mask) | (word & mask & (GICD_CTLR_EN_GRP0 | GICD_CTLR_EN_GRP1));
                } else if (0x80..0x1000).contains(&a) && !bank0(a) {
                    s.bank_write(0, a, word, mask, 0, NUM_IRQS, false);
                }
                s.update_lines(&self.irq_lines, &self.fiq_lines)
            }
        };
        self.fire_kicks(kick);
    }

    fn redist_read(&self, off: u64, size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        let c = (off >> 17) as usize;
        let off = off & 0x1_ffff;
        if c >= s.ncpus {
            return 0;
        }
        let v = if off < 0x10000 {
            let mp = s.mpidr[c];
            let raw = match off & !7u64 {
                0x0000 => 0x0300_043bu64 << 32,
                0x0008 => {
                    ((mp & 0xff_ffff) << 32)
                        | ((c as u64) << 8)
                        | if c == s.ncpus - 1 { 1u64 << 4 } else { 0 }
                }
                0x0010 => (s.cpu[c].waker as u64) << 32,
                0xffe8 => 0x3b,
                _ => 0,
            };
            raw >> ((off & 7) * 8)
        } else {
            let a = ((off - 0x10000) as u32) & !3u32;
            if (0x80..0x1000).contains(&a) && bank0(a) {
                (s.bank_read(c, a, 0, 32) >> (((off & 3) * 8) as u32)) as u64
            } else {
                0
            }
        };
        if size >= 8 {
            v
        } else {
            v & ((1u64 << (size as u32 * 8)) - 1)
        }
    }

    fn redist_write(&self, off: u64, value: u64, size: u8) {
        let kick = {
            let mut s = self.state.lock().unwrap();
            let c = (off >> 17) as usize;
            let off = off & 0x1_ffff;
            if c >= s.ncpus {
                return;
            }
            if off < 0x10000 {
                if (off & !3u64) == 0x14 {
                    let sleep = ((value >> (8 * (off & 3))) & 2) != 0;
                    s.cpu[c].waker = if sleep { 6 } else { 0 };
                }
                return;
            }
            let a = ((off - 0x10000) as u32) & !3u32;
            let mask = size_mask(off, size);
            let word = (value as u32).wrapping_shl(((off & 3) * 8) as u32);
            if (0x80..0x1000).contains(&a) && bank0(a) {
                s.bank_write(c, a, word, mask, 0, 32, true);
            }
            s.update_lines(&self.irq_lines, &self.fiq_lines)
        };
        self.fire_kicks(kick);
    }
}

struct GicLine {
    gic: Arc<Gic>,
    intid: u32,
}

impl Irq for GicLine {
    fn set(&self, level: bool) {
        self.gic.set_spi(self.intid, level);
    }

    fn pulse(&self) {
        self.gic.pend_spi(self.intid);
    }
}

struct GicDistributor(Arc<Gic>);

impl Mmio for GicDistributor {
    fn read(&self, off: u64, size: u8) -> u64 {
        self.0.dist_read(off, size)
    }

    fn write(&self, off: u64, value: u64, size: u8) {
        self.0.dist_write(off, value, size);
    }

    fn name(&self) -> &str {
        "gicv3-dist"
    }
}

struct GicRedistributor(Arc<Gic>);

impl Mmio for GicRedistributor {
    fn read(&self, off: u64, size: u8) -> u64 {
        self.0.redist_read(off, size)
    }

    fn write(&self, off: u64, value: u64, size: u8) {
        self.0.redist_write(off, value, size);
    }

    fn name(&self) -> &str {
        "gicv3-redist"
    }
}

struct GicMsiFrame {
    gic: Arc<Gic>,
    base: u32,
    count: u32,
}

impl Mmio for GicMsiFrame {
    fn read(&self, off: u64, _size: u8) -> u64 {
        if off == 0x8 {
            (1u64 << 31) | ((self.base as u64) << 16) | (self.count as u64)
        } else {
            0
        }
    }

    fn write(&self, off: u64, value: u64, _size: u8) {
        if off == 0x40 && value >= self.base as u64 && value < (self.base + self.count) as u64 {
            self.gic.pend_spi(value as u32);
        }
    }

    fn name(&self) -> &str {
        "gic-msi"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn reset_values_and_waker() {
        let gic = Gic::new(2);
        let dist = gic.distributor();
        let redist = gic.redistributor();

        // GICD_CTLR has ARE | DS set at reset.
        assert_eq!(dist.read(0x0000, 4), (GICD_CTLR_ARE | GICD_CTLR_DS) as u64);
        // GICD_TYPER: ITLinesNumber = NUM_IRQS/32 - 1, IDbits = 15.
        let typer = dist.read(0x0004, 4);
        assert_eq!(typer & 0x1f, (NUM_IRQS / 32 - 1) as u64);
        assert_eq!((typer >> 19) & 0x1f, 15);
        assert_eq!(dist.read(0x0008, 4), 0x0300_043b);
        assert_eq!((dist.read(0xffe8, 4) >> 4) & 0xf, 3);

        // Redistributor TYPER Last bit on CPU 1 only, ProcessorNumber matches CPU index.
        let r0 = redist.read(0x0008, 8);
        assert_eq!((r0 >> 4) & 1, 0);
        assert_eq!((r0 >> 8) & 0xffff, 0);
        let r1 = redist.read(0x20000 + 0x0008, 8);
        assert_eq!((r1 >> 4) & 1, 1);
        assert_eq!((r1 >> 8) & 0xffff, 1);

        // WAKER asleep at reset, clears immediately when ProcessorSleep is cleared.
        assert_eq!(redist.read(0x0014, 4), 6);
        redist.write(0x0014, 0, 4);
        assert_eq!(redist.read(0x0014, 4), 0);

        // ICC_SRE_EL1 = 7, ICC_RPR_EL1 = 0xff (idle), ICC_CTLR_EL1 has PRIbits=7 & RSS=1.
        assert_eq!(gic.icc_read(0, ICC_SRE_EL1), Some(7));
        assert_eq!(gic.icc_read(0, ICC_RPR_EL1), Some(0xff));
        assert_eq!(
            gic.icc_read(0, ICC_CTLR_EL1),
            Some((7u64 << 8) | (1u64 << 14))
        );
        // Non-ICC sysreg returns None / false.
        assert_eq!(gic.icc_read(0, sysreg(3, 3, 14, 0, 0)), None);
        assert!(!gic.icc_write(0, sysreg(3, 3, 14, 0, 0), 0));
    }

    #[test]
    fn spi_line_enable_pending_ack_eoi_and_kick() {
        let gic = Gic::new(2);
        let dist = gic.distributor();

        let kicks_cpu0 = Arc::new(AtomicUsize::new(0));
        let kicks_cpu1 = Arc::new(AtomicUsize::new(0));
        {
            let k0 = Arc::clone(&kicks_cpu0);
            gic.set_kick(0, Box::new(move || { k0.fetch_add(1, Ordering::SeqCst); }));
            let k1 = Arc::clone(&kicks_cpu1);
            gic.set_kick(1, Box::new(move || { k1.fetch_add(1, Ordering::SeqCst); }));
        }

        // Enable Distributor Group 0 + 1, CPU 1 PMR=0xff, IGRPEN1=1.
        dist.write(0x0000, 3, 4);
        assert!(gic.icc_write(1, ICC_PMR_EL1, 0xff));
        assert!(gic.icc_write(1, ICC_IGRPEN1_EL1, 1));

        // Configure SPI 33 (UART): Group 1, enabled, priority 0x80, routed to CPU 1.
        dist.write(0x0084, 1 << 1, 4);
        dist.write(0x0104, 1 << 1, 4);
        dist.write(0x0400 + 33, 0x80, 1);
        dist.write(0x6000 + 33 * 8, 1, 8);
        assert_eq!(dist.read(0x0104, 4) & 2, 2);

        // Drive via device Irq line.
        let uart_irq = gic.line(33);
        uart_irq.set(true);
        assert!(!gic.irq_pending(0));
        assert!(gic.irq_pending(1));
        assert_eq!(kicks_cpu0.load(Ordering::SeqCst), 0);
        assert_eq!(kicks_cpu1.load(Ordering::SeqCst), 1);
        assert_eq!((dist.read(0x0204, 4) >> 1) & 1, 1);

        // Acknowledge on CPU 1: INTID 33 becomes active, irq_pending drops.
        assert_eq!(gic.icc_read(1, ICC_IAR1_EL1), Some(33));
        assert!(!gic.irq_pending(1));
        assert_eq!(gic.icc_read(1, ICC_RPR_EL1), Some(0x80));
        assert_eq!(gic.icc_read(1, ICC_IAR1_EL1), Some(SPURIOUS as u64));

        // EOI while level line is still high: re-asserts IRQ and kicks again.
        assert!(gic.icc_write(1, ICC_EOIR1_EL1, 33));
        assert!(gic.irq_pending(1));
        assert_eq!(gic.icc_read(1, ICC_RPR_EL1), Some(0xff));
        assert_eq!(kicks_cpu1.load(Ordering::SeqCst), 2);

        // Lowering the level clears IRQ pending.
        uart_irq.set(false);
        assert!(!gic.irq_pending(1));
    }

    #[test]
    fn pmr_preemption_edge_sgi_and_fiq() {
        let gic = Gic::new(2);
        let dist = gic.distributor();
        let redist = gic.redistributor();

        dist.write(0x0000, 3, 4);
        gic.icc_write(0, ICC_PMR_EL1, 0x80);
        gic.icc_write(0, ICC_IGRPEN0_EL1, 1);
        gic.icc_write(0, ICC_IGRPEN1_EL1, 1);

        // SPI 33 prio 0x80 (masked by PMR 0x80), SPI 34 prio 0x40 (higher).
        dist.write(0x0084, 3 << 1, 4);
        dist.write(0x0104, 3 << 1, 4);
        dist.write(0x0400 + 33, 0x80, 1);
        dist.write(0x0400 + 34, 0x40, 1);

        gic.set_spi(33, true);
        assert!(!gic.irq_pending(0), "priority 0x80 masked by PMR 0x80");
        assert_eq!(gic.icc_read(0, ICC_HPPIR1_EL1), Some(33), "HPPIR ignores PMR");

        gic.icc_write(0, ICC_PMR_EL1, 0xff);
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(33));

        // Higher-priority SPI 34 preempts active SPI 33.
        gic.set_spi(34, true);
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(34));
        gic.icc_write(0, ICC_EOIR1_EL1, 34);
        gic.set_spi(34, false);
        gic.icc_write(0, ICC_EOIR1_EL1, 33);
        gic.set_spi(33, false);
        assert!(!gic.irq_pending(0));

        // Edge-triggered SPI 33: one rising edge, one interrupt.
        dist.write(0x0c08, 2 << 2, 4);
        gic.set_spi(33, true);
        gic.set_spi(33, false);
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(33));
        gic.icc_write(0, ICC_EOIR1_EL1, 33);
        assert!(!gic.irq_pending(0));

        // SGI 5 from CPU 0 to CPU 1 (via ICC_SGI1R_EL1) and Group 0 FIQ on CPU 0.
        redist.write(0x20000 + 0x10000 + 0x080, 1 << 5, 4);
        redist.write(0x20000 + 0x10000 + 0x100, 1 << 5, 4);
        gic.icc_write(1, ICC_PMR_EL1, 0xff);
        gic.icc_write(1, ICC_IGRPEN1_EL1, 1);
        // Target Aff0=1 -> TargetList bit 1.
        gic.icc_write(0, ICC_SGI1R_EL1, (5u64 << 24) | (1 << 1));
        assert!(gic.irq_pending(1));
        assert_eq!(gic.icc_read(1, ICC_IAR1_EL1), Some(5));
        gic.icc_write(1, ICC_EOIR1_EL1, 5);
        assert!(!gic.irq_pending(1));

        // Group 0 PPI 27 raises FIQ on CPU 0.
        redist.write(0x10000 + 0x080, 0, 4);
        redist.write(0x10000 + 0x100, 1 << 27, 4);
        gic.set_ppi(0, 27, true);
        assert!(gic.fiq_pending(0));
        assert!(!gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR0_EL1), Some(27));
        gic.set_ppi(0, 27, false);
        gic.icc_write(0, ICC_EOIR0_EL1, 27);
        assert!(!gic.fiq_pending(0));
    }

    #[test]
    fn msi_frame_reports_range_and_pends_spi() {
        let gic = Gic::new(1);
        let dist = gic.distributor();
        let msi = gic.msi_frame();

        let typer = msi.read(0x8, 4);
        assert_eq!(typer >> 31, 1);
        assert_eq!((typer >> 16) & 0x1fff, MSI_BASE as u64);
        assert_eq!(typer & 0x1fff, MSI_COUNT as u64);

        let id = MSI_BASE + 3;
        dist.write(0x0000, 3, 4);
        dist.write(0x0080 + ((id / 32) * 4) as u64, 1 << (id % 32), 4);
        dist.write(0x0100 + ((id / 32) * 4) as u64, 1 << (id % 32), 4);
        gic.icc_write(0, ICC_PMR_EL1, 0xff);
        gic.icc_write(0, ICC_IGRPEN1_EL1, 1);

        // Out-of-range write is ignored.
        msi.write(0x40, (MSI_BASE + MSI_COUNT) as u64, 4);
        assert!(!gic.irq_pending(0));

        // In-range doorbell pends the SPI.
        msi.write(0x40, id as u64, 4);
        assert!(gic.spi_latched(id));
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(id as u64));
        gic.icc_write(0, ICC_EOIR1_EL1, id as u64);
        assert!(!gic.irq_pending(0));
    }

    #[test]
    fn eoimode_separates_priority_drop_and_deactivate() {
        let gic = Gic::new(1);
        let dist = gic.distributor();
        dist.write(0x0000, 2, 4);
        dist.write(0x0084, 1 << 1, 4);
        dist.write(0x0104, 1 << 1, 4);
        gic.icc_write(0, ICC_PMR_EL1, 0xff);
        gic.icc_write(0, ICC_IGRPEN1_EL1, 1);
        gic.icc_write(0, ICC_CTLR_EL1, 2); // EOImode = 1

        gic.set_spi(33, true);
        assert_eq!(gic.icc_read(0, ICC_IAR1_EL1), Some(33));
        // EOI drops priority only; active remains set so level SPI does not re-fire.
        gic.icc_write(0, ICC_EOIR1_EL1, 33);
        assert_eq!(gic.icc_read(0, ICC_RPR_EL1), Some(0xff));
        assert!(!gic.irq_pending(0));
        // DIR deactivates; still-high level SPI now fires again.
        gic.icc_write(0, ICC_DIR_EL1, 33);
        assert!(gic.irq_pending(0));
        gic.set_spi(33, false);
    }

    #[test]
    fn concurrent_vcpu_and_device_threads() {
        let gic = Gic::new(4);
        let dist = gic.distributor();
        let redist = gic.redistributor();
        dist.write(0x0000, 3, 4);

        for c in 0..4usize {
            let base = (c as u64) * 0x20000 + 0x10000;
            redist.write(base + 0x080, 1 << 27, 4);
            redist.write(base + 0x100, 1 << 27, 4);
            gic.icc_write(c, ICC_PMR_EL1, 0xff);
            gic.icc_write(c, ICC_IGRPEN1_EL1, 1);

            let spi = 40 + c as u32;
            dist.write(0x0080 + ((spi / 32) * 4) as u64, 1 << (spi % 32), 4);
            dist.write(0x0100 + ((spi / 32) * 4) as u64, 1 << (spi % 32), 4);
            dist.write(0x6000 + (spi as u64) * 8, c as u64, 8);
        }

        std::thread::scope(|s| {
            for c in 0..4usize {
                let g = Arc::clone(&gic);
                let line = g.line(40 + c as u32);
                s.spawn(move || {
                    for _ in 0..200 {
                        line.pulse();
                        g.set_ppi(c, 27, true);
                        while g.irq_pending(c) {
                            let id = g.icc_read(c, ICC_IAR1_EL1).unwrap() as u32;
                            if id == SPURIOUS {
                                break;
                            }
                            if id == 27 {
                                g.set_ppi(c, 27, false);
                            }
                            g.icc_write(c, ICC_EOIR1_EL1, id as u64);
                        }
                    }
                });
            }
        });

        for c in 0..4usize {
            assert!(!gic.irq_pending(c));
        }
    }
}

//! PCIe host bridge (gpex-style, as vmapple uses it), ported from Henge's `devices/pcie.c`.
//!
//! Exposes:
//! - ECAM configuration space (`Pcie::ecam`, 256 MB at `0x4000_0000` on vmapple), bus 0 function 0 only
//! - PCIe MMIO window (`Pcie::window`, `0x1fff_0000` bytes at `0x5000_0000` on vmapple)
//! - Legacy INTx routing directly onto GIC SPIs (`intx_intid + slot`, matching Apple's `pcie,vmapple1`)
//! - Host bridge function on slot 0 (`1b36:0008`, class `060000`, subsystem `1af4:1100`)

use std::sync::{Arc, Mutex};

use crate::gic::Gic;
use crate::{Irq, Mmio};

/// Number of device slots on bus 0.
pub const PCI_SLOTS: usize = 32;

/// Default vmapple ECAM window size (256 MB).
pub const PCIE_ECAM_SIZE: u64 = 0x1000_0000;

/// Default vmapple PCIe MMIO window size.
pub const PCIE_MMIO_SIZE: u64 = 0x1fff_0000;

/// PCI standard header register offsets and bitmasks.
pub const PCI_COMMAND: usize = 0x04;
pub const PCI_STATUS: usize = 0x06;
pub const CMD_MEMORY: u16 = 0x0002;
pub const CMD_INTX_DISABLE: u16 = 0x0400;
pub const STATUS_INTX: u16 = 0x0008;
pub const STATUS_CAPS: u16 = 0x0010;

struct PcieIntxState {
    gic: Arc<Gic>,
    intx_base: u32,
    line_count: Mutex<[i32; PCI_SLOTS]>,
}

/// A PCI function's INTx line into the [`Pcie`] host bridge.
///
/// Apple's `pcie,vmapple1` has no interrupt-map: the kernel maps slot `s`'s INTx directly to
/// `intx_base + s` (unlike QEMU's gpex, which swizzles `s % 4`; the two agree only for slots 0..4).
#[derive(Clone)]
pub struct PciIntx {
    shared: Arc<PcieIntxState>,
    slot: usize,
    asserted: Arc<Mutex<bool>>,
}

impl PciIntx {
    /// Returns the bus-0 slot index assigned to this function.
    pub fn slot(&self) -> usize {
        self.slot
    }

    /// Returns the GIC INTID driven by this slot's INTx line.
    pub fn intid(&self) -> u32 {
        self.shared.intx_base + self.slot as u32
    }

    /// Drives this function's effective INTx output level into the host bridge.
    pub fn set(&self, level: bool) {
        let mut cur = self.asserted.lock().unwrap();
        if *cur == level {
            return;
        }
        *cur = level;
        let line_high = {
            let mut counts = self.shared.line_count.lock().unwrap();
            counts[self.slot] += if level { 1 } else { -1 };
            counts[self.slot] > 0
        };
        self.shared.gic.set_spi(self.intid(), line_high);
    }
}

impl Irq for PciIntx {
    fn set(&self, level: bool) {
        PciIntx::set(self, level);
    }

    fn pulse(&self) {
        self.shared.gic.pend_spi(self.intid());
    }
}

/// Standard 4 KB PCIe configuration space, BAR tracking, and INTx state for a single function.
///
/// Mirrors Henge's `HvPciDev` config/BAR/INTx machinery so PCI functions (such as virtio devices)
/// can embed it inside their own `Mutex`.
pub struct PciConfig {
    config: [u8; 4096],
    wmask: [u8; 256],
    bar_size: [u64; 6],
    bar64: [bool; 6],
    intx: bool,
    intx_line: Option<PciIntx>,
}

impl PciConfig {
    /// Initializes a standard Type 0 PCI header (matches Henge's `hv_pci_init`).
    pub fn new(vendor: u16, device: u16, class_rev: u32, sub_vendor: u16, sub_id: u16) -> Self {
        let mut cfg = Self {
            config: [0; 4096],
            wmask: [0; 256],
            bar_size: [0; 6],
            bar64: [false; 6],
            intx: false,
            intx_line: None,
        };
        cfg.write_u16(0x00, vendor);
        cfg.write_u16(0x02, device);
        cfg.write_u32(0x08, class_rev);
        cfg.write_u16(0x2c, sub_vendor);
        cfg.write_u16(0x2e, sub_id);
        cfg.config[0x3d] = 1; // INTA
        cfg.wmask[PCI_COMMAND..PCI_COMMAND + 2].copy_from_slice(&0x0407u16.to_le_bytes());
        cfg.wmask[0x0c] = 0xff; // cache line size
        cfg.wmask[0x0d] = 0xff; // latency timer
        cfg.wmask[0x3c] = 0xff; // interrupt line
        cfg
    }

    /// Raw 4 KB configuration space bytes.
    pub fn config(&self) -> &[u8; 4096] {
        &self.config
    }

    /// Mutable access to the 4 KB configuration space (for adding capabilities or overriding IDs).
    pub fn config_mut(&mut self) -> &mut [u8; 4096] {
        &mut self.config
    }

    /// Mutable access to the 256-byte standard header write-mask.
    pub fn wmask_mut(&mut self) -> &mut [u8; 256] {
        &mut self.wmask
    }

    #[inline]
    pub fn read_u16(&self, off: usize) -> u16 {
        u16::from_le_bytes(self.config[off..off + 2].try_into().unwrap())
    }

    #[inline]
    pub fn write_u16(&mut self, off: usize, v: u16) {
        self.config[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn read_u32(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.config[off..off + 4].try_into().unwrap())
    }

    #[inline]
    pub fn write_u32(&mut self, off: usize, v: u32) {
        self.config[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// Declares a non-prefetchable memory BAR of `size` bytes (power of two) at `bar` (`0..6`).
    ///
    /// For 64-bit BARs, `bar + 1` holds the upper 32 bits (matches Henge's `hv_pci_add_bar`).
    pub fn add_bar(&mut self, bar: usize, size: u64, is64: bool) {
        assert!(bar < 6 && (!is64 || bar < 5), "invalid BAR index {bar} (is64={is64})");
        assert!(size > 0 && size.is_power_of_two(), "BAR size must be a power of two, got {size:#x}");
        self.bar_size[bar] = size;
        self.bar64[bar] = is64;
        self.write_u32(0x10 + bar * 4, if is64 { 0x4 } else { 0x0 });
        let mask = !(size - 1);
        let lo_mask = (mask as u32) & !0xfu32;
        self.wmask[0x10 + bar * 4..0x14 + bar * 4].copy_from_slice(&lo_mask.to_le_bytes());
        if is64 {
            let hi_mask = (mask >> 32) as u32;
            self.wmask[0x14 + bar * 4..0x18 + bar * 4].copy_from_slice(&hi_mask.to_le_bytes());
        }
    }

    /// Returns the guest-programmed base address of `bar` (`0..6`).
    pub fn bar_addr(&self, bar: usize) -> u64 {
        let mut lo = (self.read_u32(0x10 + bar * 4) & !0xfu32) as u64;
        if self.bar64[bar] {
            lo |= (self.read_u32(0x14 + bar * 4) as u64) << 32;
        }
        lo
    }

    /// If memory decoding is enabled (`CMD_MEMORY`) and `pa` falls inside a programmed BAR,
    /// returns `(bar_index, offset_in_bar)`.
    pub fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)> {
        if (self.read_u16(PCI_COMMAND) & CMD_MEMORY) == 0 {
            return None;
        }
        for b in 0..6 {
            let sz = self.bar_size[b];
            if sz == 0 {
                continue;
            }
            let base = self.bar_addr(b);
            if base != 0 && pa >= base && pa - base < sz {
                return Some((b, pa - base));
            }
        }
        None
    }

    /// Binds this function's INTx line when attached to a [`Pcie`] slot.
    pub fn attach_intx(&mut self, line: PciIntx) {
        if self.intx {
            line.set(true);
        }
        self.intx_line = Some(line);
    }

    /// Updates `PCI_STATUS.INTX` and drives the host bridge's INTx line when not masked by
    /// `PCI_COMMAND.INTX_DISABLE` (matches Henge's `hv_pci_set_intx`).
    pub fn set_intx(&mut self, level: bool) {
        let cmd = self.read_u16(PCI_COMMAND);
        let eff = level && (cmd & CMD_INTX_DISABLE) == 0;
        let status = self.read_u16(PCI_STATUS);
        let new_status = if level {
            status | STATUS_INTX
        } else {
            status & !STATUS_INTX
        };
        self.write_u16(PCI_STATUS, new_status);
        if eff == self.intx {
            return;
        }
        self.intx = eff;
        if let Some(ref line) = self.intx_line {
            line.set(eff);
        }
    }

    /// Performs an ECAM configuration-space read of `size` bytes at `reg`.
    pub fn read(&self, reg: usize, size: u8) -> u64 {
        let mut buf = [0u8; 8];
        let n = (size as usize).min(4096usize.saturating_sub(reg)).min(8);
        buf[..n].copy_from_slice(&self.config[reg..reg + n]);
        u64::from_le_bytes(buf)
    }

    /// Performs an ECAM configuration-space write of `size` bytes at `reg`, honoring `wmask` and
    /// re-evaluating INTx if `CMD_INTX_DISABLE` changed.
    pub fn write(&mut self, reg: usize, value: u64, size: u8) {
        let old_cmd = self.read_u16(PCI_COMMAND);
        for i in 0..(size as usize) {
            if reg + i >= 256 {
                break;
            }
            let w = self.wmask[reg + i];
            let b = (value >> (i * 8)) as u8;
            self.config[reg + i] = (self.config[reg + i] & !w) | (b & w);
        }
        if ((old_cmd ^ self.read_u16(PCI_COMMAND)) & CMD_INTX_DISABLE) != 0 {
            let level = (self.read_u16(PCI_STATUS) & STATUS_INTX) != 0;
            self.set_intx(level);
        }
    }
}

/// A PCI function (bus 0, function 0) that attaches to [`Pcie`].
pub trait PciFunction: Send + Sync {
    /// Called by [`Pcie::attach`] when the function is placed in `slot` with its INTx line.
    fn attach(&self, slot: usize, intx: PciIntx);

    /// ECAM config-space read at byte offset `reg` (`0..4096`).
    fn config_read(&self, reg: usize, size: u8) -> u64;

    /// ECAM config-space write at byte offset `reg` (`0..4096`).
    fn config_write(&self, reg: usize, value: u64, size: u8);

    /// Checks whether `pa` (guest physical address) maps to one of this function's enabled BARs.
    fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)>;

    /// Reads `size` bytes from BAR `bar` at offset `off`.
    fn bar_read(&self, bar: usize, off: u64, size: u8) -> u64 {
        let _ = (bar, off, size);
        u64::MAX
    }

    /// Writes `size` bytes to BAR `bar` at offset `off`.
    fn bar_write(&self, bar: usize, off: u64, value: u64, size: u8) {
        let _ = (bar, off, value, size);
    }
}

/// The PCIe host bridge function at slot 0 (`1b36:0008`, QEMU gpex host bridge).
struct HostBridge(Mutex<PciConfig>);

impl HostBridge {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(PciConfig::new(
            0x1b36,
            0x0008,
            0x0600_0000,
            0x1af4,
            0x1100,
        ))))
    }
}

impl PciFunction for HostBridge {
    fn attach(&self, _slot: usize, intx: PciIntx) {
        self.0.lock().unwrap().attach_intx(intx);
    }

    fn config_read(&self, reg: usize, size: u8) -> u64 {
        self.0.lock().unwrap().read(reg, size)
    }

    fn config_write(&self, reg: usize, value: u64, size: u8) {
        self.0.lock().unwrap().write(reg, value, size);
    }

    fn bar_lookup(&self, _pa: u64) -> Option<(usize, u64)> {
        None
    }
}

/// PCIe host bridge managing bus-0 slots, ECAM config space, MMIO BAR dispatch, and INTx routing.
pub struct Pcie {
    intx: Arc<PcieIntxState>,
    slots: Mutex<[Option<Arc<dyn PciFunction>>; PCI_SLOTS]>,
    mmio_base: u64,
    mmio_size: u64,
}

impl Pcie {
    /// Creates a new PCIe host bridge wired to `gic` with INTx base `intx_intid` and MMIO window
    /// `[mmio_base, mmio_base + mmio_size)`. Attaches the host bridge function at slot 0.
    pub fn new(gic: Arc<Gic>, intx_intid: u32, mmio_base: u64, mmio_size: u64) -> Arc<Self> {
        let pcie = Arc::new(Self {
            intx: Arc::new(PcieIntxState {
                gic,
                intx_base: intx_intid,
                line_count: Mutex::new([0; PCI_SLOTS]),
            }),
            slots: Mutex::new([const { None }; PCI_SLOTS]),
            mmio_base,
            mmio_size,
        });
        let slot0 = pcie.attach(HostBridge::new());
        debug_assert_eq!(slot0, Some(0));
        pcie
    }

    /// Returns the guest physical base of the PCIe MMIO window.
    pub fn mmio_base(&self) -> u64 {
        self.mmio_base
    }

    /// Returns the size of the PCIe MMIO window.
    pub fn mmio_size(&self) -> u64 {
        self.mmio_size
    }

    /// Attaches a PCI function to the first free slot (`1..32`; slot 0 is the host bridge).
    /// Returns the assigned slot index, or `None` if all 32 slots are occupied.
    pub fn attach(&self, dev: Arc<dyn PciFunction>) -> Option<usize> {
        let slot = {
            let mut slots = self.slots.lock().unwrap();
            let s = slots.iter().position(|entry| entry.is_none())?;
            slots[s] = Some(Arc::clone(&dev));
            s
        };
        let line = PciIntx {
            shared: Arc::clone(&self.intx),
            slot,
            asserted: Arc::new(Mutex::new(false)),
        };
        dev.attach(slot, line);
        Some(slot)
    }

    /// Returns the ECAM configuration-space MMIO window (`vmapple::PCIE_ECAM`, size `0x1000_0000`).
    pub fn ecam(self: &Arc<Self>) -> Arc<dyn Mmio> {
        Arc::new(PcieEcam(Arc::clone(self)))
    }

    /// Returns the PCIe MMIO BAR window (`vmapple::PCIE_MMIO`, size `0x1fff_0000`).
    pub fn window(self: &Arc<Self>) -> Arc<dyn Mmio> {
        Arc::new(PcieWindow(Arc::clone(self)))
    }

    fn slot_dev(&self, off: u64) -> (Option<Arc<dyn PciFunction>>, usize) {
        let bus = (off >> 20) as u32;
        let slot = ((off >> 15) & 31) as usize;
        let fn_num = ((off >> 12) & 7) as u32;
        let reg = (off & 0xfff) as usize;
        let dev = if bus == 0 && fn_num == 0 {
            self.slots.lock().unwrap()[slot].clone()
        } else {
            None
        };
        (dev, reg)
    }

    fn snapshot_slots(&self) -> [Option<Arc<dyn PciFunction>>; PCI_SLOTS] {
        self.slots.lock().unwrap().clone()
    }
}

struct PcieEcam(Arc<Pcie>);

impl Mmio for PcieEcam {
    fn read(&self, off: u64, size: u8) -> u64 {
        let (dev, reg) = self.0.slot_dev(off);
        match dev {
            Some(d) => d.config_read(reg, size),
            None => {
                if size >= 8 {
                    u64::MAX
                } else {
                    (1u64 << (size as u32 * 8)) - 1
                }
            }
        }
    }

    fn write(&self, off: u64, value: u64, size: u8) {
        let (dev, reg) = self.0.slot_dev(off);
        if let Some(d) = dev {
            d.config_write(reg, value, size);
        }
    }

    fn name(&self) -> &str {
        "pcie-ecam"
    }
}

struct PcieWindow(Arc<Pcie>);

impl Mmio for PcieWindow {
    fn read(&self, off: u64, size: u8) -> u64 {
        let pa = self.0.mmio_base.wrapping_add(off);
        let devs = self.0.snapshot_slots();
        for d in devs.iter().flatten() {
            if let Some((bar, boff)) = d.bar_lookup(pa) {
                return d.bar_read(bar, boff, size);
            }
        }
        u64::MAX
    }

    fn write(&self, off: u64, value: u64, size: u8) {
        let pa = self.0.mmio_base.wrapping_add(off);
        let devs = self.0.snapshot_slots();
        for d in devs.iter().flatten() {
            if let Some((bar, boff)) = d.bar_lookup(pa) {
                d.bar_write(bar, boff, value, size);
                return;
            }
        }
    }

    fn name(&self) -> &str {
        "pcie-mmio"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{gic, vmapple, Bus};

    struct DummyDev {
        pci: Mutex<PciConfig>,
        regs: Mutex<[u32; 16]>,
    }

    impl DummyDev {
        fn new() -> Arc<Self> {
            let mut pci = PciConfig::new(0x1af4, 0x1042, 0x0100_0001, 0x1af4, 0x0002);
            pci.add_bar(4, 0x4000, true);
            pci.config_mut()[PCI_STATUS] |= STATUS_CAPS as u8;
            pci.config_mut()[0x34] = 0x40;
            // Minimal capability at 0x40 -> 0x50 -> 0x00
            pci.config_mut()[0x40] = 0x09;
            pci.config_mut()[0x41] = 0x50;
            pci.config_mut()[0x42] = 0x10;
            pci.config_mut()[0x50] = 0x09;
            pci.config_mut()[0x51] = 0x00;
            pci.config_mut()[0x52] = 0x10;
            Arc::new(Self {
                pci: Mutex::new(pci),
                regs: Mutex::new([0; 16]),
            })
        }

        fn raise_irq(&self, level: bool) {
            self.pci.lock().unwrap().set_intx(level);
        }
    }

    impl PciFunction for DummyDev {
        fn attach(&self, _slot: usize, intx: PciIntx) {
            self.pci.lock().unwrap().attach_intx(intx);
        }

        fn config_read(&self, reg: usize, size: u8) -> u64 {
            self.pci.lock().unwrap().read(reg, size)
        }

        fn config_write(&self, reg: usize, value: u64, size: u8) {
            self.pci.lock().unwrap().write(reg, value, size);
        }

        fn bar_lookup(&self, pa: u64) -> Option<(usize, u64)> {
            self.pci.lock().unwrap().bar_lookup(pa)
        }

        fn bar_read(&self, bar: usize, off: u64, _size: u8) -> u64 {
            if bar != 4 || (off as usize) >= 64 {
                return u64::MAX;
            }
            self.regs.lock().unwrap()[(off / 4) as usize] as u64
        }

        fn bar_write(&self, bar: usize, off: u64, value: u64, _size: u8) {
            if bar == 4 && (off as usize) < 64 {
                self.regs.lock().unwrap()[(off / 4) as usize] = value as u32;
            }
        }
    }

    fn ecam_addr(bus: u64, slot: u64, fn_num: u64, reg: u64) -> u64 {
        vmapple::PCIE_ECAM + (bus << 20) + (slot << 15) + (fn_num << 12) + reg
    }

    #[test]
    fn enumerate_ecam_bar_sizing_caps_and_intx() {
        let gic = gic::Gic::new(1);
        let pcie = Pcie::new(
            Arc::clone(&gic),
            vmapple::INTID_PCIE,
            vmapple::PCIE_MMIO,
            PCIE_MMIO_SIZE,
        );
        let dev = DummyDev::new();
        assert_eq!(pcie.attach(dev.clone()), Some(1));

        let mut bus = Bus::default();
        bus.add(vmapple::GIC_DIST, gic::DIST_SIZE, gic.distributor());
        bus.add(vmapple::PCIE_ECAM, PCIE_ECAM_SIZE, pcie.ecam());
        bus.add(vmapple::PCIE_MMIO, PCIE_MMIO_SIZE, pcie.window());

        // Slot 0 is the QEMU PCIe host bridge.
        assert_eq!(bus.read(ecam_addr(0, 0, 0, 0x00), 4), Some(0x0008_1b36));
        assert_eq!(bus.read(ecam_addr(0, 0, 0, 0x08), 4), Some(0x0600_0000));
        assert_eq!(bus.read(ecam_addr(0, 0, 0, 0x2c), 4), Some(0x1100_1af4));

        // Unoccupied slot, non-zero function, and non-zero bus return all-ones.
        assert_eq!(bus.read(ecam_addr(0, 2, 0, 0x00), 4), Some(0xffff_ffff));
        assert_eq!(bus.read(ecam_addr(0, 1, 1, 0x00), 2), Some(0xffff));
        assert_eq!(bus.read(ecam_addr(1, 0, 0, 0x00), 1), Some(0xff));

        // Slot 1: vendor/device/class/subsys/INTx pin.
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x00), 2), Some(0x1af4));
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x02), 2), Some(0x1042));
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x08), 4), Some(0x0100_0001));
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x3d), 1), Some(1));

        // Capability list walk: status bit 4 set, cap_ptr = 0x40 -> 0x50 -> 0x00.
        assert_ne!(bus.read(ecam_addr(0, 1, 0, 0x06), 2).unwrap() & STATUS_CAPS as u64, 0);
        let cap0 = bus.read(ecam_addr(0, 1, 0, 0x34), 1).unwrap();
        assert_eq!(cap0, 0x40);
        assert_eq!(bus.read(ecam_addr(0, 1, 0, cap0), 1), Some(0x09));
        let cap1 = bus.read(ecam_addr(0, 1, 0, cap0 + 1), 1).unwrap();
        assert_eq!(cap1, 0x50);
        assert_eq!(bus.read(ecam_addr(0, 1, 0, cap1 + 1), 1), Some(0x00));

        // 64-bit BAR 4 sizing: write all-1s to BAR4 and BAR5, read back size mask.
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x20), 4), Some(0x4)); // 64-bit mem type
        assert!(bus.write(ecam_addr(0, 1, 0, 0x20), 0xffff_ffff, 4));
        assert!(bus.write(ecam_addr(0, 1, 0, 0x24), 0xffff_ffff, 4));
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x20), 4), Some(0xffff_c004));
        assert_eq!(bus.read(ecam_addr(0, 1, 0, 0x24), 4), Some(0xffff_ffff));

        // Assign BAR 4 at PCIE_MMIO + 0x10000; reads fail until CMD_MEMORY is set.
        let bar_pa = vmapple::PCIE_MMIO + 0x1_0000;
        assert!(bus.write(ecam_addr(0, 1, 0, 0x20), bar_pa, 4));
        assert!(bus.write(ecam_addr(0, 1, 0, 0x24), bar_pa >> 32, 4));
        assert_eq!(bus.read(bar_pa, 4), Some(u64::MAX));

        assert!(bus.write(ecam_addr(0, 1, 0, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));
        assert!(bus.write(bar_pa + 0x08, 0xdead_beef, 4));
        assert_eq!(bus.read(bar_pa + 0x08, 4), Some(0xdead_beef));

        // INTx delivery to GIC SPI INTID_PCIE + slot (slot 1 -> INTID 65) and CMD_INTX_DISABLE masking.
        let intid = vmapple::INTID_PCIE + 1;
        assert!(bus.write(vmapple::GIC_DIST, 3, 4));
        let bank = (intid / 32) as u64;
        let bit = 1u64 << (intid % 32);
        assert!(bus.write(vmapple::GIC_DIST + 0x80 + bank * 4, bit, 4)); // Group 1
        assert!(bus.write(vmapple::GIC_DIST + 0x100 + bank * 4, bit, 4)); // Enable
        assert!(gic.icc_write(0, gic::ICC_PMR_EL1, 0xff));
        assert!(gic.icc_write(0, gic::ICC_IGRPEN1_EL1, 1));

        dev.raise_irq(true);
        assert!(gic.irq_pending(0));
        assert_ne!(bus.read(ecam_addr(0, 1, 0, PCI_STATUS as u64), 2).unwrap() & STATUS_INTX as u64, 0);

        // Masking INTx in PCI_COMMAND drops the GIC line while STATUS_INTX remains set.
        assert!(bus.write(
            ecam_addr(0, 1, 0, PCI_COMMAND as u64),
            (CMD_MEMORY | CMD_INTX_DISABLE) as u64,
            2,
        ));
        assert!(!gic.irq_pending(0));
        assert_ne!(bus.read(ecam_addr(0, 1, 0, PCI_STATUS as u64), 2).unwrap() & STATUS_INTX as u64, 0);

        // Unmasking re-asserts it.
        assert!(bus.write(ecam_addr(0, 1, 0, PCI_COMMAND as u64), CMD_MEMORY as u64, 2));
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, gic::ICC_IAR1_EL1), Some(intid as u64));

        dev.raise_irq(false);
        assert!(gic.icc_write(0, gic::ICC_EOIR1_EL1, intid as u64));
        assert!(!gic.irq_pending(0));
    }
}

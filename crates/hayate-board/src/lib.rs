//! Hayate's vmapple board (docs/DESIGN.md, "Layout"): the pieces devices plug into, and the devices.
//!
//! - [`Mmio`]: a device's register window. Accesses come from vCPU threads (the dispatcher's slow
//!   path) concurrently, so devices keep their state behind their own locks.
//! - [`Bus`]: guest physical address → device window.
//! - [`Irq`]: a line into the interrupt controller (level, or a pulse for edge-like use).
//! - [`GuestMem`]: guest RAM for DMA (virtio rings, buffers), by guest physical address.
//! - [`BlockDevice`]: byte-addressed block storage for boot/virtio disks.

pub mod aes;
pub mod bdif;
pub mod cfg;
pub mod gic;
pub mod pcie;
pub mod pl011;
pub mod pl031;
pub mod pl061;
pub mod timer;
pub mod virtio;
pub mod virtio_blk;
pub mod virtio_input;
pub mod xhci;

use std::sync::Arc;

/// Packs an AArch64 system register encoding `op0:op1:CRn:CRm:op2` (bits 20..5 of MRS/MSR)
/// into a `u32`, matching Henge's `R()` / `SR()` macro.
#[inline]
pub const fn sysreg(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
    (op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2
}

/// vmapple physical memory map and interrupt numbers (from Henge's `devices/vmapple.h`).
pub mod vmapple {
    pub const FIRMWARE: u64 = 0x0010_0000;
    pub const CONFIG: u64 = 0x0040_0000;
    pub const GIC_DIST: u64 = 0x1000_0000;
    pub const GIC_REDIST: u64 = 0x1001_0000;
    pub const GIC_MSI: u64 = 0x1fff_0000;
    pub const UART: u64 = 0x2001_0000;
    pub const RTC: u64 = 0x2005_0000;
    pub const GPIO: u64 = 0x2006_0000;
    pub const PVPANIC: u64 = 0x2007_0000;
    pub const BDOOR: u64 = 0x3000_0000;
    pub const GFX: u64 = 0x3020_0000;
    pub const IOSFC: u64 = 0x3021_0000;
    pub const AES_1: u64 = 0x3022_0000;
    pub const AES_2: u64 = 0x3023_0000;
    pub const RTC_SELECT: u64 = 0x3024_0000;
    pub const CTRR: u64 = 0x3026_0000;
    pub const SEALED: u64 = 0x3027_0000;
    pub const PCIE_ECAM: u64 = 0x4000_0000;
    pub const PCIE_MMIO: u64 = 0x5000_0000;
    pub const MEM: u64 = 0x7000_0000;

    /// SPI numbers (the GIC INTID is `32 + SPI`).
    pub const IRQ_UART: u32 = 1;
    pub const IRQ_RTC: u32 = 2;
    pub const IRQ_GPIO: u32 = 5;
    pub const IRQ_AES: u32 = 0x12;
    pub const IRQ_IOSFC: u32 = 0x10;
    pub const IRQ_GFX: u32 = 0x11;
    pub const IRQ_PCIE: u32 = 0x20;

    /// GIC INTIDs (`32 + SPI`) for the core devices.
    pub const INTID_UART: u32 = 32 + IRQ_UART;
    pub const INTID_RTC: u32 = 32 + IRQ_RTC;
    pub const INTID_GPIO: u32 = 32 + IRQ_GPIO;
    pub const INTID_AES: u32 = 32 + IRQ_AES;
    pub const INTID_PCIE: u32 = 32 + IRQ_PCIE;

    /// MSI INTIDs handed out through the MSI frame.
    pub const MSI_BASE: u32 = 96;
    pub const MSI_COUNT: u32 = 64;

    /// Timer PPI INTIDs.
    pub const PPI_VTIMER: u32 = crate::timer::PPI_VTIMER;
    pub const PPI_PTIMER: u32 = crate::timer::PPI_PTIMER;
}

/// A device's register window. `off` is relative to the window's base; `size` is 1, 2, 4 or 8.
pub trait Mmio: Send + Sync {
    fn read(&self, off: u64, size: u8) -> u64;
    fn write(&self, off: u64, value: u64, size: u8);
    /// A name for logs.
    fn name(&self) -> &str;
}

struct Region {
    base: u64,
    size: u64,
    dev: Arc<dyn Mmio>,
}

/// Guest physical address → device window. Built once at board creation; lookups are lock-free.
#[derive(Default)]
pub struct Bus {
    regions: Vec<Region>,
}

impl Bus {
    pub fn add(&mut self, base: u64, size: u64, dev: Arc<dyn Mmio>) {
        assert!(self.regions.iter().all(|r| base + size <= r.base || base >= r.base + r.size), "MMIO overlap at {base:#x}");
        let at = self.regions.partition_point(|r| r.base < base);
        self.regions.insert(at, Region { base, size, dev });
    }

    /// The device and offset for a physical address, if a window covers it.
    pub fn find(&self, pa: u64) -> Option<(&Arc<dyn Mmio>, u64)> {
        let i = self.regions.partition_point(|r| r.base <= pa).checked_sub(1)?;
        let r = &self.regions[i];
        (pa < r.base + r.size).then(|| (&r.dev, pa - r.base))
    }

    /// A read the guest made of device memory; unbacked addresses read as zero (and are logged by the caller).
    pub fn read(&self, pa: u64, size: u8) -> Option<u64> {
        self.find(pa).map(|(d, off)| d.read(off, size))
    }

    pub fn write(&self, pa: u64, value: u64, size: u8) -> bool {
        match self.find(pa) {
            Some((d, off)) => {
                d.write(off, value, size);
                true
            }
            None => false,
        }
    }
}

/// An interrupt line into the interrupt controller.
pub trait Irq: Send + Sync {
    /// A level-sensitive line: asserted while `level`.
    fn set(&self, level: bool);
    /// Assert and leave pending for the CPU to take (edge-like devices).
    fn pulse(&self);
}

/// Guest RAM for DMA.
pub trait GuestMem: Send + Sync {
    fn read(&self, pa: u64, buf: &mut [u8]) -> bool;
    fn write(&self, pa: u64, buf: &[u8]) -> bool;
    /// A host pointer to `len` bytes of RAM at `pa` when they are contiguous RAM (zero-copy DMA).
    fn host_ptr(&self, pa: u64, len: u64) -> Option<*mut u8>;
}

/// Byte-addressed block storage backing a virtual disk (e.g. `bdif`, virtio-blk).
pub trait BlockDevice: Send + Sync {
    /// Total capacity in bytes.
    fn size(&self) -> u64;
    /// Reads `buf.len()` bytes starting at byte `offset`. Returns `true` on success.
    fn read(&self, offset: u64, buf: &mut [u8]) -> bool;
    /// Writes `buf` starting at byte `offset`. Returns `true` on success.
    fn write(&self, offset: u64, buf: &[u8]) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Reg(Mutex<u64>, &'static str);
    impl Mmio for Reg {
        fn read(&self, off: u64, _size: u8) -> u64 {
            *self.0.lock().unwrap() + off
        }
        fn write(&self, _off: u64, value: u64, _size: u8) {
            *self.0.lock().unwrap() = value;
        }
        fn name(&self) -> &str {
            self.1
        }
    }

    #[test]
    fn the_bus_finds_windows_by_address() {
        let mut bus = Bus::default();
        bus.add(0x1000, 0x100, Arc::new(Reg(Mutex::new(0), "a")));
        bus.add(0x3000, 0x100, Arc::new(Reg(Mutex::new(0), "b")));
        assert!(bus.write(0x3004, 7, 4));
        assert_eq!(bus.read(0x3008, 4), Some(15));
        assert_eq!(bus.read(0x1000, 4), Some(0));
        assert_eq!(bus.read(0x2000, 4), None);
        assert_eq!(bus.read(0x1100, 4), None, "just past a window");
    }

    #[test]
    fn vmapple_core_devices_wire_cleanly_without_overlap() {
        struct EmptyMem;
        impl GuestMem for EmptyMem {
            fn read(&self, _pa: u64, _buf: &mut [u8]) -> bool { false }
            fn write(&self, _pa: u64, _buf: &[u8]) -> bool { false }
            fn host_ptr(&self, _pa: u64, _len: u64) -> Option<*mut u8> { None }
        }

        let gic = gic::Gic::new(2);
        let mem: Arc<dyn GuestMem> = Arc::new(EmptyMem);
        let uart = pl011::Pl011::new(gic.line(vmapple::INTID_UART), Box::new(|_| {}));
        let rtc = pl031::Pl031::new(gic.line(vmapple::INTID_RTC));
        let gpio = pl061::Pl061::new(gic.line(vmapple::INTID_GPIO));
        let aes = aes::Aes::new(Arc::clone(&mem), gic.line(vmapple::INTID_AES));
        let cfg = cfg::Cfg::new(&cfg::CfgParams { nr_cpus: 2, ..Default::default() });
        let bdif = bdif::Bdif::new(Arc::clone(&mem), None, None);

        let mut bus = Bus::default();
        bus.add(vmapple::CONFIG, cfg::CFG_WINDOW, cfg);
        bus.add(vmapple::GIC_DIST, gic::DIST_SIZE, gic.distributor());
        bus.add(vmapple::GIC_REDIST, gic::REDIST_SIZE, gic.redistributor());
        bus.add(vmapple::GIC_MSI, gic::MSI_SIZE, gic.msi_frame());
        bus.add(vmapple::UART, pl011::PL011_SIZE, uart.clone());
        bus.add(vmapple::RTC, pl031::PL031_SIZE, rtc);
        bus.add(vmapple::GPIO, pl061::PL061_SIZE, gpio.clone());
        bus.add(vmapple::BDOOR, bdif::BDIF_SIZE, bdif);
        bus.add(vmapple::AES_1, aes::AES_SIZE, aes.clone());
        bus.add(vmapple::AES_2, aes::AES_SIZE, aes.secondary());

        // Enable GIC Group 1 + UART SPI 33 via the bus, then inject a byte into PL011.
        assert!(bus.write(vmapple::GIC_DIST, 3, 4));
        assert!(bus.write(vmapple::GIC_DIST + 0x84, 1 << vmapple::IRQ_UART, 4));
        assert!(bus.write(vmapple::GIC_DIST + 0x104, 1 << vmapple::IRQ_UART, 4));
        assert!(gic.icc_write(0, gic::ICC_PMR_EL1, 0xff));
        assert!(gic.icc_write(0, gic::ICC_IGRPEN1_EL1, 1));
        assert!(bus.write(vmapple::UART + 0x38, 1 << 4, 4));

        assert!(uart.receive(b'A'));
        assert!(gic.irq_pending(0));
        assert_eq!(gic.icc_read(0, gic::ICC_IAR1_EL1), Some(vmapple::INTID_UART as u64));
        assert_eq!(bus.read(vmapple::UART, 4), Some(b'A' as u64));
        assert!(gic.icc_write(0, gic::ICC_EOIR1_EL1, vmapple::INTID_UART as u64));
        assert!(!gic.irq_pending(0));

        // Verify AES status, cfg version, bdif status, and GPIO ID via the bus.
        assert_eq!(bus.read(vmapple::AES_1 + 0x0c, 4), Some(0x3f80));
        assert_eq!(bus.read(vmapple::AES_2, 4), Some(0));
        assert_eq!(bus.read(vmapple::CONFIG, 4), Some(2));
        assert_eq!(bus.read(vmapple::BDOOR, 4), Some(1));
        assert_eq!(bus.read(vmapple::GPIO + 0xfe0, 4), Some(0x61));
    }
}

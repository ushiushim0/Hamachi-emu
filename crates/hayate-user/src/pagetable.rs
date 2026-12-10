//! VMSAv8-64 stage-1 page-table builder for the TTBR0 half (16 KB granule, 47-bit VA).
//!
//! Produces descriptor tables in guest RAM that match `hayate_mem::walk::walk` bit-for-bit:
//! three levels (L1 -> L2 -> L3), 2048 entries per 16 KB table (11 index bits per level),
//! `T0SZ = 17`, `TG0 = 16 KB`, `EPD1 = 1` (upper half disabled), and ASID 1 in `TTBR0[63:48]`.

use std::fmt;

use hayate_mem::walk::Regs;

use crate::ram::{Ram, RamError, PAGE_SHIFT, PAGE_SIZE};

/// Number of virtual address bits in the TTBR0 half (`64 - T0SZ`).
pub const VA_BITS: u32 = 47;
/// Exclusive upper bound of valid TTBR0 virtual addresses (`1 << 47`).
pub const VA_LIMIT: u64 = 1u64 << VA_BITS;
/// ASID placed in `TTBR0_EL1[63:48]`.
pub const USER_ASID: u64 = 1;

/// `TCR_EL1` value: `T0SZ = 17` (47-bit VA), `TG0 = 0b10` (16 KB), `EPD1 = 1` (TTBR1 walks
/// disabled), `AS = 1` (16-bit ASID).
pub const TCR_EL1: u64 = 17 | (2 << 14) | (1 << 23) | (1 << 36);

const INDEX_BITS: u32 = PAGE_SHIFT - 3; // 11 bits -> 2048 entries per 16 KB table
const INDEX_MASK: u64 = (1u64 << INDEX_BITS) - 1;
const OUT_ADDR_MASK: u64 = 0x0000_ffff_ffff_ffff & !(PAGE_SIZE - 1);

const DESC_TABLE: u64 = 0b11;
const DESC_PAGE: u64 = 0b11;
const DESC_AP_EL0_RW: u64 = 0b01 << 6;
const DESC_AP_EL0_RO: u64 = 0b11 << 6;
const DESC_AP_EL0_NONE: u64 = 0b10 << 6;
const DESC_AF: u64 = 1 << 10;
const DESC_NG: u64 = 1 << 11;
const DESC_PXN: u64 = 1 << 53;
const DESC_UXN: u64 = 1 << 54;

/// EL0 access permissions for a mapped user page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Perms {
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

impl Perms {
    pub const NONE: Self = Self { read: false, write: false, exec: false };
    pub const RO: Self = Self { read: true, write: false, exec: false };
    pub const RW: Self = Self { read: true, write: true, exec: false };
    pub const RX: Self = Self { read: true, write: false, exec: true };
    pub const RWX: Self = Self { read: true, write: true, exec: true };

    /// Merge two permission sets (most permissive wins), as the kernel does when two ELF
    /// segments share a page.
    pub const fn union(self, other: Self) -> Self {
        Self {
            read: self.read || other.read,
            write: self.write || other.write,
            exec: self.exec || other.exec,
        }
    }

    /// Encode a level-3 16 KB user page descriptor for physical page `pa`.
    fn page_descriptor(self, pa: u64) -> u64 {
        let ap = if self.write {
            DESC_AP_EL0_RW
        } else if self.read {
            DESC_AP_EL0_RO
        } else {
            DESC_AP_EL0_NONE
        };
        let uxn = if self.exec { 0 } else { DESC_UXN };
        (pa & OUT_ADDR_MASK) | DESC_PAGE | ap | DESC_AF | DESC_NG | DESC_PXN | uxn
    }
}

/// Errors returned while constructing stage-1 page tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTableError {
    /// `va`, `pa`, or `len` was not 16 KB aligned.
    Unaligned { va: u64, pa: u64, len: u64 },
    /// Virtual range `[va, va + len)` exceeds the 47-bit TTBR0 address space.
    VaOutOfRange { va: u64, len: u64 },
    /// Physical range `[pa, pa + len)` exceeds 48-bit output address space.
    PaOutOfRange { pa: u64, len: u64 },
    /// Guest RAM allocation or read/write failed.
    Ram(RamError),
}

impl fmt::Display for PageTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            PageTableError::Unaligned { va, pa, len } => {
                write!(f, "page-table map arguments must be 16 KB aligned: va={va:#x}, pa={pa:#x}, len={len:#x}")
            }
            PageTableError::VaOutOfRange { va, len } => {
                write!(f, "virtual range [{va:#x}, +{len:#x}) exceeds 47-bit TTBR0 limit")
            }
            PageTableError::PaOutOfRange { pa, len } => {
                write!(f, "physical range [{pa:#x}, +{len:#x}) exceeds 48-bit output address limit")
            }
            PageTableError::Ram(e) => write!(f, "guest RAM error while building page tables: {e}"),
        }
    }
}

impl std::error::Error for PageTableError {}

impl From<RamError> for PageTableError {
    fn from(e: RamError) -> Self {
        PageTableError::Ram(e)
    }
}

/// Stage-1 TTBR0 page tables (16 KB granule, 47-bit VA, levels 1..=3) stored in guest RAM.
pub struct PageTables {
    root_pa: u64,
}

impl PageTables {
    /// Allocate a fresh, empty level-1 root page table in `ram`.
    pub fn new<R: Ram>(ram: &mut R) -> Result<Self, PageTableError> {
        let root_pa = ram.alloc_page()?;
        Ok(Self { root_pa })
    }

    /// Guest physical address of the level-1 root table.
    pub fn root_pa(&self) -> u64 {
        self.root_pa
    }

    /// Translation registers (`TTBR0_EL1`, `TTBR1_EL1`, `TCR_EL1`) a CPU would load to walk
    /// these tables.
    pub fn regs(&self) -> Regs {
        Regs {
            ttbr0: (USER_ASID << 48) | (self.root_pa & OUT_ADDR_MASK),
            ttbr1: 0,
            tcr: TCR_EL1,
        }
    }

    /// Map the page-aligned range `[va, va + len)` to `[pa, pa + len)` with `perms`.
    ///
    /// Intermediate L2 and L3 tables are allocated from `ram` on demand. Mapping an already-mapped
    /// VA overwrites its L3 descriptor with the new PA and permissions.
    pub fn map<R: Ram>(
        &mut self,
        ram: &mut R,
        va: u64,
        pa: u64,
        len: u64,
        perms: Perms,
    ) -> Result<(), PageTableError> {
        let mask = PAGE_SIZE - 1;
        if (va & mask) != 0 || (pa & mask) != 0 || (len & mask) != 0 {
            return Err(PageTableError::Unaligned { va, pa, len });
        }
        let va_end = va.checked_add(len).ok_or(PageTableError::VaOutOfRange { va, len })?;
        if va_end > VA_LIMIT {
            return Err(PageTableError::VaOutOfRange { va, len });
        }
        let pa_end = pa.checked_add(len).ok_or(PageTableError::PaOutOfRange { pa, len })?;
        if pa_end > (1u64 << 48) {
            return Err(PageTableError::PaOutOfRange { pa, len });
        }

        let mut off = 0u64;
        while off < len {
            self.map_page(ram, va + off, pa + off, perms)?;
            off += PAGE_SIZE;
        }
        Ok(())
    }

    fn map_page<R: Ram>(
        &mut self,
        ram: &mut R,
        va: u64,
        pa: u64,
        perms: Perms,
    ) -> Result<(), PageTableError> {
        // Level 1: bits [46:36]
        let l1_idx = (va >> (PAGE_SHIFT + 2 * INDEX_BITS)) & INDEX_MASK;
        let l2_pa = ensure_next_table(ram, self.root_pa, l1_idx)?;

        // Level 2: bits [35:25]
        let l2_idx = (va >> (PAGE_SHIFT + INDEX_BITS)) & INDEX_MASK;
        let l3_pa = ensure_next_table(ram, l2_pa, l2_idx)?;

        // Level 3: bits [24:14]
        let l3_idx = (va >> PAGE_SHIFT) & INDEX_MASK;
        let desc = perms.page_descriptor(pa);
        ram.write_u64_le(l3_pa + l3_idx * 8, desc)?;
        Ok(())
    }
}

/// Return the next-level table PA at `table_pa[index]`, allocating and linking a new 16 KB table
/// if the entry is currently invalid.
fn ensure_next_table<R: Ram>(ram: &mut R, table_pa: u64, index: u64) -> Result<u64, PageTableError> {
    let entry_pa = table_pa + index * 8;
    let desc = ram.read_u64_le(entry_pa)?;
    if desc & 1 != 0 {
        return Ok(desc & OUT_ADDR_MASK);
    }
    let next_pa = ram.alloc_page()?;
    ram.write_u64_le(entry_pa, (next_pa & OUT_ADDR_MASK) | DESC_TABLE)?;
    Ok(next_pa)
}

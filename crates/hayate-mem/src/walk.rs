//! VMSAv8-64 stage 1 translation, as the guest's MMU would do it: the tables are in guest RAM and
//! the walk reads them through [`PhysMem`]. Covers the 4 KB, 16 KB and 64 KB granules (macOS uses
//! 16 KB), TTBR0/TTBR1 by the VA's top bits, block and page descriptors, the access permissions
//! (AP[2:1], UXN, PXN, hierarchical APTable/UXNTable/PXNTable), the access flag, and 52-bit-free
//! output addresses. Not here: stage 2, contiguous-hint use, HA/HD hardware updates (macOS manages
//! AF and dirty bits in software on this machine).

/// Where the tables live: reads of guest physical memory.
pub trait PhysMem {
    /// The 8-byte descriptor at a guest physical address, or None outside RAM.
    fn read_u64(&self, pa: u64) -> Option<u64>;
}

/// The translation registers the walk needs (EL1&0 regime).
#[derive(Clone, Copy, Debug, Default)]
pub struct Regs {
    pub ttbr0: u64,
    pub ttbr1: u64,
    pub tcr: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Exec,
}

/// What a successful walk found: the page's physical address and the permissions both ELs have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    /// Physical address of the byte at the VA.
    pub pa: u64,
    /// Size of the block or page the descriptor maps (log2).
    pub size_log2: u32,
    pub el0_read: bool,
    pub el0_write: bool,
    pub el0_exec: bool,
    pub el1_read: bool,
    pub el1_write: bool,
    pub el1_exec: bool,
    /// nG: the mapping belongs to the current ASID only.
    pub non_global: bool,
}

impl Mapping {
    pub fn allows(&self, el: u8, acc: Access) -> bool {
        match (el, acc) {
            (0, Access::Read) => self.el0_read,
            (0, Access::Write) => self.el0_write,
            (0, Access::Exec) => self.el0_exec,
            (_, Access::Read) => self.el1_read,
            (_, Access::Write) => self.el1_write,
            (_, Access::Exec) => self.el1_exec,
        }
    }
}

/// A walk that did not find a mapping: the fault status the guest's abort reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The VA is outside both TTBRs' ranges (or its region's walks are disabled): level 0.
    AddressSize,
    Translation { level: u8 },
    AccessFlag { level: u8 },
    Permission { level: u8 },
    /// A table read outside RAM (synchronous external abort on the walk).
    External { level: u8 },
}

impl Fault {
    /// The DFSC/IFSC value for ESR_ELx.
    pub fn fsc(&self) -> u32 {
        match *self {
            Fault::AddressSize => 0x00,
            Fault::Translation { level } => 0x04 + level as u32,
            Fault::AccessFlag { level } => 0x08 + level as u32,
            Fault::Permission { level } => 0x0c + level as u32,
            Fault::External { level } => 0x14 + level as u32,
        }
    }
}

/// One half's geometry, from TCR_EL1.
#[derive(Clone, Copy, Debug)]
struct Half {
    txsz: u32,
    granule_log2: u32,
    disabled: bool,
    base: u64,
}

fn half(regs: &Regs, upper: bool) -> Half {
    let tcr = regs.tcr;
    if !upper {
        let tg0 = (tcr >> 14) & 3; // 00: 4K, 01: 64K, 10: 16K
        Half {
            txsz: (tcr & 0x3f) as u32,
            granule_log2: match tg0 {
                1 => 16,
                2 => 14,
                _ => 12,
            },
            disabled: (tcr >> 7) & 1 == 1, // EPD0
            base: regs.ttbr0 & 0x0000_ffff_ffff_fffe,
        }
    } else {
        let tg1 = (tcr >> 30) & 3; // 01: 16K, 10: 4K, 11: 64K
        Half {
            txsz: ((tcr >> 16) & 0x3f) as u32,
            granule_log2: match tg1 {
                1 => 14,
                3 => 16,
                _ => 12,
            },
            disabled: (tcr >> 23) & 1 == 1, // EPD1
            base: regs.ttbr1 & 0x0000_ffff_ffff_fffe,
        }
    }
}

/// The ASID that tags a VA's non-global entries (TCR.A1 picks TTBR0's or TTBR1's), 16 bits wide
/// when TCR.AS is set.
pub fn asid(regs: &Regs) -> u16 {
    let from = if (regs.tcr >> 22) & 1 == 1 { regs.ttbr1 } else { regs.ttbr0 };
    let a = (from >> 48) as u16;
    if (regs.tcr >> 36) & 1 == 1 {
        a
    } else {
        a & 0xff
    }
}

/// Translate `va`. `tbi` folds TCR.TBI0/TBI1 (top byte ignored) in.
pub fn walk(mem: &dyn PhysMem, regs: &Regs, va: u64) -> Result<Mapping, Fault> {
    walk_run(mem, regs, va, 0, 0).map(|(m, _, _)| m)
}

/// Like [`walk`], and for a leaf page descriptor (level 3) also scans up to `max_before` /
/// `max_after` adjacent entries in the same L3 table for physically contiguous pages with identical
/// permissions, AF, and nG bits. Returns `(mapping, before_pages, after_pages)`.
pub fn walk_run(mem: &dyn PhysMem, regs: &Regs, va: u64, max_before: usize, max_after: usize) -> Result<(Mapping, usize, usize), Fault> {
    let upper = (va >> 55) & 1 == 1;
    let h = half(regs, upper);
    let tbi = if upper { (regs.tcr >> 38) & 1 } else { (regs.tcr >> 37) & 1 } == 1;
    let va = if tbi {
        if upper {
            va | 0xff00_0000_0000_0000
        } else {
            va & 0x00ff_ffff_ffff_ffff
        }
    } else {
        va
    };
    let in_bits = 64 - h.txsz.clamp(12, 48);
    // The VA's bits above the range must all equal the half's (all ones above, all zeros below).
    let top = va >> in_bits;
    let ok_top = if upper { top == (u64::MAX >> in_bits) } else { top == 0 };
    if !ok_top || h.disabled {
        return Err(Fault::AddressSize);
    }
    let g = h.granule_log2;
    let stride = g - 3; // index bits a level resolves
    // Levels: the last resolves bits [g + stride - 1 : g]; count up until the input bits are covered.
    let levels = (in_bits - g).div_ceil(stride);
    let start_level = 4 - levels; // 0..=3
    let mut table = h.base;
    let (mut ap_table_no_el0, mut ap_table_ro, mut uxn_table, mut pxn_table) = (false, false, false, false);
    for level in start_level..=3 {
        let shift = g + stride * (3 - level);
        let bits = if level == start_level { in_bits - shift } else { stride };
        let index = (va >> shift) & ((1u64 << bits) - 1);
        let desc = mem.read_u64(table + index * 8).ok_or(Fault::External { level: level as u8 })?;
        let lv = level as u8;
        if desc & 1 == 0 {
            return Err(Fault::Translation { level: lv });
        }
        let is_table = desc & 2 != 0 && level < 3;
        let out_mask = 0x0000_ffff_ffff_ffffu64 & !((1u64 << g) - 1);
        if is_table {
            // Hierarchical controls: APTable[62:61], UXNTable[60], PXNTable[59].
            ap_table_no_el0 |= (desc >> 61) & 1 == 1;
            ap_table_ro |= (desc >> 62) & 1 == 1;
            uxn_table |= (desc >> 60) & 1 == 1;
            pxn_table |= (desc >> 59) & 1 == 1;
            table = desc & out_mask;
            continue;
        }
        // A block (levels 1-2, bit 1 clear) or a page (level 3, bit 1 set).
        if level == 3 && desc & 2 == 0 {
            return Err(Fault::Translation { level: lv });
        }
        if level < 3 && desc & 2 != 0 {
            unreachable!();
        }
        if desc & (1 << 10) == 0 {
            return Err(Fault::AccessFlag { level: lv });
        }
        let size_log2 = shift;
        let pa = (desc & out_mask & !((1u64 << size_log2) - 1)) | (va & ((1u64 << size_log2) - 1));
        let ap = (desc >> 6) & 3; // AP[2:1]
        let el0_access = ap & 1 == 1 && !ap_table_no_el0;
        let read_only = ap & 2 == 2 || ap_table_ro;
        let uxn = (desc >> 54) & 1 == 1 || uxn_table;
        let pxn = (desc >> 53) & 1 == 1 || pxn_table;
        let el0_write_possible = el0_access && !read_only;
        let mut before = 0usize;
        let mut after = 0usize;
        if level == 3 && (max_before > 0 || max_after > 0) {
            const SAME_ATTR: u64 = 3 | (3 << 6) | (1 << 10) | (1 << 11) | (1 << 53) | (1 << 54);
            let page = 1u64 << g;
            let base_pa = desc & out_mask;
            let base_attr = desc & SAME_ATTR;
            let table_entries = 1u64 << bits;
            for k in 1..=max_before {
                let ku = k as u64;
                if index < ku {
                    break;
                }
                let Some(d) = mem.read_u64(table + (index - ku) * 8) else { break };
                if d & SAME_ATTR == base_attr && (d & out_mask) == base_pa.wrapping_sub(ku * page) {
                    before = k;
                } else {
                    break;
                }
            }
            for k in 1..=max_after {
                let ku = k as u64;
                if index + ku >= table_entries {
                    break;
                }
                let Some(d) = mem.read_u64(table + (index + ku) * 8) else { break };
                if d & SAME_ATTR == base_attr && (d & out_mask) == base_pa.wrapping_add(ku * page) {
                    after = k;
                } else {
                    break;
                }
            }
        }
        return Ok((
            Mapping {
                pa,
                size_log2,
                el0_read: el0_access,
                el0_write: el0_write_possible,
                el0_exec: !uxn,
                el1_read: true,
                el1_write: !read_only,
                // A page EL0 can write is never EL1-executable (WXN-style rule of the architecture for
                // EL0-writable memory), and PXN forbids it outright.
                el1_exec: !pxn && !el0_write_possible,
                non_global: (desc >> 11) & 1 == 1,
            },
            before,
            after,
        ));
    }
    Err(Fault::Translation { level: 3 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Ram(HashMap<u64, u64>);
    impl PhysMem for Ram {
        fn read_u64(&self, pa: u64) -> Option<u64> {
            Some(*self.0.get(&pa).unwrap_or(&0))
        }
    }

    // 16 KB granule, 47-bit user VA (T0SZ 17): levels 0..3, level 0 resolves 1 bit.
    fn regs16k() -> Regs {
        Regs { ttbr0: 0x1000_0000, ttbr1: 0x2000_0000, tcr: 17 | (2 << 14) | (25 << 16) | (1 << 30) }
    }

    #[test]
    fn a_16k_page_maps_with_its_permissions() {
        let mut m = HashMap::new();
        let va = 0x1_2345_6789u64;
        let g = 14;
        let idx = |level: u32| (va >> (g + 11 * (3 - level))) & 0x7ff;
        // 47 bits of VA over 16 KB pages: three levels, starting at level 1 (bits 46:36).
        let (l1, l2, l3) = (0x1000_0000u64, 0x1000_8000u64, 0x1000_c000u64);
        m.insert(l1 + idx(1) * 8, l2 | 3);
        m.insert(l2 + idx(2) * 8, l3 | 3);
        // page at PA 0x8000_0000, AF, AP=01 (EL1 rw, EL0 rw), UXN clear, PXN set, nG
        m.insert(l3 + idx(3) * 8, 0x8000_0000 | 3 | (1 << 10) | (1 << 6) | (1 << 53) | (1 << 11));
        let r = walk(&Ram(m), &regs16k(), va).unwrap();
        assert_eq!(r.pa, 0x8000_0000 | (va & 0x3fff));
        assert_eq!(r.size_log2, 14);
        assert!(r.el0_read && r.el0_write && r.el0_exec && r.el1_read && r.el1_write && !r.el1_exec && r.non_global);
    }

    #[test]
    fn a_missing_entry_is_a_translation_fault_at_its_level() {
        let m = HashMap::new();
        assert_eq!(walk(&Ram(m), &regs16k(), 0x4000), Err(Fault::Translation { level: 1 }));
    }

    #[test]
    fn a_va_outside_the_range_is_an_address_size_fault() {
        assert_eq!(walk(&Ram(HashMap::new()), &regs16k(), 1 << 50), Err(Fault::AddressSize));
    }
}

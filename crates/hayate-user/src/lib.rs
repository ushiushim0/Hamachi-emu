//! User-mode guest loader for Hayate.
//!
//! Prepares a static AArch64 Linux executable to run under Hayate's translator with guest memory
//! addressed through the guest's own VMSAv8-64 stage-1 page tables (16 KB granule, 47-bit VA):
//!
//! - [`ram`]: [`Ram`] trait extending `hayate_mem::walk::PhysMem`, [`VecRam`] for cross-platform
//!   tests, and (on Unix) [`GuestRam`] backed by a Linux `memfd` + `MAP_SHARED` host mapping.
//! - [`pagetable`]: [`PageTables`] builder producing 16 KB L1–L3 tables matching
//!   `hayate_mem::walk::walk`.
//! - [`elf`]: [`load_elf`] for 64-bit little-endian AArch64 `ET_EXEC` and static-PIE `ET_DYN`
//!   images.
//! - [`stack`]: [`setup_stack`] for the 8 MB user stack and Linux `argc`/`argv`/`envp`/`auxv`
//!   startup frame.

pub mod elf;
pub mod pagetable;
pub mod ram;
pub mod stack;

pub use elf::{load_elf, ElfError, Loaded, PIE_LOAD_BASE};
pub use pagetable::{PageTableError, PageTables, Perms, TCR_EL1, USER_ASID, VA_BITS, VA_LIMIT};
#[cfg(unix)]
pub use ram::GuestRam;
pub use ram::{Ram, RamError, VecRam, PAGE_SHIFT, PAGE_SIZE};
pub use stack::{
    setup_stack, AuxvInfo, StackError, AT_ENTRY, AT_HWCAP, AT_HWCAP2, AT_NULL, AT_PAGESZ, AT_PHDR,
    AT_PHENT, AT_PHNUM, AT_RANDOM, STACK_BOTTOM, STACK_SIZE, STACK_TOP,
};

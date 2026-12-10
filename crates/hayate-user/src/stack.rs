//! Initial Linux AArch64 user stack setup (`argc`, `argv`, `envp`, `auxv`).
//!
//! Maps an 8 MB RW non-executable stack below [`STACK_TOP`] (`0x7f_ffff_c000`) and populates the
//! standard Linux process startup frame with 16-byte SP alignment.

use std::fmt;

use crate::elf::Loaded;
use crate::pagetable::{PageTableError, PageTables, Perms};
use crate::ram::{Ram, RamError, PAGE_SHIFT, PAGE_SIZE};

/// Top of the user stack (exclusive, 16 KB aligned).
pub const STACK_TOP: u64 = 0x7f_ffff_c000;
/// Size of the mapped user stack (8 MiB).
pub const STACK_SIZE: u64 = 8 * 1024 * 1024;
/// Bottom of the user stack (inclusive).
pub const STACK_BOTTOM: u64 = STACK_TOP - STACK_SIZE;

// Standard Linux auxiliary vector types (`uapi/linux/auxvec.h`).
pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_ENTRY: u64 = 9;
pub const AT_HWCAP: u64 = 16;
pub const AT_RANDOM: u64 = 25;
pub const AT_HWCAP2: u64 = 26;

/// Default 16 bytes written for `AT_RANDOM` when the caller does not supply custom bytes.
const DEFAULT_RANDOM: [u8; 16] = [
    0x68, 0x61, 0x79, 0x61, 0x74, 0x65, 0x2d, 0x75,
    0x73, 0x65, 0x72, 0x2d, 0x72, 0x6e, 0x64, 0x01,
];

/// Auxiliary vector parameters passed to [`setup_stack`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuxvInfo {
    pub phdr: u64,
    pub phent: u64,
    pub phnum: u64,
    pub entry: u64,
    pub hwcap: u64,
    pub hwcap2: u64,
    /// 16 bytes for `AT_RANDOM`; uses deterministic non-zero bytes if `None`.
    pub random: Option<[u8; 16]>,
    /// Additional `(type, value)` pairs emitted before `AT_NULL`.
    pub extra: Vec<(u64, u64)>,
}

impl AuxvInfo {
    /// Build an [`AuxvInfo`] from a [`Loaded`] ELF plus `AT_HWCAP` / `AT_HWCAP2`.
    pub fn from_loaded(loaded: &Loaded, hwcap: u64, hwcap2: u64) -> Self {
        Self {
            phdr: loaded.phdr_va,
            phent: loaded.phent as u64,
            phnum: loaded.phnum as u64,
            entry: loaded.entry,
            hwcap,
            hwcap2,
            random: None,
            extra: Vec::new(),
        }
    }
}

/// Errors returned while setting up the user stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackError {
    /// `argv`, `envp`, and `auxv` exceeded the 8 MB stack size.
    Overflow,
    /// Guest RAM allocation or write failed.
    Ram(RamError),
    /// Page-table mapping failed.
    PageTable(PageTableError),
}

impl fmt::Display for StackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            StackError::Overflow => write!(f, "initial arguments/environment overflow the 8 MB stack"),
            StackError::Ram(e) => write!(f, "guest RAM error while setting up stack: {e}"),
            StackError::PageTable(e) => write!(f, "page-table error while setting up stack: {e}"),
        }
    }
}

impl std::error::Error for StackError {}

impl From<RamError> for StackError {
    fn from(e: RamError) -> Self {
        StackError::Ram(e)
    }
}

impl From<PageTableError> for StackError {
    fn from(e: PageTableError) -> Self {
        StackError::PageTable(e)
    }
}

/// Map an 8 MB RW non-executable stack below [`STACK_TOP`] (`0x7f_ffff_c000`), write the Linux
/// `argc` / `argv` / `envp` / `auxv` initial frame with 16-byte SP alignment, and return the
/// initial stack pointer.
pub fn setup_stack<R: Ram>(
    ram: &mut R,
    tables: &mut PageTables,
    argv: &[&str],
    envp: &[&str],
    auxv_extra: &AuxvInfo,
) -> Result<u64, StackError> {
    let page_count = (STACK_SIZE / PAGE_SIZE) as usize;
    let mut stack_pas = Vec::with_capacity(page_count);
    for i in 0..page_count {
        let pa = ram.alloc_page()?;
        let va = STACK_BOTTOM + (i as u64) * PAGE_SIZE;
        tables.map(ram, va, pa, PAGE_SIZE, Perms::RW)?;
        stack_pas.push(pa);
    }

    let mut cursor = STACK_TOP;

    // Push envp strings (high to low) and record their VAs in original order.
    let mut envp_vas = vec![0u64; envp.len()];
    for (i, s) in envp.iter().enumerate().rev() {
        let len = (s.len() + 1) as u64;
        cursor = cursor.checked_sub(len).ok_or(StackError::Overflow)?;
        if cursor < STACK_BOTTOM {
            return Err(StackError::Overflow);
        }
        write_stack_bytes(ram, &stack_pas, cursor, s.as_bytes())?;
        write_stack_bytes(ram, &stack_pas, cursor + s.len() as u64, &[0])?;
        envp_vas[i] = cursor;
    }

    // Push argv strings (high to low) and record their VAs in original order.
    let mut argv_vas = vec![0u64; argv.len()];
    for (i, s) in argv.iter().enumerate().rev() {
        let len = (s.len() + 1) as u64;
        cursor = cursor.checked_sub(len).ok_or(StackError::Overflow)?;
        if cursor < STACK_BOTTOM {
            return Err(StackError::Overflow);
        }
        write_stack_bytes(ram, &stack_pas, cursor, s.as_bytes())?;
        write_stack_bytes(ram, &stack_pas, cursor + s.len() as u64, &[0])?;
        argv_vas[i] = cursor;
    }

    // Push 16 random bytes for AT_RANDOM (16-byte aligned).
    cursor = (cursor & !15u64).checked_sub(16).ok_or(StackError::Overflow)?;
    if cursor < STACK_BOTTOM {
        return Err(StackError::Overflow);
    }
    let random_va = cursor;
    let random_bytes = auxv_extra.random.unwrap_or(DEFAULT_RANDOM);
    write_stack_bytes(ram, &stack_pas, random_va, &random_bytes)?;

    // Build auxiliary vector.
    let mut auxv: Vec<(u64, u64)> = Vec::with_capacity(9 + auxv_extra.extra.len());
    auxv.push((AT_PHDR, auxv_extra.phdr));
    auxv.push((AT_PHENT, auxv_extra.phent));
    auxv.push((AT_PHNUM, auxv_extra.phnum));
    auxv.push((AT_PAGESZ, PAGE_SIZE));
    auxv.push((AT_ENTRY, auxv_extra.entry));
    auxv.push((AT_HWCAP, auxv_extra.hwcap));
    auxv.push((AT_RANDOM, random_va));
    auxv.push((AT_HWCAP2, auxv_extra.hwcap2));
    auxv.extend_from_slice(&auxv_extra.extra);
    auxv.push((AT_NULL, 0));

    // Structured frame: argc + argv pointers + NULL + envp pointers + NULL + auxv pairs.
    let words = 1 + argv.len() + 1 + envp.len() + 1 + auxv.len() * 2;
    let frame_bytes = (words as u64)
        .checked_mul(8)
        .ok_or(StackError::Overflow)?;
    let sp = cursor.checked_sub(frame_bytes).ok_or(StackError::Overflow)? & !15u64;
    if sp < STACK_BOTTOM {
        return Err(StackError::Overflow);
    }

    let mut pos = sp;
    let mut push_u64 = |ram: &mut R, val: u64| -> Result<(), StackError> {
        write_stack_bytes(ram, &stack_pas, pos, &val.to_le_bytes())?;
        pos += 8;
        Ok(())
    };

    push_u64(ram, argv.len() as u64)?;
    for &va in &argv_vas {
        push_u64(ram, va)?;
    }
    push_u64(ram, 0)?;
    for &va in &envp_vas {
        push_u64(ram, va)?;
    }
    push_u64(ram, 0)?;
    for &(kind, val) in &auxv {
        push_u64(ram, kind)?;
        push_u64(ram, val)?;
    }

    Ok(sp)
}

fn write_stack_bytes<R: Ram>(
    ram: &mut R,
    stack_pas: &[u64],
    mut va: u64,
    mut data: &[u8],
) -> Result<(), StackError> {
    while !data.is_empty() {
        let rel = va - STACK_BOTTOM;
        let page_idx = (rel >> PAGE_SHIFT) as usize;
        let page_off = rel & (PAGE_SIZE - 1);
        let chunk = ((PAGE_SIZE - page_off) as usize).min(data.len());
        ram.write(stack_pas[page_idx] + page_off, &data[..chunk])?;
        va += chunk as u64;
        data = &data[chunk..];
    }
    Ok(())
}

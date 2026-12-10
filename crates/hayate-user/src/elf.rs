//! Minimal 64-bit little-endian AArch64 static ELF loader (`ET_EXEC` and static-PIE `ET_DYN`).
//!
//! Loads `PT_LOAD` segments into guest physical pages allocated from [`Ram`], merges permissions
//! when two segments share a 16 KB page (most permissive wins), and maps them into [`PageTables`].

use std::collections::BTreeMap;
use std::fmt;

use crate::pagetable::{PageTableError, PageTables, Perms};
use crate::ram::{Ram, RamError, PAGE_SIZE};

/// Fixed load bias for static-PIE (`ET_DYN`) executables (16 GiB).
pub const PIE_LOAD_BASE: u64 = 0x4000_0000_0;

const ELF_MAGIC: [u8; 4] = *b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_AARCH64: u16 = 183;

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;

const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

const EHDR_SIZE: usize = 64;
const PHDR_MIN_SIZE: usize = 56;

/// Metadata reported after loading an ELF into guest memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// Virtual address of the entry point (`e_entry + load_bias`).
    pub entry: u64,
    /// Virtual address of the program header table in guest memory (0 if not mapped).
    pub phdr_va: u64,
    /// Size of each program header entry (`e_phentsize`).
    pub phent: u16,
    /// Number of program headers (`e_phnum`).
    pub phnum: u16,
    /// Highest mapped virtual address (16 KB page-aligned), suitable as initial `brk`.
    pub brk: u64,
}

/// Errors returned while parsing or loading an ELF image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    /// The input slice is too short to contain an ELF64 header.
    TooShort,
    /// Missing `\x7fELF` magic bytes.
    BadMagic,
    /// Not a 64-bit ELF (`EI_CLASS != 2`).
    UnsupportedClass(u8),
    /// Not little-endian (`EI_DATA != 1`).
    UnsupportedEndian(u8),
    /// Neither `ET_EXEC` nor `ET_DYN`.
    UnsupportedType(u16),
    /// Not AArch64 (`e_machine != 183`).
    UnsupportedMachine(u16),
    /// Dynamic executable containing a `PT_INTERP` segment (only static / static-PIE supported).
    HasInterpreter,
    /// Program header table offset/size is malformed or out of bounds.
    InvalidPhdrTable,
    /// A `PT_LOAD` segment has `p_filesz > p_memsz`, overflows VA, or extends past the file.
    InvalidSegment,
    /// The ELF contains no non-empty `PT_LOAD` segments.
    NoLoadSegments,
    /// Guest RAM allocation or write failed.
    Ram(RamError),
    /// Page-table mapping failed.
    PageTable(PageTableError),
}

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            ElfError::TooShort => write!(f, "ELF image is shorter than the 64-byte ELF64 header"),
            ElfError::BadMagic => write!(f, "invalid ELF magic bytes"),
            ElfError::UnsupportedClass(c) => write!(f, "unsupported ELF class {c} (expected 64-bit)"),
            ElfError::UnsupportedEndian(e) => write!(f, "unsupported ELF endianness {e} (expected little-endian)"),
            ElfError::UnsupportedType(t) => write!(f, "unsupported ELF type {t} (expected ET_EXEC or ET_DYN)"),
            ElfError::UnsupportedMachine(m) => write!(f, "unsupported ELF machine {m} (expected EM_AARCH64=183)"),
            ElfError::HasInterpreter => write!(f, "ELF has a PT_INTERP segment; only static binaries are supported"),
            ElfError::InvalidPhdrTable => write!(f, "malformed or out-of-bounds program header table"),
            ElfError::InvalidSegment => write!(f, "invalid PT_LOAD segment bounds"),
            ElfError::NoLoadSegments => write!(f, "ELF has no non-empty PT_LOAD segments"),
            ElfError::Ram(e) => write!(f, "guest RAM error while loading ELF: {e}"),
            ElfError::PageTable(e) => write!(f, "page-table error while loading ELF: {e}"),
        }
    }
}

impl std::error::Error for ElfError {}

impl From<RamError> for ElfError {
    fn from(e: RamError) -> Self {
        ElfError::Ram(e)
    }
}

impl From<PageTableError> for ElfError {
    fn from(e: PageTableError) -> Self {
        ElfError::PageTable(e)
    }
}

#[derive(Clone, Copy, Debug)]
struct Phdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
}

fn read_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

/// Parse a 64-bit little-endian AArch64 static ELF (`ET_EXEC` or static-PIE `ET_DYN`), allocate
/// physical pages from `ram`, copy initialized bytes and zero BSS, and map all segments into
/// `tables`.
///
/// Segments that are not 16 KB aligned may share a 16 KB page; in that case the shared page
/// receives the union of their permissions (most permissive wins).
pub fn load_elf<R: Ram>(
    ram: &mut R,
    tables: &mut PageTables,
    bytes: &[u8],
) -> Result<Loaded, ElfError> {
    if bytes.len() < EHDR_SIZE {
        return Err(ElfError::TooShort);
    }
    if bytes[0..4] != ELF_MAGIC {
        return Err(ElfError::BadMagic);
    }
    if bytes[4] != ELFCLASS64 {
        return Err(ElfError::UnsupportedClass(bytes[4]));
    }
    if bytes[5] != ELFDATA2LSB {
        return Err(ElfError::UnsupportedEndian(bytes[5]));
    }

    let e_type = read_u16(bytes, 16);
    let load_bias = match e_type {
        ET_EXEC => 0u64,
        ET_DYN => PIE_LOAD_BASE,
        other => return Err(ElfError::UnsupportedType(other)),
    };
    let e_machine = read_u16(bytes, 18);
    if e_machine != EM_AARCH64 {
        return Err(ElfError::UnsupportedMachine(e_machine));
    }

    let e_entry = read_u64(bytes, 24);
    let e_phoff = read_u64(bytes, 32);
    let e_phentsize = read_u16(bytes, 54);
    let e_phnum = read_u16(bytes, 56);

    if (e_phentsize as usize) < PHDR_MIN_SIZE {
        return Err(ElfError::InvalidPhdrTable);
    }
    let phdr_table_size = (e_phnum as u64)
        .checked_mul(e_phentsize as u64)
        .ok_or(ElfError::InvalidPhdrTable)?;
    let phdr_table_end = e_phoff
        .checked_add(phdr_table_size)
        .ok_or(ElfError::InvalidPhdrTable)?;
    if phdr_table_end > bytes.len() as u64 {
        return Err(ElfError::InvalidPhdrTable);
    }

    let mut phdrs = Vec::with_capacity(e_phnum as usize);
    for i in 0..e_phnum as usize {
        let off = e_phoff as usize + i * e_phentsize as usize;
        let ph = Phdr {
            p_type: read_u32(bytes, off),
            p_flags: read_u32(bytes, off + 4),
            p_offset: read_u64(bytes, off + 8),
            p_vaddr: read_u64(bytes, off + 16),
            p_filesz: read_u64(bytes, off + 32),
            p_memsz: read_u64(bytes, off + 40),
        };
        if ph.p_type == PT_INTERP {
            return Err(ElfError::HasInterpreter);
        }
        phdrs.push(ph);
    }

    // Track allocated pages: va_page -> (pa_page, merged_perms).
    let mut mapped_pages: BTreeMap<u64, (u64, Perms)> = BTreeMap::new();
    let mut pt_phdr_va: Option<u64> = None;
    let mut phdr_from_load_va: Option<u64> = None;
    let mut highest_va: u64 = 0;

    for ph in &phdrs {
        if ph.p_type == PT_PHDR {
            pt_phdr_va = Some(ph.p_vaddr.checked_add(load_bias).ok_or(ElfError::InvalidSegment)?);
            continue;
        }
        if ph.p_type != PT_LOAD || ph.p_memsz == 0 {
            continue;
        }
        if ph.p_filesz > ph.p_memsz {
            return Err(ElfError::InvalidSegment);
        }
        let file_end = ph
            .p_offset
            .checked_add(ph.p_filesz)
            .ok_or(ElfError::InvalidSegment)?;
        if file_end > bytes.len() as u64 {
            return Err(ElfError::InvalidSegment);
        }

        let seg_va = ph.p_vaddr.checked_add(load_bias).ok_or(ElfError::InvalidSegment)?;
        let seg_end = seg_va.checked_add(ph.p_memsz).ok_or(ElfError::InvalidSegment)?;
        let page_start = seg_va & !(PAGE_SIZE - 1);
        let page_end = seg_end
            .checked_add(PAGE_SIZE - 1)
            .ok_or(ElfError::InvalidSegment)?
            & !(PAGE_SIZE - 1);

        let perms = Perms {
            read: ph.p_flags & PF_R != 0,
            write: ph.p_flags & PF_W != 0,
            exec: ph.p_flags & PF_X != 0,
        };

        let mut va_page = page_start;
        while va_page < page_end {
            if let Some(entry) = mapped_pages.get_mut(&va_page) {
                entry.1 = entry.1.union(perms);
            } else {
                let pa_page = ram.alloc_page()?;
                mapped_pages.insert(va_page, (pa_page, perms));
            }
            va_page += PAGE_SIZE;
        }

        // Copy file-backed bytes across page boundaries.
        let src = &bytes[ph.p_offset as usize..file_end as usize];
        write_to_pages(ram, &mapped_pages, seg_va, src)?;

        // Zero the BSS tail [p_filesz..p_memsz].
        let bss_len = ph.p_memsz - ph.p_filesz;
        if bss_len > 0 {
            zero_in_pages(ram, &mapped_pages, seg_va + ph.p_filesz, bss_len)?;
        }

        if phdr_from_load_va.is_none()
            && ph.p_offset <= e_phoff
            && phdr_table_end <= ph.p_offset + ph.p_filesz
        {
            phdr_from_load_va = Some(seg_va + (e_phoff - ph.p_offset));
        }

        if page_end > highest_va {
            highest_va = page_end;
        }
    }

    if mapped_pages.is_empty() {
        return Err(ElfError::NoLoadSegments);
    }

    for (&va_page, &(pa_page, perms)) in &mapped_pages {
        tables.map(ram, va_page, pa_page, PAGE_SIZE, perms)?;
    }

    let entry = e_entry.checked_add(load_bias).ok_or(ElfError::InvalidSegment)?;
    let phdr_va = pt_phdr_va.or(phdr_from_load_va).unwrap_or(0);

    Ok(Loaded {
        entry,
        phdr_va,
        phent: e_phentsize,
        phnum: e_phnum,
        brk: highest_va,
    })
}

fn write_to_pages<R: Ram>(
    ram: &mut R,
    pages: &BTreeMap<u64, (u64, Perms)>,
    mut va: u64,
    mut data: &[u8],
) -> Result<(), ElfError> {
    while !data.is_empty() {
        let va_page = va & !(PAGE_SIZE - 1);
        let page_off = va & (PAGE_SIZE - 1);
        let (pa_page, _) = pages[&va_page];
        let chunk = ((PAGE_SIZE - page_off) as usize).min(data.len());
        ram.write(pa_page + page_off, &data[..chunk])?;
        va += chunk as u64;
        data = &data[chunk..];
    }
    Ok(())
}

fn zero_in_pages<R: Ram>(
    ram: &mut R,
    pages: &BTreeMap<u64, (u64, Perms)>,
    mut va: u64,
    mut rem: u64,
) -> Result<(), ElfError> {
    while rem > 0 {
        let va_page = va & !(PAGE_SIZE - 1);
        let page_off = va & (PAGE_SIZE - 1);
        let (pa_page, _) = pages[&va_page];
        let chunk = (PAGE_SIZE - page_off).min(rem) as usize;
        ram.write_zeroes(pa_page + page_off, chunk)?;
        va += chunk as u64;
        rem -= chunk as u64;
    }
    Ok(())
}

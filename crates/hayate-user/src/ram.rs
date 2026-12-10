//! Guest physical RAM abstractions: a [`Ram`] trait extending [`PhysMem`], an in-memory
//! [`VecRam`] backing for cross-platform tests, and (on Unix) [`GuestRam`] backed by a Linux
//! `memfd` with a host `MAP_SHARED` mapping.

use std::fmt;

use hayate_mem::walk::PhysMem;

/// Guest page size shift (16 KB granule, matching macOS and `hayate-mem`).
pub const PAGE_SHIFT: u32 = 14;
/// Guest page size in bytes (16 KB).
pub const PAGE_SIZE: u64 = 1 << PAGE_SHIFT;

/// Errors returned by guest RAM allocation and access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RamError {
    /// The bump allocator has no more physical pages available.
    OutOfMemory,
    /// An access fell outside `[ram_pa, ram_pa + size)`.
    OutOfBounds { pa: u64, len: usize },
    /// A physical base address or size was not 16 KB page-aligned (or size was zero).
    Misaligned { pa: u64, size: usize },
    /// An underlying OS call (`memfd_create`, `ftruncate`, `mmap`) failed with this errno.
    Os(i32),
}

impl fmt::Display for RamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            RamError::OutOfMemory => write!(f, "guest RAM out of memory"),
            RamError::OutOfBounds { pa, len } => {
                write!(f, "guest physical access out of bounds: pa={pa:#x}, len={len:#x}")
            }
            RamError::Misaligned { pa, size } => {
                write!(f, "guest RAM base/size must be non-zero and 16 KB aligned: pa={pa:#x}, size={size:#x}")
            }
            RamError::Os(e) => write!(f, "OS error {e}"),
        }
    }
}

impl std::error::Error for RamError {}

/// Backing store for guest physical RAM.
///
/// Extends [`PhysMem`] so any implementation can be passed directly to `hayate_mem::walk::walk`.
pub trait Ram: PhysMem {
    /// Guest physical base address of RAM.
    fn base_pa(&self) -> u64;

    /// Total size of guest RAM in bytes.
    fn size(&self) -> u64;

    /// Allocate one zero-initialized 16 KB physical page and return its guest physical address.
    fn alloc_page(&mut self) -> Result<u64, RamError>;

    /// Copy `dst.len()` bytes starting at guest physical address `pa` into `dst`.
    fn read(&self, pa: u64, dst: &mut [u8]) -> Result<(), RamError>;

    /// Copy `src` into guest physical memory starting at `pa`.
    fn write(&mut self, pa: u64, src: &[u8]) -> Result<(), RamError>;

    /// Read a little-endian `u64` from guest physical address `pa`.
    fn read_u64_le(&self, pa: u64) -> Result<u64, RamError> {
        let mut buf = [0u8; 8];
        self.read(pa, &mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    /// Write a little-endian `u64` to guest physical address `pa`.
    fn write_u64_le(&mut self, pa: u64, val: u64) -> Result<(), RamError> {
        self.write(pa, &val.to_le_bytes())
    }

    /// Zero `len` bytes starting at guest physical address `pa`.
    fn write_zeroes(&mut self, pa: u64, len: usize) -> Result<(), RamError> {
        const ZEROS: [u8; 4096] = [0u8; 4096];
        let mut cur = pa;
        let mut rem = len;
        while rem > 0 {
            let chunk = rem.min(ZEROS.len());
            self.write(cur, &ZEROS[..chunk])?;
            cur += chunk as u64;
            rem -= chunk;
        }
        Ok(())
    }
}

/// Helper to translate a guest physical range `[pa, pa + len)` into a slice offset.
fn range_to_offset(base_pa: u64, total_len: usize, pa: u64, len: usize) -> Result<usize, RamError> {
    let off = pa.checked_sub(base_pa).ok_or(RamError::OutOfBounds { pa, len })?;
    let off_usize = usize::try_from(off).map_err(|_| RamError::OutOfBounds { pa, len })?;
    let end = off_usize.checked_add(len).ok_or(RamError::OutOfBounds { pa, len })?;
    if end > total_len {
        return Err(RamError::OutOfBounds { pa, len });
    }
    Ok(off_usize)
}

/// In-memory `Vec<u8>` guest RAM backing, usable on all hosts (including Windows) for tests.
pub struct VecRam {
    ram_pa: u64,
    data: Vec<u8>,
    next: usize,
}

impl VecRam {
    /// Create a zero-initialized guest RAM region of `size` bytes at guest physical base `ram_pa`.
    ///
    /// Both `ram_pa` and `size` must be 16 KB aligned and `size` must be non-zero.
    pub fn new(ram_pa: u64, size: usize) -> Result<Self, RamError> {
        if size == 0 || ram_pa & (PAGE_SIZE - 1) != 0 || (size as u64) & (PAGE_SIZE - 1) != 0 {
            return Err(RamError::Misaligned { pa: ram_pa, size });
        }
        Ok(Self { ram_pa, data: vec![0u8; size], next: 0 })
    }

    /// Number of bytes handed out by the bump allocator so far.
    pub fn used_bytes(&self) -> u64 {
        self.next as u64
    }

    /// View the entire backing slice.
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    /// Mutably view the entire backing slice.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

impl PhysMem for VecRam {
    fn read_u64(&self, pa: u64) -> Option<u64> {
        let off = range_to_offset(self.ram_pa, self.data.len(), pa, 8).ok()?;
        let bytes: [u8; 8] = self.data[off..off + 8].try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    }
}

impl Ram for VecRam {
    fn base_pa(&self) -> u64 {
        self.ram_pa
    }

    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn alloc_page(&mut self) -> Result<u64, RamError> {
        let page = PAGE_SIZE as usize;
        let end = self.next.checked_add(page).ok_or(RamError::OutOfMemory)?;
        if end > self.data.len() {
            return Err(RamError::OutOfMemory);
        }
        let pa = self.ram_pa + self.next as u64;
        self.data[self.next..end].fill(0);
        self.next = end;
        Ok(pa)
    }

    fn read(&self, pa: u64, dst: &mut [u8]) -> Result<(), RamError> {
        let off = range_to_offset(self.ram_pa, self.data.len(), pa, dst.len())?;
        dst.copy_from_slice(&self.data[off..off + dst.len()]);
        Ok(())
    }

    fn write(&mut self, pa: u64, src: &[u8]) -> Result<(), RamError> {
        let off = range_to_offset(self.ram_pa, self.data.len(), pa, src.len())?;
        self.data[off..off + src.len()].copy_from_slice(src);
        Ok(())
    }
}

/// Guest physical RAM backed by one Linux `memfd` with a host `MAP_SHARED` mapping.
///
/// The `memfd` file descriptor can be passed to `hayate_mem::window::Windows::new`, while the
/// host mapping lets the loader write ELF segments, page tables, and the initial stack directly.
#[cfg(unix)]
pub struct GuestRam {
    fd: i32,
    ptr: *mut u8,
    ram_pa: u64,
    size: usize,
    next: usize,
}

#[cfg(unix)]
unsafe impl Send for GuestRam {}

#[cfg(unix)]
impl GuestRam {
    /// Allocate a new `memfd`-backed guest RAM region of `size` bytes at guest physical base
    /// `ram_pa`, mapped `MAP_SHARED` into the host address space.
    ///
    /// Both `ram_pa` and `size` must be 16 KB aligned and `size` must be non-zero.
    pub fn new(ram_pa: u64, size: usize) -> Result<Self, RamError> {
        if size == 0 || ram_pa & (PAGE_SIZE - 1) != 0 || (size as u64) & (PAGE_SIZE - 1) != 0 {
            return Err(RamError::Misaligned { pa: ram_pa, size });
        }
        let fd = create_memfd()?;
        if unsafe { libc::ftruncate(fd, size as libc::off_t) } != 0 {
            let err = last_errno();
            unsafe { libc::close(fd) };
            return Err(RamError::Os(err));
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let err = last_errno();
            unsafe { libc::close(fd) };
            return Err(RamError::Os(err));
        }
        Ok(Self { fd, ptr: ptr as *mut u8, ram_pa, size, next: 0 })
    }

    /// Underlying `memfd` file descriptor for passing to `hayate_mem::window::Windows`.
    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// Number of bytes handed out by the bump allocator so far.
    pub fn used_bytes(&self) -> u64 {
        self.next as u64
    }

    /// View the entire host mapping as a byte slice.
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }

    /// Mutably view the entire host mapping as a byte slice.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size) }
    }
}

#[cfg(unix)]
impl Drop for GuestRam {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.size);
            libc::close(self.fd);
        }
    }
}

#[cfg(unix)]
impl PhysMem for GuestRam {
    fn read_u64(&self, pa: u64) -> Option<u64> {
        let off = range_to_offset(self.ram_pa, self.size, pa, 8).ok()?;
        let bytes: [u8; 8] = self.as_slice()[off..off + 8].try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    }
}

#[cfg(unix)]
impl Ram for GuestRam {
    fn base_pa(&self) -> u64 {
        self.ram_pa
    }

    fn size(&self) -> u64 {
        self.size as u64
    }

    fn alloc_page(&mut self) -> Result<u64, RamError> {
        let page = PAGE_SIZE as usize;
        let end = self.next.checked_add(page).ok_or(RamError::OutOfMemory)?;
        if end > self.size {
            return Err(RamError::OutOfMemory);
        }
        let pa = self.ram_pa + self.next as u64;
        let start = self.next;
        self.as_mut_slice()[start..end].fill(0);
        self.next = end;
        Ok(pa)
    }

    fn read(&self, pa: u64, dst: &mut [u8]) -> Result<(), RamError> {
        let off = range_to_offset(self.ram_pa, self.size, pa, dst.len())?;
        dst.copy_from_slice(&self.as_slice()[off..off + dst.len()]);
        Ok(())
    }

    fn write(&mut self, pa: u64, src: &[u8]) -> Result<(), RamError> {
        let off = range_to_offset(self.ram_pa, self.size, pa, src.len())?;
        self.as_mut_slice()[off..off + src.len()].copy_from_slice(src);
        Ok(())
    }
}

#[cfg(unix)]
fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn create_memfd() -> Result<i32, RamError> {
    let name = b"hayate-ram\0".as_ptr() as *const libc::c_char;
    let fd = unsafe { libc::memfd_create(name, libc::MFD_CLOEXEC) };
    if fd < 0 {
        Err(RamError::Os(last_errno()))
    } else {
        Ok(fd)
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn create_memfd() -> Result<i32, RamError> {
    Err(RamError::Os(libc::ENOSYS))
}

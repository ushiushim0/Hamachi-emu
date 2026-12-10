//! Guest physical memory: one memfd holding vmapple's firmware region (1 MB at `vmapple::FIRMWARE`,
//! RAM as QEMU and Henge map it: the boot ROM may write there) and the RAM (`vmapple::MEM`). The
//! fastmem windows map pages of the same file (`Windows::add_region`).

use hayate_board::vmapple;
use hayate_mem::walk::PhysMem;

pub const ROM_PA: u64 = vmapple::FIRMWARE;
pub const ROM_SIZE: u64 = 0x10_0000;
pub const RAM_PA: u64 = vmapple::MEM;

pub struct VmRam {
    fd: i32,
    base: *mut u8,
    pub ram_size: u64,
}

unsafe impl Send for VmRam {}
unsafe impl Sync for VmRam {}

impl VmRam {
    pub fn new(ram_size: u64) -> std::io::Result<VmRam> {
        let name = b"hayate-ram\0";
        let fd = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), 0) } as i32;
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let total = ROM_SIZE + ram_size;
        if unsafe { libc::ftruncate(fd, total as libc::off_t) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let base = unsafe { libc::mmap(std::ptr::null_mut(), total as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if base == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(VmRam { fd, base: base as *mut u8, ram_size })
    }

    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// The whole file as mapped: (host address of offset 0, length).
    pub fn file_span(&self) -> (*mut u8, u64) {
        (self.base, ROM_SIZE + self.ram_size)
    }

    /// (guest physical base, length, offset in the file) of each region.
    pub fn regions(&self) -> [(u64, u64, u64); 2] {
        [(RAM_PA, self.ram_size, ROM_SIZE), (ROM_PA, ROM_SIZE, 0)]
    }

    /// The file offset of `[pa, pa + len)`, if one region holds all of it.
    fn offset(&self, pa: u64, len: u64) -> Option<u64> {
        self.regions().iter().find(|r| pa >= r.0 && pa.checked_add(len).is_some_and(|e| e <= r.0 + r.1)).map(|r| pa - r.0 + r.2)
    }

    pub fn contains(&self, pa: u64, len: u64) -> bool {
        self.offset(pa, len).is_some()
    }

    pub fn host(&self, pa: u64, len: u64) -> Option<*mut u8> {
        self.offset(pa, len).map(|o| unsafe { self.base.add(o as usize) })
    }

    pub fn read(&self, pa: u64, buf: &mut [u8]) -> bool {
        match self.host(pa, buf.len() as u64) {
            Some(p) => {
                unsafe { std::ptr::copy_nonoverlapping(p, buf.as_mut_ptr(), buf.len()) };
                true
            }
            None => false,
        }
    }

    pub fn write(&self, pa: u64, buf: &[u8]) -> bool {
        match self.host(pa, buf.len() as u64) {
            Some(p) => {
                unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), p, buf.len()) };
                true
            }
            None => false,
        }
    }
}

impl PhysMem for VmRam {
    #[inline]
    fn read_u64(&self, pa: u64) -> Option<u64> {
        if pa >= RAM_PA && pa.wrapping_sub(RAM_PA) + 8 <= self.ram_size {
            return Some(unsafe { (self.base.add((pa - RAM_PA + ROM_SIZE) as usize) as *const u64).read_unaligned() });
        }
        if pa >= ROM_PA && pa.wrapping_sub(ROM_PA) + 8 <= ROM_SIZE {
            return Some(unsafe { (self.base.add((pa - ROM_PA) as usize) as *const u64).read_unaligned() });
        }
        None
    }
}

impl hayate_board::GuestMem for VmRam {
    fn read(&self, pa: u64, buf: &mut [u8]) -> bool {
        VmRam::read(self, pa, buf)
    }
    fn write(&self, pa: u64, buf: &[u8]) -> bool {
        VmRam::write(self, pa, buf)
    }
    fn host_ptr(&self, pa: u64, len: u64) -> Option<*mut u8> {
        self.host(pa, len)
    }
}

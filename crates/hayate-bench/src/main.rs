//! Feasibility benchmarks for Hayate's guest memory through the host MMU (docs/DESIGN.md, "1.").
//! Run on the phone: `adb push hayate-bench /data/local/tmp/ && adb shell /data/local/tmp/hayate-bench`.
//!
//! What it answers, each as one line:
//! - va:      how many bits of virtual address this process can map (a fixed mapping as high as it goes)
//! - map16k:  mapping one 16 KB guest page of a memfd at a fixed spot in a reserved window, and unmapping it
//! - fault:   a SIGSEGV on an untouched window page whose handler maps the guest page and returns
//! - prot:    mprotect of a 2 MB range (a TLBI over a range) and of one 16 KB page
//! - load:    random 8-byte loads through a window (fastmem) against a 256-entry soft TLB probe
//!            (Henge's shape: index, tag compare, add the host offset, load), over the same pages

use std::ptr;
use std::time::Instant;

const PAGE: usize = 16 << 10; // the guest's page (arm64 macOS)
const RAM: usize = 512 << 20; // guest RAM for the benchmark
const WINDOW: usize = 4 << 30; // one window's reservation
/// Linux MAP_FIXED_NOREPLACE (4.17+); not in the libc crate for Android.
const MAP_FIXED_NOREPLACE: i32 = 0x100000;

fn ns(t: Instant, n: usize) -> f64 {
    t.elapsed().as_nanos() as f64 / n as f64
}

unsafe fn reserve(len: usize) -> *mut u8 {
    let p = libc::mmap(ptr::null_mut(), len, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0);
    assert!(p != libc::MAP_FAILED, "reserve {len}");
    p as *mut u8
}

unsafe fn map_page(window: *mut u8, slot: usize, fd: i32, ram_off: usize) {
    let p = libc::mmap(window.add(slot * PAGE) as *mut _, PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, fd, ram_off as i64);
    assert!(p != libc::MAP_FAILED, "map page");
}

unsafe fn unmap_page(window: *mut u8, slot: usize) {
    // Back to a reservation, not a hole another mapping could take.
    let p = libc::mmap(window.add(slot * PAGE) as *mut _, PAGE, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED | libc::MAP_NORESERVE, -1, 0);
    assert!(p != libc::MAP_FAILED, "unmap page");
}

/// The highest address bit at which a fixed mapping succeeds.
unsafe fn va_bits() -> u32 {
    let mut best = 0;
    for bit in 32..=56u32 {
        let want = 1usize << bit;
        let p = libc::mmap(want as *mut _, PAGE, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
        if p != libc::MAP_FAILED && p as usize == want {
            best = bit + 1;
            libc::munmap(p, PAGE);
        }
    }
    best
}

// ---- the fault benchmark's handler: map the guest page under the faulting address and return ----
static mut FAULT_WINDOW: usize = 0;
static mut FAULT_FD: i32 = -1;
static mut FAULTS: usize = 0;

extern "C" fn on_segv(_sig: i32, info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    unsafe {
        let addr = (*info).si_addr() as usize;
        let slot = (addr - FAULT_WINDOW) / PAGE;
        // The guest page behind the slot: any page of RAM, here the slot's own modulo RAM.
        let off = (slot * PAGE) % RAM;
        libc::mmap((FAULT_WINDOW + slot * PAGE) as *mut _, PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, FAULT_FD, off as i64);
        FAULTS += 1;
    }
}

unsafe fn install_segv() {
    let stack = libc::mmap(ptr::null_mut(), 1 << 16, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
    let ss = libc::stack_t { ss_sp: stack, ss_flags: 0, ss_size: 1 << 16 };
    libc::sigaltstack(&ss, ptr::null_mut());
    let mut sa: libc::sigaction = std::mem::zeroed();
    sa.sa_sigaction = on_segv as usize;
    sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    libc::sigemptyset(&mut sa.sa_mask);
    libc::sigaction(libc::SIGSEGV, &sa, ptr::null_mut());
    libc::sigaction(libc::SIGBUS, &sa, ptr::null_mut());
}

/// Henge's soft TLB, reduced: 256 entries, tag = VA page, addend = host - guest.
#[derive(Clone, Copy)]
struct Entry {
    tag: u64,
    addend: u64,
}

#[inline(never)]
fn soft_loads(tlb: &[Entry; 256], vas: &[u64], miss: &mut u64) -> u64 {
    let mut sum = 0u64;
    for &va in vas {
        let page = va >> 14;
        let e = tlb[(page & 255) as usize];
        if e.tag != page {
            *miss += 1;
            continue;
        }
        sum = sum.wrapping_add(unsafe { ptr::read_volatile((va.wrapping_add(e.addend)) as *const u64) });
    }
    sum
}

#[inline(never)]
fn window_loads(base: *const u8, vas: &[u64]) -> u64 {
    let mut sum = 0u64;
    for &va in vas {
        sum = sum.wrapping_add(unsafe { ptr::read_volatile(base.add(va as usize) as *const u64) });
    }
    sum
}

fn main() {
    unsafe {
        let pagesize = libc::sysconf(libc::_SC_PAGESIZE);
        println!("host page {pagesize} bytes, {} CPUs", libc::sysconf(libc::_SC_NPROCESSORS_ONLN));
        println!("va: fixed mappings succeed up to bit {} (host VA width)", va_bits());

        let fd = libc::memfd_create(b"hayate-ram\0".as_ptr() as *const _, 0);
        assert!(fd >= 0 && libc::ftruncate(fd, RAM as i64) == 0, "memfd");
        let window = reserve(WINDOW);

        // map16k
        let n = 20000;
        let slots: Vec<usize> = (0..n).map(|i| (i * 7919) % (WINDOW / PAGE)).collect();
        let t = Instant::now();
        for (i, &s) in slots.iter().enumerate() {
            map_page(window, s, fd, (i * PAGE) % RAM);
        }
        let map_ns = ns(t, n);
        let t = Instant::now();
        for &s in &slots {
            unmap_page(window, s);
        }
        println!("map16k: map {map_ns:.0} ns, unmap {:.0} ns (per 16 KB page)", ns(t, n));

        // fault
        install_segv();
        let fw = reserve(WINDOW);
        FAULT_WINDOW = fw as usize;
        FAULT_FD = fd;
        let n = 20000;
        let t = Instant::now();
        let mut sum = 0u64;
        for i in 0..n {
            sum = sum.wrapping_add(ptr::read_volatile(fw.add(((i * 104729) % (WINDOW / PAGE)) * PAGE + 64) as *const u64));
        }
        println!("fault: {:.0} ns per fault-and-map ({} faults, sum {sum})", ns(t, n), FAULTS);

        // prot
        let t = Instant::now();
        let reps = 2000;
        for i in 0..reps {
            let at = fw.add((i % 1000) * (2 << 20));
            libc::mprotect(at as *mut _, 2 << 20, libc::PROT_NONE);
        }
        let range_ns = ns(t, reps);
        let t = Instant::now();
        for i in 0..reps {
            libc::mprotect(fw.add(i * 7 * PAGE) as *mut _, PAGE, libc::PROT_READ);
        }
        println!("prot: 2 MB range {range_ns:.0} ns, one 16 KB page {:.0} ns", ns(t, reps));

        // load: 256 guest pages (4 MB) mapped both ways, random VAs inside them
        let pages = 256usize;
        let lw = reserve(64 << 20);
        let ram = libc::mmap(ptr::null_mut(), RAM, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) as *mut u8;
        let mut tlb = [Entry { tag: u64::MAX, addend: 0 }; 256];
        for p in 0..pages {
            map_page(lw, p, fd, p * PAGE);
            // the soft TLB maps guest VA page p (at guest VA p * PAGE) to the same RAM through `ram`
            tlb[p & 255] = Entry { tag: p as u64, addend: (ram as u64).wrapping_add((p * PAGE) as u64).wrapping_sub((p * PAGE) as u64) };
        }
        let mut x = 0x9e3779b97f4a7c15u64;
        let vas: Vec<u64> = (0..1 << 22)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % (pages * PAGE) as u64) & !7
            })
            .collect();
        let mut miss = 0;
        let mut best_soft = f64::MAX;
        let mut best_win = f64::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            let a = soft_loads(&tlb, &vas, &mut miss);
            best_soft = best_soft.min(ns(t, vas.len()));
            let t = Instant::now();
            let b = window_loads(lw, &vas);
            best_win = best_win.min(ns(t, vas.len()));
            assert_eq!(a, b, "both read the same bytes");
        }
        println!("load: soft TLB {best_soft:.2} ns, window {best_win:.2} ns per random load over 4 MB (soft misses {miss})");
    }
}

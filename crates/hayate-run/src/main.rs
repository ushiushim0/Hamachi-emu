//! `hayate-run <static aarch64 linux elf> [args...]`: run a user-mode program under Hayate's
//! translator, with guest memory behind the guest's own page tables and fastmem windows, exactly as
//! the system emulator will; only the syscalls are emulated here (write, exit, clock_gettime).
//! Prints the translator's counters on exit (stderr).

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
mod imp {
    use hayate_cpu::cache::CodeCache;
    use hayate_cpu::dispatch::{self, Vcpu};
    use hayate_cpu::fault::{self, Outcome, Site};
    use hayate_cpu::state::{Cpu, Exit};
    use hayate_cpu::translate::{Config, Fetch, Translator};
    use hayate_mem::walk::{self, Access, Regs};
    use hayate_mem::window::{FillError, Space, Windows};
    use hayate_user::{load_elf, setup_stack, AuxvInfo, GuestRam, PageTables, Ram, VA_BITS};
    use std::time::Instant;

    const RAM_PA: u64 = 0x8000_0000;
    const RAM_SIZE: usize = 512 << 20;
    const SEG_LOG2: u32 = 27;
    const WINDOWS: usize = 16;

    struct Env {
        ram: GuestRam,
        regs: Regs,
        windows: Windows,
        space: Space,
        faults: u64,
        aliases: u64,
        /// Last fault: (guest pc, va, via), for the watchdog.
        last: (u64, u64, u64),
        repeats: u32,
    }

    static mut ENV: *mut Env = std::ptr::null_mut();

    fn env() -> &'static mut Env {
        unsafe { &mut *ENV }
    }

    struct Hooks;

    impl fault::Hooks for Hooks {
        fn fault(&self, _cpu: &mut Cpu, site: &Site, va: u64, via: u64) -> Outcome {
            let e = env();
            e.faults += 1;
            // The same access faulting again right after a retry: the fill did not help.
            if e.last == (site.guest_pc, va, via) {
                e.repeats += 1;
                if e.repeats > 16 {
                    eprintln!("hayate: fault loop at pc {:#x} va {:#x} via {:#x}", site.guest_pc, va, via);
                    return Outcome::SlowPath;
                }
            } else {
                e.repeats = 0;
            }
            e.last = (site.guest_pc, va, via);
            // Every page the access touches: an access may straddle two (and their segments).
            let end = va.wrapping_add(site.size.max(1) as u64 - 1);
            let pages = if (va ^ end) >> 14 == 0 { 1 } else { 2 };
            for a in [va, end].into_iter().take(pages) {
                let m = match walk::walk(&e.ram, &e.regs, a) {
                    Ok(m) => m,
                    Err(f) => return Outcome::GuestAbort { far: a, iss: fault::data_abort_iss(site, f.fsc()) },
                };
                if via >> SEG_LOG2 != a >> SEG_LOG2 {
                    e.aliases += 1;
                }
                match e.windows.fill_via(&mut e.space, via, a, &m, 0, site.access, &mut |_| None) {
                    Ok(_) => {}
                    Err(FillError::NotRam) | Err(FillError::Far) => return Outcome::SlowPath,
                    Err(_) => return Outcome::GuestAbort { far: a, iss: fault::data_abort_iss(site, 0x0f) },
                }
            }
            Outcome::Retry
        }
    }

    struct GuestFetch;

    impl Fetch for GuestFetch {
        fn fetch(&mut self, va: u64) -> Option<u32> {
            let e = env();
            let m = walk::walk(&e.ram, &e.regs, va).ok()?;
            if !m.allows(0, Access::Exec) {
                return None;
            }
            let mut b = [0u8; 4];
            e.ram.read(m.pa, &mut b).ok()?;
            Some(u32::from_le_bytes(b))
        }
    }

    fn guest_read(va: u64, len: usize) -> Option<Vec<u8>> {
        let e = env();
        let mut out = vec![0u8; len];
        let mut done = 0;
        while done < len {
            let a = va + done as u64;
            let m = walk::walk(&e.ram, &e.regs, a).ok()?;
            if !m.allows(0, Access::Read) {
                return None;
            }
            let n = (0x4000 - (a & 0x3fff) as usize).min(len - done);
            e.ram.read(m.pa, &mut out[done..done + n]).ok()?;
            done += n;
        }
        Some(out)
    }

    fn guest_write(va: u64, data: &[u8]) -> bool {
        let e = env();
        let mut done = 0;
        while done < data.len() {
            let a = va + done as u64;
            let Ok(m) = walk::walk(&e.ram, &e.regs, a) else { return false };
            if !m.allows(0, Access::Write) {
                return false;
            }
            let n = (0x4000 - (a & 0x3fff) as usize).min(data.len() - done);
            if e.ram.write(m.pa, &data[done..done + n]).is_err() {
                return false;
            }
            done += n;
        }
        true
    }

    struct Counters {
        start: Instant,
        syscalls: u64,
        exits: u64,
    }

    fn report(tr: &Translator, v: &Vcpu, c: &Counters) {
        // HAYATE_TRACEMAP=<file>: "guest host_start host_words" per trace, to attribute profiler
        // samples in the code cache to guest code.
        if let Some(path) = std::env::var_os("HAYATE_TRACEMAP") {
            let mut out = String::new();
            for t in tr.traces() {
                out += &format!("{:x} {:x} {}
", t.guest, t.indirect - 8, t.host_words);
            }
            let _ = std::fs::write(path, out);
        }
        let s = tr.stats;
        let secs = c.start.elapsed().as_secs_f64();
        eprintln!(
            "hayate: {:.3}s  traces {}  guest insns translated {}  host words {} ({:.2}/insn)  chains {}  flushes {}  lookups {}  faults {} (aliases {})  syscalls {}  exits {}",
            secs,
            s.traces,
            s.guest_insns,
            s.host_words,
            s.host_words as f64 / s.guest_insns.max(1) as f64,
            s.chains,
            s.flushes,
            v.lookups,
            env().faults,
            env().aliases,
            c.syscalls,
            c.exits
        );
    }

    /// A Linux syscall from the guest; false when the program exits.
    fn syscall(cpu: &mut Cpu, tr: &Translator, v_lookups: &Vcpu, c: &mut Counters) -> bool {
        c.syscalls += 1;
        let nr = cpu.x[8];
        let a = [cpu.x[0], cpu.x[1], cpu.x[2]];
        let ret: i64 = match nr {
            64 => match guest_read(a[1], a[2] as usize) {
                Some(buf) => unsafe { libc::write(a[0] as i32, buf.as_ptr() as *const _, buf.len()) as i64 },
                None => -14,
            },
            93 | 94 => {
                report(tr, v_lookups, c);
                std::process::exit(a[0] as i32);
            }
            113 => {
                let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
                unsafe { libc::clock_gettime(a[0] as i32, &mut ts) };
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&(ts.tv_sec as i64).to_le_bytes());
                b[8..].copy_from_slice(&(ts.tv_nsec as i64).to_le_bytes());
                if guest_write(a[1], &b) { 0 } else { -14 }
            }
            _ => -38,
        };
        cpu.x[0] = ret as u64;
        true
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        if args.len() < 2 {
            eprintln!("usage: hayate-run <elf> [args...]");
            std::process::exit(2);
        }
        let bytes = std::fs::read(&args[1]).expect("read elf");
        let mut ram = GuestRam::new(RAM_PA, RAM_SIZE).expect("guest ram");
        let mut pt = PageTables::new(&mut ram).expect("page tables");
        let loaded = load_elf(&mut ram, &mut pt, &bytes).expect("load elf");
        let hwcap = unsafe { libc::getauxval(libc::AT_HWCAP) };
        let hwcap2 = unsafe { libc::getauxval(libc::AT_HWCAP2) };
        let aux = AuxvInfo::from_loaded(&loaded, hwcap, hwcap2);
        let argv: Vec<&str> = args[1..].iter().map(|s| s.as_str()).collect();
        let sp = setup_stack(&mut ram, &mut pt, &argv, &[], &aux).expect("stack");
        let regs = pt.regs();
        let windows = Windows::new(SEG_LOG2, WINDOWS, VA_BITS, ram.fd(), RAM_PA, RAM_SIZE as u64).expect("windows");
        let space = windows.new_space(1);
        let index_bits = windows.index_bits;
        unsafe { ENV = Box::leak(Box::new(Env { ram, regs, windows, space, faults: 0, aliases: 0, last: (0, 0, 0), repeats: 0 })) };

        // Guest code runs with the guest SP in SP: signals must use their own stack.
        unsafe {
            let size = 256 << 10;
            let mem = libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            let ss = libc::stack_t { ss_sp: mem, ss_flags: 0, ss_size: size };
            assert_eq!(libc::sigaltstack(&ss, std::ptr::null_mut()), 0);
        }
        fault::install(Box::leak(Box::new(Hooks)));

        let cache = CodeCache::new(64 << 20).expect("code cache");
        let cfg = Config { seg_log2: SEG_LOG2, index_bits, max_insns: 64, el: 0, cache_bases: std::env::var_os("HAYATE_NOCACHE").is_none(), align_main: std::env::var_os("HAYATE_ALIGN").is_some(), system: false };
        let mut tr = Translator::new(cfg, cache);
        let mut v = Vcpu::new(&tr);
        v.cpu.pc = loaded.entry;
        v.cpu.sp = sp;
        v.cpu.seg_table = env().space.table_ptr() as u64;
        let mut c = Counters { start: Instant::now(), syscalls: 0, exits: 0 };
        // HAYATE_WATCHDOG=<seconds>: print fault counters periodically (debugging hangs).
        if let Some(secs) = std::env::var("HAYATE_WATCHDOG").ok().and_then(|s| s.parse::<u64>().ok()) {
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(secs));
                let e = env();
                eprintln!("hayate: watchdog: faults {} aliases {} last pc {:#x} va {:#x} via {:#x}", e.faults, e.aliases, e.last.0, e.last.1, e.last.2);
            });
        }
        let mut fetch = GuestFetch;
        loop {
            let r = unsafe { dispatch::run(&mut tr, &mut v, &mut fetch) };
            c.exits += 1;
            match r {
                Ok(Exit::Exception) if v.cpu.insn & 0xffe0_001f == 0xd400_0001 => {
                    let cpu: &mut Cpu = &mut v.cpu;
                    let cpu = cpu as *mut Cpu;
                    syscall(unsafe { &mut *cpu }, &tr, &v, &mut c);
                }
                Ok(Exit::Requested) => {}
                Ok(why) => {
                    eprintln!(
                        "hayate: stopped: {:?} at pc {:#x} insn {:#010x} far {:#x} iss {:#x}",
                        why, v.cpu.pc, v.cpu.insn, v.cpu.abort.far, v.cpu.abort.iss
                    );
                    report(&tr, &v, &c);
                    std::process::exit(134);
                }
                Err(e) => {
                    eprintln!("hayate: translation failed: {e:?}");
                    report(&tr, &v, &c);
                    std::process::exit(134);
                }
            }
        }
    }
}

fn main() {
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    imp::main();
    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android"))))]
    eprintln!("hayate-run needs an AArch64 Linux/Android host");
}

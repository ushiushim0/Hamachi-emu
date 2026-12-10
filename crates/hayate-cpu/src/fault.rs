//! Faults in translated code (docs/CPU.md, "Faults in translated code").
//!
//! Every fastmem access the translator emits is a [`Site`]. A SIGSEGV/SIGBUS whose PC is a site's
//! access comes here, on the vCPU's own thread (a synchronous fault from its own code, never from
//! inside the translator), on its alternate signal stack. The site says how to form the guest VA
//! ([`Addr`]): from a host register, or from a guest base register whose host address the trace
//! keeps cached (`bias + base`, see docs/CPU.md). The [`Hooks`] decide:
//!
//! - [`Outcome::Retry`]: the page is mapped now; the handler recomputes every cached base live at
//!   the access from the (possibly changed) segment table, and the sequence restarts (uncached
//!   sites at their first instruction, reloading the bias; cached ones at the access itself);
//! - [`Outcome::GuestAbort`]: the guest's tables refuse; the guest registers held in host registers
//!   are saved into `Cpu`, `Cpu.pc` becomes the access's guest PC, and the thread resumes at the exit
//!   routine with `Exit::Abort`;
//! - [`Outcome::SlowPath`]: not RAM (device memory); the same exit with `Exit::System`, and the
//!   dispatcher emulates the access.
//!
//! Sites are registered per trace; lookups take a short lock that only the translator (on another
//! vCPU's thread) can hold, and it never faults while holding it.

use crate::state::{in_host, Cpu, Exit};
use hayate_mem::walk::Access;
use std::sync::OnceLock;

/// One fastmem access in translated code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    /// The access instruction's host address.
    pub host_pc: usize,
    /// The access sequence's first instruction (where a retry restarts).
    pub seq_start: usize,
    pub guest_pc: u64,
    pub access: Access,
    /// Bytes accessed (for the abort's syndrome).
    pub size: u8,
    /// How the guest VA is formed.
    pub addr: Addr,
    /// Guest EL the code was translated for.
    pub el: u8,
    /// Host registers the sequence borrowed to hold guest registers that live in `Cpu`: entry `i`
    /// (0xff: none) has its own guest value in `Cpu.spill[i]` while the sequence runs.
    pub borrow: [u8; 4],
    /// Cached bases live at the access (host register 0xff: none).
    pub live: [Live; 2],
    /// The segment table's geometry (`Config::seg_log2`, `index_bits`).
    pub seg_log2: u8,
    pub index_bits: u8,
}

pub const NO_BORROW: [u8; 4] = [0xff; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Addr {
    /// The VA is in this host register (x17, or a host-held base register).
    Reg(u8),
    /// Through a cached base: VA = `base` (guest register, 31: SP) + `off`; the cache register
    /// holds `bias + (base - drift)`, so the host address is relative to the window of
    /// `base - drift`'s segment.
    Cached { base: u8, off: i32, drift: i32 },
}

/// A cached base: host register `host` holds `bias(seg(b)) + b` for `b = base - drift`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Live {
    pub host: u8,
    pub base: u8,
    pub drift: i32,
}

pub const NO_LIVE: Live = Live { host: 0xff, base: 0, drift: 0 };

impl Site {
    /// The guest VA accessed and the guest address whose segment the host address is relative to,
    /// given a reader of guest base registers (31: SP).
    pub fn resolve(&self, reg: impl Fn(u8) -> u64) -> (u64, u64) {
        match self.addr {
            Addr::Reg(r) => {
                let v = reg(r);
                (v, v)
            }
            Addr::Cached { base, off, drift } => {
                let b = reg(base);
                (b.wrapping_add(off as i64 as u64), b.wrapping_sub(drift as i64 as u64))
            }
        }
    }
}

pub enum Outcome {
    Retry,
    GuestAbort { far: u64, iss: u32 },
    SlowPath,
}

/// What the fault handler asks of the memory system.
pub trait Hooks: Send + Sync {
    /// The guest accessed `va` at `site` and the host faulted: map it, or say why not. The host
    /// address is relative to the window of `via`'s segment (`via == va` unless the access went
    /// through a cached base: then `va` may lie in a neighbouring segment, reached through `via`'s
    /// window's slack; see `hayate_mem::window::Windows::fill_via`).
    fn fault(&self, cpu: &mut Cpu, site: &Site, va: u64, via: u64) -> Outcome;
}

static HOOKS: OnceLock<&'static dyn Hooks> = OnceLock::new();

thread_local! {
    /// Every site of this thread's code cache, sorted by host pc. A thread runs the code its own
    /// translator made (several vCPUs: a thread and a translator each), so the table is the
    /// thread's: no lock on a fault, and the caches' sites never interleave (one shared table
    /// sorted by host pc took an insertion in its middle, and a move of everything after, for
    /// every trace once two caches filled at once). Code caches only append (and reset whole),
    /// so a trace's sites almost always extend the end: no allocation per trace.
    static SITES: std::cell::RefCell<Vec<Site>> = const { std::cell::RefCell::new(Vec::new()) };

    /// The vCPU this thread runs (set by the dispatcher before entering translated code).
    pub static CURRENT: std::cell::Cell<*mut Cpu> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// Register the sites of a trace occupying host `[start, end)`. `sites` need not be sorted.
pub fn register(start: usize, end: usize, sites: impl IntoIterator<Item = Site>) {
    SITES.with(|all| register_in(&mut all.borrow_mut(), start, end, sites))
}

fn register_in(all: &mut Vec<Site>, start: usize, end: usize, sites: impl IntoIterator<Item = Site>) {
    if all.capacity() == 0 {
        // Room for a full code cache's sites up front: growing it copied it again and again.
        all.reserve(1 << 20);
    }
    if all.last().is_none_or(|x| x.host_pc < start) {
        let from = all.len();
        all.extend(sites);
        if !all[from..].is_sorted_by_key(|s| s.host_pc) {
            all[from..].sort_unstable_by_key(|s| s.host_pc);
        }
    } else {
        let at = all.partition_point(|x| x.host_pc < start);
        debug_assert!(all.get(at).is_none_or(|x| x.host_pc >= end));
        let mut v: Vec<Site> = sites.into_iter().collect();
        v.sort_unstable_by_key(|s| s.host_pc);
        all.splice(at..at, v);
    }
}

/// Forget every site in host `[start, end)` (the code cache freed or reused it).
pub fn unregister(start: usize, end: usize) {
    SITES.with(|all| {
        let mut all = all.borrow_mut();
        let a = all.partition_point(|x| x.host_pc < start);
        let b = all.partition_point(|x| x.host_pc < end);
        all.drain(a..b);
    })
}

/// The site at `host_pc` in this thread's code cache.
pub fn find(host_pc: usize) -> Option<Site> {
    SITES.with(|all| {
        let all = all.try_borrow().ok()?;
        let j = all.binary_search_by_key(&host_pc, |s| s.host_pc).ok()?;
        Some(all[j])
    })
}

/// The abort syndrome's ISS for a data abort at `site` (ISV clear: the dispatcher's emulation, not
/// the syndrome, describes the access), with the fault status code `fsc`.
pub fn data_abort_iss(site: &Site, fsc: u32) -> u32 {
    let wnr = matches!(site.access, Access::Write) as u32;
    (wnr << 6) | (fsc & 0x3f)
}

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
mod handler {
    use super::*;

    static mut PRIOR_SEGV: libc::sigaction = unsafe { std::mem::zeroed() };
    static mut PRIOR_BUS: libc::sigaction = unsafe { std::mem::zeroed() };

    pub fn install(hooks: &'static dyn Hooks) {
        let _ = HOOKS.set(hooks);
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_fault as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGSEGV, &sa, std::ptr::addr_of_mut!(PRIOR_SEGV));
            libc::sigaction(libc::SIGBUS, &sa, std::ptr::addr_of_mut!(PRIOR_BUS));
        }
    }

    extern "C" fn on_fault(sig: i32, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
        unsafe {
            let uc = &mut *(ctx as *mut libc::ucontext_t);
            let mc = &mut uc.uc_mcontext;
            let pc = mc.pc as usize;
            let cpu = CURRENT.with(|c| c.get());
            let hooks = HOOKS.get().copied();
            match (find(pc), cpu.is_null(), hooks) {
                (Some(site), false, Some(hooks)) => {
                    let cpu = &mut *cpu;
                    let (va, via) = site.resolve(|r| if r == 31 { mc.sp } else { mc.regs[r as usize] });
                    match hooks.fault(cpu, &site, va, via) {
                        Outcome::Retry => {
                            refresh(mc, &site);
                            mc.pc = site.seq_start as u64;
                        }
                        Outcome::GuestAbort { far, iss } => {
                            cpu.abort.far = far;
                            cpu.abort.iss = iss;
                            cpu.abort.instruction = 0;
                            leave(cpu, mc, &site, Exit::Abort);
                        }
                        Outcome::SlowPath => leave(cpu, mc, &site, Exit::System),
                    }
                }
                _ => {
                    // Not translated code's: the prior handler (or the default action) takes it.
                    let prior = if sig == libc::SIGBUS { std::ptr::addr_of!(PRIOR_BUS) } else { std::ptr::addr_of!(PRIOR_SEGV) };
                    let p = &*prior;
                    if p.sa_flags & libc::SA_SIGINFO != 0 && p.sa_sigaction > 1 {
                        let f: extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void) = std::mem::transmute(p.sa_sigaction);
                        f(sig, info, ctx);
                    } else {
                        libc::signal(sig, libc::SIG_DFL);
                    }
                }
            }
        }
    }

    /// Recompute the cached bases live at `site` from the segment table (x27): a fill may have
    /// assigned or evicted windows.
    unsafe fn refresh(mc: &mut libc::mcontext_t, site: &Site) {
        let table = mc.regs[27] as *const u64;
        let mask = (1u64 << site.index_bits) - 1;
        for l in site.live {
            if l.host == 0xff {
                continue;
            }
            let v = if l.base == 31 { mc.sp } else { mc.regs[l.base as usize] };
            let b = v.wrapping_sub(l.drift as i64 as u64);
            let bias = *table.add(((b >> site.seg_log2) & mask) as usize);
            mc.regs[l.host as usize] = bias.wrapping_add(b);
        }
    }

    /// Save the guest state the host registers hold and resume at the exit routine.
    unsafe fn leave(cpu: &mut Cpu, mc: &mut libc::mcontext_t, site: &Site, why: Exit) {
        for r in 0..31u8 {
            if in_host(r) {
                cpu.x[r as usize] = mc.regs[r as usize];
            }
        }
        for (i, &b) in site.borrow.iter().enumerate() {
            if b != 0xff {
                cpu.x[b as usize] = cpu.spill[i];
                // The exit routine stores the host registers into `Cpu`: give it the guest's own.
                mc.regs[b as usize] = cpu.spill[i];
            }
        }
        cpu.sp = mc.sp;
        cpu.nzcv = mc.pstate & 0xf000_0000;
        cpu.pc = site.guest_pc;
        cpu.exit_reason = why as u32;
        // A System exit from a site is device memory: no instruction word (the dispatcher fetches it).
        if why == Exit::System {
            cpu.insn = 0;
        }
        mc.pc = cpu.exit_routine;
        // SP stays the guest's: the exit routine saves it to `Cpu.sp` and switches to the host SP.
        mc.regs[28] = cpu as *mut Cpu as u64;
    }
}

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
pub use handler::install;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_are_found_by_their_access_and_only_there() {
        let site = |pc| Site {
            host_pc: pc,
            seq_start: pc - 8,
            guest_pc: 0x1000,
            access: Access::Read,
            size: 8,
            addr: Addr::Reg(17),
            el: 0,
            borrow: NO_BORROW,
            live: [NO_LIVE; 2],
            seg_log2: 27,
            index_bits: 20,
        };
        register(0x10000, 0x10100, vec![site(0x10040), site(0x10010)]);
        register(0x20000, 0x20100, vec![site(0x20020)]);
        assert_eq!(find(0x10010).map(|s| s.host_pc), Some(0x10010));
        assert_eq!(find(0x10040).map(|s| s.seq_start), Some(0x10038));
        assert_eq!(find(0x10044), None, "not an access");
        assert_eq!(find(0x20020).map(|s| s.host_pc), Some(0x20020));
        assert_eq!(find(0x30000), None, "outside every range");
        unregister(0x10000, 0x10100);
        assert_eq!(find(0x10010), None);
        assert_eq!(find(0x20020).map(|s| s.host_pc), Some(0x20020));
    }

    #[test]
    fn a_cached_site_resolves_through_the_base_it_was_cached_from() {
        let mut s = Site {
            host_pc: 0,
            seq_start: 0,
            guest_pc: 0,
            access: Access::Read,
            size: 8,
            addr: Addr::Cached { base: 31, off: -16, drift: 0x40 },
            el: 0,
            borrow: NO_BORROW,
            live: [NO_LIVE; 2],
            seg_log2: 27,
            index_bits: 20,
        };
        let regs = |r: u8| if r == 31 { 0x8000_0010 } else { r as u64 };
        assert_eq!(s.resolve(regs), (0x8000_0000, 0x7fff_ffd0));
        s.addr = Addr::Reg(5);
        assert_eq!(s.resolve(regs), (5, 5));
    }
}

//! Hayate's system mode (docs/SYSTEM.md): the vmapple board under Hayate's translator. Boots either a
//! bare-metal AArch64 ELF (loaded by its physical addresses, entered at EL1h with the MMU off) or
//! Apple's AVPBooter from the firmware region with the machine's disks, as a virtual Mac starts. The
//! guest's own MMU (fastmem spaces per EL view and regime), exceptions and ERET, system registers
//! (`hayate_cpu::sys`), device memory through the board's bus (`hayate_cpu::memop`), the GICv3 and
//! generic timer, PSCI over HVC. Up to eight vCPUs (HAYATE_CPUS, default four), each a host thread
//! with its own translator; RAM, the board and the fastmem windows are shared.
//!
//! PSCI SYSTEM_OFF ends the process (exit status 0); counters go to stderr.
#![cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]

pub mod avp;
pub mod bootargs;
pub mod control;
pub mod disk;
pub mod gpu;
pub mod input;
#[cfg(target_os = "android")]
pub mod pvg;
pub mod ram;

pub use imp::{run, Options, GPIO, GPU, POWER_HOOK};
pub use input::INPUT;

mod imp {
    use hayate_board::gic::{self, Gic};
    use hayate_board::pl011::Pl011;
    use hayate_board::timer::{host_now_ns, Timers};
    use hayate_board::{vmapple, Bus};
    use hayate_cpu::cache::CodeCache;
    use hayate_cpu::dispatch::{self, Vcpu};
    use hayate_cpu::fault::{self, Outcome, Site};
    use hayate_cpu::memop::{self, EmuError, MemFault, MemOps};
    use hayate_cpu::state::{Abort, Cpu, Exit};
    use hayate_cpu::sys::{self, AtRequest, AtWalk, Effect, ExcInsn, Exception, SysDevices, SysEffect, SysRegs, Trap, Wait};
    use hayate_cpu::translate::{Config, Error, Fetch, Translator};
    use hayate_mem::walk::{self, Access, Mapping, Regs};
    use hayate_mem::window::{FillError, Space, Windows};
    use crate::avp::{AvpRegs, PvPanic, RtcSelect};
    use crate::disk::Disk;
    use hayate_board::pcie::Pcie;
    use hayate_board::virtio_blk::{VirtioBlk, VirtioBlkVariant};
    use hayate_board::virtio_input::{VirtioInput, VirtioInputKind};

    /// The paravirtual GPU, once the board has one.
    pub static GPU: std::sync::OnceLock<Arc<crate::gpu::Gpu>> = std::sync::OnceLock::new();
    /// What PSCI SYSTEM_OFF (false) / SYSTEM_RESET (true) does when set (the app: restart itself);
    /// otherwise the process exits 0 / 3.
    pub static POWER_HOOK: std::sync::OnceLock<fn(bool)> = std::sync::OnceLock::new();

    /// The GPIO block, for the power button.
    pub static GPIO: std::sync::OnceLock<Arc<Pl061>> = std::sync::OnceLock::new();
    use crate::ram::{VmRam, RAM_PA, ROM_PA, ROM_SIZE};
    use hayate_board::{aes::Aes, bdif::Bdif, cfg::{Cfg, CfgParams}, pl031::Pl031, pl061::Pl061, BlockDevice};
    use hayate_mem::fxhash::FxHashMap as HashMap;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const SEG_LOG2: u32 = 27;
    /// Fastmem windows (128 MB of guest VA each, 136 MB of host VA with the slack).
    const WINDOWS: usize = 2048;
    const VA_BITS: u32 = 48;

    /// Which permissions a space's pages carry: EL0's, EL1's, or EL1's with PAN.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum View {
        El0,
        El1,
        El1Pan,
    }

    /// Which low-half translations code maintenance makes stale (`flush_code_at`).
    #[derive(Clone, Copy, Debug)]
    enum Stale {
        /// A TLBI's: the contexts of its ASID (`None`: every ASID).
        Asid(Option<u16>),
        /// IC IVAU's: the contexts mapping the VA to the page the current regime does.
        SamePa,
    }

    thread_local! {
        static WIDE_FLUSH: bool = std::env::var_os("HAYATE_WIDE_FLUSH").is_some();
        static TLBI_ALL: Option<String> = std::env::var("HAYATE_TLBI_ALL").ok();
    }

    /// A fastmem space's key (docs/SYSTEM.md): the view and the translation regime.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    struct SpaceKey {
        view: View,
        mmu: bool,
        ttbr0: u64,
        ttbr1: u64,
        tcr: u64,
    }

    /// A translation context's key: the EL and the regime (the code a VA holds depends on both).
    /// The regime half is `ttbr`: TTBR0 for the low half, TTBR1 (with `hi`) for the high half. Not
    /// the EL: the kernel's half runs at EL1 and the user's at EL0 (PXN), so a syscall keeps both
    /// halves' translations and the indirect-branch table.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    struct CtxKey {
        el: u8,
        mmu: bool,
        hi: bool,
        ttbr: u64,
        tcr: u64,
        /// When `!hi && (tcr & TCR_A1 != 0)` (iBoot's microkernel), TTBR1 holds the ASID; keying
        /// on it lets `TLBI ASIDE1` drop only the matching ASID instead of all low-half contexts.
        asid_a1: u16,
    }

    /// Fastmem spaces kept at most (each segment table is 512 KB). The kernel half's windows are
    /// shared (`Env::hi_owners`), so a space costs its table and its own user pages.
    const MAX_SPACES: usize = 320;
    const TCR_A1: u64 = 1 << 22;

    /// The vCPUs' shared fastmem state (`ENV_LOCK` held while it is used).
    struct Env {
        windows: Windows,
        /// Space `id` is `spaces[id - 1]`; `space_of[i]` its key, `space_used[i]` when it was last
        /// selected (spaces are recycled, least recently used first, past `MAX_SPACES`).
        spaces: Vec<Box<Space>>,
        space_keys: HashMap<SpaceKey, usize>,
        space_of: Vec<SpaceKey>,
        space_used: Vec<u64>,
        clock: u64,
        /// Shared owners of the kernel half's windows, by regime (view, TTBR1, TCR): every space of
        /// one regime points at the same windows there (hayate-mem window.rs). Empty with
        /// HAYATE_NOSHARE=1.
        hi_owners: HashMap<(View, u64, u64), u64>,
        share_hi: bool,
        // Counters.
        faults: u64,
        aliases: u64,
        /// Faults whose mapping the host refused (they took the slow path).
        host_refusals: u64,
    }

    /// Guest RAM and the device bus: fixed once the vCPUs run (no lock).
    struct Board {
        ram: Arc<VmRam>,
        bus: Bus,
    }
    static BOARD: std::sync::OnceLock<Board> = std::sync::OnceLock::new();
    fn ram() -> &'static Arc<VmRam> {
        &BOARD.get().expect("board").ram
    }
    fn bus() -> &'static Bus {
        &BOARD.get().expect("board").bus
    }
    static MMIO: AtomicU64 = AtomicU64::new(0);

    const MAX_CPUS: usize = 8;

    /// One vCPU's regime: the space it runs in and the tables it walks (its own thread's only).
    struct Local {
        cur: usize,
        cur_table: u64,
        /// At EL1: the spaces of the current regime with PAN clear and set (`Cpu.seg_pan`).
        pan_pair: [usize; 2],
        pan_tables: [u64; 2],
        /// The regime the current space walks with.
        regs: Regs,
        mmu: bool,
        view: View,
        /// Current guest instruction-fetch / trace page size (log2): 14 for 16 KB granule, 12 otherwise.
        page_log2: u32,
        last: (u64, u64, u64),
        repeats: u32,
        /// What `switch` last selected for (view, MMU, TTBR0, TTBR1, TCR, EL), and how many times
        /// since it took the lock: the same regime again needs nothing shared.
        last_key: Option<(View, bool, u64, u64, u64, u8)>,
        fast: u32,
        /// This vCPU's translation contexts (its translator's own ids: no lock), and the
        /// (hi, TTBR, TCR, asid_a1) of each (for TLBI by ASID / VA and narrow flushes).
        ctx_keys: HashMap<CtxKey, u64>,
        ctx_info: HashMap<u64, (bool, u64, u64, u16)>,
        /// The spaces this vCPU has selected: (slot, its segment table, the slot's generation then).
        space_cache: HashMap<SpaceKey, (usize, u64, u64)>,
        slow: u32,
    }

    impl Local {
        fn new() -> Local {
            Local { cur: usize::MAX, cur_table: 0, pan_pair: [usize::MAX; 2], pan_tables: [0; 2], regs: Regs::default(), mmu: false, view: View::El1, page_log2: 12, last: (0, 0, 0), repeats: 0, last_key: None, fast: 0, ctx_keys: HashMap::default(), ctx_info: HashMap::default(), space_cache: HashMap::default(), slow: 0 }
        }

        fn el_of(&self) -> u8 {
            if self.view == View::El0 {
                0
            } else {
                1
            }
        }

        /// The current regime's mapping of `va` (the identity, all permissions, with the MMU off),
        /// with PAN applied for the EL1-with-PAN view.
        fn translate(&self, va: u64) -> Result<Mapping, walk::Fault> {
            translate_with(ram(), self.mmu, &self.regs, self.view == View::El1Pan, va)
        }

        /// Translated code switched spaces itself (MSR PAN, #imm: `Cpu.seg_pan`): follow it.
        fn sync_view(&mut self, seg_table: u64) {
            if self.cur_table == seg_table {
                return;
            }
            for k in 0..2 {
                if self.pan_pair[k] != usize::MAX && self.pan_tables[k] == seg_table {
                    self.cur = self.pan_pair[k];
                    self.cur_table = seg_table;
                    self.view = if k == 0 { View::El1 } else { View::El1Pan };
                    return;
                }
            }
            panic!("hayate-vm: segment table {seg_table:#x} is no space's");
        }
    }

    static LOCALS: [std::sync::atomic::AtomicPtr<Local>; MAX_CPUS] = [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; MAX_CPUS];
    thread_local! {
        static LOCAL: std::cell::Cell<*mut Local> = const { std::cell::Cell::new(std::ptr::null_mut()) };
        /// This thread's vCPU index (0 for other threads).
        static ME: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// This vCPU's regime (another thread: CPU 0's, for debugging views).
    fn local() -> &'static mut Local {
        let p = LOCAL.with(|l| l.get());
        let p = if p.is_null() { LOCALS[0].load(Ordering::Acquire) } else { p };
        unsafe { &mut *p }
    }

    fn me() -> usize {
        ME.with(|m| m.get())
    }

    /// Make this thread vCPU `i`'s.
    fn become_vcpu(i: usize) {
        let l = Box::leak(Box::new(Local::new()));
        LOCALS[i].store(l, Ordering::Release);
        LOCAL.with(|c| c.set(l));
        ME.with(|m| m.set(i));
        // Translated code keeps the guest's SP in the host's: faults run on their own stack.
        unsafe {
            let size = 256 << 10;
            let mem = libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            let ss = libc::stack_t { ss_sp: mem, ss_flags: 0, ss_size: size };
            assert_eq!(libc::sigaltstack(&ss, std::ptr::null_mut()), 0);
        }
    }

    /// The shared fastmem state's lock: a spin lock, as its holders keep it for microseconds (an
    /// mmap at most) and its waiters are vCPU threads with nothing else to do: a futex sleep and
    /// wake-up cost more than the wait (they were a tenth of four vCPUs' time).
    /// TLBIs so far (counted under the lock): a fault's walk done before the lock still holds if
    /// none came meanwhile.
    static TLBI_GEN: AtomicU64 = AtomicU64::new(0);
    static ENV_LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    struct EnvGuard;
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            ENV_LOCK.store(false, Ordering::Release);
        }
    }
    fn lock() -> EnvGuard {
        let mut spins = 0u32;
        while ENV_LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while ENV_LOCK.load(Ordering::Relaxed) {
                spins += 1;
                if spins < 1 << 16 {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
        }
        EnvGuard
    }

    /// `GuestFetch::ident`'s cache by `(page_log2, physical page address)` (its own lock: the
    /// translators look it up for every trace).
    static PAGE_IDS: std::sync::Mutex<Option<HashMap<(u32, u64), u64>>> = std::sync::Mutex::new(None);
    fn page_ids() -> std::sync::MutexGuard<'static, Option<HashMap<(u32, u64), u64>>> {
        PAGE_IDS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What one vCPU's TLB or code maintenance asks of the others' translators.
    #[derive(Clone)]
    enum TrOp {
        /// Every translation (IC IALLU, code in the kernel half).
        Flush,
        /// TLBI ALL.
        DropAll,
        /// TLBI by ASID: these contexts, where they hold non-global code.
        DropNg { asid: u64, asid_mask: u64 },
        /// TLBI by VA or range: code in `[lo, hi)`, as the issuer's regime saw it.
        Code { lo: u64, hi: u64, va: u64, asid: Option<u16>, tcr: u64, mmu: bool, regs: Regs },
        /// IC IVAU: the page of `va`.
        Ic { va: u64, pg: u32, tcr: u64, mmu: bool, regs: Regs },
    }

    /// A vCPU as the others see it.
    struct Peer {
        mpidr: u64,
        /// Its `Cpu` (for `exit_request`) and `SysRegs` (the watchdog's), 0 before it first starts.
        cpu: std::sync::atomic::AtomicUsize,
        sys: std::sync::atomic::AtomicUsize,
        thread: std::sync::Mutex<Option<std::thread::Thread>>,
        /// Translator work posted by the others; `posted` counts it, `acked` what was done.
        ops: std::sync::Mutex<Vec<TrOp>>,
        posted: AtomicU64,
        acked: AtomicU64,
        /// Running translated code (it may hold cached window bases), and how many times it left.
        in_guest: std::sync::atomic::AtomicBool,
        epoch: AtomicU64,
        /// PSCI: 0 off, 1 on, 2 on pending.
        state: std::sync::atomic::AtomicU8,
        start: std::sync::Mutex<Option<(u64, u64)>>,
        wake: std::sync::Condvar,
    }

    static PEERS: std::sync::OnceLock<Vec<Peer>> = std::sync::OnceLock::new();
    fn peers() -> &'static [Peer] {
        PEERS.get().map(|v| v.as_slice()).unwrap_or(&[])
    }

    fn kick(p: &Peer) {
        let c = p.cpu.load(Ordering::Acquire);
        if c != 0 {
            exit_request(unsafe { &*(c as *const Cpu) }).store(1, Ordering::Release);
        }
        if let Some(t) = p.thread.lock().unwrap().as_ref() {
            t.unpark();
        }
    }

    /// Hand `op` to every other vCPU's translator, and make the running ones leave translated
    /// code to do it (before their next trace).
    fn post(op: &TrOp) {
        let me = me();
        for (i, p) in peers().iter().enumerate() {
            if i == me {
                continue;
            }
            {
                let mut q = p.ops.lock().unwrap();
                if q.len() >= 64 {
                    q.clear();
                    q.push(TrOp::Flush);
                } else {
                    q.push(op.clone());
                }
                p.posted.fetch_add(1, Ordering::SeqCst);
            }
            if p.state.load(Ordering::Acquire) != 0 {
                kick(p);
            }
        }
    }

    /// Windows emptied while other vCPUs ran wait until each has left translated code once.
    struct VcpuGrace;
    impl hayate_mem::window::Grace for VcpuGrace {
        fn stamp(&self) -> [u64; 8] {
            std::sync::atomic::fence(Ordering::SeqCst);
            let mut s = [0; 8];
            for (i, p) in peers().iter().enumerate() {
                s[i] = p.epoch.load(Ordering::SeqCst);
            }
            s
        }
        fn passed(&self, s: &[u64; 8]) -> bool {
            let me = me();
            peers().iter().enumerate().all(|(i, p)| i == me || !p.in_guest.load(Ordering::SeqCst) || p.epoch.load(Ordering::SeqCst) != s[i])
        }
        fn hurry(&self) {
            let me = me();
            for (i, p) in peers().iter().enumerate() {
                if i != me && p.in_guest.load(Ordering::Relaxed) {
                    kick(p);
                }
            }
        }
    }

    /// Each vCPU's current space and PAN pair (`usize::MAX`: none): never recycled while a vCPU
    /// may run in them. A vCPU sets its own without the lock (`switch`'s cached path).
    static PINNED: [[std::sync::atomic::AtomicUsize; 3]; MAX_CPUS] = [const { [const { std::sync::atomic::AtomicUsize::new(usize::MAX) }; 3] }; MAX_CPUS];
    /// Each space slot's generation: moves when the slot is recycled for another key.
    /// HAYATE_EXIT_PAN unset: MSR PAN, #imm switches spaces in translated code.
    static PAN_INLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    static SLOT_GEN: [AtomicU64; MAX_SPACES] = [const { AtomicU64::new(0) }; MAX_SPACES];
    /// When each space slot was last switched to (the host's counter, `now_ticks`), from the
    /// lock-free path too: the recency that space recycling and the windows' GC go by.
    static SLOT_SEEN: [AtomicU64; MAX_SPACES] = [const { AtomicU64::new(0) }; MAX_SPACES];

    /// The host's virtual counter (CNTVCT_EL0): cheap, monotonic, no shared writes.
    #[inline]
    fn now_ticks() -> u64 {
        #[cfg(target_arch = "aarch64")]
        {
            let t: u64;
            unsafe { std::arch::asm!("mrs {}, cntvct_el0", out(reg) t, options(nomem, nostack)) };
            t
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            T0.get_or_init(Instant::now).elapsed().as_micros() as u64
        }
    }

    /// Ticks of `now_ticks` per second.
    fn tick_hz() -> u64 {
        #[cfg(target_arch = "aarch64")]
        {
            let f: u64;
            unsafe { std::arch::asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
            f.max(1)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            1_000_000
        }
    }

    fn seen(i: usize) {
        if let Some(s) = SLOT_SEEN.get(i) {
            s.store(now_ticks(), Ordering::Relaxed);
        }
    }

    fn pinned(i: usize) -> bool {
        PINNED.iter().any(|p| p.iter().any(|x| x.load(Ordering::SeqCst) == i))
    }

    fn pin(me: usize, ids: [usize; 3]) {
        for (k, &i) in ids.iter().enumerate() {
            PINNED[me][k].store(i, Ordering::SeqCst);
        }
        std::sync::atomic::fence(Ordering::SeqCst);
    }

    static mut ENV: *mut Env = std::ptr::null_mut();
    /// The translator, for the SIGILL report (debugging: a guest instruction copied that the host
    /// cannot execute).
    static mut TR: *const Translator = std::ptr::null();

    extern "C" fn on_sigill(_sig: i32, _info: *mut libc::siginfo_t, uc: *mut libc::c_void) {
        unsafe {
            let mc = &(*(uc as *const libc::ucontext_t)).uc_mcontext;
            let pc = mc.pc as usize;
            let word = *(pc as *const u32);
            let mut guest = None;
            if !TR.is_null() {
                for t in (*TR).traces() {
                    let start = t.indirect - 8;
                    if pc >= start && pc < start + t.host_words as usize * 4 {
                        guest = Some(t.guest);
                    }
                }
            }
            eprintln!("hayate-vm: SIGILL at host {pc:#x} word {word:#010x} in trace of guest {guest:#x?}");
            libc::_exit(132);
        }
    }

    fn env() -> &'static mut Env {
        unsafe { &mut *ENV }
    }

    impl Env {
        /// The space for `sk`: found, made, or (past MAX_SPACES) the least recently used one
        /// recycled. Stamps it as just used.
        fn space_index(&mut self, sk: SpaceKey) -> usize {
            let e = self;
            e.clock += 1;
            let idx = match e.space_keys.get(&sk) {
                Some(&i) => i,
                None if e.spaces.len() < MAX_SPACES => {
                    let id = e.spaces.len() as u32 + 1;
                    e.spaces.push(Box::new(e.windows.new_space(id)));
                    e.space_of.push(sk);
                    e.space_used.push(0);
                    e.space_keys.insert(sk, id as usize - 1);
                    e.set_hi_owner(id as usize - 1, sk);
                    id as usize - 1
                }
                None => {
                    // Recycle the least recently selected space no vCPU is in. Its slot's generation
                    // moves first: a vCPU that pins it from its cache after that sees the change
                    // (`switch`), and one that pinned it before is seen here (both SeqCst).
                    let mut skip: Vec<usize> = Vec::new();
                    let i = loop {
                        let i = (0..e.spaces.len()).filter(|i| !skip.contains(i) && !pinned(*i)).min_by_key(|&i| SLOT_SEEN[i].load(Ordering::Relaxed)).unwrap();
                        SLOT_GEN[i].fetch_add(1, Ordering::SeqCst);
                        std::sync::atomic::fence(Ordering::SeqCst);
                        if !pinned(i) {
                            break i;
                        }
                        skip.push(i);
                    };
                    let sp = &mut *e.spaces[i] as *mut Space;
                    e.windows.drop_space(unsafe { &mut *sp }).expect("drop space");
                    let old = e.space_of[i];
                    e.space_keys.remove(&old);
                    e.space_of[i] = sk;
                    e.space_keys.insert(sk, i);
                    e.set_hi_owner(i, sk);
                    i
                }
            };
            e.space_used[idx] = e.clock;
            idx
        }

        fn space_ptr(&mut self, id: u32) -> Option<*mut Space> {
            self.spaces.get_mut(id as usize - 1).map(|s| {
                // The windows' GC reads the space's recency here (the lock-free switch keeps it
                // in SLOT_SEEN only).
                s.last_used = SLOT_SEEN[id as usize - 1].load(Ordering::Relaxed);
                &mut **s as *mut Space
            })
        }

        /// Every space's pages back to unmapped (TLBI: first version, docs/SYSTEM.md).
        fn drop_all(&mut self) {
            let owners: Vec<u64> = self.hi_owners.values().copied().collect();
            for o in owners {
                self.drop_owner(o);
            }
            for i in 0..self.spaces.len() {
                let s = &mut *self.spaces[i] as *mut Space;
                self.windows.drop_space(unsafe { &mut *s }).expect("drop space");
            }
        }

        /// The shared kernel-half windows of `owner` go.
        fn drop_owner(&mut self, owner: u64) {
            let envp = self as *mut Env;
            self.windows.drop_owner(owner, &mut |id| unsafe { (*envp).space_ptr(id) }).expect("drop owner");
        }

        /// Give space `i` (just made or recycled for `sk`) its shared kernel-half owner.
        fn set_hi_owner(&mut self, i: usize, sk: SpaceKey) {
            let sp = &mut self.spaces[i];
            if !self.share_hi || !sk.mmu {
                sp.hi_owner = 0;
                sp.hi_shares_asid = false;
                return;
            }
            let n = self.hi_owners.len() as u64;
            let owner = *self.hi_owners.entry((sk.view, sk.ttbr1, sk.tcr)).or_insert(hayate_mem::window::SHARED_OWNER_BASE + n);
            sp.hi_owner = owner;
            sp.hi_shares_asid = sk.tcr & TCR_A1 != 0;
        }
    }

    fn translate_with(ram: &VmRam, mmu: bool, regs: &Regs, pan: bool, va: u64) -> Result<Mapping, walk::Fault> {
        translate_with_run(ram, mmu, regs, pan, va, 0, 0).map(|(m, _, _)| m)
    }

    fn translate_with_run(ram: &VmRam, mmu: bool, regs: &Regs, pan: bool, va: u64, max_before: usize, max_after: usize) -> Result<(Mapping, usize, usize), walk::Fault> {
        if !mmu {
            return Ok((Mapping { pa: va, size_log2: 21, el0_read: true, el0_write: true, el0_exec: true, el1_read: true, el1_write: true, el1_exec: true, non_global: false }, 0, 0));
        }
        let (mut m, b, a) = walk::walk_run(ram, regs, va, max_before, max_after)?;
        if pan && (m.el0_read || m.el0_write) {
            m.el1_read = false;
            m.el1_write = false;
        }
        Ok((m, b, a))
    }

    struct Hooks;

    impl fault::Hooks for Hooks {
        fn fault(&self, cpu: &mut Cpu, site: &Site, va: u64, via: u64) -> Outcome {
            let l = local();
            l.sync_view(cpu.seg_table);
            if l.last == (site.guest_pc, va, via) {
                l.repeats += 1;
                if l.repeats > 16 {
                    return Outcome::SlowPath;
                }
            } else {
                l.repeats = 0;
            }
            l.last = (site.guest_pc, va, via);
            // The handler is a quiescent point for the windows' grace (fault::handler then
            // recomputes every cached base live at the site from the table, or leaves translated
            // code): counted, so a window emptied before it can be given out again. No window free
            // yet (all in quarantine): the others are hurried and the fill tried again, never the
            // slow path (the dispatcher's emulation of an exclusive or atomic access is not atomic
            // against the other vCPUs).
            let peer = peers().get(me());
            let mut attempt = 0u32;
            loop {
                let r = fault_once(l, site, va, via);
                if let Some(p) = peer {
                    p.epoch.fetch_add(1, Ordering::SeqCst);
                }
                if let Some(o) = r {
                    return o;
                }
                hayate_mem::window::Grace::hurry(&VcpuGrace);
                attempt += 1;
                if attempt < 64 {
                    for _ in 0..256 {
                        std::hint::spin_loop();
                    }
                } else {
                    std::thread::yield_now();
                }
            }
        }
    }

    /// One try at mapping what the access at `site` needs: `None` when no window was free.
    fn fault_once(l: &mut Local, site: &Site, va: u64, via: u64) -> Option<Outcome> {
        let end = va.wrapping_add(site.size.max(1) as u64 - 1);
        let pages = if (va ^ end) >> 14 == 0 { 1 } else { 2 };
        let el = l.el_of();
        // The guest's tables are walked before the lock (they are the guest's, in RAM): a TLBI
        // meanwhile (it counts under the lock) may have made a walk stale, and then it is done again.
        let walk_at = |a: u64| {
            let is_alias = via >> SEG_LOG2 != a >> SEG_LOG2;
            let (mb, ma) = if is_alias { (0, 0) } else { (16, 111) };
            (is_alias, translate_with_run(ram(), l.mmu, &l.regs, l.view == View::El1Pan, a, mb, ma))
        };
        let gen = TLBI_GEN.load(Ordering::Acquire);
        let mut walks = [walk_at(va), (false, Err(walk::Fault::Translation { level: 0 }))];
        if pages == 2 {
            walks[1] = walk_at(end);
        }
        let _g = lock();
        if TLBI_GEN.load(Ordering::Relaxed) != gen {
            walks[0] = walk_at(va);
            if pages == 2 {
                walks[1] = walk_at(end);
            }
        }
        let e = env();
        e.faults += 1;
        for (a, (is_alias, w)) in [va, end].into_iter().zip(walks).take(pages) {
            let (m, before, after) = match w {
                Ok(x) => x,
                Err(f) => return Some(Outcome::GuestAbort { far: a, iss: fault::data_abort_iss(site, f.fsc()) }),
            };
            if is_alias {
                e.aliases += 1;
            }
            let sp = &mut *e.spaces[l.cur] as *mut Space;
            let envp = e as *mut Env;
            let r = e.windows.fill_via_span(unsafe { &mut *sp }, via, a, &m, before, after, el, site.access, &mut |id| unsafe { (*envp).space_ptr(id) });
            match r {
                Ok(_) => {}
                Err(FillError::Busy) => return None,
                Err(FillError::NotRam) | Err(FillError::Far) => return Some(Outcome::SlowPath),
                Err(FillError::Guest) => return Some(Outcome::GuestAbort { far: a, iss: fault::data_abort_iss(site, 0x0f) }),
                Err(FillError::Host(err)) => {
                    // The host refused a mapping even after emptying windows (out of VMAs):
                    // the dispatcher performs this access instead.
                    e.host_refusals += 1;
                    if e.host_refusals.is_power_of_two() {
                        eprintln!("hayate-vm: mmap failed ({err}) at va {a:#x} ({} times): slow path", e.host_refusals);
                    }
                    return Some(Outcome::SlowPath);
                }
            }
        }
        Some(Outcome::Retry)
    }

    /// Why an instruction fetch failed: the IFSC.
    fn fetch_fault(va: u64, el: u8) -> u32 {
        match local().translate(va) {
            Err(f) => f.fsc(),
            Ok(m) if !m.allows(el, Access::Exec) => 0x0f,
            Ok(_) => 0x10, // not RAM: synchronous external abort
        }
    }

    /// Instruction fetch for the translator. Within one translation the guest's mappings cannot
    /// change, so the last guest page's walk is kept (`begin` forgets it): a trace's words come
    /// from one page (`e.page_log2`, 16 KB on macOS, 4 KB otherwise).
    #[derive(Default)]
    struct GuestFetch {
        /// (VA >> page_log2, host address of the page's RAM, its PA, page_log2, non_global), or (u64::MAX, ..).
        page: (u64, usize, u64, u32, bool),
    }

    impl GuestFetch {
        fn new() -> Self {
            GuestFetch { page: (u64::MAX, 0, 0, 12, true) }
        }

        /// The host address of the executable RAM page holding `va`, and that page's PA.
        fn page_of(&mut self, va: u64) -> Option<(usize, u64, u32)> {
            let l = local();
            let pg = l.page_log2;
            let m = l.translate(va).ok()?;
            if !m.allows(l.el_of(), Access::Exec) {
                return None;
            }
            let psize = 1u64 << pg;
            let pa = m.pa & !(psize - 1);
            let host = ram().host(pa, psize)? as usize;
            self.page = (va >> pg, host, pa, pg, m.non_global);
            Some((host, pa, pg))
        }
    }

    impl Fetch for GuestFetch {
        fn begin(&mut self) {
            self.page = (u64::MAX, 0, 0, 12, true);
        }

        fn fetch(&mut self, va: u64) -> Option<u32> {
            let pg = local().page_log2;
            let host = if self.page.0 == va >> pg && self.page.3 == pg { self.page.1 } else { self.page_of(va)?.0 };
            let off = (va & (((1u64 << pg) - 1) & !3)) as usize;
            Some(unsafe { ((host + off) as *const u32).read_unaligned() })
        }

        fn non_global(&mut self, va: u64) -> bool {
            let pg = local().page_log2;
            if self.page.0 == va >> pg && self.page.3 == pg {
                self.page.4
            } else if self.page_of(va).is_some() {
                self.page.4
            } else {
                true
            }
        }

        fn ident(&mut self, va: u64, _n: u32) -> Option<u64> {
            let pg = local().page_log2;
            let (host, pa, pg) = if self.page.0 == va >> pg && self.page.3 == pg {
                (self.page.1, self.page.2, self.page.3)
            } else {
                self.page_of(va)?
            };
            if let Some(h) = page_ids().get_or_insert_with(HashMap::default).get(&(pg, pa)).copied() {
                return Some(h);
            }
            // The physical page and all its words (a trace never leaves its page), mixed in four
            // lanes: a strong 64-bit mix, so a match means the same code at the same place.
            let mix = |h: u64, v: u64| {
                let x = (h ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                x ^ (x >> 29)
            };
            let nwords = 1usize << (pg - 3);
            let words = unsafe { std::slice::from_raw_parts(host as *const u64, nwords) };
            let mut l = [0x6a09_e667_f3bc_c908u64 ^ pa ^ (pg as u64), 0xbb67_ae85_84ca_a73b, 0x3c6e_f372_fe94_f82b, 0xa54f_f53a_5f1d_36f1];
            for c in words.chunks_exact(4) {
                for i in 0..4 {
                    l[i] = mix(l[i], c[i]);
                }
            }
            let h = mix(mix(mix(mix(pa ^ (pg as u64), l[0]), l[1]), l[2]), l[3]) | 1;
            page_ids().get_or_insert_with(HashMap::default).insert((pg, pa), h);
            Some(h)
        }
    }

    /// Code maintenance: the page holding `va` (None, or no mapping: every page) may hold new code.
    fn forget_code(va: Option<u64>) {
        let pa = va.and_then(|va| local().translate(va).ok()).map(|m| m.pa);
        let mut ids = page_ids();
        let ids = ids.get_or_insert_with(HashMap::default);
        match pa {
            Some(pa) => {
                ids.remove(&(12, pa & !0xfff));
                ids.remove(&(14, pa & !0x3fff));
            }
            None => ids.clear(),
        }
    }

    /// Guest accesses the dispatcher performs (device memory, DC ZVA): through the current
    /// regime at the current EL, to RAM or the bus.
    struct GuestMem {
        mmio_unbacked: u64,
    }

    impl GuestMem {
        fn pa(&self, va: u64, write: bool) -> Result<u64, MemFault> {
            let l = local();
            let m = l.translate(va).map_err(|_| MemFault { va, write })?;
            if !m.allows(l.el_of(), if write { Access::Write } else { Access::Read }) {
                return Err(MemFault { va, write });
            }
            Ok(m.pa)
        }
    }

    /// HAYATE_MMIO_TRACE=1: every device register access to stderr (for bring-up of new firmware).
    fn mmio_trace() -> bool {
        static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *T.get_or_init(|| std::env::var_os("HAYATE_MMIO_TRACE").is_some())
    }

    impl MemOps for GuestMem {
        fn read(&mut self, va: u64, size: usize) -> Result<u128, MemFault> {
            if size == 16 {
                let lo = self.read(va, 8)?;
                let hi = self.read(va + 8, 8)?;
                return Ok(lo | hi << 64);
            }
            let pa = self.pa(va, false)?;
            let ram = ram();
            if ram.contains(pa, size as u64) {
                let mut b = [0u8; 8];
                if !ram.read(pa, &mut b[..size]) {
                    return Err(MemFault { va, write: false });
                }
                return Ok(u64::from_le_bytes(b) as u128);
            }
            MMIO.fetch_add(1, Ordering::Relaxed);
            let r = bus().read(pa, size as u8);
            if mmio_trace() {
                eprintln!("mmio r {pa:#x}/{size} = {:#x?}", r);
            }
            Ok(match r {
                Some(v) => v as u128,
                None => {
                    self.mmio_unbacked += 1;
                    if self.mmio_unbacked <= 16 {
                        eprintln!("hayate-vm: read of unbacked pa {pa:#x} (size {size})");
                    }
                    0
                }
            })
        }

        fn write(&mut self, va: u64, size: usize, value: u128) -> Result<(), MemFault> {
            if size == 16 {
                self.write(va, 8, value & u64::MAX as u128)?;
                return self.write(va + 8, 8, value >> 64);
            }
            let pa = self.pa(va, true)?;
            let ram = ram();
            if ram.contains(pa, size as u64) {
                let b = (value as u64).to_le_bytes();
                if !ram.write(pa, &b[..size]) {
                    return Err(MemFault { va, write: true });
                }
                return Ok(());
            }
            MMIO.fetch_add(1, Ordering::Relaxed);
            if mmio_trace() {
                eprintln!("mmio w {pa:#x}/{size} = {:#x}", value as u64);
            }
            // HAYATE_DUMP_ON_PANIC=<file>: the first 4 MB of RAM when the guest reports a panic.
            if pa == vmapple::PVPANIC {
                if let Some(path) = std::env::var_os("HAYATE_DUMP_ON_PANIC") {
                    let mut b = vec![0u8; 4 << 20];
                    if ram.read(vmapple::MEM, &mut b) && std::fs::write(&path, &b).is_ok() {
                        eprintln!("hayate-vm: RAM {:#x}.. dumped", vmapple::MEM);
                    }
                }
            }
            if !bus().write(pa, value as u64, size as u8) {
                self.mmio_unbacked += 1;
                if self.mmio_unbacked <= 16 {
                    eprintln!("hayate-vm: write of unbacked pa {pa:#x} (size {size}) = {:#x}", value as u64);
                }
            }
            Ok(())
        }
    }

    struct Devices {
        gic: Arc<Gic>,
        timers: Arc<Timers>,
    }

    impl SysDevices for Devices {
        fn icc_read(&mut self, cpu: usize, reg: u32) -> Option<u64> {
            self.gic.icc_read(cpu, reg)
        }
        fn icc_write(&mut self, cpu: usize, reg: u32, value: u64) -> bool {
            self.gic.icc_write(cpu, reg, value)
        }
        fn timer_read(&mut self, cpu: usize, reg: u32) -> Option<u64> {
            self.timers.sysreg_read(cpu, reg)
        }
        fn timer_write(&mut self, cpu: usize, reg: u32, value: u64) -> bool {
            self.timers.sysreg_write(cpu, reg, value)
        }
        fn irq_line(&mut self, cpu: usize) -> bool {
            self.gic.irq_pending(cpu)
        }
        fn fiq_line(&mut self, cpu: usize) -> bool {
            self.gic.fiq_pending(cpu)
        }
    }

    #[derive(Default)]
    struct Counters {
        exits: [u64; 5],
        sysregs: u64,
        irqs: u64,
        exceptions: u64,
        svcs: u64,
        hvcs: u64,
        aborts: u64,
        waits: u64,
        tlbis: u64,
        ics: u64,
        user_flushes: u64,
        ic_el: [u64; 2],
        ic_hit: u64,
        /// Low-half code invalidations narrowed to some contexts (`flush_code_at`).
        narrow_flushes: u64,
        /// System instructions that exited, by encoding without Rt (HAYATE_STATS).
        hist: HashMap<u32, u64>,
        /// HAYATE_STATS=<seconds>: report every so often.
        stats_every: f64,
        /// Returns from translated code (HAYATE_STATS: when to look at the clock).
        runs: u64,
        next_stats: f64,
    }

    struct Vm {
        /// Which vCPU (its GIC redistributor, timers, MPIDR).
        idx: usize,
        tr: Translator,
        v: Vcpu,
        sys: SysRegs,
        dev: Devices,
        mem: GuestMem,
        c: Counters,
        start: Instant,
        /// PSCI CPU_OFF: stop once this exit is done.
        off: bool,
    }

    fn exit_request(cpu: &Cpu) -> &AtomicU32 {
        unsafe { &*(&cpu.exit_request as *const u32 as *const AtomicU32) }
    }

    impl Vm {
        fn report(&self) {
            let s = self.tr.stats;
            let _g = lock();
            let e = env();
            let c = &self.c;
            eprintln!(
                "hayate-vm: {:.3}s  traces {}  guest insns translated {}  host words {} ({:.2}/insn)  chains {}  flushes {}  lookups {} (stubs {})  by region (kernel/shared/user) {:?} again {:?} lost {:?}  full flushes {}  revived {} ({} insns)  shared {} ({} insns)  ic el0 {} el1 {} hit {}",
                self.start.elapsed().as_secs_f64(),
                s.traces,
                s.guest_insns,
                s.host_words,
                s.host_words as f64 / s.guest_insns.max(1) as f64,
                s.chains,
                s.flushes,
                self.v.lookups,
                self.v.link_lookups,
                s.insns_by_region,
                s.insns_again,
                s.insns_lost,
                s.full_flushes,
                s.revived,
                s.revived_insns,
                s.shared,
                s.shared_insns,
                c.ic_el[0],
                c.ic_el[1],
                c.ic_hit
            );
            eprintln!(
                "hayate-vm: exits requested {} exception {} (svc {} hvc {}) abort {} system {}  sysregs {}  mmio {}  irqs {}  aborts {}  waits {}  tlbi {}  ic {}  faults {} (aliases {})  spaces {}  kernel halves {}  evictions {} (for room {})  mapped pages {} (vmas {}, refused {})  nG refused {}  user flushes {} (narrowed {})  busy {}",
                c.exits[1], c.exits[2], c.svcs, c.hvcs, c.exits[3], c.exits[4], c.sysregs, MMIO.load(Ordering::Relaxed), c.irqs, c.aborts, c.waits, c.tlbis, c.ics, e.faults, e.aliases, e.spaces.len(), e.hi_owners.len(), e.windows.evictions, e.windows.gc_evictions, e.windows.mapped_pages, e.windows.mapped_vmas, e.windows.enomem, e.windows.shared_refused, c.user_flushes, c.narrow_flushes, e.windows.busy
            );
            if peers().len() > 1 {
                let on: Vec<String> = peers().iter().map(|p| ["off", "on", "pending"][p.state.load(Ordering::Relaxed).min(2) as usize].to_string()).collect();
                eprintln!("hayate-vm: cpus {}", on.join(" "));
            }
            let mut h: Vec<_> = c.hist.iter().map(|(&k, &v)| (v, k)).collect();
            h.sort_unstable_by(|a, b| b.cmp(a));
            let top: Vec<String> = h.iter().take(12).map(|(n, k)| format!("{k:#010x}:{n}")).collect();
            if !top.is_empty() {
                eprintln!("hayate-vm: system insns {}", top.join(" "));
            }
        }

        fn stop(&self, why: &str) -> ! {
            eprintln!(
                "hayate-vm: stopped: {why} at pc {:#x} el {} insn {:#010x}  elr {:#x} esr {:#x} far {:#x}",
                self.v.cpu.pc, self.v.cpu.el, self.v.cpu.insn, self.sys.elr_el1, self.sys.esr_el1, self.sys.far_el1
            );
            self.report();
            std::process::exit(134);
        }

        /// Select the space and translation context the vCPU's state calls for.
        fn switch(&mut self) {
            let l = local();
            let cpu = &mut self.v.cpu;
            let mmu = self.sys.sctlr_el1 & 1 != 0;
            let (ttbr0, ttbr1, tcr) = if mmu { (self.sys.ttbr0_el1, self.sys.ttbr1_el1, self.sys.tcr_el1) } else { (0, 0, 0) };
            let view = match (cpu.el, self.sys.pan()) {
                (0, _) => View::El0,
                (_, false) => View::El1,
                (_, true) => View::El1Pan,
            };
            // The same regime as last time (its spaces are pinned, its contexts' ids fixed): only
            // now and then through the lock, to keep the spaces' recency stamps current.
            let key = (view, mmu, ttbr0, ttbr1, tcr, cpu.el);
            if l.last_key == Some(key) && l.fast < 1024 && cpu.seg_table == l.cur_table {
                l.fast += 1;
                let el = cpu.el;
                self.v.select_lut(&self.tr, el);
                return;
            }
            l.fast = 0;
            l.last_key = Some(key);
            let me = self.idx;
            let sk = SpaceKey { view, mmu, ttbr0, ttbr1, tcr };
            let pan_inline = PAN_INLINE.load(Ordering::Relaxed);
            let other = (view != View::El0 && pan_inline).then(|| SpaceKey { view: if view == View::El1 { View::El1Pan } else { View::El1 }, ..sk });
            // A regime this vCPU has run before: its spaces from the cache, without the lock, if
            // their slots still hold them once pinned. Every 64th time through the lock (the
            // spaces' recency stamps).
            l.slow += 1;
            if l.slow % 64 != 0 {
                if let Some(&(idx, table, gen)) = l.space_cache.get(&sk) {
                    let pair = match other {
                        None => Some(None),
                        Some(o) => l.space_cache.get(&o).map(|&x| Some(x)),
                    };
                    if let Some(pair) = pair {
                        let k = (view == View::El1Pan) as usize;
                        let ids = match pair {
                            None => [idx, usize::MAX, usize::MAX],
                            Some((o, _, _)) => {
                                let mut p = [0; 2];
                                p[k] = idx;
                                p[1 - k] = o;
                                [idx, p[0], p[1]]
                            }
                        };
                        pin(me, ids);
                        let ok = SLOT_GEN[idx].load(Ordering::SeqCst) == gen && pair.is_none_or(|(o, _, og)| SLOT_GEN[o].load(Ordering::SeqCst) == og);
                        if ok {
                            seen(idx);
                            if let Some((o, _, _)) = pair {
                                seen(o);
                            }
                            if l.mmu != mmu || l.regs.ttbr0 != ttbr0 || l.regs.ttbr1 != ttbr1 || l.regs.tcr != tcr {
                                cpu.last_ic_page = u64::MAX;
                            }
                            l.cur = idx;
                            l.cur_table = table;
                            l.mmu = mmu;
                            l.view = view;
                            l.regs = Regs { ttbr0, ttbr1, tcr };
                            let pg = if mmu && ((tcr >> 14) & 3 == 2) && ((tcr >> 30) & 3 == 1) { 14 } else { 12 };
                            l.page_log2 = pg;
                            self.tr.page_log2 = pg;
                            cpu.seg_table = table;
                            cpu.seg_pan = [0, 0];
                            match pair {
                                Some((o, ot, _)) => {
                                    let mut p = [0; 2];
                                    let mut t = [0; 2];
                                    p[k] = idx;
                                    t[k] = table;
                                    p[1 - k] = o;
                                    t[1 - k] = ot;
                                    l.pan_pair = p;
                                    l.pan_tables = t;
                                    cpu.seg_pan = t;
                                }
                                None => l.pan_pair = [usize::MAX; 2],
                            }
                            self.contexts(mmu, ttbr0, ttbr1, tcr);
                            return;
                        }
                    }
                }
            }
            let _g = lock();
            let e = env();
            let idx = e.space_index(sk);
            seen(idx);
            let regime_changed = l.mmu != mmu || l.regs.ttbr0 != ttbr0 || l.regs.ttbr1 != ttbr1 || l.regs.tcr != tcr;
            if regime_changed {
                cpu.last_ic_page = u64::MAX;
            }
            l.cur = idx;
            l.cur_table = e.spaces[idx].table_ptr() as u64;
            l.mmu = mmu;
            l.view = view;
            l.regs = Regs { ttbr0, ttbr1, tcr };
            let pg = if mmu && ((tcr >> 14) & 3 == 2) && ((tcr >> 30) & 3 == 1) { 14 } else { 12 };
            l.page_log2 = pg;
            self.tr.page_log2 = pg;
            cpu.seg_table = l.cur_table;
            pin(me, [idx, usize::MAX, usize::MAX]);
            // At EL1, the space of the other PAN setting too: MSR PAN, #imm in translated code
            // switches between the two itself (Translator::msr_imm_el1), and `sync_view` follows.
            cpu.seg_pan = [0, 0];
            if other.is_some() {
                let other = SpaceKey { view: if view == View::El1 { View::El1Pan } else { View::El1 }, ..sk };
                let k = (view == View::El1Pan) as usize;
                let o = l.pan_pair[1 - k];
                let o = if l.pan_pair[k] == idx && o < e.spaces.len() && e.space_of[o] == other {
                    o
                } else {
                    let o = e.space_index(other);
                    seen(o);
                    seen(idx);
                    o
                };
                l.pan_pair[k] = idx;
                l.pan_pair[1 - k] = o;
                seen(o);
                l.pan_tables = [e.spaces[l.pan_pair[0]].table_ptr() as u64, e.spaces[l.pan_pair[1]].table_ptr() as u64];
                cpu.seg_pan = l.pan_tables;
                pin(me, [idx, l.pan_pair[0], l.pan_pair[1]]);
            } else {
                l.pan_pair = [usize::MAX; 2];
            }
            if l.space_cache.len() > 4096 {
                l.space_cache.clear();
            }
            l.space_cache.insert(sk, (idx, l.cur_table, SLOT_GEN[idx].load(Ordering::SeqCst)));
            if let Some(o) = other.filter(|_| l.pan_pair[0] != usize::MAX) {
                let k = (o.view == View::El1Pan) as usize;
                let oi = l.pan_pair[k];
                l.space_cache.insert(o, (oi, l.pan_tables[k], SLOT_GEN[oi].load(Ordering::SeqCst)));
            }
            drop(_g);
            self.contexts(mmu, ttbr0, ttbr1, tcr);
        }

        /// The translator's contexts for the regime just selected.
        fn contexts(&mut self, mmu: bool, ttbr0: u64, ttbr1: u64, tcr: u64) {
            let l = local();
            let el = self.v.cpu.el;
            let mut ctx = |hi: bool, ttbr: u64| {
                let asid_a1 = if !hi && (tcr & TCR_A1 != 0) { (ttbr1 >> 48) as u16 } else { 0 };
                let k = CtxKey { el, mmu, hi, ttbr, tcr, asid_a1 };
                let n = l.ctx_keys.len() as u64 + 1;
                let id = *l.ctx_keys.entry(k).or_insert(n);
                l.ctx_info.insert(id, (hi, ttbr, tcr, asid_a1));
                id
            };
            let lo = ctx(false, ttbr0);
            let hi = ctx(true, ttbr1);
            let [old_lo, old_hi] = self.tr.context();
            if [lo, hi] != [old_lo, old_hi] || self.tr.cfg.el != el {
                self.tr.set_context(lo, hi, el);
            }
            self.v.select_lut(&self.tr, el);
        }

        /// TLB maintenance: unmap what it names from the fastmem spaces (shared: done here, once),
        /// and drop translations that may be stale, here and (posted) in the other vCPUs'
        /// translators (docs/SYSTEM.md, "Invalidation").
        fn tlbi(&mut self, scope: sys::TlbiScope) {
            use sys::TlbiScope;
            let g = lock();
            TLBI_GEN.fetch_add(1, Ordering::Release);
            let e = env();
            let l = local();
            let tcr_el1 = self.sys.tcr_el1;
            let asid_mask = if tcr_el1 >> 36 & 1 == 1 { 0xffff } else { 0xff };
            let page = 1u64 << 14;
            // A user-half TLBI that names an ASID reaches only the spaces of that ASID (TTBR0's,
            // TCR.A1 clear); otherwise every space.
            let a1 = tcr_el1 & TCR_A1 != 0;
            let mut invalidate = |lo: u64, hi: u64, asid: Option<u16>| {
                // A kernel-half page is unmapped once per shared owner, not once per space.
                let high = (lo >> 55) & 1 == 1;
                let only = if high || a1 { None } else { asid.map(|a| a as u64 & asid_mask) };
                let mut seen: [u64; 8] = [0; 8];
                let mut nseen = 0;
                for i in 0..e.spaces.len() {
                    if let Some(a) = only {
                        let k = e.space_of[i];
                        if !k.mmu || (k.ttbr0 >> 48) & asid_mask != a {
                            continue;
                        }
                    }
                    let sp = &mut *e.spaces[i] as *mut Space;
                    let owner = unsafe { (*sp).hi_owner };
                    if high && owner != 0 {
                        if seen[..nseen].contains(&owner) {
                            continue;
                        }
                        if nseen < seen.len() {
                            seen[nseen] = owner;
                            nseen += 1;
                        }
                    }
                    if let Err(err) = e.windows.invalidate_range(unsafe { &*sp }, lo, hi) {
                        // Out of VMAs even for that: the whole space goes (always a safe superset).
                        eprintln!("hayate-vm: invalidate range failed ({err}): dropping the space");
                        if high && owner != 0 {
                            e.drop_owner(owner);
                        }
                        e.windows.drop_space(unsafe { &mut *sp }).expect("drop space");
                    }
                }
            };
            // Debug: HAYATE_TLBI_ALL treats every TLBI as TLBI ALL.
            let scope = match (TLBI_ALL.with(|t| t.clone()).as_deref(), &scope) { (Some("1"), _) | (Some("va"), TlbiScope::Va { .. } | TlbiScope::Range { .. }) | (Some("asid"), TlbiScope::Asid { .. }) => TlbiScope::All, _ => scope };
            let op = match scope {
                TlbiScope::All => {
                    e.drop_all();
                    TrOp::DropAll
                }
                TlbiScope::Asid { asid } => {
                    let asid = asid as u64 & asid_mask;
                    // The ASID a space's non-global entries carry: TTBR0's field, or TTBR1's with
                    // TCR.A1 (iBoot's microkernel sets A1: matching TTBR0 alone left stale pages).
                    for i in 0..e.spaces.len() {
                        let k = e.space_of[i];
                        let from = if k.tcr & TCR_A1 != 0 { k.ttbr1 } else { k.ttbr0 };
                        if (from >> 48) & asid_mask == asid {
                            let sp = &mut *e.spaces[i] as *mut Space;
                            e.windows.drop_space(unsafe { &mut *sp }).expect("drop space");
                        }
                    }
                    // With TCR.A1 the kernel half's non-global pages carry TTBR1's ASID: its shared
                    // windows go too. (Without A1 shared windows hold global pages only.)
                    let tagged: Vec<u64> = e.hi_owners.iter().filter(|((_, t1, tcr), _)| tcr & TCR_A1 != 0 && (t1 >> 48) & asid_mask == asid).map(|(_, &o)| o).collect();
                    for o in tagged {
                        e.drop_owner(o);
                    }
                    // The contexts of that ASID (each translator keeps those with non-global code).
                    TrOp::DropNg { asid, asid_mask }
                }
                TlbiScope::Va { va, granule_log2, asid, .. } => {
                    let g = 1u64 << granule_log2.max(14);
                    let lo = va & !(g - 1);
                    invalidate(lo, lo + g, asid);
                    let code_lo = va & !((1 << granule_log2) - 1);
                    let code_hi = (va | ((1 << granule_log2) - 1)) + 1;
                    TrOp::Code { lo: code_lo, hi: code_hi, va, asid, tcr: tcr_el1, mmu: l.mmu, regs: l.regs }
                }
                TlbiScope::Range { va, len, asid, .. } => {
                    invalidate(va & !(page - 1), va.wrapping_add(len), asid);
                    TrOp::Code { lo: va, hi: va + len, va, asid, tcr: tcr_el1, mmu: l.mmu, regs: l.regs }
                }
            };
            drop(g);
            self.apply(&op);
            post(&op);
        }

        /// Translator work (no lock: the translator and its contexts are this vCPU's): this vCPU's
        /// maintenance, or another's posted.
        fn apply(&mut self, op: &TrOp) {
            self.v.cpu.last_ic_page = u64::MAX;
            local().last_key = None;
            match op {
                TrOp::Flush => self.flush_code(),
                TrOp::DropAll => {
                    if self.tr.drop_contexts(&|_| true) {
                        self.v.reset_lut_l1(&self.tr);
                    }
                }
                &TrOp::DropNg { asid, asid_mask } => {
                    // This translator's contexts of that ASID. Global-only code contexts (nG == 0 on
                    // every fetched code page) are unaffected by TLBI ASIDE1 (notably iBoot's
                    // microkernel, avoiding millions of revivals).
                    let ng_drop: hayate_mem::fxhash::FxHashSet<u64> = local()
                        .ctx_info
                        .iter()
                        .filter(|(_, &(hi, ttbr, tcr, asid_a1))| {
                            if tcr & TCR_A1 != 0 {
                                let a = if hi { ttbr >> 48 } else { asid_a1 as u64 };
                                a & asid_mask == asid
                            } else {
                                !hi && (ttbr >> 48) & asid_mask == asid
                            }
                        })
                        .map(|(&c, _)| c)
                        .filter(|&c| self.tr.has_non_global(c))
                        .collect();
                    if !ng_drop.is_empty() && self.tr.drop_contexts(&|c| ng_drop.contains(&c)) {
                        self.v.reset_lut_l1(&self.tr);
                    }
                }
                &TrOp::Code { lo, hi, va, asid, tcr, mmu, regs } => {
                    let e = local();
                    let asid_mask = if tcr >> 36 & 1 == 1 { 0xffff } else { 0xff };
                    let a1 = tcr & TCR_A1 != 0;
                    let high = (va >> 55) & 1 != 0;
                    let has_code = if high {
                        self.tr.has_code_in_matching(lo, hi, |c| e.ctx_info.get(&c).is_none_or(|&(hi, _, _, _)| hi))
                    } else if let Some(a) = asid.filter(|_| !a1) {
                        let a = a as u64 & asid_mask;
                        self.tr.has_code_in_matching(lo, hi, |c| e.ctx_info.get(&c).is_some_and(|&(hi, t0, _, _)| !hi && (t0 >> 48) & asid_mask == a))
                    } else {
                        self.tr.has_code_in_matching(lo, hi, |c| e.ctx_info.get(&c).is_none_or(|&(hi, _, _, _)| !hi))
                    };
                    if has_code {
                        self.flush_code_at(va, Stale::Asid(asid), tcr, mmu, regs);
                    }
                }
                &TrOp::Ic { va, pg, tcr, mmu, regs } => {
                    let psize = 1u64 << pg;
                    let page = va & !(psize - 1);
                    if self.tr.has_code_in(page, page + psize) {
                        self.c.ic_hit += 1;
                        self.flush_code_at(va, Stale::SamePa, tcr, mmu, regs);
                    }
                }
            }
        }

        /// Do what the other vCPUs posted (before running translated code again).
        fn mailbox(&mut self) {
            let Some(p) = peers().get(self.idx) else { return };
            if p.posted.load(Ordering::Acquire) == p.acked.load(Ordering::Relaxed) {
                return;
            }
            let (ops, seq) = {
                let mut q = p.ops.lock().unwrap();
                (std::mem::take(&mut *q), p.posted.load(Ordering::SeqCst))
            };
            if !ops.is_empty() {
                for op in &ops {
                    self.apply(op);
                }
            }
            p.acked.store(seq, Ordering::Release);
        }

        fn take(&mut self, x: Exception) {
            sys::take(&mut self.v.cpu, &mut self.sys, x);
        }

        fn flush_code(&mut self) {
            self.tr.flush();
            self.v.reset_lut(&self.tr);
        }

        /// Translations that may be stale after code at `va` changed: for a low-half (user) VA the
        /// low-half contexts' only (their traces never chain into the kernel's, nor the kernel's into
        /// theirs: translate.rs, `place`), so the kernel keeps its translations; otherwise all.
        /// Within the low half, `which` narrows it to the contexts the maintenance reaches (a
        /// context's traces only chain among themselves, so dropping some is safe): a TLBI that
        /// names an ASID, the contexts of that ASID; IC IVAU (by PA, through the current regime),
        /// the contexts that map `va` to the same page. HAYATE_WIDE_FLUSH=1: all of them, as before.
        /// `tcr`, `mmu`, `regs`: the regime of the vCPU that did the maintenance.
        fn flush_code_at(&mut self, va: u64, which: Stale, tcr: u64, mmu: bool, regs: Regs) {
            if (va >> 55) & 1 != 0 {
                self.flush_code();
                return;
            }
            let e = local();
            let wide = WIDE_FLUSH.with(|w| *w);
            let asid_mask = if tcr >> 36 & 1 == 1 { 0xffff } else { 0xff };
            let a1 = tcr & TCR_A1 != 0;
            let drop: Option<hayate_mem::fxhash::FxHashSet<u64>> = match which {
                _ if wide || a1 || !mmu => None,
                Stale::Asid(None) => None,
                Stale::Asid(Some(asid)) => {
                    let asid = asid as u64 & asid_mask;
                    Some(e.ctx_info.iter().filter(|(_, &(hi, t0, _, _))| !hi && (t0 >> 48) & asid_mask == asid).map(|(&c, _)| c).collect())
                }
                Stale::SamePa => match translate_with(ram(), mmu, &regs, false, va) {
                    Err(_) => None,
                    Ok(m) => {
                        let pa = m.pa >> 12;
                        let ram = ram();
                        let cur = self.tr.context()[0];
                        let tr = &self.tr;
                        Some(
                            e.ctx_info
                                .iter()
                                .filter(|(&c, &(hi, t, _, _))| {
                                    // Only contexts that still have translations need the walk.
                                    !hi && (c == cur || (tr.has_context(c) && translate_with(ram, true, &Regs { ttbr0: t, ..regs }, false, va).is_ok_and(|m| m.pa >> 12 == pa)))
                                })
                                .map(|(&c, _)| c)
                                .collect(),
                        )
                    }
                },
            };
            let dropped = match drop {
                None => {
                    self.c.user_flushes += 1;
                    self.tr.drop_contexts(&|c| e.ctx_info.get(&c).is_some_and(|&(hi, _, _, _)| !hi))
                }
                Some(set) => {
                    self.c.narrow_flushes += 1;
                    self.tr.drop_contexts(&|c| set.contains(&c))
                }
            };
            if dropped {
                self.v.reset_lut_low(&self.tr);
            }
        }

        /// Take a pending, unmasked interrupt.
        fn interrupts(&mut self) {
            if let Some(x) = sys::interrupt_pending(&self.sys, self.dev.gic.irq_pending(self.idx), self.dev.gic.fiq_pending(self.idx)) {
                self.c.irqs += 1;
                self.take(x);
            }
        }

        /// WFI: until an interrupt is pending (masked or not) or a while has passed.
        fn wait(&mut self) {
            self.c.waits += 1;
            let begin = Instant::now();
            loop {
                let now = host_now_ns();
                let next = self.dev.timers.update(self.idx, now);
                let pending = self.dev.gic.irq_pending(self.idx) || self.dev.gic.fiq_pending(self.idx);
                if !pending && exit_request(&self.v.cpu).load(Ordering::Acquire) != 0 {
                    // Another vCPU's translator work (it kicks): done here, the wait goes on.
                    if let Some(p) = peers().get(self.idx).filter(|p| p.posted.load(Ordering::Acquire) != p.acked.load(Ordering::Relaxed)) {
                        let _ = p;
                        exit_request(&self.v.cpu).store(0, Ordering::Release);
                        self.mailbox();
                        continue;
                    }
                }
                if pending || exit_request(&self.v.cpu).load(Ordering::Acquire) != 0 {
                    return;
                }
                if next.is_none() && peers().len() <= 1 && begin.elapsed() > Duration::from_secs(5) {
                    self.stop("WFI with nothing to wake it");
                }
                let d = next.map(|t| t.saturating_sub(now)).unwrap_or(10_000_000).min(10_000_000);
                std::thread::park_timeout(Duration::from_nanos(d.max(1000)));
            }
        }

        fn effect(&mut self, eff: Effect) {
            match eff {
                // `Timers::sysreg_write` already re-evaluates and drives the GIC PPI lines.
                Effect::Timer => {}
                Effect::Wait(Wait::Wfi) => self.wait(),
                Effect::Wait(Wait::Wfe) => std::thread::yield_now(),
                // Regime, ASID, PAN: `switch` at the next entry; masks and GIC: `interrupts`.
                _ => {}
            }
        }

        /// HVC #0 at EL1: PSCI and vmapple's paravirtualized PAC (XNU osfmk/arm64/hv_hvc.h,
        /// as Henge answers: pointer authentication is a no-op here, so there are no keys to set).
        fn hvc(&mut self, imm: u16) {
            let cpu = &mut self.v.cpu;
            let fid = cpu.x[0] as u32;
            const NOT_SUPPORTED: u64 = -1i64 as u64;
            if imm != 0 {
                cpu.x[0] = NOT_SUPPORTED;
                return;
            }
            cpu.x[0] = match fid {
                0x8400_0000 => 0x0001_0000, // PSCI_VERSION: 1.0
                0x8400_0006 => 2,           // MIGRATE_INFO_TYPE: no trusted OS
                0x8400_0008 | 0x8400_0009 => {
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                    eprintln!("hayate-vm: PSCI {}", if fid == 0x8400_0008 { "SYSTEM_OFF" } else { "SYSTEM_RESET" });
                    self.report();
                    if let Some(h) = POWER_HOOK.get() {
                        h(fid == 0x8400_0009);
                    }
                    std::process::exit(if fid == 0x8400_0008 { 0 } else { 3 });
                }
                0x8400_000a => match cpu.x[1] as u32 {
                    0x8400_0000 | 0x8400_0002 | 0x8400_0006 | 0x8400_0008 | 0x8400_0009 | 0x8400_000a | 0xc400_0003 | 0x8400_0003 | 0xc400_0004 | 0x8400_0004 => 0,
                    _ => NOT_SUPPORTED,
                },
                // CPU_OFF: this vCPU stops once the call is done, until another CPU_ON.
                0x8400_0002 => {
                    self.off = true;
                    if let Some(p) = peers().get(self.idx) {
                        let _start = p.start.lock().unwrap();
                        p.state.store(0, Ordering::Release);
                    }
                    0
                }
                // CPU_ON: target MPIDR, entry point, context id (x0 at the entry).
                0x8400_0003 | 0xc400_0003 => {
                    let (mut entry, mut context) = (cpu.x[2], cpu.x[3]);
                    if fid == 0x8400_0003 {
                        (entry, context) = (entry as u32 as u64, context as u32 as u64);
                    }
                    cpu_on(cpu.x[1], entry, context)
                }
                // AFFINITY_INFO: 0 on, 1 off, 2 on pending.
                0x8400_0004 | 0xc400_0004 => match peer_of(cpu.x[1]) {
                    Some(p) => match p.state.load(Ordering::Acquire) {
                        0 => 1,
                        1 => 0,
                        _ => 2,
                    },
                    None if cpu.x[1] & 0xff_ffff == 0 => 0,
                    None => -2i64 as u64,
                },
                0xc100_0000 | 0xc100_0002..=0xc100_0006 | 0xc100_00f0 => 0, // PAC keys, diversifiers, NOP
                0xc100_0001 => {
                    // VMAPPLE_PAC_GET_DEFAULT_KEYS: the values only name keys.
                    cpu.x[2] = 0x52_4f50;
                    cpu.x[3] = 0x4a_4f50;
                    0
                }
                _ => {
                    eprintln!("hayate-vm: unknown hypervisor call {fid:#x} (x1 {:#x})", cpu.x[1]);
                    NOT_SUPPORTED
                }
            };
        }

        fn exception(&mut self) {
            self.c.exceptions += 1;
            let (el, insn, pc) = (self.v.cpu.el, self.v.cpu.insn, self.v.cpu.pc);
            match Exception::decode_insn(el, insn, pc) {
                ExcInsn::Take(x) => {
                    if insn & 0xffe0_001f == 0xd400_0001 {
                        self.c.svcs += 1;
                    }
                    self.take(x);
                }
                ExcInsn::Hvc(imm) => {
                    self.c.hvcs += 1;
                    self.hvc(imm);
                    self.v.cpu.pc = pc + 4;
                }
            }
        }

        /// An access the dispatcher performs; a fault becomes the guest's data abort.
        fn emulate(&mut self) {
            let pc = self.v.cpu.pc;
            let el = self.v.cpu.el;
            let Some(insn) = GuestFetch::new().fetch(pc) else {
                let fsc = fetch_fault(pc, el);
                return self.take(Exception::iabt(el, pc, fsc, false, pc));
            };
            self.v.cpu.insn = insn;
            if insn != 0 && insn & 0xffc0_0000 == 0xd500_0000 {
                // A system instruction that touches memory (DC ZVA) left to the slow path.
                return self.system();
            }
            match memop::emulate(&mut self.v.cpu, insn, pc, &mut self.mem) {
                Ok(()) => self.v.cpu.pc = pc + 4,
                Err(EmuError::Fault(f)) => {
                    let fsc = match local().translate(f.va) {
                        Err(x) => x.fsc(),
                        Ok(_) => 0x0f,
                    };
                    self.c.aborts += 1;
                    self.take(Exception::dabt(el, f.va, fsc, f.write, false, pc));
                }
                Err(EmuError::Unsupported(_)) => self.stop("device access the emulator does not do"),
            }
        }

        fn xreg(&self, r: u32) -> u64 {
            if r == 31 {
                0
            } else {
                self.v.cpu.x[r as usize]
            }
        }

        fn system(&mut self) {
            let insn = self.v.cpu.insn;
            let pc = self.v.cpu.pc;
            if insn == 0 {
                return self.emulate();
            }
            if matches!(insn, 0xd69f_03e0 | 0xd69f_0bff | 0xd69f_0fff) {
                // ERET, ERETAA, ERETAB.
                if let Err(t) = sys::eret(&mut self.v.cpu, &mut self.sys) {
                    self.take(t.exception(pc));
                }
                return;
            }
            if insn & 0xffc0_0000 != 0xd500_0000 {
                // A memory instruction the translator leaves to the dispatcher (e.g. CASP on
                // registers it keeps for itself): emulated, as a device access is.
                return self.emulate();
            }
            self.c.sysregs += 1;
            if self.c.stats_every > 0.0 {
                *self.c.hist.entry(insn & !31).or_insert(0) += 1;
            }
            let l = (insn >> 21) & 1;
            let op0 = (insn >> 19) & 3;
            let op1 = (insn >> 16) & 7;
            let crn = (insn >> 12) & 0xf;
            let crm = (insn >> 8) & 0xf;
            let op2 = (insn >> 5) & 7;
            let rt = insn & 31;
            let r: Result<Effect, Trap> = if op0 >= 2 {
                let reg = sys::reg::enc_of_insn(insn);
                if l == 1 {
                    match sys::mrs(&self.v.cpu, &self.sys, &mut self.dev, reg) {
                        Ok(v) => {
                            if rt != 31 {
                                self.v.cpu.x[rt as usize] = v;
                            }
                            Ok(Effect::None)
                        }
                        Err(t) => Err(t),
                    }
                } else {
                    let v = self.xreg(rt);
                    sys::msr(&mut self.v.cpu, &mut self.sys, &mut self.dev, reg, v)
                }
            } else if op0 == 0 && l == 0 && crn == 4 && rt == 31 {
                sys::msr_imm(&mut self.v.cpu, &mut self.sys, op1, op2, crm)
            } else if op0 == 0 && l == 0 && crn == 2 && rt == 31 {
                match crm << 3 | op2 {
                    3 => sys::wfi(&self.v.cpu, &self.sys),
                    2 => sys::wfe(&self.v.cpu, &self.sys),
                    _ => Ok(Effect::None),
                }
            } else if op0 == 0 && l == 0 && crn == 3 && rt == 31 {
                Ok(Effect::None)
            } else if op0 == 1 && l == 0 {
                let xt = self.xreg(rt);
                let ram = ram();
                let (mmu, regs) = (local().mmu, local().regs);
                let mut walker = |req: AtRequest| -> AtWalk {
                    match translate_with(ram, mmu, &regs, req.pan, req.va) {
                        Err(f) => AtWalk { fsc: f.fsc(), s1ptw: false, pa: 0, attr: 0 },
                        Ok(m) => {
                            let acc = match req.access {
                                sys::AtAccess::Read => Access::Read,
                                sys::AtAccess::Write => Access::Write,
                            };
                            if m.allows(req.el, acc) {
                                AtWalk { fsc: 0, s1ptw: false, pa: m.pa, attr: 0xff }
                            } else {
                                AtWalk { fsc: 0x0f, s1ptw: false, pa: 0, attr: 0 }
                            }
                        }
                    }
                };
                match sys::sys_op(&self.v.cpu, &mut self.sys, op1, crn, crm, op2, xt, &mut walker) {
                    Ok(SysEffect::Tlbi(t)) => {
                        self.c.tlbis += 1;
                        self.tlbi(t.scope);
                        Ok(Effect::None)
                    }
                    Ok(SysEffect::Ic(op)) => {
                        // IC IVAU (a cache line at a time over code just written): drop translations
                        // only when that page has some; IC IALLU(IS): all of them.
                        self.c.ics += 1;
                        match op {
                            sys::IcOp::Ivau { va } => {
                                let l = local();
                                let pg = l.page_log2;
                                self.c.ic_el[(self.v.cpu.el != 0) as usize] += 1;
                                let op = TrOp::Ic { va, pg, tcr: self.sys.tcr_el1, mmu: l.mmu, regs: l.regs };
                                forget_code(Some(va));
                                self.apply(&op);
                                post(&op);
                                if self.v.cpu.el == 1 {
                                    self.v.cpu.last_ic_page = va >> pg;
                                }
                            }
                            _ => {
                                forget_code(None);
                                self.apply(&TrOp::Flush);
                                post(&TrOp::Flush);
                            }
                        }
                        Ok(Effect::None)
                    }
                    Ok(SysEffect::DcZva { va, size }) => {
                        let mut a = va;
                        while a < va + size {
                            if let Err(f) = self.mem.write(a, 8, 0) {
                                let fsc = local().translate(f.va).err().map(|x| x.fsc()).unwrap_or(0x0f);
                                self.take(Exception::dabt(self.v.cpu.el, f.va, fsc, true, false, pc));
                                return;
                            }
                            a += 8;
                        }
                        Ok(Effect::None)
                    }
                    Ok(_) => Ok(Effect::None),
                    Err(t) => Err(t),
                }
            } else {
                Err(Trap::Undefined)
            };
            match r {
                Ok(eff) => {
                    self.v.cpu.pc = pc + 4;
                    self.effect(eff);
                }
                Err(t) => self.take(t.exception(pc)),
            }
        }

        fn run(&mut self) -> ! {
            let mut fetch = GuestFetch::new();
            let peer = peers().get(self.idx);
            loop {
                self.mailbox();
                self.interrupts();
                self.switch();
                // EL1 traces reach SysRegs through this (Translator::system); `self` does not move
                // while the VM runs, but setting it per entry costs nothing.
                self.v.cpu.sysregs = &mut self.sys as *mut SysRegs as u64;
                if let Some(p) = peer {
                    p.in_guest.store(true, Ordering::SeqCst);
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
                let r = unsafe { dispatch::run(&mut self.tr, &mut self.v, &mut fetch) };
                if let Some(p) = peer {
                    p.epoch.fetch_add(1, Ordering::SeqCst);
                    p.in_guest.store(false, Ordering::SeqCst);
                }
                local().sync_view(self.v.cpu.seg_table);
                if self.c.stats_every > 0.0 {
                    self.c.runs += 1;
                    if self.c.runs & 0xfff == 0 {
                        let t = self.start.elapsed().as_secs_f64();
                        if t >= self.c.next_stats {
                            self.c.next_stats = t + self.c.stats_every;
                            if self.idx == 0 {
                                self.report();
                            } else {
                                let (s, c) = (self.tr.stats, &self.c);
                                eprintln!(
                                    "hayate-vm: cpu {} at {t:.0}s: traces {} insns translated {} flushes {} full {} lookups {} exits {:?} exceptions {} irqs {} waits {} tlbi {} ic {} user flushes {} narrowed {}",
                                    self.idx, s.traces, s.guest_insns, s.flushes, s.full_flushes, self.v.lookups, c.exits, c.exceptions, c.irqs, c.waits, c.tlbis, c.ics, c.user_flushes, c.narrow_flushes
                                );
                            }
                        }
                    }
                }
                match r {
                    Err(Error::Fetch(va)) => {
                        let el = self.v.cpu.el;
                        let fsc = fetch_fault(va, el);
                        self.c.aborts += 1;
                        self.take(Exception::iabt(el, va, fsc, false, va));
                    }
                    Err(e) => {
                        eprintln!("hayate-vm: translation failed: {e:?}");
                        self.stop("translation failed");
                    }
                    Ok(x) => {
                        self.c.exits[x as usize] += 1;
                        match x {
                            Exit::Lookup => {}
                            Exit::Requested => {
                                exit_request(&self.v.cpu).store(0, Ordering::Release);
                                self.dev.timers.update(self.idx, host_now_ns());
                            }
                            Exit::Exception => self.exception(),
                            Exit::Abort => {
                                self.c.aborts += 1;
                                let a: Abort = self.v.cpu.abort;
                                let x = Exception::from_abort(self.v.cpu.el, &a, self.v.cpu.pc);
                                self.take(x);
                            }
                            Exit::System => self.system(),
                        }
                    }
                }
                if self.off {
                    self.off = false;
                    self.power_off();
                }
            }
        }

        /// PSCI CPU_OFF: wait for a CPU_ON, then start over at its entry point, as at reset.
        fn power_off(&mut self) {
            let Some(p) = peers().get(self.idx) else { return };
            eprintln!("hayate-vm: CPU {} off", self.idx);
            let (entry, context) = power_wait(p);
            self.start_at(entry, context);
        }

        /// As at reset (EL1h, MMU off, everything masked), at `entry` with `context` in x0.
        fn start_at(&mut self, entry: u64, context: u64) {
            self.sys.reset(&mut self.v.cpu);
            self.v.cpu.pc = entry;
            self.v.cpu.x[0] = context;
            self.v.cpu.last_ic_page = u64::MAX;
            local().last_key = None;
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                eprintln!("hayate-vm: CPU {} on at {entry:#x}", self.idx);
            }
        }
    }

    fn peer_of(mpidr: u64) -> Option<&'static Peer> {
        peers().iter().find(|p| p.mpidr & 0xff00_ff_ffff == mpidr & 0xff00_ff_ffff)
    }

    /// PSCI CPU_ON from another vCPU.
    fn cpu_on(target: u64, entry: u64, context: u64) -> u64 {
        let Some(p) = peer_of(target) else { return -2i64 as u64 }; // INVALID_PARAMETERS
        let mut start = p.start.lock().unwrap();
        match p.state.load(Ordering::Acquire) {
            0 => {}
            1 => return -4i64 as u64, // ALREADY_ON
            _ => return -5i64 as u64, // ON_PENDING
        }
        *start = Some((entry, context));
        p.state.store(2, Ordering::Release);
        p.wake.notify_one();
        0
    }

    /// A vCPU that is off: until a CPU_ON names it.
    fn power_wait(p: &Peer) -> (u64, u64) {
        let mut start = p.start.lock().unwrap();
        loop {
            if let Some(x) = start.take() {
                p.state.store(1, Ordering::Release);
                return x;
            }
            start = p.wake.wait(start).unwrap();
        }
    }

    /// Copy an ELF's PT_LOAD segments to RAM at their physical addresses; returns the entry.
    fn load_elf(ram: &VmRam, b: &[u8]) -> u64 {
        let u16_at = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) as usize;
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        assert!(b.len() > 64 && &b[..4] == b"\x7fELF" && b[4] == 2 && u16_at(18) == 183, "not an AArch64 ELF64");
        let (phoff, phentsize, phnum) = (u64_at(0x20) as usize, u16_at(0x36), u16_at(0x38));
        for i in 0..phnum {
            let p = phoff + i * phentsize;
            if u32_at(p) != 1 {
                continue;
            }
            let (off, paddr, filesz, memsz) = (u64_at(p + 8) as usize, u64_at(p + 0x18), u64_at(p + 0x20) as usize, u64_at(p + 0x28) as usize);
            assert!(ram.write(paddr, &b[off..off + filesz]), "segment outside RAM");
            if memsz > filesz {
                assert!(ram.write(paddr + filesz as u64, &vec![0u8; memsz - filesz]), "bss outside RAM");
            }
            eprintln!("hayate-vm: load {:#x}..{:#x} ({} bytes from file)", paddr, paddr + memsz as u64, filesz);
        }
        u64_at(0x18)
    }

    /// What to boot and with what.
    pub struct Options {
        /// A bare-metal ELF (loaded by physical address, entered at EL1 with the MMU off)...
        pub elf: Option<String>,
        /// ...or AVPBooter, loaded into the firmware region and entered there.
        pub rom: Option<String>,
        pub disk: Option<String>,
        pub aux: Option<String>,
        /// Where the auxiliary storage starts in its file (Henge's default: 16 KB).
        pub aux_offset: u64,
        pub ram_mb: u64,
        pub ecid: u64,
        /// Write to the disk images (default: writes stay in memory).
        pub writable_disks: bool,
        /// Where the PL011's bytes go (default: stdout).
        pub serial: Option<Box<dyn Fn(u8) + Send + Sync>>,
        /// Words to add to the macOS kernel's command line (e.g. "serial=3 -v").
        pub boot_args: Option<String>,
        /// reims-vgpu's library (default: "libreims_vgpu.so" from the library path); none: no GPU.
        pub gpu_lib: Option<String>,
        /// Where the GPU's frames go first (the app sets its own later through `GPU`).
        pub frame_sink: Option<crate::gpu::FrameSink>,
    }

    impl Default for Options {
        fn default() -> Self {
            Options { elf: None, rom: None, disk: None, aux: None, aux_offset: 16384, ram_mb: 256, ecid: 0, writable_disks: false, serial: None, boot_args: None, gpu_lib: Some("libreims_vgpu.so".into()), frame_sink: None }
        }
    }

    /// Pin the vCPU thread to the highest-frequency ("prime") CPU cores on heterogeneous SoCs
    /// (e.g. Oryon Prime cpu6/cpu7 at 4.47 GHz on Snapdragon 8 Elite vs 3.53 GHz on cpu0..5).
    fn pin_to_prime_cores() {
        let mut freqs: Vec<(usize, u64)> = Vec::new();
        for cpu in 0..64usize {
            let p = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
            if let Ok(s) = std::fs::read_to_string(&p) {
                if let Ok(f) = s.trim().parse::<u64>() {
                    freqs.push((cpu, f));
                }
            }
        }
        let Some(max_f) = freqs.iter().map(|&(_, f)| f).max() else { return };
        let min_f = freqs.iter().map(|&(_, f)| f).min().unwrap_or(max_f);
        if max_f <= min_f {
            return;
        }
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_ZERO(&mut set);
            let mut pinned = Vec::new();
            for &(cpu, f) in &freqs {
                if f == max_f {
                    libc::CPU_SET(cpu, &mut set);
                    pinned.push(cpu);
                }
            }
            if !pinned.is_empty() && libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0 {
                eprintln!("hayate-vm: pinned vCPU to prime cores {:?} ({} MHz)", pinned, max_f / 1000);
            }
        }
    }

    pub fn run(opts: Options) -> ! {
        // HAYATE_DISPLAY=WxH[:WMMxHMM] (command-line runs; the app sets its window's shape itself).
        if let Ok(d) = std::env::var("HAYATE_DISPLAY") {
            let (px, mm) = d.split_once(':').unwrap_or((&d, ""));
            let pair = |s: &str| s.split_once('x').and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)));
            if let Some((w, h)) = pair(px) {
                let (wm, hm) = pair(mm).unwrap_or((0, 0));
                #[cfg(target_os = "android")]
                crate::pvg::set_display(w, h, wm, hm);
                let _ = (wm, hm);
                crate::input::set_screen(w, h);
            }
        }
        let ram_size = opts.ram_mb << 20;
        let ram = Arc::new(VmRam::new(ram_size).expect("guest ram"));
        let entry = if let Some(path) = &opts.elf {
            load_elf(&ram, &std::fs::read(path).expect("read elf"))
        } else if let Some(path) = &opts.rom {
            let rom = std::fs::read(path).expect("read rom");
            assert!(rom.len() as u64 <= ROM_SIZE, "ROM larger than the firmware region");
            assert!(ram.write(ROM_PA, &rom));
            eprintln!("hayate-vm: ROM {} ({} bytes)", path, rom.len());
            ROM_PA
        } else {
            panic!("nothing to boot: give an ELF or a ROM");
        };

        // The board (as Henge's devices/vmapple.c). A bare-metal ELF gets one vCPU.
        let ncpus = if opts.elf.is_some() {
            1
        } else {
            std::env::var("HAYATE_CPUS").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()).min(4))
        }
        .clamp(1, MAX_CPUS);
        let gic = Gic::new(ncpus);
        for i in 0..ncpus {
            gic.set_mpidr(i, SysRegs::new(i as u32).mpidr);
        }
        let timers = Arc::new(Timers::new(ncpus, gic.clone()));
        let uart = match opts.serial {
            Some(out) => Pl011::new(gic.line(vmapple::INTID_UART), out),
            None => Pl011::with_stdout(gic.line(vmapple::INTID_UART)),
        };
        let open = |p: &Option<String>, off: u64| -> Option<Arc<dyn BlockDevice>> {
            p.as_ref().map(|p| Arc::new(Disk::open(p, off, opts.writable_disks).unwrap_or_else(|e| panic!("open {p}: {e}"))) as Arc<dyn BlockDevice>)
        };
        let root = open(&opts.disk, 0);
        let aux = open(&opts.aux, opts.aux_offset);
        let (root_blk, aux_blk) = (root.clone(), aux.clone());
        let mem: Arc<dyn hayate_board::GuestMem> = ram.clone();
        let rtc = Pl031::new(gic.line(vmapple::INTID_RTC));
        let aes = Aes::new(mem.clone(), gic.line(vmapple::INTID_AES));
        let seed = std::env::var("HAYATE_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0); // debug: reproducible rnd
        let cfg = Cfg::new(&CfgParams { nr_cpus: ncpus as u32, ecid: opts.ecid, ram_size, seed, ..Default::default() });
        let mut bus = Bus::default();
        bus.add(vmapple::GIC_DIST, gic::DIST_SIZE, gic.distributor());
        bus.add(vmapple::GIC_REDIST, gic::REDIST_SIZE, gic.redistributor());
        bus.add(vmapple::GIC_MSI, gic::MSI_SIZE, gic.msi_frame());
        bus.add(vmapple::UART, 0x1000, uart);
        bus.add(vmapple::RTC, 0x1000, rtc.clone());
        let gpio = Pl061::new(gic.line(vmapple::INTID_GPIO));
        let _ = GPIO.set(gpio.clone());
        bus.add(vmapple::GPIO, 0x1000, gpio);
        bus.add(vmapple::PVPANIC, 0x1000, Arc::new(PvPanic { events: Default::default() }));
        bus.add(vmapple::BDOOR, 0x20_0000, Bdif::new(mem.clone(), root, aux));
        bus.add(vmapple::AES_1, 0x4000, aes.clone());
        bus.add(vmapple::AES_2, 0x4000, aes.secondary());
        bus.add(vmapple::RTC_SELECT, 0x4000, Arc::new(RtcSelect::new()));
        bus.add(vmapple::CTRR, 0x10000, Arc::new(AvpRegs::ctrr(RAM_PA, ram_size)));
        bus.add(vmapple::SEALED, 0x10000, Arc::new(AvpRegs::new("avp-sealed-registers")));
        bus.add(vmapple::CONFIG, hayate_board::cfg::CFG_WINDOW, cfg);
        // PCIe: virtio-blk for the auxiliary storage and the root disk (QEMU's order: aux, root),
        // then keyboard and mouse.
        let pcie = Pcie::new(gic.clone(), 32 + vmapple::IRQ_PCIE, vmapple::PCIE_MMIO, 0x1fff_0000);
        bus.add(vmapple::PCIE_ECAM, 0x1000_0000, pcie.ecam());
        bus.add(vmapple::PCIE_MMIO, 0x1fff_0000, pcie.window());
        let mut blks = Vec::new();
        for (d, variant) in [(aux_blk, VirtioBlkVariant::Aux), (root_blk, VirtioBlkVariant::Root)] {
            if let Some(d) = d {
                let b = VirtioBlk::new(mem.clone(), d, variant);
                pcie.attach(b.clone());
                blks.push(b);
            }
        }
        // The keyboard and pointer macOS listens to: USB, an xHCI controller with a keyboard, a Magic
        // Trackpad 2 and an absolute pointer (the touch screen). virtio-input stays for older setups.
        let xhci = hayate_board::xhci::Xhci::new(mem.clone());
        pcie.attach(xhci.clone());
        let keyboard = VirtioInput::new(mem.clone(), VirtioInputKind::Keyboard);
        let mouse = VirtioInput::new(mem.clone(), VirtioInputKind::Mouse);
        pcie.attach(keyboard.clone());
        pcie.attach(mouse.clone());
        let input = crate::input::Input::new(xhci.clone());
        let _ = crate::input::INPUT.set(input.clone());
        if let Ok(path) = std::env::var("HAYATE_INPUT") {
            crate::control::spawn(path, input.clone());
        }
        // HAYATE_NUDGE_SECS=N (unattended runs): move the pointer a pixel and back every N seconds,
        // user activity that keeps the guest's display awake.
        if let Some(secs) = std::env::var("HAYATE_NUDGE_SECS").ok().and_then(|s| s.parse::<u64>().ok()).filter(|&s| s > 0) {
            let input = input.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(secs));
                input.pointer_by(1, 0);
                std::thread::sleep(Duration::from_millis(100));
                input.pointer_by(-1, 0);
            });
        }

        // Guest RAM and the firmware region, both in the memfd (`VmRam::regions`).
        if let Some(words) = opts.boot_args.clone().filter(|w| !w.is_empty()) {
            crate::bootargs::spawn(ram.clone(), words);
        }
        let mut windows = Windows::new(SEG_LOG2, WINDOWS, VA_BITS, ram.fd(), RAM_PA, 0).expect("windows");
        for (pa, len, off) in ram.regions() {
            windows.add_region(pa, len, off);
        }
        if ncpus > 1 {
            windows.grace = Some(&VcpuGrace);
        }
        // A space not switched to for half a second is cold for the GC (SLOT_SEEN's ticks).
        windows.cold_after = tick_hz() / 2;
        let index_bits = windows.index_bits;

        // The paravirtual GPU: Henge's own device and Vulkan replayer (pvg.rs), or with HAYATE_GPU=reims
        // reims-vgpu (gpu.rs). Both take gfx and the IOSurface mapper windows.
        let use_reims = !cfg!(target_os = "android") || std::env::var("HAYATE_GPU").is_ok_and(|g| g == "reims");
        #[cfg(target_os = "android")]
        if !use_reims && opts.rom.is_some() && std::env::var("HAYATE_GPU").map_or(true, |g| g != "none") {
            let p = crate::pvg::PvgLite::create(ram.clone(), gic.clone(), 32 + vmapple::IRQ_GFX, 32 + vmapple::IRQ_IOSFC);
            let (gfx, iosfc) = p.windows();
            bus.add(vmapple::GFX, 0x10000, gfx);
            bus.add(vmapple::IOSFC, 0x10000, iosfc);
            let _ = crate::pvg::PVG.set(p);
        }
        static CPU0: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if let Some(path) = opts.gpu_lib.as_deref().filter(|_| opts.rom.is_some() && use_reims) {
            let vcpu_thread = std::thread::current().id();
            let cpu = crate::gpu::CpuView {
                kva_to_pa: Box::new(|va| local().translate(va).ok().map(|m| m.pa)),
                xreg: Box::new(move |i| {
                    (std::thread::current().id() == vcpu_thread).then(|| if i == 31 { 0 } else { unsafe { (*(CPU0.load(Ordering::Acquire) as *const Cpu)).x[i as usize] } })
                }),
            };
            if let Some(g) = crate::gpu::Gpu::create(path, ram.clone(), gic.clone(), 32 + vmapple::IRQ_GFX, 32 + vmapple::IRQ_IOSFC, cpu) {
                let (gfx, iosfc) = g.windows();
                bus.add(vmapple::GFX, 0x10000, gfx);
                bus.add(vmapple::IOSFC, 0x10000, iosfc);
                if let Some(sink) = opts.frame_sink {
                    g.set_sink(Some(sink));
                }
                let _ = GPU.set(g);
            }
        }

        // From here the board is fixed: the vCPUs read RAM and the bus without a lock.
        let _ = BOARD.set(Board { ram, bus });
        PAN_INLINE.store(std::env::var_os("HAYATE_EXIT_PAN").is_none(), Ordering::Relaxed);
        unsafe {
            ENV = Box::leak(Box::new(Env {
                windows,
                spaces: Vec::with_capacity(MAX_SPACES),
                space_keys: HashMap::default(),
                space_of: Vec::new(),
                space_used: Vec::new(),
                clock: 0,
                hi_owners: HashMap::default(),
                share_hi: std::env::var_os("HAYATE_NOSHARE").is_none(),
                faults: 0,
                aliases: 0,
                host_refusals: 0,
            }))
        };
        let _ = PEERS.set(
            (0..ncpus)
                .map(|i| Peer {
                    mpidr: SysRegs::new(i as u32).mpidr,
                    cpu: Default::default(),
                    sys: Default::default(),
                    thread: std::sync::Mutex::new(None),
                    ops: std::sync::Mutex::new(Vec::new()),
                    posted: AtomicU64::new(0),
                    acked: AtomicU64::new(0),
                    in_guest: Default::default(),
                    epoch: AtomicU64::new(0),
                    state: std::sync::atomic::AtomicU8::new((i == 0) as u8),
                    start: std::sync::Mutex::new(None),
                    wake: std::sync::Condvar::new(),
                })
                .collect(),
        );
        become_vcpu(0);
        fault::install(Box::leak(Box::new(Hooks)));
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_sigill as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigaction(libc::SIGILL, &sa, std::ptr::null_mut());
        }

        {
            let timers = timers.clone();
            std::thread::spawn(move || loop {
                let now = host_now_ns();
                let mut next: Option<u64> = None;
                for i in 0..ncpus {
                    if let Some(t) = timers.update(i, now) {
                        next = Some(next.map_or(t, |n| n.min(t)));
                    }
                }
                rtc.tick();
                for b in &blks {
                    b.poll();
                }
                keyboard.poll();
                mouse.poll();
                xhci.poll();
                let d = next.map(|t| t.saturating_sub(now)).unwrap_or(1_000_000).clamp(20_000, 1_000_000);
                std::thread::sleep(Duration::from_nanos(d));
            });
        }

        let mut vm = new_vm(0, &gic, &timers, index_bits);
        unsafe { TR = &vm.tr };
        CPU0.store(&*vm.v.cpu as *const Cpu as usize, Ordering::Release);
        // HAYATE_WATCHDOG=<seconds>: where CPU 0 is, periodically (racy reads: debugging only).
        if let Some(secs) = std::env::var("HAYATE_WATCHDOG").ok().and_then(|s| s.parse::<u64>().ok()).filter(|&s| s > 0) {
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(secs));
                for (i, p) in peers().iter().enumerate() {
                    let (cpu, sysr) = (p.cpu.load(Ordering::Acquire), p.sys.load(Ordering::Acquire));
                    if cpu == 0 || sysr == 0 {
                        continue;
                    }
                    let (c, s) = unsafe { (&*(cpu as *const Cpu), &*(sysr as *const SysRegs)) };
                    eprintln!(
                        "hayate-vm: watchdog: cpu {i} ({}) pc {:#x} el {} sp {:#x} lr {:#x}  elr {:#x} esr {:#x} far {:#x} vbar {:#x} sctlr {:#x} daif {:#x}  epoch {} faults {} mmio {}",
                        ["off", "on", "pending"][p.state.load(Ordering::Relaxed).min(2) as usize], c.pc, c.el, c.sp, c.x[30], s.elr_el1, s.esr_el1, s.far_el1, s.vbar_el1, s.sctlr_el1, s.daif, p.epoch.load(Ordering::Relaxed), env().faults, MMIO.load(Ordering::Relaxed)
                    );
                    let l = LOCALS[i].load(Ordering::Acquire);
                    if l.is_null() {
                        continue;
                    }
                    let l = unsafe { &*l };
                    let mut words = Vec::new();
                    for k in 0..12u64 {
                        let va = c.pc.wrapping_sub(16).wrapping_add(k * 4);
                        let w = l.translate(va).ok().and_then(|m| {
                            let mut b = [0u8; 4];
                            BOARD.get().expect("board").ram.read(m.pa, &mut b).then(|| u32::from_le_bytes(b))
                        });
                        words.push(w.map(|w| format!("{w:08x}")).unwrap_or_else(|| "????????".into()));
                    }
                    eprintln!("hayate-vm: watchdog: cpu {i} code at pc-16: {}  x0..x7 {:x?}", words.join(" "), &c.x[..8]);
                }
            });
        }
        vm.sys.reset(&mut vm.v.cpu);
        vm.v.cpu.pc = entry;
        eprintln!("hayate-vm: entry {entry:#x}, {} MB RAM, {ncpus} vCPU{}", opts.ram_mb, if ncpus == 1 { "" } else { "s" });
        // The other vCPUs: each its own thread and translator, off until the guest's PSCI CPU_ON.
        for i in 1..ncpus {
            let (gic, timers) = (gic.clone(), timers.clone());
            std::thread::Builder::new()
                .name(format!("vcpu{i}"))
                .stack_size(16 << 20)
                .spawn(move || {
                    become_vcpu(i);
                    let p = &peers()[i];
                    *p.thread.lock().unwrap() = Some(std::thread::current());
                    let (entry, context) = power_wait(p);
                    let mut vm = new_vm(i, &gic, &timers, index_bits);
                    vm.start_at(entry, context);
                    vm.run();
                })
                .expect("vCPU thread");
        }
        // Not by default: an affinity mask is inherited by every thread this thread starts later,
        // and the GPU's (pvg, display, the shader compilers, the queue threads) are started from
        // the vCPU's own MMIO accesses, so pinning here put them all on the vCPU's two cores (the
        // pointer stuttered, the shader compiles queued behind the vCPU), and a pinned vCPU cannot
        // move off a throttled cluster. The scheduler moves a busy thread to the prime cores itself.
        if std::env::var_os("HAYATE_PIN_PRIME").is_some() {
            pin_to_prime_cores();
        }
        vm.run();
    }

    /// vCPU `idx` (on its own thread: the GIC's kick wakes this thread).
    fn new_vm(idx: usize, gic: &Arc<Gic>, timers: &Arc<Timers>, index_bits: u32) -> Box<Vm> {
        let cache = CodeCache::new(224 << 20).expect("code cache");
        let cfg = Config { seg_log2: SEG_LOG2, index_bits, max_insns: std::env::var("HAYATE_MAX_INSNS").ok().and_then(|s| s.parse().ok()).unwrap_or(64), el: 1, cache_bases: std::env::var_os("HAYATE_NOCACHE").is_none(), align_main: false, system: true };
        let tr = Translator::new(cfg, cache);
        let v = Vcpu::new(&tr);
        let mut vm = Box::new(Vm {
            idx,
            tr,
            v,
            sys: SysRegs::new(idx as u32),
            dev: Devices { gic: gic.clone(), timers: timers.clone() },
            mem: GuestMem { mmio_unbacked: 0 },
            c: Counters::default(),
            start: Instant::now(),
            off: false,
        });
        vm.c.stats_every = std::env::var("HAYATE_STATS").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        vm.c.next_stats = vm.c.stats_every;
        // The timer device runs on the host counter: translated code reads the guest's CNTVCT
        // from it directly (Translator::counter), the same value the device would give.
        if let Some(c) = hayate_board::timer::counter() {
            vm.v.cpu.cnt_base = c.base;
            vm.v.cpu.cnt_mul = c.mul;
            vm.v.cpu.cnt_off = vm.dev.timers.cntvoff(idx);
            vm.tr.inline_counter = true;
        }
        // DAIFClr checks the interrupt lines itself (Translator::msr_imm_el1).
        if std::env::var_os("HAYATE_EXIT_DAIFCLR").is_none() {
            let (irq, fiq) = vm.dev.gic.line_mirrors(idx);
            vm.tr.irq_lines = vec![irq, fiq];
        }
        vm.tr.inline_pac_hvc = true;
        // Interrupts reach the vCPU: the GIC's kick and a device thread set `exit_request` (the
        // trace's entry check leaves for the dispatcher) and wake a WFI.
        let cpu_addr = &*vm.v.cpu as *const Cpu as usize;
        if let Some(p) = peers().get(idx) {
            p.cpu.store(cpu_addr, Ordering::Release);
            p.sys.store(&vm.sys as *const SysRegs as usize, Ordering::Release);
            *p.thread.lock().unwrap() = Some(std::thread::current());
        }
        let me = std::thread::current();
        gic.set_kick(
            idx,
            Box::new(move || {
                exit_request(unsafe { &*(cpu_addr as *const Cpu) }).store(1, Ordering::Release);
                me.unpark();
            }),
        );
        vm
    }
}

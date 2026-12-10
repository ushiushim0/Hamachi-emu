//! The translator (docs/CPU.md): guest code into traces in the code cache.
//!
//! A trace is laid out as
//!
//! ```text
//! literal:         the trace's guest VA (8 bytes, data)
//! indirect entry:  ldr x16, literal; eor x16, x16, x17; cbnz x16, miss   (x17: the branch target)
//! main entry:      ldr w16, [x28, #exit_request]; cbnz w16, requested
//! body:            guest instructions, copied or rewritten
//! stubs:           exits: direct-branch stubs (chained by patching their first word), the
//!                  exception / system / requested exits
//! ```
//!
//! The indirect-branch table (`Cpu.lut`) points at indirect entries, which check that the trace is
//! the one for `Cpu.pc`; direct chaining and the dispatcher use the main entry.
//!
//! Everything here is plain computation on instruction words (it runs and is tested on any host);
//! only executing the result needs an AArch64 host.

use crate::cache::CodeCache;
use crate::fault::{self, Addr, Live, Site};
use crate::operands;
use crate::state::*;
use crate::sys::SysRegs;
use hayate_asm::enc;
use hayate_asm::{Extend, MemExtend, Shift, SP, X, W, XZR};
use hayate_mem::walk::Access;
use hayate_mem::fxhash::FxHashMap as HashMap;

const S0: u8 = 16;
const S1: u8 = 17;
const CPU: u8 = 28;
const SEGT: u8 = 27;
const SPILL_VA: usize = 3;
/// How far a cached base may drift from where it was cached (docs/CPU.md, "Cached bases"): with
/// offsets below 64 KiB, accesses stay within `hayate_mem::window::SLACK / 2` of the window.
const DRIFT_MAX: i64 = 1 << 20;
/// Guest instructions looked at ahead when deciding whether a base is worth caching.
const PEEK: usize = 8;

// `SysRegs` fields EL1 traces reach through `Cpu.sysregs` (system mode).
const SYS_DAIF: u32 = std::mem::offset_of!(SysRegs, daif) as u32;
const SYS_SPSEL: u32 = std::mem::offset_of!(SysRegs, spsel) as u32;
const SYS_SP_EL0: u32 = std::mem::offset_of!(SysRegs, sp_el0) as u32;
const SYS_ESR: u32 = std::mem::offset_of!(SysRegs, esr_el1) as u32;
const SYS_FAR: u32 = std::mem::offset_of!(SysRegs, far_el1) as u32;
const SYS_ELR: u32 = std::mem::offset_of!(SysRegs, elr_el1) as u32;
const SYS_SPSR: u32 = std::mem::offset_of!(SysRegs, spsr_el1) as u32;
const SYS_CNTKCTL: u32 = std::mem::offset_of!(SysRegs, cntkctl_el1) as u32;
const SYS_SCTLR: u32 = std::mem::offset_of!(SysRegs, sctlr_el1) as u32;
const SYS_PAR: u32 = std::mem::offset_of!(SysRegs, par_el1) as u32;
const SYS_TTBR0: u32 = std::mem::offset_of!(SysRegs, ttbr0_el1) as u32;
const SYS_TTBR1: u32 = std::mem::offset_of!(SysRegs, ttbr1_el1) as u32;
const SYS_TCR: u32 = std::mem::offset_of!(SysRegs, tcr_el1) as u32;
const SYS_MAIR: u32 = std::mem::offset_of!(SysRegs, mair_el1) as u32;
const SYS_VBAR: u32 = std::mem::offset_of!(SysRegs, vbar_el1) as u32;
const SYS_CONTEXTIDR: u32 = std::mem::offset_of!(SysRegs, contextidr_el1) as u32;
const SYS_MPIDR: u32 = std::mem::offset_of!(SysRegs, mpidr) as u32;
const SYS_PSTATE_EXTRA: u32 = std::mem::offset_of!(SysRegs, pstate_extra) as u32;
// SPSel's inline switch indexes the SP banks by PSTATE.SP.
const _: () = assert!(std::mem::offset_of!(SysRegs, sp_el1) == std::mem::offset_of!(SysRegs, sp_el0) + 8);

fn x_off(r: u8) -> u32 {
    (OFF_X + 8 * r as usize) as u32
}
fn spill_off(i: usize) -> u32 {
    (OFF_SPILL + 8 * i) as u32
}
fn ok(r: Result<u32, hayate_asm::EncodeError>) -> u32 {
    r.expect("translator emitted an unencodable instruction")
}
fn sext(v: u64, bits: u32) -> i64 {
    ((v << (64 - bits)) as i64) >> (64 - bits)
}
fn in_state(r: u8) -> bool {
    r != 31 && !in_host(r)
}
fn reg(n: u8) -> hayate_asm::Reg {
    if n == 31 {
        SP.into()
    } else {
        X(n).into()
    }
}
/// `add/sub xt, xt, #imm` (64-bit, t may be SP): the immediate added.
fn add_sub_imm_self(w: u32, t: u8) -> Option<i64> {
    if w & 0x9f80_0000 != 0x9100_0000 || operands::field(w, 0) != t || operands::field(w, 5) != t {
        return None;
    }
    let imm = (((w >> 10) & 0xfff) as i64) << if (w >> 22) & 1 == 1 { 12 } else { 0 };
    Some(if (w >> 30) & 1 == 1 { -imm } else { imm })
}
/// A load or store that would go through `b`'s cache slot: an immediate-offset single register or
/// pair form with base register `b` (register-offset and the other forms use the plain sequence).
fn uses_base(w: u32, b: u8) -> bool {
    let cached_form = w & 0x3b00_0000 == 0x3900_0000 || w & 0x3b20_0000 == 0x3800_0000 || w & 0x3a00_0000 == 0x2800_0000;
    cached_form && ((w >> 5) & 31) as u8 == b
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// log2 of a fastmem segment and the segment table's index bits (hayate_mem::window).
    pub seg_log2: u32,
    pub index_bits: u32,
    /// Guest instructions per trace at most.
    pub max_insns: usize,
    /// The guest EL code is translated for (0 in user mode).
    pub el: u8,
    /// Keep host addresses of base registers in x16/x17 across accesses (docs/CPU.md, "Cached
    /// bases"); off: every access does its own segment-table lookup.
    pub cache_bases: bool,
    /// Align traces' main entries to 64 bytes.
    pub align_main: bool,
    /// System mode (docs/SYSTEM.md): traces stop at 4 KB guest pages; SVC exits with the PC of the
    /// SVC itself (`sys::Exception::decode_insn` computes ELR); WFI, ID registers and the generic
    /// timer's registers go to the dispatcher (the board's timer is the guest's counter).
    pub system: bool,
}

/// Guest instruction fetch: the word at `va`, or `None` if it cannot be fetched.
pub trait Fetch {
    /// A translation starts: what `fetch` and `ident` learn about the guest's mappings holds until
    /// the next `begin` (nothing runs in between).
    fn begin(&mut self) {}
    fn fetch(&mut self, va: u64) -> Option<u32>;
    /// What the code at `va` is, now: a hash of the physical 4 KB page holding it and all of that
    /// page's words (executable RAM only; in system mode a trace never leaves its page, so this
    /// covers every word it was made from and every trace it may chain to in that page). A dropped
    /// translation whose identity is unchanged is used again instead of translating anew
    /// (Translator::drop_contexts), as is one of dyld's shared region made in another process
    /// (`Translator::pool`). None: never reused.
    fn ident(&mut self, _va: u64, _n: u32) -> Option<u64> {
        None
    }
    /// Whether the page fetched at `va` is non-global (`nG = 1`, ASID-tagged). Conservative
    /// default is `true`; returning `false` lets `TLBI ASIDE1` skip dropping contexts whose code
    /// lives exclusively in global pages.
    fn non_global(&mut self, _va: u64) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Trace {
    pub guest: u64,
    /// Where the dispatcher and backward chained branches enter (checks `exit_request`).
    pub main: usize,
    /// Where forward chained branches enter (no check: every loop has a backward edge).
    pub fast: usize,
    /// Where the indirect-branch table enters (checks `Cpu.pc`).
    pub indirect: usize,
    pub guest_insns: u32,
    pub host_words: u32,
    /// `Fetch::ident` when it was made (0: none).
    pub ident: u64,
}

#[derive(Debug)]
pub enum Error {
    /// The code cache is full: flush and retry.
    Full,
    /// The first instruction cannot be fetched.
    Fetch(u64),
}

#[derive(Clone, Copy, Default)]
struct Runtime {
    lookup: usize,
    lookup_fwd: usize,
    miss: usize,
    /// A direct branch of an EL0 trace never chained (x16 = target): through the indirect-branch
    /// tables.
    far: usize,
    /// Same for EL1 (used if a direct chain exceeds ±128 MB in a >128 MB code cache).
    far_el1: usize,
    exception: usize,
    system: usize,
    requested: usize,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub traces: u64,
    pub guest_insns: u64,
    pub host_words: u64,
    pub chains: u64,
    pub flushes: u64,
    /// Guest instructions translated by where: TTBR1 half, TTBR0 in dyld's shared region
    /// (0x1_8000_0000..0x3_0000_0000), other TTBR0 (system mode only).
    pub insns_by_region: [u64; 3],
    /// Of those, ones at a VA translated before (in any context, before any flush).
    pub insns_again: [u64; 3],
    /// Of those, ones at a VA translated before in the same context (lost to a flush or a drop).
    pub insns_lost: [u64; 3],
    /// Flushes because the cache was full (the rest: code maintenance).
    pub full_flushes: u64,
    /// Dropped translations used again (their identity unchanged), and guest instructions in them.
    pub revived: u64,
    pub revived_insns: u64,
    /// Shared-region translations made in another context, used as they are, and their guest
    /// instructions.
    pub shared: u64,
    pub shared_insns: u64,
}

#[derive(Clone, Copy)]
enum Tgt {
    /// A word of this trace.
    Idx(usize),
    /// A host address outside the trace.
    Abs(usize),
    /// Stub `i` of this trace.
    Stub(usize),
}

#[derive(Clone, Copy)]
enum Stub {
    /// To a guest VA; whether the edge goes backward; the conditional branch (word index) that
    /// reaches the stub, which chaining patches too when the target is in its range.
    Direct(u64, bool, Option<usize>),
    Requested(u64),
    Miss,
    /// `Exit` reason, guest PC to record, instruction word.
    Exit(Exit, u64, u32),
}

struct SiteRel {
    access: usize,
    /// Where a retry restarts.
    seq: usize,
    guest_pc: u64,
    kind: Access,
    size: u8,
    addr: Addr,
    live: [Live; 2],
    borrow: [u8; 4],
}

/// A cache register (x16 for slot 0, x17 for slot 1) holding `bias + b` for guest base register
/// `base` (31: SP), whose value is now `b + drift`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Slot {
    base: u8,
    drift: i64,
    used: u64,
}

#[derive(Default)]
struct Em {
    w: Vec<u32>,
    fixes: Vec<(usize, Tgt)>,
    sites: Vec<SiteRel>,
    stubs: Vec<Stub>,
    slots: [Option<Slot>; 2],
    tick: u64,
    /// The guest words after the current instruction (straight-line), for caching decisions.
    peek: Vec<u32>,
}

impl Em {
    /// Empty again, keeping the buffers' capacity (one `Em` is reused for every trace: allocating
    /// them per trace was a visible share of the VM's time in malloc).
    fn reset(&mut self) {
        self.w.clear();
        self.fixes.clear();
        self.sites.clear();
        self.stubs.clear();
        self.slots = [None; 2];
        self.tick = 0;
        self.peek.clear();
    }
    fn push(&mut self, w: u32) -> usize {
        self.w.push(w);
        self.w.len() - 1
    }
    fn branch(&mut self, w: u32, to: Tgt) {
        let at = self.push(w);
        self.fixes.push((at, to));
    }
    fn stub(&mut self, s: Stub) -> Tgt {
        self.stubs.push(s);
        Tgt::Stub(self.stubs.len() - 1)
    }
    fn mov(&mut self, rd: u8, imm: u64) {
        for w in enc::mov_imm64(X(rd), imm).unwrap() {
            self.push(w);
        }
    }
    fn ld(&mut self, rt: u8, off: u32) {
        self.push(ok(enc::ldr_uimm(X(rt), X(CPU), off)));
    }
    fn st(&mut self, rt: u8, off: u32) {
        self.push(ok(enc::str_uimm(X(rt), X(CPU), off)));
    }
    fn slot_of(&self, b: u8) -> Option<usize> {
        (0..2).find(|&i| self.slots[i].map(|s| s.base) == Some(b))
    }
    fn kill_all(&mut self) {
        self.slots = [None; 2];
    }
    /// Guest register `b` was written other than by a tracked add.
    fn kill_base(&mut self, b: u8) {
        for s in &mut self.slots {
            if s.map(|x| x.base) == Some(b) {
                *s = None;
            }
        }
    }
    /// Guest register `b` (31: SP) became `b + delta`.
    fn moved(&mut self, b: u8, delta: i64) {
        if let Some(i) = self.slot_of(b) {
            let s = self.slots[i].as_mut().unwrap();
            s.drift += delta;
            if s.drift.abs() > DRIFT_MAX {
                self.slots[i] = None;
            }
        }
    }
    /// The slot to (re)use: an empty one, else the least recently used.
    fn victim(&self) -> usize {
        match (self.slots[0], self.slots[1]) {
            (None, _) => 0,
            (_, None) => 1,
            (Some(a), Some(b)) => (a.used > b.used) as usize,
        }
    }
    fn live(&self) -> [Live; 2] {
        let mut l = [fault::NO_LIVE; 2];
        for i in 0..2 {
            if let Some(s) = self.slots[i] {
                l[i] = Live { host: S0 + i as u8, base: s.base, drift: s.drift as i32 };
            }
        }
        l
    }
    /// `rd = rn + imm`, rn may be 31 (SP); rd is a scratch or a host register.
    fn add_imm(&mut self, rd: u8, rn: u8, imm: i64) {
        let r = |n: u8| -> hayate_asm::Reg { if n == 31 { SP.into() } else { X(n).into() } };
        let mag = imm.unsigned_abs();
        let sub = imm < 0;
        let one = |em: &mut Em, d: u8, n: u8, v: u16, sh: bool| {
            em.push(ok(if sub { enc::sub_imm(r(d), r(n), v, sh) } else { enc::add_imm(r(d), r(n), v, sh) }));
        };
        if mag < 4096 {
            one(self, rd, rn, mag as u16, false);
        } else if mag < (1 << 24) {
            one(self, rd, rn, (mag >> 12) as u16, true);
            if mag & 0xfff != 0 {
                one(self, rd, rd, (mag & 0xfff) as u16, false);
            }
        } else {
            // rd is never x16 here (x16 holds the constant).
            assert_ne!(rd, S0);
            self.mov(S0, imm as u64);
            self.push(ok(enc::add_ext(r(rd), r(rn), X(S0), Extend::Uxtx, 0)));
        }
    }
}

/// Host registers a guest instruction may borrow: those that hold guest registers of their own.
const BORROWABLE: [u8; 26] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23, 24, 25, 26, 29, 30];

/// Guest registers that live in `Cpu`, mapped to host registers for one instruction.
struct Borrow {
    /// (guest register, host register)
    map: [(u8, u8); 4],
    len: usize,
    /// Host registers saved in `Cpu.spill[i]`.
    saved: [u8; 4],
}

impl Borrow {
    fn slice(&self) -> &[(u8, u8)] {
        &self.map[..self.len]
    }
    fn host(&self, g: u8) -> u8 {
        if g == 31 || in_host(g) {
            return g;
        }
        self.slice().iter().find(|m| m.0 == g).map(|m| m.1).unwrap_or(g)
    }
}

pub struct Translator {
    pub cfg: Config,
    pub cache: CodeCache,
    rt: Runtime,
    /// context -> guest VA -> translation (by context first, so dropping a context is one removal,
    /// not a pass over every translation).
    map: HashMap<u64, HashMap<u64, Trace>>,
    /// The contexts translations are looked up and made in, for VAs with bit 55 clear (the TTBR0
    /// half) and set (TTBR1): the dispatcher's keys, see `set_context`.
    ctx: [u64; 2],
    /// Per-context monotonic generation tags for the L2 indirect-branch table: bumped whenever a
    /// context is dropped (`drop_contexts`), so L2 entries of dropped contexts never match while
    /// surviving contexts keep theirs without wiping the 1 MB table.
    l2_gen: HashMap<u64, u64>,
    next_l2: u64,
    l2_ctx: [u64; 2],
    /// 4 KB guest VA pages translations came from, per context, for TLBI and IC IVAU.
    code_pages: HashMap<u64, hayate_mem::fxhash::FxHashSet<u64>>,
    /// Contexts that contain at least one translation fetched from a non-global (`nG = 1`) page.
    /// Contexts absent from this set hold global-only code and are unaffected by `TLBI ASIDE1`.
    ng_contexts: hayate_mem::fxhash::FxHashSet<u64>,
    /// Direct-branch stub -> the conditional branch that reaches it.
    cond_sites: HashMap<usize, usize>,
    pub stats: Stats,
    /// Buffers kept between translations (`Em::reset`).
    spare: Option<Box<Spare>>,
    /// System mode: MRS CNTVCT_EL0 reads the host counter (scaled by `Cpu.cnt_*`) instead of
    /// leaving translated code. The VM sets it when the timer device runs on the same clock.
    pub inline_counter: bool,
    /// System mode: the host addresses of this vCPU's IRQ and FIQ line mirrors (bytes, non-zero:
    /// asserted), for DAIFClr without leaving. Empty: DAIFClr exits.
    pub irq_lines: Vec<usize>,
    /// System mode: guest page size (log2) used as the trace boundary and shared-region chaining
    /// boundary (12 for 4 KB granule, 14 for 16 KB granule such as macOS).
    pub page_log2: u32,
    /// System mode: inline vmapple's paravirtualized PAC key/diversifier `HVC #0` calls
    /// (`0xc100_0000`, `0xc100_0002..=0xc100_0006`, `0xc100_00f0`) at EL1 without exiting.
    pub inline_pac_hvc: bool,
    /// Trace start VAs ever translated (Stats::insns_again).
    seen: hayate_mem::fxhash::FxHashSet<u64>,
    /// HAYATE_TRANSLATION_STATS: keep `seen` / `seen_ctx` (every VA ever translated: memory).
    track_again: bool,
    seen_ctx: hayate_mem::fxhash::FxHashSet<(u64, u64)>,
    /// Translations of dropped contexts, still in the cache: context -> guest VA -> translation.
    grave: HashMap<u64, HashMap<u64, Trace>>,
    /// Chain patches made in each live context: (address, word before), most recent last. A
    /// dropped context's move to `grave_chains`; the first revival in that context undoes them
    /// all, so dropped translations no longer jump straight into each other.
    chains_of: HashMap<u64, Vec<Patch>>,
    grave_chains: HashMap<u64, Vec<Patch>>,
    /// EL0 translations of dyld's shared region by VA (the latest made), for any context whose page
    /// there has the same identity: every process maps the same shared cache. Such a trace chains
    /// only to traces of its own page and identity (`share_links`); its branches out of the page
    /// go through the second-level table.
    pool: HashMap<u64, Trace>,
    /// Direct-branch stubs of pooled traces: (VA page, identity, page_log2) of their trace.
    share_links: HashMap<usize, (u64, u64, u32)>,
    /// The identity of the shared-region page being translated (None: not pooled).
    sharing: Option<u64>,
}

/// A chain patch: the word at `at` before it, and for a conditional branch the stub it was made
/// for (to put back in `cond_sites`).
#[derive(Clone, Copy)]
struct Patch {
    at: usize,
    word: u32,
    cond_of: usize,
}

#[derive(Default)]
struct Spare {
    em: Em,
    visited: Vec<u64>,
    ahead: std::collections::VecDeque<(u64, Option<u32>)>,
    stub_at: Vec<usize>,
    conds: Vec<(usize, usize)>,
}

impl Translator {
    pub fn new(cfg: Config, cache: CodeCache) -> Self {
        let mut t = Translator { cfg, cache, rt: Runtime::default(), map: HashMap::default(), ctx: [0; 2], l2_gen: HashMap::default(), next_l2: 1, l2_ctx: [0; 2], code_pages: HashMap::default(), ng_contexts: Default::default(), cond_sites: HashMap::default(), stats: Stats::default(), spare: None, inline_counter: false, irq_lines: Vec::new(), page_log2: 12, inline_pac_hvc: false, seen: Default::default(), track_again: std::env::var_os("HAYATE_TRANSLATION_STATS").is_some(), seen_ctx: Default::default(), grave: HashMap::default(), chains_of: HashMap::default(), grave_chains: HashMap::default(), pool: HashMap::default(), share_links: HashMap::default(), sharing: None };
        t.l2_ctx = [t.l2_id(0), t.l2_id(0)];
        t.emit_runtime();
        t
    }

    /// Whether live context `c` contains any translation from a non-global (`nG = 1`) page.
    pub fn has_non_global(&self, c: u64) -> bool {
        self.ng_contexts.contains(&c)
    }

    /// Record every 4 KB sub-page covered by `va`'s `self.page_log2` page in `code_pages[ctx]`.
    fn record_code_pages(&mut self, ctx: u64, va: u64) {
        let pg = self.page_log2.max(12);
        let base4k = (va >> pg) << (pg - 12);
        let set = self.code_pages.entry(ctx).or_default();
        if !set.insert(base4k) {
            return;
        }
        let n = 1u64 << (pg - 12);
        for k in 1..n {
            set.insert(base4k + k);
        }
    }

    fn l2_id(&mut self, c: u64) -> u64 {
        let next = &mut self.next_l2;
        *self.l2_gen.entry(c).or_insert_with(|| {
            *next += 1;
            *next
        })
    }

    /// The runtime exits every trace branches to (they sit at the start of the cache).
    fn emit_runtime(&mut self) {
        // Lookup: x16 = target, x17 = the stub to chain.
        let mut w = vec![
            ok(enc::str_uimm(X(S0), X(CPU), OFF_PC as u32)),
            ok(enc::str_uimm(X(S1), X(CPU), OFF_LINK as u32)),
            ok(enc::str_uimm(hayate_asm::WZR, X(CPU), OFF_EXIT_REASON as u32)),
            ok(enc::ldr_uimm(X(S0), X(CPU), OFF_EXIT_ROUTINE as u32)),
            ok(enc::br(X(S0))),
        ];
        self.rt.lookup = self.cache.push_rt(&w).expect("code cache too small");
        // Forward edges: mark the link (bit 0) so the chain goes to the unchecked entry.
        w.insert(0, ok(enc::orr_imm(X(S1), X(S1), 1)));
        self.rt.lookup_fwd = self.cache.push_rt(&w).unwrap();
        // Indirect miss: x17 holds the target. First the second-level table (Cpu.l2): an entry for
        // this VA in the context of its half enters the trace there (whose indirect entry checks
        // the VA again). Host x0/x1 (guest registers) are parked in Cpu.spill meanwhile; NZCV is
        // the guest's, so no flag-setting instructions.
        let (sp0, sp1) = (spill_off(0), spill_off(1));
        w = vec![
            ok(enc::str_uimm(X(0), X(CPU), sp0)),
            ok(enc::str_uimm(X(1), X(CPU), sp1)),
            ok(enc::eor_shifted(X(S0), X(S1), X(S1), Shift::Lsr, L2_BITS as u8)),
            ok(enc::ubfx(X(S0), X(S0), 2, L2_BITS as u8)),
            ok(enc::ldr_uimm(X(0), X(CPU), OFF_L2 as u32)),
            ok(enc::add_shifted(X(0), X(0), X(S0), Shift::Lsl, 5)),
            ok(enc::ldp(X(1), X(S0), X(0), 0)),
            ok(enc::eor_shifted(X(1), X(1), X(S1), Shift::Lsl, 0)),
            0, // cbnz x1, slow
            ok(enc::ubfx(X(1), X(S1), 55, 1)),
            ok(enc::add_shifted(X(1), X(CPU), X(1), Shift::Lsl, 3)),
            ok(enc::ldr_uimm(X(1), X(1), OFF_CTX as u32)),
            ok(enc::eor_shifted(X(1), X(1), X(S0), Shift::Lsl, 0)),
            0, // cbnz x1, slow
            ok(enc::ldr_uimm(X(S0), X(0), 16)),
            // A hit fills the first level too, so the next jump there takes the short way; at EL1
            // only for kernel VAs (Vcpu::select_lut resets EL0's half whole, EL1's by the
            // dispatcher's record of the low VAs it put there).
            ok(enc::ubfx(X(1), X(S1), 55, 1)),
            ok(enc::ldrb_uimm(W(0), X(CPU), OFF_EL as u32)),
            ok(enc::bic_shifted(X(1), X(0), X(1), Shift::Lsl, 0)),
            0, // cbnz x1, done
            ok(enc::ubfx(X(1), X(S1), 2, LUT_BITS as u8)),
            ok(enc::add_shifted(X(1), X(1), X(0), Shift::Lsl, LUT_BITS as u8)),
            ok(enc::add_shifted(X(0), X(CPU), X(1), Shift::Lsl, 3)),
            ok(enc::str_uimm(X(S0), X(0), OFF_LUT as u32)),
            // done:
            ok(enc::ldr_uimm(X(0), X(CPU), sp0)),
            ok(enc::ldr_uimm(X(1), X(CPU), sp1)),
            ok(enc::br(X(S0))),
            // slow:
            ok(enc::ldr_uimm(X(0), X(CPU), sp0)),
            ok(enc::ldr_uimm(X(1), X(CPU), sp1)),
            ok(enc::str_uimm(X(S1), X(CPU), OFF_PC as u32)),
            ok(enc::str_uimm(XZR, X(CPU), OFF_LINK as u32)),
            ok(enc::str_uimm(hayate_asm::WZR, X(CPU), OFF_EXIT_REASON as u32)),
            ok(enc::ldr_uimm(X(S0), X(CPU), OFF_EXIT_ROUTINE as u32)),
            ok(enc::br(X(S0))),
        ];
        let done = 23;
        let slow = 26;
        w[8] = ok(enc::cbnz(X(1), (slow - 8) * 4));
        w[13] = ok(enc::cbnz(X(1), (slow - 13) * 4));
        w[18] = ok(enc::cbnz(X(1), (done - 18) * 4));
        self.rt.miss = self.cache.push_rt(&w).unwrap();
        // Far (EL0): through EL0's half of the first level.
        self.rt.far = self
            .cache
            .push_rt(&[
                ok(enc::orr_shifted(X(S1), XZR, X(S0), Shift::Lsl, 0)),
                ok(enc::ubfx(X(S0), X(S1), 2, LUT_BITS as u8)),
                ok(enc::add_shifted(X(S0), X(CPU), X(S0), Shift::Lsl, 3)),
                ok(enc::ldr_uimm(X(S0), X(S0), OFF_LUT as u32)),
                ok(enc::br(X(S0))),
            ])
            .unwrap();
        // Far (EL1): through EL1's half of the first level.
        self.rt.far_el1 = self
            .cache
            .push_rt(&[
                ok(enc::orr_shifted(X(S1), XZR, X(S0), Shift::Lsl, 0)),
                ok(enc::ubfx(X(S0), X(S1), 2, LUT_BITS as u8)),
                ok(enc::orr_imm(X(S0), X(S0), 1 << LUT_BITS)),
                ok(enc::add_shifted(X(S0), X(CPU), X(S0), Shift::Lsl, 3)),
                ok(enc::ldr_uimm(X(S0), X(S0), OFF_LUT as u32)),
                ok(enc::br(X(S0))),
            ])
            .unwrap();
        // Other exits: x16 = guest PC, w17 = instruction word.
        let exit = |why: Exit| {
            vec![
                ok(enc::str_uimm(X(S0), X(CPU), OFF_PC as u32)),
                ok(enc::str_uimm(W(S1), X(CPU), OFF_INSN as u32)),
                ok(enc::str_uimm(XZR, X(CPU), OFF_LINK as u32)),
                ok(enc::movz(W(S0), why as u16, 0)),
                ok(enc::str_uimm(W(S0), X(CPU), OFF_EXIT_REASON as u32)),
                ok(enc::ldr_uimm(X(S0), X(CPU), OFF_EXIT_ROUTINE as u32)),
                ok(enc::br(X(S0))),
            ]
        };
        self.rt.exception = self.cache.push_rt(&exit(Exit::Exception)).unwrap();
        self.rt.system = self.cache.push_rt(&exit(Exit::System)).unwrap();
        self.rt.requested = self.cache.push_rt(&exit(Exit::Requested)).unwrap();
    }

    /// Where an empty indirect-branch table entry points.
    pub fn miss_entry(&self) -> usize {
        self.rt.miss
    }

    /// Every live translation (for profiling: host ranges back to guest PCs).
    pub fn traces(&self) -> impl Iterator<Item = &Trace> {
        self.map.values().flat_map(|m| m.values())
    }

    fn key(&self, va: u64) -> (u64, u64) {
        (va, self.ctx[((va >> 55) & 1) as usize])
    }

    /// Whether context `c` has translations.
    pub fn has_context(&self, c: u64) -> bool {
        self.map.get(&c).is_some_and(|m| !m.is_empty())
    }

    pub fn lookup(&self, va: u64) -> Option<Trace> {
        let (va, ctx) = self.key(va);
        self.map.get(&ctx)?.get(&va).copied()
    }

    /// Switch the contexts lookups and new translations use (`lo` for the TTBR0 half of the VA
    /// space, `hi` for the TTBR1 half: kernel code is shared by every process), and the EL they are
    /// made for. The caller resets the vCPU's indirect-branch table (`Vcpu::reset_lut`) when they
    /// change: its entries check the guest VA only. Direct chains never cross contexts: a context
    /// changes only at a dispatcher exit (which clears `Cpu.link`), and a branch from one half to the
    /// other is never chained.
    pub fn set_context(&mut self, lo: u64, hi: u64, el: u8) {
        self.ctx = [lo, hi];
        self.l2_ctx = [self.l2_id(lo), self.l2_id(hi)];
        self.cfg.el = el;
    }

    pub fn context(&self) -> [u64; 2] {
        self.ctx
    }

    /// The current contexts' monotonic L2 generation tags (`Cpu.ctx` / `L2Entry.ctx`).
    pub fn l2_context(&self) -> [u64; 2] {
        self.l2_ctx
    }

    /// Whether a translation in any live context came from a 4 KB VA page in `[lo, hi)`.
    pub fn has_code_in(&self, lo: u64, hi: u64) -> bool {
        self.has_code_in_matching(lo, hi, |_| true)
    }

    /// Whether a translation in any live context matching `pred` came from a 4 KB VA page in `[lo, hi)`.
    pub fn has_code_in_matching(&self, lo: u64, hi: u64, pred: impl Fn(u64) -> bool) -> bool {
        if hi <= lo {
            return false;
        }
        let p0 = lo >> 12;
        let p1 = (hi.wrapping_sub(1)) >> 12;
        let wide = p1.saturating_sub(p0) > 4096;
        for (&c, pages) in &self.code_pages {
            if pages.is_empty() || !pred(c) {
                continue;
            }
            if wide || pages.len() < (p1 - p0 + 1) as usize {
                if pages.iter().any(|&p| p >= p0 && p <= p1) {
                    return true;
                }
            } else if (p0..=p1).any(|p| pages.contains(&p)) {
                return true;
            }
        }
        false
    }

    /// Forget every translation made in a context `drop` names (their code stays in the cache until
    /// the next flush). Chains into them come only from their own context, which goes too. Returns
    /// whether any live context was dropped; each dropped context gets a fresh L2 generation tag.
    pub fn drop_contexts(&mut self, drop: &dyn Fn(u64) -> bool) -> bool {
        let grave = &mut self.grave;
        let code_pages = &mut self.code_pages;
        let ng_contexts = &mut self.ng_contexts;
        let l2_gen = &mut self.l2_gen;
        let next_l2 = &mut self.next_l2;
        let mut any = false;
        self.map.retain(|&c, m| {
            if !drop(c) {
                return true;
            }
            any = true;
            code_pages.remove(&c);
            ng_contexts.remove(&c);
            *next_l2 += 1;
            l2_gen.insert(c, *next_l2);
            // The larger map stays (no rehash of it); the other's entries join it.
            let g = grave.entry(c).or_default();
            if g.len() < m.len() {
                std::mem::swap(g, m);
            }
            g.extend(m.drain());
            false
        });
        if any {
            self.l2_ctx = [self.l2_id(self.ctx[0]), self.l2_id(self.ctx[1])];
        }
        let gc = &mut self.grave_chains;
        self.chains_of.retain(|&c, l| {
            if !drop(c) {
                return true;
            }
            gc.entry(c).or_default().append(l);
            false
        });
        any
    }

    /// A dropped translation of `va` in the current context whose instructions are unchanged
    /// (`Fetch::ident`), live again. The first in a context undoes that context's chain patches.
    fn revive(&mut self, va: u64, fetch: &mut dyn Fetch) -> Option<Trace> {
        let (va, ctx) = self.key(va);
        let g = self.grave.get_mut(&ctx)?;
        let t = g.remove(&va)?;
        if fetch.ident(va, t.guest_insns) != Some(t.ident) {
            return None;
        }
        if let Some(log) = self.grave_chains.remove(&ctx) {
            for p in log.iter().rev() {
                self.cache.patch(p.at, p.word);
                if p.cond_of != 0 {
                    self.cond_sites.insert(p.cond_of, p.at);
                }
            }
        }
        self.map.entry(ctx).or_insert_with(new_trace_map).insert(va, t);
        self.record_code_pages(ctx, va);
        if fetch.non_global(va) {
            self.ng_contexts.insert(ctx);
        }
        self.stats.revived += 1;
        self.stats.revived_insns += t.guest_insns as u64;
        Some(t)
    }

    /// Patch the direct-branch stub `link` (`Cpu.link`: the stub's address, bit 0 set for a
    /// forward edge) to jump to `t`, and the conditional branch that reaches it, if any and in range.
    pub fn chain(&mut self, link: u64, t: &Trace) {
        let fwd = link & 1 == 1;
        let link = (link & !1) as usize;
        if !self.cache.contains(link) {
            return;
        }
        if let Some(&(page, id, pg)) = self.share_links.get(&link) {
            if t.guest >> pg != page || t.ident != id {
                // A pooled trace may run in another context: only its own page's code is known to
                // be the same there. This stub goes through the second-level table for good.
                self.share_links.remove(&link);
                for i in 0..6 {
                    let w = self.cache.read(link + i * 4);
                    if w & 0xfc00_0000 == 0x1400_0000 {
                        if let Ok(b) = enc::b(self.rt.far as i64 - (link + i * 4) as i64) {
                            self.cache.patch(link + i * 4, b);
                        }
                        break;
                    }
                }
                return;
            }
        }
        let target = if fwd { t.fast } else { t.main };
        // Chains never cross contexts: the stub is the target's context's.
        let ctx = self.key(t.guest).1;
        let log = self.chains_of.entry(ctx).or_default();
        if let Ok(b) = enc::b(target as i64 - link as i64) {
            log.push(Patch { at: link, word: self.cache.read(link), cond_of: 0 });
            self.cache.patch(link, b);
            self.stats.chains += 1;
        } else {
            // Target is >128 MB away in a large code cache: route this stub through the indirect
            // LUT instead of repeatedly exiting to the dispatcher.
            let far = if self.cfg.el != 0 { self.rt.far_el1 } else { self.rt.far };
            for i in 0..6 {
                let at = link + i * 4;
                let w = self.cache.read(at);
                if w & 0xfc00_0000 == 0x1400_0000 {
                    if let Ok(b) = enc::b(far as i64 - at as i64) {
                        log.push(Patch { at, word: w, cond_of: 0 });
                        self.cache.patch(at, b);
                    }
                    break;
                }
            }
        }
        if let Some(c) = self.cond_sites.remove(&link) {
            let old = self.cache.read(c);
            if let Ok(w) = enc::patch_branch(old, target as i64 - c as i64) {
                log.push(Patch { at: c, word: old, cond_of: link });
                self.cache.patch(c, w);
            } else {
                self.cond_sites.insert(link, c);
            }
        }
    }

    /// Drop every translation. The caller resets indirect-branch tables to `miss_entry()` and
    /// clears `Cpu.link` of every vCPU.
    pub fn flush(&mut self) {
        let (a, b) = self.cache.range();
        fault::unregister(a, b);
        self.map.clear();
        self.code_pages.clear();
        self.ng_contexts.clear();
        self.cond_sites.clear();
        self.grave.clear();
        self.chains_of.clear();
        self.grave_chains.clear();
        self.pool.clear();
        self.share_links.clear();
        self.cache.reset();
        self.emit_runtime();
        self.stats.flushes += 1;
    }

    pub fn translate(&mut self, pc0: u64, fetch: &mut dyn Fetch) -> Result<Trace, Error> {
        fetch.begin();
        if let Some(t) = self.revive(pc0, fetch) {
            return Ok(t);
        }
        self.sharing = None;
        if self.cfg.system && self.cfg.el == 0 && (0x1_8000_0000..0x3_0000_0000).contains(&pc0) {
            self.sharing = fetch.ident(pc0, 0);
            if let Some(id) = self.sharing {
                if let Some(&t) = self.pool.get(&pc0).filter(|t| t.ident == id) {
                    let (va, ctx) = self.key(pc0);
                    self.map.entry(ctx).or_insert_with(new_trace_map).insert(va, t);
                    self.record_code_pages(ctx, pc0);
                    if fetch.non_global(pc0) {
                        self.ng_contexts.insert(ctx);
                    }
                    self.stats.shared += 1;
                    self.stats.shared_insns += t.guest_insns as u64;
                    return Ok(t);
                }
            }
        }
        let first = fetch.fetch(pc0).ok_or(Error::Fetch(pc0))?;
        let mut sp = self.spare.take().unwrap_or_default();
        let mut em = std::mem::take(&mut sp.em);
        em.reset();
        // The guest VA as data, then the indirect entry (the cache aligns traces to 16 bytes).
        em.push(pc0 as u32);
        em.push((pc0 >> 32) as u32);
        em.push(ok(enc::ldr_lit(X(S0), -8)));
        em.push(ok(enc::eor_shifted(X(S0), X(S0), X(S1), Shift::Lsl, 0)));
        let miss = em.stub(Stub::Miss);
        em.branch(ok(enc::cbnz(X(S0), 0)), miss);
        // Main entry.
        let main_idx = em.w.len();
        em.push(ok(enc::ldr_uimm(W(S0), X(CPU), OFF_EXIT_REQUEST as u32)));
        let req = em.stub(Stub::Requested(pc0));
        em.branch(ok(enc::cbnz(W(S0), 0)), req);

        let mut pc = pc0;
        let mut word = Some(first);
        let mut n = 0usize;
        let mut visited = std::mem::take(&mut sp.visited);
        visited.clear();
        // Words after `pc` already fetched (straight-line): (va, word).
        let mut ahead = std::mem::take(&mut sp.ahead);
        ahead.clear();
        let pg = self.page_log2.max(12);
        let mut ng = fetch.non_global(pc0);
        let mut unrolls = 0usize;
        let mut loop_len = 0usize;
        loop {
            let Some(w) = word else {
                // Unfetchable: let the dispatcher meet the fault when it translates there.
                self.exit_direct(&mut em, pc, false);
                break;
            };
            if n >= self.cfg.max_insns || (self.cfg.system && (pc ^ pc0) >> pg != 0) {
                self.exit_direct(&mut em, pc, false);
                break;
            }
            visited.push(pc);
            n += 1;
            if ahead.front().map(|a| a.0) != Some(pc + 4) {
                ahead.clear();
            }
            while ahead.len() < PEEK {
                let a = pc + 4 * (ahead.len() as u64 + 1);
                ahead.push_back((a, fetch.fetch(a)));
            }
            em.peek.clear();
            em.peek.extend(ahead.iter().map_while(|a| a.1));
            let cur_len = if loop_len == 0 { n } else { loop_len };
            let can_unroll = self.cfg.cache_bases
                && unrolls < 2
                && cur_len <= 10
                && n + cur_len <= self.cfg.max_insns
                && (unrolls > 0 || em.slots.iter().any(|s| s.is_some()) || cur_len <= 4);
            match self.insn(&mut em, pc, w, pc0, main_idx, can_unroll) {
                Flow::Next => pc += 4,
                Flow::Unroll => {
                    if loop_len == 0 {
                        loop_len = n;
                    }
                    unrolls += 1;
                    visited.clear();
                    pc = pc0;
                }
                Flow::Jump(t) => {
                    if t == pc0 {
                        if can_unroll {
                            if loop_len == 0 {
                                loop_len = n;
                            }
                            unrolls += 1;
                            visited.clear();
                            pc = pc0;
                        } else {
                            em.branch(ok(enc::b(0)), Tgt::Idx(main_idx));
                            break;
                        }
                    } else if visited.contains(&t) || n >= self.cfg.max_insns || (self.cfg.system && (t ^ pc0) >> pg != 0) {
                        self.exit_direct(&mut em, t, t <= pc);
                        break;
                    } else {
                        pc = t;
                    }
                }
                Flow::End => break,
            }
            word = match ahead.front() {
                Some(&(a, w)) if a == pc => {
                    ahead.pop_front();
                    w
                }
                _ => {
                    let w = fetch.fetch(pc);
                    if w.is_some() {
                        ng |= fetch.non_global(pc);
                    }
                    w
                }
            };
        }
        sp.visited = visited;
        sp.ahead = ahead;
        let mut stub_at = std::mem::take(&mut sp.stub_at);
        let mut conds = std::mem::take(&mut sp.conds);
        let r = self.place(&mut em, pc0, n, main_idx, &mut stub_at, &mut conds, ng);
        sp.stub_at = stub_at;
        sp.conds = conds;
        sp.em = em;
        self.spare = Some(sp);
        let mut t = r?;
        let id = if self.sharing.is_some() { self.sharing } else if self.cfg.system { fetch.ident(pc0, t.guest_insns) } else { None };
        if let Some(id) = id {
            t.ident = id;
            let (va, ctx) = self.key(pc0);
            if let Some(e) = self.map.get_mut(&ctx).and_then(|m| m.get_mut(&va)) {
                e.ident = id;
            }
            if self.sharing.is_some() {
                self.pool.insert(pc0, t);
            }
        }
        Ok(t)
    }

    fn exit_direct(&mut self, em: &mut Em, target: u64, backward: bool) {
        let s = em.stub(Stub::Direct(target, backward, None));
        em.branch(ok(enc::b(0)), s);
    }

    fn place(&mut self, em: &mut Em, pc0: u64, n: usize, main_idx: usize, stub_at: &mut Vec<usize>, conds: &mut Vec<(usize, usize)>, ng: bool) -> Result<Trace, Error> {
        // Stubs.
        let pg = self.page_log2.max(12);
        stub_at.clear();
        conds.clear();
        for i in 0..em.stubs.len() {
            let s = em.stubs[i];
            let at = em.w.len();
            stub_at.push(at);
            match s {
                Stub::Direct(t, _, _) if self.sharing.is_some() && (t ^ pc0) >> pg != 0 => {
                    // Out of a pooled trace's page: never chained.
                    em.mov(S0, t);
                    em.branch(ok(enc::b(0)), Tgt::Abs(self.rt.far));
                }
                Stub::Direct(t, backward, cond) => {
                    em.mov(S0, t);
                    let here = em.w.len();
                    if (t ^ pc0) >> 55 & 1 != 0 {
                        // To the other half of the VA space (another context): never chained.
                        em.push(ok(enc::movz(X(S1), 0, 0)));
                    } else {
                        em.push(ok(enc::adr(X(S1), -(((here - at) * 4) as i64))));
                    }
                    em.branch(ok(enc::b(0)), Tgt::Abs(if backward { self.rt.lookup } else { self.rt.lookup_fwd }));
                    if let Some(c) = cond {
                        conds.push((at, c));
                    }
                }
                Stub::Requested(t) => {
                    em.mov(S0, t);
                    em.push(ok(enc::movz(W(S1), 0, 0)));
                    em.branch(ok(enc::b(0)), Tgt::Abs(self.rt.requested));
                }
                Stub::Miss => em.branch(ok(enc::b(0)), Tgt::Abs(self.rt.miss)),
                Stub::Exit(why, gpc, insn) => {
                    em.mov(S0, gpc);
                    em.push(ok(enc::movz(W(S1), insn as u16, 0)));
                    em.push(ok(enc::movk(W(S1), (insn >> 16) as u16, 16)));
                    let to = if why == Exit::Exception { self.rt.exception } else { self.rt.system };
                    em.branch(ok(enc::b(0)), Tgt::Abs(to));
                }
            }
        }
        let len = em.w.len() * 4;
        if !self.cache.ensure_room(len) {
            return Err(Error::Full);
        }
        // The main entry (every loop's head) on a 64-byte boundary: a fetch block of its own.
        if self.cfg.align_main && !self.cache.align_next(64, main_idx * 4, len) {
            return Err(Error::Full);
        }
        let base = self.cache.cursor();
        for &(at, to) in &em.fixes {
            let dest = match to {
                Tgt::Idx(i) => base + i * 4,
                Tgt::Abs(a) => a,
                Tgt::Stub(i) => base + stub_at[i] * 4,
            };
            let off = dest as i64 - (base + at * 4) as i64;
            em.w[at] = enc::patch_branch(em.w[at], off).expect("branch out of range");
        }
        let host = self.cache.push(&em.w).ok_or(Error::Full)?;
        debug_assert_eq!(host, base);
        for &(at, c) in conds.iter() {
            self.cond_sites.insert(base + at * 4, base + c * 4);
        }
        if let Some(id) = self.sharing {
            for (i, s) in em.stubs.iter().enumerate() {
                if matches!(s, Stub::Direct(t, _, _) if (t ^ pc0) >> pg == 0) {
                    self.share_links.insert(base + stub_at[i] * 4, (pc0 >> pg, id, pg));
                }
            }
        }
        let sites = em
            .sites
            .iter()
            .map(|s| Site {
                host_pc: base + s.access * 4,
                seq_start: base + s.seq * 4,
                guest_pc: s.guest_pc,
                access: s.kind,
                size: s.size,
                addr: s.addr,
                el: self.cfg.el,
                borrow: s.borrow,
                live: s.live,
                seg_log2: self.cfg.seg_log2 as u8,
                index_bits: self.cfg.index_bits as u8,
            });
        if !em.sites.is_empty() {
            fault::register(base, base + len, sites);
        }
        let t = Trace { guest: pc0, main: base + main_idx * 4, fast: base + main_idx * 4 + 8, indirect: base + 8, guest_insns: n as u32, host_words: em.w.len() as u32, ident: 0 };
        let (va, ctx) = self.key(pc0);
        self.map.entry(ctx).or_insert_with(new_trace_map).insert(va, t);
        self.record_code_pages(ctx, pc0);
        if ng {
            self.ng_contexts.insert(ctx);
        }
        self.stats.traces += 1;
        self.stats.guest_insns += n as u64;
        if self.cfg.system {
            let r = if (pc0 >> 55) & 1 == 1 {
                0
            } else if (0x1_8000_0000..0x3_0000_0000).contains(&pc0) {
                1
            } else {
                2
            };
            self.stats.insns_by_region[r] += n as u64;
            if self.track_again {
                if !self.seen.insert(pc0) {
                    self.stats.insns_again[r] += n as u64;
                    if !self.seen_ctx.insert((ctx, va)) {
                        self.stats.insns_lost[r] += n as u64;
                    }
                } else {
                    self.seen_ctx.insert((ctx, va));
                }
            }
        }
        self.stats.host_words += em.w.len() as u64;
        Ok(t)
    }

    // ---- one guest instruction ----

    fn insn(&mut self, em: &mut Em, pc: u64, w: u32, pc0: u64, main_idx: usize, can_unroll: bool) -> Flow {
        // Branches.
        if w & 0x7c00_0000 == 0x1400_0000 {
            let t = pc.wrapping_add((sext((w & 0x03ff_ffff) as u64, 26) * 4) as u64);
            if w >> 31 == 1 {
                em.mov(30, pc + 4); // BL
                em.kill_base(30);
            }
            return Flow::Jump(t);
        }
        if w & 0xff00_0000 == 0x5400_0000 {
            let t = pc.wrapping_add((sext(((w >> 5) & 0x7ffff) as u64, 19) * 4) as u64);
            if t == pc0 && can_unroll && (w & 0xf) < 14 {
                let at = em.w.len();
                let to = em.stub(Stub::Direct(pc + 4, false, Some(at)));
                em.branch((w ^ 1) & !(0x7ffff << 5) & !0x10, to);
                return Flow::Unroll;
            }
            let to = self.cond_target(em, t, pc, pc0, main_idx);
            em.branch(w & !(0x7ffff << 5) & !0x10, to); // BC.cond: as B.cond
            return Flow::Next;
        }
        if w & 0x7e00_0000 == 0x3400_0000 || w & 0x7e00_0000 == 0x3600_0000 {
            let tb = w & 0x7e00_0000 == 0x3600_0000;
            let imm = if tb { sext(((w >> 5) & 0x3fff) as u64, 14) } else { sext(((w >> 5) & 0x7ffff) as u64, 19) };
            let t = pc.wrapping_add((imm * 4) as u64);
            let rt = (w & 31) as u8;
            let mut w2 = w;
            if in_state(rt) {
                em.kill_all();
                em.ld(S0, x_off(rt));
                w2 = (w2 & !31) | S0 as u32;
            } else if t == pc0 && can_unroll {
                let at = em.w.len();
                let to = em.stub(Stub::Direct(pc + 4, false, Some(at)));
                let inv = (w2 ^ (1 << 24)) & if tb { !(0x3fff << 5) } else { !(0x7ffff << 5) };
                em.branch(inv, to);
                return Flow::Unroll;
            }
            let to = self.cond_target(em, t, pc, pc0, main_idx);
            w2 &= if tb { !(0x3fff << 5) } else { !(0x7ffff << 5) };
            em.branch(w2, to);
            return Flow::Next;
        }
        if w & 0xfe00_0000 == 0xd600_0000 {
            return self.branch_reg(em, pc, w);
        }
        // Exception generation.
        if w & 0xff00_0000 == 0xd400_0000 {
            if self.cfg.system && self.cfg.el == 1 && self.inline_pac_hvc && w == 0xd400_0002 {
                // HVC #0 at EL1: vmapple's paravirtualized PAC key/diversifier calls
                // (0xc100_0000, 0xc100_0002..=0xc100_0006, 0xc100_00f0) are no-ops returning 0
                // (Vm::hvc). Handle them inline without leaving translated code (preserving NZCV).
                em.kill_all();
                let s = em.stub(Stub::Exit(Exit::Exception, pc, w));
                em.push(ok(enc::movz(W(S0), 0xc100, 16)));
                em.push(ok(enc::eor_shifted(W(S0), W(0), W(S0), Shift::Lsl, 0)));
                let ok_zero_1 = em.push(0); // cbz w16, done
                em.push(ok(enc::eor_imm(W(S1), W(S0), 0xf0)));
                let ok_zero_2 = em.push(0); // cbz w17, done
                em.push(ok(enc::sub_imm(W(S1), W(S0), 2, false)));
                em.push(ok(enc::lsr_imm(W(S1), W(S1), 2)));
                let ok_zero_3 = em.push(0); // cbz w17, done (2..=5)
                em.push(ok(enc::eor_imm(W(S1), W(S0), 6)));
                em.branch(ok(enc::cbnz(W(S1), 0)), s);
                let done = em.w.len();
                em.w[ok_zero_1] = ok(enc::cbz(W(S0), ((done - ok_zero_1) * 4) as i64));
                em.w[ok_zero_2] = ok(enc::cbz(W(S1), ((done - ok_zero_2) * 4) as i64));
                em.w[ok_zero_3] = ok(enc::cbz(W(S1), ((done - ok_zero_3) * 4) as i64));
                em.push(ok(enc::movz(X(0), 0, 0)));
                em.kill_base(0);
                return Flow::Next;
            }
            let svc = w & 0xffe0_001f == 0xd400_0001;
            let ret = if svc && !self.cfg.system { pc + 4 } else { pc };
            let s = em.stub(Stub::Exit(Exit::Exception, ret, w));
            em.branch(ok(enc::b(0)), s);
            return Flow::End;
        }
        // System.
        if w & 0xffc0_0000 == 0xd500_0000 {
            return self.system(em, pc, w);
        }
        // PC-relative addressing.
        if w & 0x1f00_0000 == 0x1000_0000 {
            let rd = (w & 31) as u8;
            let imm = sext((((w >> 5) & 0x7ffff) << 2 | (w >> 29) & 3) as u64, 21);
            let v = if w >> 31 == 1 { (pc & !0xfff).wrapping_add((imm << 12) as u64) } else { pc.wrapping_add(imm as u64) };
            if rd != 31 {
                em.kill_base(rd);
                if in_state(rd) {
                    em.kill_all();
                    em.mov(S0, v);
                    em.st(S0, x_off(rd));
                } else {
                    em.mov(rd, v);
                }
            }
            return Flow::Next;
        }
        // Loads and stores.
        if w & 0x0a00_0000 == 0x0800_0000 {
            if self.mem(em, pc, w) {
                return Flow::Next;
            }
            return self.unsupported(em, pc, w);
        }
        // Reserved / SME / SVE: undefined for the guest.
        if (w >> 25) & 0xf <= 0x3 {
            let s = em.stub(Stub::Exit(Exit::Exception, pc, w));
            em.branch(ok(enc::b(0)), s);
            return Flow::End;
        }
        self.copy(em, w);
        Flow::Next
    }

    /// Where a conditional branch at `pc` to `t` goes; the branch word is pushed right after.
    fn cond_target(&mut self, em: &mut Em, t: u64, pc: u64, pc0: u64, main_idx: usize) -> Tgt {
        if t == pc0 {
            Tgt::Idx(main_idx)
        } else {
            let at = em.w.len();
            em.stub(Stub::Direct(t, t <= pc, Some(at)))
        }
    }

    fn unsupported(&mut self, em: &mut Em, pc: u64, w: u32) -> Flow {
        let s = em.stub(Stub::Exit(Exit::System, pc, w));
        em.branch(ok(enc::b(0)), s);
        Flow::End
    }

    /// Borrow host registers for the guest registers in `regs` that live in `Cpu`: saves each
    /// borrowed host register in `Cpu.spill`, loads the guest value. `avoid`: host registers the
    /// instruction itself uses.
    fn borrow(&self, em: &mut Em, regs: &[u8], avoid: &[u8]) -> Borrow {
        let mut b = Borrow { map: [(0, 0); 4], len: 0, saved: fault::NO_BORROW };
        let mut slot = 0;
        for &g in regs {
            if !in_state(g) || b.slice().iter().any(|m| m.0 == g) {
                continue;
            }
            let h = *BORROWABLE
                .iter()
                .find(|&&h| !avoid.contains(&h) && !regs.contains(&h) && !b.slice().iter().any(|m| m.1 == h))
                .expect("no host register to borrow");
            assert!(slot < SPILL_VA, "too many guest registers in Cpu for one instruction");
            em.st(h, spill_off(slot));
            em.ld(h, x_off(g));
            b.saved[slot] = h;
            b.map[b.len] = (g, h);
            b.len += 1;
            slot += 1;
        }
        b
    }

    /// Write back the borrowed guest registers in `written` and restore the host registers.
    fn unborrow(&self, em: &mut Em, b: &Borrow, written: &[u8]) {
        for &(g, h) in b.slice() {
            if written.contains(&g) {
                em.st(h, x_off(g));
            }
        }
        for (i, &h) in b.saved.iter().enumerate() {
            if h != 0xff {
                em.ld(h, spill_off(i));
            }
        }
    }

    /// Copy a data-processing or SIMD&FP instruction, rewriting fields that name guest registers
    /// living in `Cpu` (x16 and x17 first, then borrowed host registers).
    fn copy(&mut self, em: &mut Em, w: u32) {
        if self.cfg.system && w & 0xffff_0000 == 0xdac1_0000 {
            // PAC*/AUT*/XPAC* (see the hints in `system`).
            let opcode = (w >> 10) & 0x3f;
            if opcode >= 16 || opcode & 4 != 0 {
                let instr = if opcode >= 16 { opcode == 16 } else { opcode & 2 == 0 };
                self.strip(em, (w & 31) as u8, instr);
            }
            return;
        }
        if self.cfg.system && w & 0xffe0_fc00 == 0x9ac0_3000 {
            // PACGA: a fixed code (zero) keeps sign/verify pairs consistent.
            let rd = (w & 31) as u8;
            if rd != 31 {
                em.kill_base(rd);
                if in_state(rd) {
                    em.kill_all();
                    em.push(ok(enc::str_uimm(XZR, X(CPU), x_off(rd))));
                } else {
                    em.push(ok(enc::movz(X(rd), 0, 0)));
                }
            }
            return;
        }
        let f = operands::gpr_fields(w);
        // At most one register per field (FIELDS): on the stack, as this runs for every
        // instruction copied (a heap Vec here was a tenth of the VM's time in malloc).
        let mut regs_a = [0u8; operands::FIELDS.len()];
        let mut used_a = [0u8; operands::FIELDS.len()];
        let (mut nregs, mut nused) = (0, 0);
        for (bit, shift) in operands::FIELDS {
            if f & bit != 0 {
                let r = operands::field(w, shift);
                used_a[nused] = r;
                nused += 1;
                if in_state(r) && !regs_a[..nregs].contains(&r) {
                    regs_a[nregs] = r;
                    nregs += 1;
                }
            }
        }
        let regs = &regs_a[..nregs];
        let used = &used_a[..nused];
        if regs.is_empty() {
            em.push(w);
            // A cached base written: tracked if it moved by an immediate, else forgotten.
            if f & operands::RD != 0 {
                let rd = operands::field(w, 0);
                let t = if rd != 31 { Some(rd) } else if f & operands::RD_SP != 0 { Some(31) } else { None };
                if let Some(t) = t {
                    if em.slot_of(t).is_some() {
                        match add_sub_imm_self(w, t) {
                            Some(d) => em.moved(t, d),
                            None => em.kill_base(t),
                        }
                    }
                }
            }
            return;
        }
        em.kill_all(); // x16/x17 hold guest registers below
        let rd = if f & operands::RD != 0 { Some(operands::field(w, 0)) } else { None };
        // Registers the instruction reads (Rd only for MOVK and BFM, which merge into it, and the
        // pointer-authentication group PAC*/AUT*/XPAC*, which sign or check the pointer in Rd).
        let reads_rd = w & 0x7f80_0000 == 0x7280_0000 || w & 0x7f80_0000 == 0x3300_0000 || w & 0x7fff_0000 == 0x5ac1_0000;
        let read = |g: u8| {
            operands::FIELDS.iter().any(|&(bit, shift)| f & bit != 0 && (bit != operands::RD || reads_rd) && operands::field(w, shift) == g)
        };
        // Scratch registers first.
        let mut map = [(0u8, 0u8); 6];
        let mut nmap = 0usize;
        let scratch = [S0, S1];
        for (i, &g) in regs.iter().enumerate().take(2) {
            if read(g) {
                em.ld(scratch[i], x_off(g));
            }
            map[nmap] = (g, scratch[i]);
            nmap += 1;
        }
        let extra = if regs.len() > 2 { &regs[2..] } else { &[][..] };
        let b = self.borrow(em, extra, used);
        for &pair in b.slice() {
            map[nmap] = pair;
            nmap += 1;
        }
        let map = &map[..nmap];
        let mut out = w;
        for (bit, shift) in operands::FIELDS {
            if f & bit != 0 {
                let r = operands::field(w, shift);
                if let Some(m) = map.iter().find(|m| m.0 == r) {
                    out = operands::set_field(out, shift, m.1);
                }
            }
        }
        em.push(out);
        if let Some(d) = rd {
            if let Some(m) = map.iter().take(2).find(|m| m.0 == d) {
                em.st(m.1, x_off(d));
            }
        }
        let w_buf = [rd.unwrap_or(0)];
        let written = if rd.is_some() { &w_buf[..1] } else { &[][..] };
        self.unborrow(em, &b, written);
    }

    /// BR, BLR, RET and their pointer-authenticating forms (and ERET: to the dispatcher).
    fn branch_reg(&mut self, em: &mut Em, pc: u64, w: u32) -> Flow {
        let opc = (w >> 21) & 0xf;
        let op2 = (w >> 16) & 0x1f;
        let op3 = (w >> 10) & 0x3f;
        let rn = ((w >> 5) & 31) as u8;
        let op4 = (w & 31) as u8;
        if op2 != 0x1f || !matches!(opc, 0 | 1 | 2 | 8 | 9) {
            return self.unsupported(em, pc, w);
        }
        let pac = op3 >> 1 == 1;
        let key_b = op3 & 1 == 1;
        if !pac && (op3 != 0 || op4 != 0) {
            return self.unsupported(em, pc, w);
        }
        // Target into x17 (RETAA/RETAB name no register: x30).
        let rn = if opc == 2 && pac { 30 } else { rn };
        if in_state(rn) {
            em.ld(S1, x_off(rn));
        } else if rn == 31 {
            em.push(ok(enc::movz(X(S1), 0, 0)));
        } else {
            em.push(ok(enc::add_imm(X(S1), X(rn), 0, false)));
        }
        if pac && self.cfg.system {
            // Strip instead of authenticating (see `strip`).
            em.kill_all();
            em.push(0x9340_0000 | 55 << 16 | 55 << 10 | (S1 as u32) << 5 | S0 as u32); // sbfx x16, x17, #55, #1
            em.push(0xb340_0000 | 16 << 16 | 15 << 10 | (S0 as u32) << 5 | S1 as u32); // bfi x17, x16, #48, #16
        } else if pac {
            let (zero_mod, modifier) = match opc {
                0 | 1 => (true, 0),
                2 => (false, 31u8), // RETAA/RETAB: SP
                _ => (false, op4),  // BRAA/BLRAA: Xm|SP
            };
            if zero_mod {
                // AUTIZA / AUTIZB x17
                em.push(if key_b { 0xdac1_37e0 } else { 0xdac1_33e0 } | S1 as u32);
            } else {
                let m = if in_state(modifier) {
                    em.ld(S0, x_off(modifier));
                    S0
                } else {
                    modifier
                };
                // AUTIA / AUTIB x17, Xm|SP
                em.push(if key_b { 0xdac1_1400 } else { 0xdac1_1000 } | (m as u32) << 5 | S1 as u32);
            }
        }
        if opc == 1 || opc == 9 {
            em.mov(30, pc + 4); // BLR: after reading the target (BLR x30 reads the old x30)
        }
        self.indirect(em);
        Flow::End
    }

    /// Strip the PAC field of guest register `r`: bits 63..48 (an instruction address) or 54..48 (a
    /// data address: the top byte is the tag) take bit 55's value. Guest pointers are never signed
    /// here, so this only matters for pointers signed elsewhere (firmware data).
    fn strip(&mut self, em: &mut Em, r: u8, instr: bool) {
        if r == 31 {
            return;
        }
        em.kill_all();
        let width = if instr { 16 } else { 7 };
        let h = if in_state(r) {
            em.ld(S1, x_off(r));
            S1
        } else {
            r
        };
        em.push(0x9340_0000 | 55 << 16 | 55 << 10 | (h as u32) << 5 | S0 as u32); // sbfx x16, xh, #55, #1
        em.push(0xb340_0000 | 16 << 16 | (width - 1) << 10 | (S0 as u32) << 5 | h as u32); // bfi xh, x16, #48, #width
        if h == S1 {
            em.st(S1, x_off(r));
        }
    }

    /// Jump to the guest VA in x17 through the indirect-branch table (x17 stays the target: the
    /// entry checks it, the miss exit stores it).
    fn indirect(&mut self, em: &mut Em) {
        em.push(ok(enc::ubfx(X(S0), X(S1), 2, LUT_BITS as u8)));
        if self.cfg.el != 0 {
            // EL1's half of the table (Vcpu::select_lut).
            em.push(ok(enc::orr_imm(X(S0), X(S0), 1 << LUT_BITS)));
        }
        em.push(ok(enc::add_shifted(X(S0), X(CPU), X(S0), Shift::Lsl, 3)));
        em.push(ok(enc::ldr_uimm(X(S0), X(S0), OFF_LUT as u32)));
        em.push(ok(enc::br(X(S0))));
    }

    fn system(&mut self, em: &mut Em, pc: u64, w: u32) -> Flow {
        let l = (w >> 21) & 1;
        let op0 = (w >> 19) & 3;
        let op1 = (w >> 16) & 7;
        let crn = (w >> 12) & 0xf;
        let crm = (w >> 8) & 0xf;
        let op2 = (w >> 5) & 7;
        let rt = (w & 31) as u8;
        if op0 == 0 && l == 0 && rt == 31 {
            match crn {
                2 => {
                    // Hints.
                    let hint = crm << 3 | op2;
                    match hint {
                        0 | 32 | 34 | 36 | 38 => {} // NOP, BTI: nothing
                        3 if self.cfg.el == 0 && !self.cfg.system => {} // WFI in user mode: a NOP
                        3 => return self.unsupported(em, pc, w), // WFI in system mode: the dispatcher waits
                        // System mode: pointer authentication is a no-op (as in Henge): signing does
                        // nothing, authenticating strips the PAC field. The guest's keys are its own
                        // (firmware data holds pointers signed with fixed keys), not the host's.
                        7 | 28..=31 if self.cfg.system => self.strip(em, 30, true), // XPACLRI, AUTI[AB]Z/SP
                        12 | 14 if self.cfg.system => self.strip(em, 17, true),     // AUTIA1716, AUTIB1716
                        8 | 10 | 24..=27 if self.cfg.system => {}                   // PACI[AB]1716, Z, SP
                        8 | 10 | 12 | 14 => {
                            // PACIA1716 / PACIB1716 / AUTIA1716 / AUTIB1716 use x16/x17.
                            em.kill_all();
                            em.ld(S0, x_off(16));
                            em.ld(S1, x_off(17));
                            em.push(w);
                            em.st(S1, x_off(17));
                        }
                        _ => {
                            em.push(w); // PAC*SP/XPACLRI and friends change x30
                            em.kill_base(30);
                        }
                    }
                    return Flow::Next;
                }
                3 => {
                    // CLREX, DSB, DMB, ISB, SB.
                    em.push(w);
                    return Flow::Next;
                }
                4 if self.cfg.system && self.cfg.el == 1 => return self.msr_imm_el1(em, pc, w, op1, op2, crm),
                _ => return self.unsupported(em, pc, w),
            }
        }
        em.kill_all(); // what follows may use x16/x17 or write a register
        if op0 == 1 {
            // SYS: DC/IC/AT/TLBI.
            if op1 == 3 && crn == 7 && crm == 4 && op2 == 1 && l == 0 {
                // DC ZVA: zero the block holding the VA in Xt.
                let va = if in_state(rt) {
                    em.ld(S1, x_off(rt));
                    S1
                } else {
                    rt
                };
                self.access(em, pc, va, 0xd50b_7430, true, Access::Write, 64, fault::NO_BORROW); // dc zva, x16
                return Flow::Next;
            }
            if op1 == 3 && crn == 7 && crm == 5 && op2 == 1 && l == 0 && self.cfg.system && self.cfg.el == 1 {
                // IC IVAU, Xt at EL1: skip exiting if this guest page (`page_log2`) was just
                // invalidated with no translation or regime change since.
                let pg = self.page_log2.max(12) as u8;
                if rt == 31 {
                    em.push(ok(enc::movz(X(S0), 0, 0)));
                } else if in_state(rt) {
                    em.ld(S0, x_off(rt));
                    em.push(ok(enc::lsr_imm(X(S0), X(S0), pg)));
                } else {
                    em.push(ok(enc::lsr_imm(X(S0), X(rt), pg)));
                }
                em.ld(S1, OFF_LAST_IC_PAGE as u32);
                em.push(ok(enc::eor_shifted(X(S1), X(S0), X(S1), Shift::Lsl, 0)));
                let s = em.stub(Stub::Exit(Exit::System, pc, w));
                em.branch(ok(enc::cbnz(X(S1), 0)), s);
                return Flow::Next;
            }
            if op1 == 3 && crn == 7 && matches!(crm, 10 | 11 | 12 | 13 | 14) && op2 == 1 && l == 0 {
                return Flow::Next; // DC CVAC/CVAU/CVAP/CVADP/CIVAC: the host is coherent
            }
            return self.unsupported(em, pc, w);
        }
        // MRS / MSR (register).
        let sr = (op0, op1, crn, crm, op2);
        if self.cfg.system && self.cfg.el == 1 {
            // The exception registers and PSTATE reads xnu's EL1 paths make on every trap, IRQ and
            // interrupt-state save: loads and stores of `SysRegs` (sys::mrs / sys::msr have no other
            // effect for these). MSR DAIF checks the IRQ/FIQ line mirrors first; MSR SPSel (register)
            // stays with the dispatcher (it switches the SP).
            // (offset, byte, writable here). Writes left out have effects (SCTLR/TTBR/TCR/MAIR: the
            // regime; VBAR: masked) or are not registers to write (MPIDR).
            let f = match sr {
                (3, 0, 4, 0, 0) => Some((SYS_SPSR, false, true)),
                (3, 0, 4, 0, 1) => Some((SYS_ELR, false, true)),
                (3, 0, 5, 2, 0) => Some((SYS_ESR, false, true)),
                (3, 0, 6, 0, 0) => Some((SYS_FAR, false, true)),
                (3, 0, 7, 4, 0) => Some((SYS_PAR, false, true)),
                (3, 0, 13, 0, 1) => Some((SYS_CONTEXTIDR, false, true)),
                (3, 3, 4, 2, 1) => Some((SYS_DAIF, false, false)),
                (3, 0, 4, 2, 0) => Some((SYS_SPSEL, true, false)),
                (3, 0, 1, 0, 0) => Some((SYS_SCTLR, false, false)),
                (3, 0, 2, 0, 0) => Some((SYS_TTBR0, false, false)),
                (3, 0, 2, 0, 1) => Some((SYS_TTBR1, false, false)),
                (3, 0, 2, 0, 2) => Some((SYS_TCR, false, false)),
                (3, 0, 10, 2, 0) => Some((SYS_MAIR, false, false)),
                (3, 0, 12, 0, 0) => Some((SYS_VBAR, false, false)),
                (3, 0, 0, 0, 5) => Some((SYS_MPIDR, false, false)),
                _ => None,
            };
            // PAN, UAO, DIT: bits of `pstate_extra` (in their SPSR positions), no other effect here
            // (PAN's MSR (register) switches the view: the dispatcher).
            let extra_bit = match sr {
                (3, 0, 4, 2, 3) => Some(1u64 << 22),
                (3, 0, 4, 2, 4) => Some(1 << 23),
                (3, 3, 4, 2, 5) => Some(1 << 24),
                _ => None,
            };
            if let Some(bit) = extra_bit {
                if l == 1 {
                    if rt != 31 {
                        let h = if in_state(rt) { S0 } else { rt };
                        em.ld(S0, OFF_SYSREGS as u32);
                        em.push(ok(enc::ldr_uimm(X(h), X(S0), SYS_PSTATE_EXTRA)));
                        em.push(ok(enc::and_imm(X(h), X(h), bit)));
                        if h == S0 {
                            em.st(S0, x_off(rt));
                        }
                    }
                    return Flow::Next;
                }
                if bit != 1 << 22 {
                    // new = old ^ ((old ^ v) & bit), without the flags.
                    if rt == 31 {
                        em.push(ok(enc::movz(X(S1), 0, 0)));
                    } else if in_state(rt) {
                        em.ld(S1, x_off(rt));
                    } else {
                        em.push(ok(enc::orr_shifted(X(S1), XZR, X(rt), Shift::Lsl, 0)));
                    }
                    em.ld(S0, OFF_SYSREGS as u32);
                    em.push(ok(enc::ldr_uimm(X(S0), X(S0), SYS_PSTATE_EXTRA)));
                    em.push(ok(enc::eor_shifted(X(S1), X(S1), X(S0), Shift::Lsl, 0)));
                    em.push(ok(enc::and_imm(X(S1), X(S1), bit)));
                    em.push(ok(enc::eor_shifted(X(S1), X(S1), X(S0), Shift::Lsl, 0)));
                    em.ld(S0, OFF_SYSREGS as u32);
                    em.push(ok(enc::str_uimm(X(S1), X(S0), SYS_PSTATE_EXTRA)));
                    return Flow::Next;
                }
            }
            if sr == (3, 0, 12, 1, 0) && l == 1 && !self.irq_lines.is_empty() {
                // MRS Xt, ISR_EL1: (irq_line << 7) | (fiq_line << 6) from the GIC's AtomicBool mirrors.
                if rt != 31 {
                    let h = if in_state(rt) { S0 } else { rt };
                    em.mov(S0, self.irq_lines[0] as u64);
                    em.push(ok(enc::ldrb_uimm(W(S0), X(S0), 0)));
                    em.mov(S1, self.irq_lines[1] as u64);
                    em.push(ok(enc::ldrb_uimm(W(S1), X(S1), 0)));
                    em.push(ok(enc::orr_shifted(X(S1), X(S1), X(S0), Shift::Lsl, 1)));
                    em.push(ok(enc::lsl_imm(X(h), X(S1), 6)));
                    if h == S0 {
                        em.st(S0, x_off(rt));
                    }
                }
                return Flow::Next;
            }
            if sr == (3, 0, 4, 2, 2) && l == 1 {
                // MRS CurrentEL: this trace's EL.
                if rt != 31 {
                    let h = if in_state(rt) { S0 } else { rt };
                    em.push(ok(enc::movz(X(h), (self.cfg.el as u16) << 2, 0)));
                    if h == S0 {
                        em.st(S0, x_off(rt));
                    }
                }
                return Flow::Next;
            }
            if sr == (3, 0, 4, 1, 0) {
                // SP_EL0 while PSTATE.SP is 1 (the kernel's case): the bank. Otherwise SP_EL0 is the
                // SP itself (a read) or not writable (the trap): the dispatcher.
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldrb_uimm(W(S1), X(S0), SYS_SPSEL)));
                let s = em.stub(Stub::Exit(Exit::System, pc, w));
                em.branch(ok(enc::cbz(W(S1), 0)), s);
                if l == 1 {
                    if rt != 31 {
                        let h = if in_state(rt) { S0 } else { rt };
                        em.push(ok(enc::ldr_uimm(X(h), X(S0), SYS_SP_EL0)));
                        if h == S0 {
                            em.st(S0, x_off(rt));
                        }
                    }
                } else {
                    let src: hayate_asm::Reg = if rt == 31 {
                        XZR.into()
                    } else if in_state(rt) {
                        em.ld(S1, x_off(rt));
                        X(S1).into()
                    } else {
                        X(rt).into()
                    };
                    em.push(ok(enc::str_uimm(src, X(S0), SYS_SP_EL0)));
                }
                return Flow::Next;
            }
            if sr == (3, 3, 4, 2, 1) && l == 0 && !self.irq_lines.is_empty() {
                // MSR DAIF, Xt: as DAIFClr (msr_imm_el1), with no IRQ or FIQ line up an unmask
                // delivers nothing; with one, the dispatcher writes it and delivers.
                em.kill_all();
                let s = em.stub(Stub::Exit(Exit::System, pc, w));
                for &line in &self.irq_lines[..2] {
                    em.mov(S0, line as u64);
                    em.push(ok(enc::ldrb_uimm(W(S1), X(S0), 0)));
                    em.branch(ok(enc::cbnz(W(S1), 0)), s);
                }
                let h = if rt == 31 {
                    em.push(ok(enc::movz(X(S1), 0, 0)));
                    S1
                } else if in_state(rt) {
                    em.ld(S1, x_off(rt));
                    S1
                } else {
                    rt
                };
                em.push(ok(enc::and_imm(X(S1), X(h), 0x3c0)));
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::str_uimm(X(S1), X(S0), SYS_DAIF)));
                return Flow::Next;
            }
            if sr == (3, 0, 1, 0, 0) && l == 0 && !in_state(rt) {
                // MSR SCTLR_EL1, Xt: xnu flips PAC enable bits on process switches without changing
                // any translation-regime bit (M, WXN, E0E, EE = 0x0308_0001). Inline when unchanged.
                let s = em.stub(Stub::Exit(Exit::System, pc, w));
                let src: hayate_asm::Reg = if rt == 31 { XZR.into() } else { X(rt).into() };
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldr_uimm(X(S1), X(S0), SYS_SCTLR)));
                if rt != 31 {
                    em.push(ok(enc::eor_shifted(X(S1), X(S1), X(rt), Shift::Lsl, 0)));
                }
                let reg_bits = crate::sys::regs::SCTLR_REGIME;
                em.push(ok(enc::movz(X(S0), reg_bits as u16, 0)));
                em.push(ok(enc::movk(X(S0), (reg_bits >> 16) as u16, 16)));
                em.push(ok(enc::and_shifted(X(S1), X(S1), X(S0), Shift::Lsl, 0)));
                em.branch(ok(enc::cbnz(X(S1), 0)), s);
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::str_uimm(src, X(S0), SYS_SCTLR)));
                return Flow::Next;
            }
            match f {
                Some((off, byte, _)) if l == 1 => {
                    if rt != 31 {
                        let h = if in_state(rt) { S0 } else { rt };
                        em.ld(S0, OFF_SYSREGS as u32);
                        em.push(ok(if byte { enc::ldrb_uimm(W(h), X(S0), off) } else { enc::ldr_uimm(X(h), X(S0), off) }));
                        if h == S0 {
                            em.st(S0, x_off(rt));
                        }
                    }
                    return Flow::Next;
                }
                Some((off, _, true)) => {
                    let src: hayate_asm::Reg = if rt == 31 {
                        XZR.into()
                    } else if in_state(rt) {
                        em.ld(S1, x_off(rt));
                        X(S1).into()
                    } else {
                        X(rt).into()
                    };
                    em.ld(S0, OFF_SYSREGS as u32);
                    em.push(ok(enc::str_uimm(src, X(S0), off)));
                    return Flow::Next;
                }
                _ => {}
            }
        }
        let field = match sr {
            (3, 3, 13, 0, 2) => Some(OFF_TPIDR_EL0),
            (3, 3, 13, 0, 3) => Some(OFF_TPIDRRO_EL0),
            (3, 0, 13, 0, 4) if self.cfg.system && self.cfg.el == 1 => Some(OFF_TPIDR_EL1),
            _ => None,
        };
        if let Some(off) = field {
            if l == 1 {
                if rt != 31 {
                    let h = if in_state(rt) { S0 } else { rt };
                    em.ld(h, off as u32);
                    if h == S0 {
                        em.st(S0, x_off(rt));
                    }
                }
            } else if !(sr == (3, 3, 13, 0, 3) && self.cfg.el == 0) {
                let h = if rt == 31 {
                    em.push(ok(enc::movz(X(S0), 0, 0)));
                    S0
                } else if in_state(rt) {
                    em.ld(S0, x_off(rt));
                    S0
                } else {
                    rt
                };
                em.st(h, off as u32);
            } else {
                return self.unsupported(em, pc, w);
            }
            return Flow::Next;
        }
        if self.cfg.system && self.inline_counter && l == 1 && matches!(sr, (3, 3, 14, 0, 2) | (3, 3, 14, 0, 6)) {
            return self.counter(em, pc, w, rt);
        }
        let native = matches!(
            sr,
            (3, 3, 4, 2, 0)          // NZCV
            | (3, 3, 4, 4, 0)        // FPCR
            | (3, 3, 4, 4, 1)        // FPSR
            | (3, 3, 0, 0, 7)        // DCZID_EL0
            | (3, 3, 0, 0, 1)        // CTR_EL0
        ) || (!self.cfg.system
            && (matches!(
                sr,
                (3, 3, 14, 0, 0)     // CNTFRQ_EL0
                | (3, 3, 14, 0, 2)   // CNTVCT_EL0
                | (3, 3, 14, 0, 6)   // CNTVCTSS_EL0
            ) || (self.cfg.el == 0 && l == 1 && op0 == 3 && op1 == 0 && crn == 0))); // ID registers (the host kernel emulates)
        if native {
            let mut w2 = w;
            if sr == (3, 3, 14, 0, 1) {
                w2 = (w2 & !(7 << 5)) | (2 << 5); // CNTPCT -> CNTVCT
            }
            if in_state(rt) {
                if l == 0 {
                    em.ld(S0, x_off(rt));
                }
                em.push((w2 & !31) | S0 as u32);
                if l == 1 {
                    em.st(S0, x_off(rt));
                }
            } else {
                em.push(w2);
            }
            return Flow::Next;
        }
        self.unsupported(em, pc, w)
    }

    /// System mode: `MRS Xt, CNTVCT_EL0` (or CNTVCTSS) as the timer device computes it, from the
    /// host's counter. At EL0 only while CNTKCTL_EL1.EL0VCTEN allows it; otherwise the dispatcher
    /// raises the trap.
    fn counter(&mut self, em: &mut Em, pc: u64, w: u32, rt: u8) -> Flow {
        em.kill_all();
        if self.cfg.el == 0 {
            em.ld(S0, OFF_SYSREGS as u32);
            em.push(ok(enc::ldr_uimm(X(S0), X(S0), SYS_CNTKCTL)));
            let s = em.stub(Stub::Exit(Exit::System, pc, w));
            em.branch(ok(enc::tbz(X(S0), 1, 0)), s);
        }
        em.push(0xd53b_e040 | S0 as u32); // mrs x16, cntvct_el0
        em.ld(S1, OFF_CNT_BASE as u32);
        em.push(ok(enc::sub_shifted(X(S0), X(S0), X(S1), Shift::Lsl, 0)));
        em.ld(S1, OFF_CNT_MUL as u32);
        em.push(ok(enc::madd(X(S0), X(S0), X(S1), XZR)));
        em.push(ok(enc::lsr_imm(X(S0), X(S0), 16)));
        em.ld(S1, OFF_CNT_OFF as u32);
        if rt == 31 {
            return Flow::Next;
        }
        if in_state(rt) {
            em.push(ok(enc::sub_shifted(X(S0), X(S0), X(S1), Shift::Lsl, 0)));
            em.st(S0, x_off(rt));
        } else {
            em.push(ok(enc::sub_shifted(X(rt), X(S0), X(S1), Shift::Lsl, 0)));
        }
        Flow::Next
    }

    /// System mode, EL1: `MSR DAIFSet, #imm` and `MSR SPSel, #imm` without leaving translated code
    /// (both are on xnu's every exception path). DAIFSet only masks, so no interrupt becomes
    /// deliverable; SPSel does what `SysRegs::sp_switch` does: bank the SP in use (by PSTATE.SP) and
    /// take the other bank's. DAIFClr and the rest go to the dispatcher.
    fn msr_imm_el1(&mut self, em: &mut Em, pc: u64, w: u32, op1: u32, op2: u32, crm: u32) -> Flow {
        match (op1 & 7) << 3 | (op2 & 7) {
            0o36 => {
                let bits = ((crm & 0xf) as u64) << 6;
                if bits == 0 {
                    return Flow::Next;
                }
                let Ok(orr) = enc::orr_imm(X(S1), X(S1), bits) else {
                    return self.unsupported(em, pc, w);
                };
                em.kill_all();
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldr_uimm(X(S1), X(S0), SYS_DAIF)));
                em.push(orr);
                em.push(ok(enc::str_uimm(X(S1), X(S0), SYS_DAIF)));
                Flow::Next
            }
            0o05 => {
                let sel = crm & 1;
                em.kill_all();
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldrb_uimm(W(S1), X(S0), SYS_SPSEL)));
                em.push(ok(enc::add_shifted(X(S0), X(S0), X(S1), Shift::Lsl, 3)));
                em.add_imm(S1, 31, 0); // mov x17, sp
                em.push(ok(enc::str_uimm(X(S1), X(S0), SYS_SP_EL0))); // the bank in use
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldr_uimm(X(S1), X(S0), SYS_SP_EL0 + 8 * sel)));
                em.add_imm(31, S1, 0); // mov sp, x17
                em.push(ok(enc::movz(X(S1), sel as u16, 0)));
                em.push(ok(enc::strb_uimm(W(S1), X(S0), SYS_SPSEL)));
                em.kill_base(31);
                Flow::Next
            }
            0o04 => {
                // PAN: the other space of this regime (Cpu.seg_pan, prepared by the dispatcher at
                // EL1; 0: not prepared, the dispatcher switches), and PSTATE.PAN in SysRegs. The
                // VM's fault handler finds the space by the segment table in use.
                let set = crm & 1;
                em.kill_all();
                let s = em.stub(Stub::Exit(Exit::System, pc, w));
                em.ld(S0, (OFF_SEG_PAN + 8 * set as usize) as u32);
                em.branch(ok(enc::cbz(X(S0), 0)), s);
                em.push(ok(enc::orr_shifted(X(SEGT), XZR, X(S0), Shift::Lsl, 0))); // mov x27, x16
                em.st(S0, OFF_SEG_TABLE as u32);
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldr_uimm(X(S1), X(S0), SYS_PSTATE_EXTRA)));
                em.push(ok(if set == 1 { enc::orr_imm(X(S1), X(S1), 1 << 22) } else { enc::and_imm(X(S1), X(S1), !(1u64 << 22)) }));
                em.push(ok(enc::str_uimm(X(S1), X(S0), SYS_PSTATE_EXTRA)));
                Flow::Next
            }
            0o37 if !self.irq_lines.is_empty() => {
                // DAIFClr: an unmask may make a pending interrupt deliverable. With no IRQ or FIQ
                // line up (the GIC's mirrors), clear the bits here; with one, the dispatcher does
                // it and delivers. A line that rises just after the check sets exit_request,
                // which the next trace entry sees: the interrupt arrives one trace later.
                let bits = ((crm & 0xf) as u64) << 6;
                if bits == 0 {
                    return Flow::Next;
                }
                let Ok(and) = enc::and_imm(X(S1), X(S1), !bits) else {
                    return self.unsupported(em, pc, w);
                };
                em.kill_all();
                let s = em.stub(Stub::Exit(Exit::System, pc, w));
                em.mov(S0, self.irq_lines[0] as u64);
                em.push(ok(enc::ldrb_uimm(W(S1), X(S0), 0)));
                em.branch(ok(enc::cbnz(W(S1), 0)), s);
                em.mov(S0, self.irq_lines[1] as u64);
                em.push(ok(enc::ldrb_uimm(W(S1), X(S0), 0)));
                em.branch(ok(enc::cbnz(W(S1), 0)), s);
                em.ld(S0, OFF_SYSREGS as u32);
                em.push(ok(enc::ldr_uimm(X(S1), X(S0), SYS_DAIF)));
                em.push(and);
                em.push(ok(enc::str_uimm(X(S1), X(S0), SYS_DAIF)));
                Flow::Next
            }
            _ => self.unsupported(em, pc, w),
        }
    }

    // ---- memory ----

    /// The fastmem sequence for an access whose guest VA is in x17. `host` is the access with its
    /// address operands already rewritten: `[x16, x17]` (register-offset form) unless `base_form`,
    /// in which case the sequence first makes x16 the host address and `host` uses `[x16]`.
    fn access(&mut self, em: &mut Em, pc: u64, va: u8, host: u32, base_form: bool, kind: Access, size: u8, borrow: [u8; 4]) {
        let seq = em.push(ok(enc::ubfx(X(S0), X(va), self.cfg.seg_log2 as u8, self.cfg.index_bits as u8)));
        em.push(ok(enc::ldr_reg(X(S0), X(SEGT), X(S0), MemExtend::Lsl, true)));
        let host = if base_form {
            em.push(ok(enc::add_shifted(X(S0), X(S0), X(va), Shift::Lsl, 0)));
            host
        } else {
            (host & !(31 << 16)) | (va as u32) << 16 // [x16, x<va>]
        };
        let at = em.push(host);
        let live = em.live();
        em.sites.push(SiteRel { access: at, seq, guest_pc: pc, kind, size, addr: Addr::Reg(va), live, borrow });
    }

    /// The slot caching guest base register `b` (a host register or SP), materializing it into the
    /// victim slot if none does: `xS = bias(seg(b)) + b`.
    fn base_slot(&mut self, em: &mut Em, b: u8) -> usize {
        em.tick += 1;
        if let Some(i) = em.slot_of(b) {
            em.slots[i].as_mut().unwrap().used = em.tick;
            return i;
        }
        let i = em.victim();
        let h = S0 + i as u8;
        let (seg, bits) = (self.cfg.seg_log2 as u8, self.cfg.index_bits as u8);
        if b == 31 {
            em.add_imm(h, 31, 0); // mov xS, sp
            em.push(ok(enc::ubfx(X(h), X(h), seg, bits)));
        } else {
            em.push(ok(enc::ubfx(X(h), X(b), seg, bits)));
        }
        em.push(ok(enc::ldr_reg(X(h), X(SEGT), X(h), MemExtend::Lsl, true)));
        if b == 31 {
            em.push(ok(enc::add_ext(X(h), reg(31), X(h), Extend::Uxtx, 0)));
        } else {
            em.push(ok(enc::add_shifted(X(h), X(h), X(b), Shift::Lsl, 0)));
        }
        em.slots[i] = Some(Slot { base: b, drift: 0, used: em.tick });
        i
    }

    /// An access at guest `base + off` through slot `i` (which caches `base`). `form(h, d)` is the
    /// access addressing `[xh, #d]`, `None` if `d` is not encodable: the drift is then folded into
    /// the cache register first.
    fn cached_access(&mut self, em: &mut Em, pc: u64, i: usize, off: i64, form: &dyn Fn(u8, i64) -> Option<u32>, kind: Access, size: u8, borrow: [u8; 4]) {
        let h = S0 + i as u8;
        let slot = em.slots[i].expect("cached base");
        let word = match form(h, slot.drift + off) {
            Some(w) => w,
            None => {
                em.add_imm(h, h, slot.drift);
                em.slots[i].as_mut().unwrap().drift = 0;
                form(h, off).expect("a guest offset is encodable in its own form")
            }
        };
        let drift = em.slots[i].unwrap().drift;
        let at = em.push(word);
        let live = em.live();
        let addr = Addr::Cached { base: slot.base, off: off as i32, drift: drift as i32 };
        em.sites.push(SiteRel { access: at, seq: at, guest_pc: pc, kind, size, addr, live, borrow });
    }

    /// Whether the next few guest instructions address memory through `b` (through a cache slot)
    /// before writing it or branching.
    fn base_soon(&self, em: &Em, b: u8) -> bool {
        for &w in &em.peek {
            if uses_base(w, b) {
                return true;
            }
            if w & 0x1c00_0000 == 0x1400_0000 {
                return false; // branches, exception generation, system
            }
            if w & 0x0a00_0000 == 0x0800_0000 {
                // Another load/store: may load into b.
                if operands::field(w, 0) == b || (w & 0x3a00_0000 == 0x2800_0000 && operands::field(w, 10) == b) {
                    return false;
                }
                continue;
            }
            if w & 0x1f00_0000 == 0x1000_0000 && operands::field(w, 0) == b {
                return false; // ADR/ADRP
            }
            let f = operands::gpr_fields(w);
            if f & operands::RD != 0 && add_sub_imm_self(w, b).is_none() {
                let rd = operands::field(w, 0);
                if rd == b && (b != 31 || f & operands::RD_SP != 0) {
                    return false;
                }
            }
        }
        false
    }

    /// The guest VA base register (31: SP) + imm, in x17 or, for a zero offset from a host-held
    /// register, that register itself. Returns the register.
    fn addr_imm(&mut self, em: &mut Em, rn: u8, imm: i64) -> u8 {
        let base = if in_state(rn) {
            em.ld(S1, x_off(rn));
            S1
        } else {
            rn
        };
        if imm == 0 && base != 31 {
            return base;
        }
        em.add_imm(S1, base, imm);
        S1
    }

    /// Base register writeback: `xn = va` (pre-index) or `xn += imm` (post-index; `va` holds the
    /// old xn).
    fn writeback(&mut self, em: &mut Em, rn: u8, va: u8, post: Option<i64>) {
        match post {
            None => {
                if in_state(rn) {
                    em.st(va, x_off(rn));
                } else if va != rn {
                    em.add_imm(rn, va, 0);
                }
            }
            Some(imm) => {
                if in_state(rn) {
                    em.add_imm(S1, va, imm);
                    em.st(S1, x_off(rn));
                } else {
                    em.add_imm(rn, rn, imm);
                }
            }
        }
    }

    /// A single-register load or store with an immediate offset (unsigned, unscaled, pre- or
    /// post-indexed) from a host-held base or SP, through the base's cache register; or, for a
    /// zero offset from a base not used again soon, the plain sequence on one scratch register.
    fn single_cached(&mut self, em: &mut Em, pc: u64, w: u32, size: u32, opc: u32, v: u32, scale: u32, store: bool) {
        let rn = ((w >> 5) & 31) as u8;
        let rt = (w & 31) as u8;
        let uimm = w & 0x3b00_0000 == 0x3900_0000;
        let (off, wb) = if uimm {
            ((((w >> 10) & 0xfff) as i64) << scale, None)
        } else {
            let simm = sext(((w >> 12) & 0x1ff) as u64, 9);
            match (w >> 10) & 3 {
                1 => (0, Some(simm)),
                3 => (simm, Some(simm)),
                _ => (simm, None),
            }
        };
        let kind = if store { Access::Write } else { Access::Read };
        let gpr_in_state = v == 0 && in_state(rt);
        let fixed = (size << 30) | (v << 26) | (opc << 22);
        if em.slot_of(rn).is_none() && rn != 31 && off == 0 && wb.is_none() && !gpr_in_state && !self.base_soon(em, rn) {
            // ubfx xS, xn; ldr xS, [x27, xS, lsl #3]; op rt, [xS, xn]
            let i = em.victim();
            em.slots[i] = None;
            let h = S0 + i as u8;
            let seq = em.push(ok(enc::ubfx(X(h), X(rn), self.cfg.seg_log2 as u8, self.cfg.index_bits as u8)));
            em.push(ok(enc::ldr_reg(X(h), X(SEGT), X(h), MemExtend::Lsl, true)));
            let at = em.push(fixed | 0x3820_6800 | (rn as u32) << 16 | (h as u32) << 5 | rt as u32);
            let live = em.live();
            em.sites.push(SiteRel { access: at, seq, guest_pc: pc, kind, size: 1 << scale, addr: Addr::Reg(rn), live, borrow: fault::NO_BORROW });
        } else {
            let i = self.base_slot(em, rn);
            let mut borrowed = None;
            let mut load_to = None;
            let t = if !gpr_in_state {
                rt
            } else if store {
                let mut avoid_buf = [rn, 0];
                let navoid = if let Some(o) = em.slots[1 - i] {
                    avoid_buf[1] = o.base;
                    2
                } else {
                    1
                };
                let b = self.borrow(em, &[rt], &avoid_buf[..navoid]);
                let h = b.host(rt);
                borrowed = Some(b);
                h
            } else {
                // Load into the other cache register, then into Cpu.
                em.slots[1 - i] = None;
                let o = S0 + (1 - i) as u8;
                load_to = Some(o);
                o
            };
            let fixed = fixed | t as u32;
            let sc = 1i64 << scale;
            let form = move |h: u8, d: i64| -> Option<u32> {
                let x = fixed | (h as u32) << 5;
                if d >= 0 && d % sc == 0 && d / sc < 4096 {
                    Some(x | 0x3900_0000 | ((d / sc) as u32) << 10)
                } else if (-256..256).contains(&d) {
                    Some(x | 0x3800_0000 | ((d as u32) & 0x1ff) << 12)
                } else {
                    None
                }
            };
            let saved = borrowed.as_ref().map(|b| b.saved).unwrap_or(fault::NO_BORROW);
            self.cached_access(em, pc, i, off, &form, kind, 1 << scale, saved);
            if let Some(b) = borrowed {
                self.unborrow(em, &b, &[]);
            }
            if let Some(o) = load_to {
                em.st(o, x_off(rt));
            }
        }
        if !store && v == 0 && rt != 31 {
            em.kill_base(rt);
        }
        if let Some(d) = wb {
            em.add_imm(rn, rn, d);
            em.moved(rn, d);
        }
    }

    /// Lower a load or store; false if the encoding is not handled.
    fn mem(&mut self, em: &mut Em, pc: u64, w: u32) -> bool {
        let rn = ((w >> 5) & 31) as u8;
        let rt = (w & 31) as u8;
        let size = w >> 30;
        let v = (w >> 26) & 1;

        // Single register: unsigned imm, imm9 forms, register offset.
        let uimm = w & 0x3b00_0000 == 0x3900_0000;
        let imm9 = w & 0x3b20_0000 == 0x3800_0000;
        let regoff = w & 0x3b20_0c00 == 0x3820_0800;
        let literal = w & 0x3b00_0000 == 0x1800_0000;
        if uimm || imm9 || regoff || literal {
            let (size, opc, v) = if literal {
                let opc = w >> 30;
                match (v, opc) {
                    (0, 0) => (2, 1, 0),
                    (0, 1) => (3, 1, 0),
                    (0, 2) => (2, 2, 0),
                    (0, 3) => return true, // PRFM literal
                    (1, 0) => (2, 1, 1),
                    (1, 1) => (3, 1, 1),
                    (1, 2) => (0, 3, 1),
                    _ => return false,
                }
            } else {
                (size, (w >> 22) & 3, v)
            };
            if v == 0 && size == 3 && opc == 2 {
                return true; // PRFM / PRFUM: a hint, dropped
            }
            if v == 0 && ((size == 3 && opc == 3) || (size == 2 && opc == 3)) {
                return false;
            }
            let scale = if v == 1 && opc & 2 != 0 { 4 } else { size };
            let store = opc == 0 || (v == 1 && opc == 2);
            if self.cfg.cache_bases && !literal && !regoff && !in_state(rn) {
                self.single_cached(em, pc, w, size, opc, v, scale, store);
                return true;
            }
            em.kill_all();
            let mut post = None;
            let mut pre = false;
            let mut va = S1;
            if literal {
                let a = pc.wrapping_add((sext(((w >> 5) & 0x7ffff) as u64, 19) * 4) as u64);
                em.mov(S1, a);
            } else if uimm {
                va = self.addr_imm(em, rn, (((w >> 10) & 0xfff) << scale) as i64);
            } else if imm9 {
                let simm = sext(((w >> 12) & 0x1ff) as u64, 9);
                match (w >> 10) & 3 {
                    1 => {
                        va = self.addr_imm(em, rn, 0);
                        post = Some(simm);
                    }
                    3 => {
                        va = self.addr_imm(em, rn, simm);
                        pre = true;
                    }
                    _ => va = self.addr_imm(em, rn, simm), // unscaled, unprivileged
                }
            } else {
                // Register offset.
                let rm = ((w >> 16) & 31) as u8;
                let option = (w >> 13) & 7;
                let amount = if (w >> 12) & 1 == 1 { scale as u8 } else { 0 };
                let ext = match option {
                    2 => Extend::Uxtw,
                    3 => Extend::Uxtx,
                    6 => Extend::Sxtw,
                    7 => Extend::Sxtx,
                    _ => return false,
                };
                let base = if in_state(rn) {
                    em.ld(S1, x_off(rn));
                    S1
                } else {
                    rn
                };
                let m = if in_state(rm) {
                    em.ld(S0, x_off(rm));
                    S0
                } else {
                    rm
                };
                let rn_reg: hayate_asm::Reg = if base == 31 { SP.into() } else { X(base).into() };
                let rm_reg: hayate_asm::Reg = match (option & 1 == 1, m) {
                    (true, 31) => XZR.into(),
                    (true, m) => X(m).into(),
                    (false, 31) => hayate_asm::WZR.into(),
                    (false, m) => W(m).into(),
                };
                em.push(ok(enc::add_ext(X(S1), rn_reg, rm_reg, ext, amount)));
            }
            let host = |rt: u8| (size << 30) | (v << 26) | (opc << 22) | 0x3831_6a00 | rt as u32;
            let kind = if store { Access::Write } else { Access::Read };
            if v == 0 && in_state(rt) {
                if store {
                    let b = self.borrow(em, &[rt], &[rn]);
                    let h = b.host(rt);
                    self.access(em, pc, va, host(h), false, kind, 1 << size, b.saved);
                    self.unborrow(em, &b, &[]);
                } else {
                    self.access(em, pc, va, host(S0), false, kind, 1 << size, fault::NO_BORROW);
                    em.st(S0, x_off(rt));
                }
            } else {
                self.access(em, pc, va, host(rt), false, kind, 1 << scale, fault::NO_BORROW);
            }
            if pre {
                self.writeback(em, rn, va, None);
            } else if post.is_some() {
                self.writeback(em, rn, va, post);
            }
            return true;
        }

        // Pair.
        if w & 0x3a00_0000 == 0x2800_0000 {
            let opc = w >> 30;
            let l = (w >> 22) & 1;
            let mode = (w >> 23) & 3;
            let rt2 = ((w >> 10) & 31) as u8;
            if v == 0 && opc == 1 && l == 0 {
                return false; // STGP
            }
            if opc == 3 {
                return false;
            }
            let scale = if v == 0 { 2 + (opc >> 1) } else { 2 + opc };
            let imm = sext(((w >> 15) & 0x7f) as u64, 7) << scale;
            let post = mode == 1;
            let gprs_buf = [rt, rt2];
            let gprs: &[u8] = if v == 0 { &gprs_buf } else { &[] };
            if self.cfg.cache_bases && !in_state(rn) {
                let kind = if l == 1 { Access::Read } else { Access::Write };
                let i = self.base_slot(em, rn);
                let mut avoid_buf = [rn, 0];
                let navoid = if let Some(o) = em.slots[1 - i] {
                    avoid_buf[1] = o.base;
                    2
                } else {
                    1
                };
                let b = self.borrow(em, gprs, &avoid_buf[..navoid]);
                let (t1, t2) = if v == 0 { (b.host(rt), b.host(rt2)) } else { (rt, rt2) };
                let fixed = (w & 0xc440_0000) | 0x2900_0000 | (t2 as u32) << 10 | t1 as u32;
                let sc = 1i64 << scale;
                let form = move |h: u8, d: i64| -> Option<u32> {
                    if d % sc == 0 && (-64..64).contains(&(d / sc)) {
                        Some(fixed | (((d / sc) as u32) & 0x7f) << 15 | (h as u32) << 5)
                    } else {
                        None
                    }
                };
                self.cached_access(em, pc, i, if post { 0 } else { imm }, &form, kind, 2 << scale, b.saved);
                self.unborrow(em, &b, if l == 1 { gprs } else { &[] });
                if l == 1 {
                    for r in gprs.iter().copied().filter(|&r| r != 31) {
                        em.kill_base(r);
                    }
                }
                if matches!(mode, 1 | 3) {
                    em.add_imm(rn, rn, imm);
                    em.moved(rn, imm);
                }
                return true;
            }
            em.kill_all();
            let va = if post { self.addr_imm(em, rn, 0) } else { self.addr_imm(em, rn, imm) };
            let b = self.borrow(em, gprs, &[rn]);
            let (t1, t2) = if v == 0 { (b.host(rt), b.host(rt2)) } else { (rt, rt2) };
            let host = (w & 0xc440_0000) | 0x2900_0000 | (t2 as u32) << 10 | (S0 as u32) << 5 | t1 as u32;
            let kind = if l == 1 { Access::Read } else { Access::Write };
            self.access(em, pc, va, host, true, kind, 2 << scale, b.saved);
            self.unborrow(em, &b, if l == 1 { gprs } else { &[] });
            match mode {
                1 => self.writeback(em, rn, va, Some(imm)),
                3 => self.writeback(em, rn, va, None),
                _ => {}
            }
            return true;
        }

        // Base-register-only forms: exclusives/ordered/CAS, LSE atomics, LDAPUR/STLUR, LDRAA, SIMD structures.
        let excl = w & 0x3f00_0000 == 0x0800_0000;
        let atomic = w & 0x3b20_0c00 == 0x3820_0000 && v == 0;
        let rcpc = w & 0x3f20_0c00 == 0x1900_0000;
        let ldra = w & 0xff20_0400 == 0xf820_0400;
        let structs = w & 0xbf00_0000 == 0x0c00_0000 && (w >> 23) & 2 == 0 || w & 0xbf00_0000 == 0x0d00_0000;
        if excl || atomic || rcpc || ldra || structs {
            em.kill_all();
        }
        if excl || atomic || rcpc {
            let rs = ((w >> 16) & 31) as u8;
            let rt2 = ((w >> 10) & 31) as u8;
            let mut imm = 0;
            let mut regs_buf = [rt, 0, 0];
            let mut nregs = 1usize;
            let kind;
            let sz;
            if excl {
                let o2 = (w >> 23) & 1;
                let l = (w >> 22) & 1;
                let o1 = (w >> 21) & 1;
                let casp = o1 == 1 && o2 == 0 && size < 2;
                if casp && (in_state(rs) || in_state(rs + 1) || in_state(rt) || in_state(rt + 1)) {
                    return false;
                }
                regs_buf[nregs] = rs;
                nregs += 1;
                if o1 == 1 && o2 == 0 && !casp {
                    regs_buf[nregs] = rt2; // LDXP/STXP
                    nregs += 1;
                }
                kind = if l == 0 || (o1 == 1 && (o2 == 1 || casp)) { Access::Write } else { Access::Read };
                sz = 1 << size;
            } else if atomic {
                regs_buf[nregs] = rs;
                nregs += 1;
                let ldapr = (w >> 15) & 1 == 1 && (w >> 12) & 7 == 4;
                kind = if ldapr { Access::Read } else { Access::Write };
                sz = 1 << size;
            } else {
                imm = sext(((w >> 12) & 0x1ff) as u64, 9);
                kind = if (w >> 22) & 3 == 0 { Access::Write } else { Access::Read };
                sz = 1 << size;
            }
            let regs = &regs_buf[..nregs];
            let va = self.addr_imm(em, rn, imm);
            let b = self.borrow(em, regs, &[rn]);
            let mut host = (w & !(31 << 5)) | (S0 as u32) << 5;
            if rcpc {
                host &= !(0x1ff << 12);
            }
            host = (host & !31) | b.host(rt) as u32;
            if excl || atomic {
                host = (host & !(31 << 16)) | (b.host(rs) as u32) << 16;
            }
            if excl && nregs == 3 {
                host = (host & !(31 << 10)) | (b.host(rt2) as u32) << 10;
            }
            self.access(em, pc, va, host, true, kind, sz, b.saved);
            self.unborrow(em, &b, regs);
            return true;
        }
        if ldra {
            let key_b = (w >> 23) & 1 == 1;
            let off = sext((((w >> 22) & 1) << 9 | (w >> 12) & 0x1ff) as u64, 10) << 3;
            let base = self.addr_imm(em, rn, 0);
            if base != S1 {
                em.add_imm(S1, base, 0);
            }
            if self.cfg.system {
                // The guest's keys are not the host's: strip the data pointer's PAC (bits 54..48
                // from bit 55) instead of authenticating it (see `strip`).
                em.kill_all();
                em.push(0x9340_0000 | 55 << 16 | 55 << 10 | (S1 as u32) << 5 | S0 as u32); // sbfx x16, x17, #55, #1
                em.push(0xb340_0000 | 16 << 16 | 6 << 10 | (S0 as u32) << 5 | S1 as u32); // bfi x17, x16, #48, #7
            } else {
                em.push(if key_b { 0xdac1_3fe0 } else { 0xdac1_3be0 } | S1 as u32); // AUTDZA/AUTDZB x17
            }
            if off != 0 {
                em.add_imm(S1, S1, off);
            }
            let h = if in_state(rt) { S0 } else { rt };
            self.access(em, pc, S1, 0xf871_6a00 | h as u32, false, Access::Read, 8, fault::NO_BORROW);
            if h == S0 {
                em.st(S0, x_off(rt));
            }
            if (w >> 11) & 1 == 1 {
                self.writeback(em, rn, S1, None);
            }
            return true;
        }
        if structs {
            let post = (w >> 23) & 1 == 1;
            let rm = ((w >> 16) & 31) as u8;
            let l = (w >> 22) & 1;
            let q = (w >> 30) & 1;
            let single = (w >> 24) & 1 == 1;
            let bytes: i64 = if !single {
                let regs = match (w >> 12) & 0xf {
                    0 | 2 => 4,
                    4 | 6 => 3,
                    7 => 1,
                    8 | 10 => 2,
                    _ => return false,
                };
                regs * if q == 1 { 16 } else { 8 }
            } else {
                let opcode = (w >> 13) & 7;
                let r = (w >> 21) & 1;
                let selem = (((opcode & 1) << 1) | r) + 1;
                let s = (w >> 10) & 3;
                let scale = match opcode >> 1 {
                    0 => 0,
                    1 => 1,
                    2 => if s & 1 == 1 { 3 } else { 2 },
                    _ => s,
                };
                (selem as i64) << scale
            };
            let va = self.addr_imm(em, rn, 0);
            let host = (w & !(1 << 23) & !(31 << 16) & !(31 << 5)) | (S0 as u32) << 5;
            let kind = if l == 1 { Access::Read } else { Access::Write };
            self.access(em, pc, va, host, true, kind, bytes.min(255) as u8, fault::NO_BORROW);
            if post {
                if rm == 31 {
                    self.writeback(em, rn, va, Some(bytes));
                } else {
                    // xn = old xn (va) + xm
                    let m = if in_state(rm) {
                        em.ld(S0, x_off(rm));
                        S0
                    } else {
                        rm
                    };
                    em.push(ok(enc::add_shifted(X(S1), X(va), X(m), Shift::Lsl, 0)));
                    self.writeback(em, rn, S1, None);
                }
            }
            return true;
        }
        false
    }
}

enum Flow {
    Next,
    Unroll,
    Jump(u64),
    End,
}

/// A context's trace map, sized for a process's first burst of translation (growing one from
/// empty rehashed it a dozen times: a tenth of translation's time).
fn new_trace_map() -> HashMap<u64, Trace> {
    HashMap::with_capacity_and_hasher(2048, Default::default())
}

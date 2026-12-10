//! The dispatcher: find or make the translation for `Cpu.pc`, chain the branch that missed, enter
//! translated code, and return when it leaves for a reason other than a lookup.

use crate::state::{Cpu, Exit, L2Entry, L2_BITS, LUT_BITS};
use crate::translate::{Error, Fetch, Translator};

/// A vCPU.
pub struct Vcpu {
    pub cpu: Box<Cpu>,
    /// Dispatcher round trips (lookups that left translated code).
    pub lookups: u64,
    /// Of those, from a direct-branch stub not chained yet (the rest: indirect-branch table misses).
    pub link_lookups: u64,
    /// The guest VA each LUT entry was filled for by the dispatcher (system mode: which half it
    /// belongs to). EL0's half holds only low VAs, and is reset whole; EL1's holds low VAs only
    /// from the dispatcher (the second-level probe fills only high ones there), noted in
    /// `low_in_el1`.
    lut_va: Box<[u64]>,
    low_in_el1: bool,
    /// The translation contexts (low, high) each EL's half of the table was filled in.
    lut_ctx: [[u64; 2]; 2],
    /// The second-level table `Cpu.l2` points to.
    l2: Box<[L2Entry]>,
}

impl Vcpu {
    pub fn new(tr: &Translator) -> Self {
        let mut v = Vcpu { cpu: unsafe { Box::new_zeroed().assume_init() }, lookups: 0, link_lookups: 0, lut_va: vec![0; 2 << LUT_BITS].into_boxed_slice(), low_in_el1: false, lut_ctx: [[u64::MAX; 2]; 2], l2: vec![L2Entry::EMPTY; 1 << L2_BITS].into_boxed_slice() };
        v.cpu.l2 = v.l2.as_mut_ptr() as u64;
        v.cpu.last_ic_page = u64::MAX;
        v.reset_lut(tr);
        v
    }

    pub fn reset_lut(&mut self, tr: &Translator) {
        let miss = tr.miss_entry() as u64;
        self.cpu.lut.iter_mut().for_each(|e| *e = miss);
        self.low_in_el1 = false;
        self.cpu.link = 0;
        self.clear_l2();
    }

    /// Reset only the first-level indirect-branch table (both EL halves): dropped contexts carry
    /// fresh L2 generation tags (`Translator::l2_context`), so L2 entries of surviving contexts
    /// (notably the kernel and other processes) remain valid without wiping 1 MB.
    pub fn reset_lut_l1(&mut self, tr: &Translator) {
        let miss = tr.miss_entry() as u64;
        self.cpu.lut.iter_mut().for_each(|e| *e = miss);
        self.low_in_el1 = false;
        self.cpu.link = 0;
        self.cpu.ctx = tr.l2_context();
    }

    /// Forget the second-level table: translations went away (full code-cache flush).
    fn clear_l2(&mut self) {
        self.l2.fill(L2Entry::EMPTY);
    }

    /// Only the entries filled for low-half (TTBR0) VAs back to the miss exit: a switch of the
    /// user context keeps the kernel's. L2 stays intact (dropped contexts get fresh L2 tags).
    pub fn reset_lut_low(&mut self, tr: &Translator) {
        self.reset_low_in(tr, 0);
        self.reset_low_in(tr, 1);
        self.cpu.link = 0;
        self.cpu.ctx = tr.l2_context();
    }

    /// The low-VA entries of EL `half`'s half of the table back to the miss exit.
    fn reset_low_in(&mut self, tr: &Translator, half: usize) {
        let miss = tr.miss_entry() as u64;
        let n = 1usize << LUT_BITS;
        if half == 0 {
            self.cpu.lut[..n].fill(miss);
        } else if self.low_in_el1 {
            for (e, va) in self.cpu.lut[n..].iter_mut().zip(self.lut_va[n..].iter()) {
                if (va >> 55) & 1 == 0 {
                    *e = miss;
                }
            }
            self.low_in_el1 = false;
        }
    }

    /// The vCPU now runs at `el` in the translator's current L2 contexts `[lo, hi]`: that EL's
    /// half of the table keeps what was filled in the same contexts (all of it, or the kernel's
    /// entries when only the user context changed), the rest goes back to the miss exit. The other
    /// EL's half is left as it is.
    pub fn select_lut(&mut self, tr: &Translator, el: u8) {
        let [lo, hi] = tr.l2_context();
        let half = (el != 0) as usize;
        let [old_lo, old_hi] = self.lut_ctx[half];
        if old_hi != hi {
            let n = 1usize << LUT_BITS;
            let miss = tr.miss_entry() as u64;
            self.cpu.lut[half * n..(half + 1) * n].fill(miss);
            if half == 1 {
                self.low_in_el1 = false;
            }
            self.lut_ctx[half] = [lo, hi];
        } else if old_lo != lo {
            self.reset_low_in(tr, half);
            self.lut_ctx[half] = [lo, hi];
        }
        self.cpu.link = 0;
        self.cpu.ctx = [lo, hi];
    }
}

static BREAK_HITS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// `HAYATE_BREAK=pc:hits[,pc:hits...]` (hex pc, decimal hits; with HAYATE_BLOCKTRACE): print the
/// registers when the trace at `pc` is entered for hits-2 ..= hits+2.
fn break_at() -> &'static [(u64, u64)] {
    static R: std::sync::OnceLock<Vec<(u64, u64)>> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        let v: Vec<(u64, u64)> = std::env::var("HAYATE_BREAK").unwrap_or_default().split(',').filter_map(|e| {
            let (a, b) = e.split_once(':')?;
            Some((u64::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, b.parse().ok()?))
        }).collect();
        *BREAK_HITS.lock().unwrap() = vec![0; v.len()];
        v
    })
}

/// `HAYATE_BLOCKTRACE=lo-hi` (hex guest VAs), read once.
fn block_trace() -> Option<(u64, u64)> {
    static R: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
    *R.get_or_init(|| {
        let s = std::env::var("HAYATE_BLOCKTRACE").ok()?;
        let (a, b) = s.split_once('-')?;
        Some((u64::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, u64::from_str_radix(b.trim_start_matches("0x"), 16).ok()?))
    })
}

pub fn exit_of(r: u32) -> Exit {
    match r {
        0 => Exit::Lookup,
        1 => Exit::Requested,
        2 => Exit::Exception,
        3 => Exit::Abort,
        _ => Exit::System,
    }
}

/// Run translated code until it leaves for something the caller handles.
///
/// # Safety
/// The fault handler must be installed and this thread must have an alternate signal stack: guest
/// code runs with the guest's SP in the host SP.
#[cfg(target_arch = "aarch64")]
pub unsafe fn run(tr: &mut Translator, v: &mut Vcpu, fetch: &mut dyn Fetch) -> Result<Exit, Error> {
    let mask = (1u64 << LUT_BITS) - 1;
    crate::fault::CURRENT.with(|c| c.set(&mut *v.cpu as *mut Cpu));
    v.cpu.ctx = tr.l2_context();
    loop {
        let pc = v.cpu.pc;
        let t = match tr.lookup(pc) {
            Some(t) => t,
            None => {
                v.cpu.last_ic_page = u64::MAX;
                match tr.translate(pc, fetch) {
                    Ok(t) => t,
                    Err(Error::Full) => {
                        tr.stats.full_flushes += 1;
                        tr.flush();
                        v.reset_lut(tr);
                        continue;
                    }
                    Err(e) => {
                        v.cpu.link = 0;
                        return Err(e);
                    }
                }
            }
        };
        if let Some((lo, hi)) = block_trace() {
            // Debug (HAYATE_BLOCKTRACE=lo-hi, hex): no chaining, no indirect-branch table, so
            // every trace entry comes back here; print the ones in [lo, hi).
            v.cpu.link = 0;
            if pc >= lo && pc < hi {
                eprintln!("block {pc:x}");
            }
            for (k, &(bp, n)) in break_at().iter().enumerate() {
                if pc == bp {
                    let hit = {
                        let mut h = BREAK_HITS.lock().unwrap();
                        h[k] += 1;
                        h[k]
                    };
                    if hit + 2 >= n && hit <= n + 2 {
                        eprintln!("break {pc:x} hit {hit}: sp {:x} nzcv {:x} el {}", v.cpu.sp, v.cpu.nzcv, v.cpu.el);
                        for (i, r) in v.cpu.x.chunks(4).enumerate() {
                            eprintln!("  x{:<2} {}", i * 4, r.iter().map(|r| format!("{r:016x}")).collect::<Vec<_>>().join(" "));
                        }
                    }
                }
            }
        } else {
            if v.cpu.link != 0 {
                tr.chain(v.cpu.link, &t);
                v.cpu.link = 0;
            }
            let i = ((pc >> 2) & mask) as usize | ((v.cpu.el != 0) as usize) << LUT_BITS;
            v.cpu.lut[i] = t.indirect as u64;
            v.lut_va[i] = pc;
            v.low_in_el1 |= v.cpu.el != 0 && (pc >> 55) & 1 == 0;
            let ctx = v.cpu.ctx[((pc >> 55) & 1) as usize];
            let l2_idx = (((pc ^ (pc >> L2_BITS)) >> 2) & ((1 << L2_BITS) - 1)) as usize;
            v.l2[l2_idx] = L2Entry { va: pc, ctx, host: t.indirect as u64, _pad: 0 };
        }
        let r = exit_of(crate::enter::enter(&mut v.cpu, t.main));
        if r != Exit::Lookup {
            return Ok(r);
        }
        v.lookups += 1;
        v.link_lookups += (v.cpu.link != 0) as u64;
    }
}

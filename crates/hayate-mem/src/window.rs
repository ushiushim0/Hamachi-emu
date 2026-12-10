//! Guest VAs through host-MMU windows (docs/DESIGN.md, "1.").
//!
//! An address space (a guest ASID's TTBR0 half, or the kernel's TTBR1 half) has a **segment table**:
//! entry `i` is a *bias* such that `bias + va` is the host address of guest VA `va` for VAs of the
//! segment the entry holds. Translated code does, for a guest access at VA `va`:
//!
//! ```text
//! ubfx x16, va, #SEG_LOG2, #INDEX_BITS   // the entry
//! ldr  x16, [table, x16, lsl #3]         // its bias
//! ldr  xt,  [x16, va]                    // the access itself
//! ```
//!
//! The bias is `window_base - (segment << SEG_LOG2)` with the **whole** segment number, so a VA of
//! another segment that shares the entry lands `k << (SEG_LOG2 + INDEX_BITS)` bytes away, outside
//! every window, and faults rather than reading the wrong page. An entry with no window holds the
//! guard bias, whose addresses lie in a reservation that is never mapped. Pages inside a window
//! start inaccessible; the first access faults and [`Windows::fill`] maps the guest RAM page (one
//! memfd) there with the permissions the guest's tables give.
//!
//! The fault handler learns the guest VA from the access site (the translator records which host
//! register holds it), not from the host address, so faults from collisions and guards resolve the
//! same way: find or assign the segment's window, map the page, retry.
//!
//! **Slack.** Every window (and the guard) has [`SLACK`] bytes of never-mapped reservation on each
//! side. Translated code may keep `bias + base` for a guest base register and address
//! `[that, #offset]` natively while the base drifts by at most a bounded amount: an access just past
//! its segment then lands in the slack, faults, and [`Windows::fill_via`] maps the page there (an
//! alias of the same RAM page), relative to the base's window.
//!
//! **Shared kernel half.** The TTBR1 half maps the same way in every space of one regime (view,
//! TTBR1, TCR), so a space may name a [`Space::hi_owner`]: its high-half segments are then held by
//! that owner, not by the space, and every space of the regime points at the same windows (the
//! kernel's pages fault in once, not once per process). A window records the spaces whose tables
//! point at it ([`Windows`]' users), so evicting it resets all of them.

use crate::fxhash::FxHashMap as HashMap;
use crate::walk::{Access, Mapping};

pub type SpaceId = u32;

/// One address space's segment table.
pub struct Space {
    pub id: SpaceId,
    /// The owner of this space's high-half (VA bit 55 set) segments, shared with every space of
    /// the same kernel regime; 0: the space holds them itself.
    pub hi_owner: u64,
    /// The shared owner's key carries the ASID that tags non-global high-half pages (TCR.A1), so
    /// those may be shared too.
    pub hi_shares_asid: bool,
    /// `1 << index_bits` biases; translated code holds a pointer to it.
    pub table: Box<[u64]>,
    index_bits: u32,
    /// Windows this space's table has pointed at (some may since have gone to others: checked
    /// against the window's users), so dropping the space does not scan every window and entry.
    used: Vec<u32>,
    /// Monotonic recency stamp updated by the VM whenever this space becomes active, so VMA GC
    /// evicts dead/inactive processes' windows first instead of thrashing the running process.
    pub last_used: u64,
}

impl Space {
    pub fn table_ptr(&self) -> *const u64 {
        self.table.as_ptr()
    }
    pub fn index(&self, va: u64, seg_log2: u32) -> usize {
        ((va >> seg_log2) & ((1u64 << self.index_bits) - 1)) as usize
    }
}

/// What a window holds: `owner` is a space's id, or a shared high-half owner (`Space::hi_owner`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Holder {
    owner: u64,
    segment: u64,
}

/// Owners of shared high halves are numbered from here (space ids stay below).
pub const SHARED_OWNER_BASE: u64 = 1 << 32;

#[derive(Debug)]
pub enum FillError {
    /// The guest's tables refuse this access: the guest takes the abort.
    Guest,
    /// The page is not guest RAM (device memory): the site goes to the slow path for good.
    NotRam,
    /// A host mmap failed.
    Host(i32),
    /// The VA is too far from the cached base it was reached through (translator bug or guard).
    Far,
    /// No window to give right now: every free one may still be in use by another vCPU
    /// ([`Grace`]); the dispatcher performs this access instead.
    Busy,
}

/// Several vCPUs share the windows, and translated code keeps window addresses in registers
/// (cached bases) for the length of a trace. A window emptied while another vCPU may still hold a
/// cached base into it (it then faults: it is inaccessible) must not hold another segment's pages
/// until that vCPU has left translated code once: emptied windows wait in quarantine until
/// `passed` says so.
pub trait Grace: Send + Sync {
    /// Where every vCPU is now (a stamp to compare with later).
    fn stamp(&self) -> [u64; 8];
    /// Whether every other vCPU has been out of translated code since `stamp`.
    fn passed(&self, stamp: &[u64; 8]) -> bool;
    /// Make the other vCPUs leave translated code soon (no window was free).
    fn hurry(&self);
}

/// Never-mapped bytes on each side of a window: translated code keeps cached bases within
/// `SLACK / 2` of where they were cached and offsets below `SLACK / 2`.
pub const SLACK: usize = 4 << 20;

/// The windows: `count` reservations of `1 << seg_log2` bytes each, and one guard reservation.
pub struct Windows {
    pub seg_log2: u32,
    pub index_bits: u32,
    base: usize,
    count: usize,
    guard: usize,
    holders: Vec<Option<Holder>>,
    /// Which window holds a (space, segment), and the windows nobody holds.
    held: HashMap<Holder, usize>,
    free: Vec<usize>,
    /// Several vCPUs: emptied windows wait here until no vCPU can hold a cached base into them.
    pub grace: Option<&'static dyn Grace>,
    quarantine: std::collections::VecDeque<(usize, [u64; 8])>,
    /// Accesses left to the dispatcher because every free window was still in quarantine.
    pub busy: u64,
    /// Windows emptied to make room for another segment.
    pub evictions: u64,
    /// Use stamps, for evicting the least recently assigned window.
    stamps: Vec<u64>,
    clock: u64,
    /// The guest page size the guest's tables use (log2), at most a window.
    pub guest_page_log2: u32,
    ram_fd: i32,
    /// Guest physical ranges backed by `ram_fd`: (pa, len, offset in the file).
    regions: Vec<(u64, u64, u64)>,
    /// Pages of a neighbouring segment mapped in a window's slack: (guest VA page, host address).
    aliases: Vec<Vec<(u64, usize)>>,
    /// The spaces whose tables point at each window (one for a private window, any number for a
    /// shared one).
    users: Vec<Vec<SpaceId>>,
    /// High-half pages a shared window refused because the guest marked them non-global (they
    /// differ per ASID): those accesses take the slow path.
    pub shared_refused: u64,
    /// Which pages of each window are mapped (one bit per guest page), how many pages are
    /// mapped in all (aliases included), and an upper bound on how many host VMAs those mappings
    /// take (`win_vmas` / `mapped_vmas`). A coalesced or block `mmap` maps many contiguous guest
    /// pages in one VMA; the kernel limits VMAs (~65k per process), not mapped pages.
    mapped: Vec<Vec<u64>>,
    pub mapped_pages: usize,
    win_vmas: Vec<usize>,
    pub mapped_vmas: usize,
    /// Windows emptied to keep the mapping count under the kernel's limit.
    pub gc_evictions: u64,
    /// The current limits (`MAPPED_HIGH`/`MAPPED_LOW` at first, lowered when the kernel refuses a
    /// mapping anyway: the rest of the process, the GPU's mappings above all, shares the limit).
    high: usize,
    low: usize,
    /// Mappings the kernel refused (ENOMEM), each answered by emptying windows and retrying.
    pub enomem: u64,
    /// The last process-wide VMA count from the watcher this has seen, and (that count, the
    /// windows' `mapped_vmas` then).
    measure_gen: u64,
    measure_total: usize,
    maps_since: usize,
    /// Mappings since the count that went with their windows (each took all its VMAs along).
    cleared_since: usize,
    /// `mmap`s into each window since it was last emptied.
    win_maps: Vec<usize>,
    /// How much older than the most recently used space (in `Space::last_used` units) a space
    /// may be and still count as active for [`Windows::shrink`].
    pub cold_after: u64,
}

/// Window VMAs past which [`Windows::make_room`] evicts at first, and the count it evicts down to
/// after the kernel has refused a mapping. `mapped_vmas` counts the mappings and the gaps of
/// inaccessible reservation they split off (an isolated page costs two VMAs), so it tracks the
/// windows' real share of Linux's `vm.max_map_count` (65530 on the Fold7, measured).
const MAPPED_HIGH: usize = 52_000;
const MAPPED_LOW: usize = 40_000;

/// Host VMAs the rest of the process holds over guest RAM outside the windows: the GPU's
/// contiguous views of scattered guest pages (hayate-pvg's `Mapping`, one VMA per run of pages; a
/// 1920x1080 RGBA16Float surface of scattered pages is ~1000). They share the kernel's limit with
/// the windows, so [`Windows::make_room`] keeps the windows' pages under
/// `(VMA_BUDGET - EXTERNAL_VMAS) / 2`: a Tahoe boot died when the Setup Assistant's blurs took the
/// GPU's share from ~1k to ~35k VMAs in two minutes.
pub static EXTERNAL_VMAS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Process VMAs (measured) past which the windows give some back, and the count they go down to:
/// under the kernel's 65530, with room for the GPU driver and the allocator, which must never be
/// refused (the allocator aborts).
const PROCESS_HIGH: usize = 60_000;
const PROCESS_LOW: usize = 57_000;

static VMA_TOTAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static VMA_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static VMA_WATCH: std::sync::Once = std::sync::Once::new();
static VMA_THREAD: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();

/// Ask the watcher for a count now (it counts at most every 200 ms).
fn request_count() {
    if let Some(t) = VMA_THREAD.get() {
        t.unpark();
    }
}

/// The process's VMA count as last measured, and the measurement's number; `None` before the
/// first (or where `/proc/self/maps` cannot be read). Starts the watcher thread.
fn measured_vmas() -> Option<(usize, u64)> {
    VMA_WATCH.call_once(|| {
        let h = std::thread::Builder::new().name("hayate-vmas".into()).spawn(|| {
            use std::io::Read;
            let mut buf = vec![0u8; 256 << 10];
            loop {
                let Ok(mut f) = std::fs::File::open("/proc/self/maps") else { return };
                let mut n = 0usize;
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(k) => n += buf[..k].iter().filter(|&&b| b == 10).count(),
                        Err(_) => return,
                    }
                }
                VMA_TOTAL.store(n, std::sync::atomic::Ordering::Relaxed);
                VMA_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
                // Reading the list takes the kernel's mm lock, which every mmap and fault of the
                // vCPUs waits for, and a third of a core at 4 Hz on a desktop: every 2 s, or when
                // the windows near the limit (`request_count`), at most every 200 ms.
                std::thread::sleep(std::time::Duration::from_millis(200));
                std::thread::park_timeout(std::time::Duration::from_millis(1800));
            }
        });
        if let Ok(h) = h {
            let _ = VMA_THREAD.set(h.thread().clone());
        }
    });
    let g = VMA_GEN.load(std::sync::atomic::Ordering::Acquire);
    (g > 0).then(|| (VMA_TOTAL.load(std::sync::atomic::Ordering::Relaxed), g))
}

/// The VMAs the windows and [`EXTERNAL_VMAS`] may use together: the kernel's 65530 less what the
/// rest of the process (libraries, threads, the allocator, the GPU driver's ~2k; ART in the app:
/// ~9k in all on a Tahoe desktop) takes, and a margin (the rest of the process must never be
/// refused: the allocator aborts).
const VMA_BUDGET: usize = 50_000;

impl Windows {
    /// Reserve `count` windows of `1 << seg_log2` bytes (plus the guard) for guest VAs of
    /// `va_bits` bits, over guest RAM `ram_fd` that holds guest physical `[ram_pa, ram_pa + ram_len)`.
    pub fn new(seg_log2: u32, count: usize, va_bits: u32, ram_fd: i32, ram_pa: u64, ram_len: u64) -> Result<Windows, i32> {
        let size = 1usize << seg_log2;
        let stride = size + 2 * SLACK;
        let base = reserve(stride * count)? + SLACK;
        let guard = reserve(stride)? + SLACK;
        Ok(Windows {
            seg_log2,
            // 16 bits: a 512 KB table per space (VAs 2^43 apart share an entry, and fault in turn).
            index_bits: va_bits.saturating_sub(seg_log2).clamp(1, 16),
            base,
            count,
            guard,
            holders: vec![None; count],
            held: HashMap::default(),
            free: (0..count).rev().collect(),
            grace: None,
            quarantine: std::collections::VecDeque::new(),
            busy: 0,
            evictions: 0,
            stamps: vec![0; count],
            clock: 0,
            guest_page_log2: 14,
            ram_fd,
            regions: vec![(ram_pa, ram_len, 0)],
            aliases: vec![Vec::new(); count],
            users: vec![Vec::new(); count],
            shared_refused: 0,
            mapped: vec![Vec::new(); count],
            mapped_pages: 0,
            win_vmas: vec![0; count],
            mapped_vmas: 0,
            gc_evictions: 0,
            high: MAPPED_HIGH,
            low: MAPPED_LOW,
            enomem: 0,
            cold_after: 256,
            measure_gen: 0,
            measure_total: 0,
            maps_since: 0,
            cleared_since: 0,
            win_maps: vec![0; count],
        })
    }

    /// Another guest physical range backed by the same file, at `fd_off` in it (e.g. a boot ROM
    /// the guest may write, as vmapple's firmware region).
    pub fn add_region(&mut self, pa: u64, len: u64, fd_off: u64) {
        self.regions.push((pa, len, fd_off));
    }

    /// The file offset of the guest page at `pa_page` (`page` bytes), if RAM backs all of it.
    fn file_offset(&self, pa_page: u64, page: u64) -> Option<u64> {
        self.regions.iter().find(|r| pa_page >= r.0 && pa_page + page <= r.0 + r.1).map(|r| pa_page - r.0 + r.2)
    }

    /// The RAM region containing `[pa_page, pa_page + page)`: `(region_pa_start, region_pa_end, fd_off_base)`.
    fn region_of(&self, pa_page: u64, page: u64) -> Option<(u64, u64, u64)> {
        self.regions.iter().find(|r| pa_page >= r.0 && pa_page + page <= r.0 + r.1).map(|r| (r.0, r.0 + r.1, r.2))
    }

    fn stride(&self) -> usize {
        (1usize << self.seg_log2) + 2 * SLACK
    }

    /// The bias `space` holds for `va`'s entry (translated code's view).
    pub fn bias_of(&self, space: &Space, va: u64) -> u64 {
        space.table[space.index(va, self.seg_log2)]
    }

    pub fn new_space(&self, id: SpaceId) -> Space {
        let mut s = Space { id, hi_owner: 0, hi_shares_asid: false, table: vec![0u64; 1usize << self.index_bits].into_boxed_slice(), index_bits: self.index_bits, used: Vec::new(), last_used: 0 };
        for (i, e) in s.table.iter_mut().enumerate() {
            *e = self.guard_bias(i as u64);
        }
        s
    }

    fn window_base(&self, w: usize) -> usize {
        self.base + w * self.stride()
    }

    /// Who holds `space`'s `segment`: its shared high-half owner for a high-half segment, if it
    /// has one, else the space.
    fn owner_of(&self, space: &Space, segment: u64) -> u64 {
        if space.hi_owner != 0 && ((segment << self.seg_log2) >> 55) & 1 == 1 {
            space.hi_owner
        } else {
            space.id as u64
        }
    }

    /// Whether window `w` is held by a shared owner.
    fn shared(&self, w: usize) -> bool {
        self.holders[w].is_some_and(|h| h.owner >= SHARED_OWNER_BASE)
    }

    /// Point `space`'s entry for `segment` at window `w`, recording the space as a user.
    fn attach(&mut self, space: &mut Space, w: usize, segment: u64) {
        let index = space.index(segment << self.seg_log2, self.seg_log2);
        space.table[index] = self.bias(w, segment);
        if !self.users[w].contains(&space.id) {
            self.users[w].push(space.id);
            space.used.push(w as u32);
            if space.used.len() > 4 * self.count {
                // Windows taken back by evictions leave stale entries: keep the live ones, once each.
                let users = &self.users;
                space.used.sort_unstable();
                space.used.dedup();
                space.used.retain(|&u| users[u as usize].contains(&space.id));
            }
        }
    }

    /// Put window `w`, slack included, back to an inaccessible reservation. At the kernel's VMA
    /// limit the whole range may be refused (the edges split a mapping): then each mapped run and
    /// alias page alone, which replace whole mappings and so need no new VMA.
    fn clear_window(&mut self, w: usize) -> Result<(), i32> {
        if let Err(e) = rereserve(self.window_base(w) - SLACK, self.stride()) {
            if e != libc::ENOMEM {
                return Err(e);
            }
            let page = 1usize << self.guest_page_log2;
            let base = self.window_base(w);
            let bits = &self.mapped[w];
            let n = bits.len() * 64;
            let mut i = 0;
            while i < n {
                if bits[i / 64] >> (i % 64) & 1 == 0 {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < n && bits[i / 64] >> (i % 64) & 1 == 1 {
                    i += 1;
                }
                rereserve(base + start * page, (i - start) * page)?;
            }
            for &(_, host) in &self.aliases[w] {
                rereserve(host, page)?;
            }
        }
        let n: usize = self.mapped[w].iter().map(|x| x.count_ones() as usize).sum::<usize>() + self.aliases[w].len();
        self.mapped_pages -= n;
        self.cleared_since += std::mem::take(&mut self.win_maps[w]);
        self.mapped[w].iter_mut().for_each(|x| *x = 0);
        self.aliases[w].clear();
        self.mapped_vmas = self.mapped_vmas.saturating_sub(self.win_vmas[w]);
        self.win_vmas[w] = 0;
        Ok(())
    }

    /// Map a guest page; when the kernel is out of mappings (ENOMEM), lower the limits, empty
    /// windows other than `keep` down to the new low mark, and try again.
    fn map_page(&mut self, keep: usize, host: usize, len: usize, prot: i32, file_off: u64, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<(), FillError> {
        for _ in 0..4 {
            match map_ram(host, len, prot, self.ram_fd, file_off) {
                Ok(()) => {
                    self.maps_since += 1;
                    self.win_maps[keep] += 1;
                    return Ok(());
                }
                Err(libc::ENOMEM) if self.measure_gen > 0 => {
                    // At the kernel's limit after all (the count was too old): a tenth of the
                    // pages go, coldest first, and the next fills wait for a fresh count.
                    self.enomem += 1;
                    eprintln!("hayate-mem: mmap refused at ~{} VMAs ({} pages): emptying a tenth", self.measure_total + self.maps_since, self.mapped_pages);
                    let held = self.holders[keep].take();
                    let r = self.shrink_by((self.mapped_pages / 10).max(4096), spaces);
                    self.holders[keep] = held;
                    self.measure_total = PROCESS_LOW;
                    self.maps_since = 0;
                    self.cleared_since = 0;
                    request_count();
                    r?;
                }
                Err(libc::ENOMEM) => {
                    self.enomem += 1;
                    self.high = (self.mapped_vmas * 3 / 4).max(1024);
                    self.low = self.high * 2 / 3;
                    eprintln!("hayate-mem: mmap refused at {} mapped VMAs ({} pages): limits now {}/{}", self.mapped_vmas, self.mapped_pages, self.high, self.low);
                    let held = self.holders[keep].take();
                    let r = self.shrink(self.low, spaces);
                    self.holders[keep] = held;
                    r?;
                }
                Err(e) => return Err(FillError::Host(e)),
            }
        }
        Err(FillError::Host(libc::ENOMEM))
    }

    /// Put the mapped runs of pages `[a, b)` of window `w` back to the reservation: only what is
    /// mapped (most of a TLBI's range usually is not), so no syscall for an empty range and no
    /// split of the reservation around it.
    fn unmap_runs(&self, w: usize, a: usize, b: usize) -> Result<(), i32> {
        let bits = &self.mapped[w];
        if bits.is_empty() {
            return Ok(());
        }
        let page = 1usize << self.guest_page_log2;
        let base = self.window_base(w);
        let total = bits.len() * 64;
        let b = b.min(total);
        // A word at a time: a TLBI of a large range meets thousands of pages, few mapped.
        let mut i = a;
        while i < b {
            let wi = i / 64;
            let word = bits[wi] & (!0u64 << (i % 64));
            if word == 0 {
                i = (wi + 1) * 64;
                continue;
            }
            let start = wi * 64 + word.trailing_zeros() as usize;
            if start >= b {
                break;
            }
            let mut j = start;
            while j < total {
                let wj = j / 64;
                let gap = !bits[wj] & (!0u64 << (j % 64));
                if gap != 0 {
                    j = wj * 64 + gap.trailing_zeros() as usize;
                    break;
                }
                j = (wj + 1) * 64;
            }
            let end = j.min(b);
            rereserve(base + start * page, (end - start) * page)?;
            i = end;
        }
        Ok(())
    }

    /// Record pages `[start, start + count)` of window `w` as mapped by one contiguous `mmap`.
    fn mark_range(&mut self, w: usize, start: usize, count: usize) {
        let words = (1usize << (self.seg_log2 - self.guest_page_log2)).div_ceil(64);
        let m = &mut self.mapped[w];
        if m.is_empty() {
            m.resize(words, 0);
        }
        let total = m.len() * 64;
        let end = start + count;
        let left = start > 0 && (m[(start - 1) / 64] >> ((start - 1) % 64)) & 1 == 1;
        let right = end < total && (m[end / 64] >> (end % 64)) & 1 == 1;
        let mut added = 0usize;
        for_words(start, end, |wi, mask| {
            added += (!m[wi] & mask).count_ones() as usize;
            m[wi] |= mask;
        });
        self.mapped_pages += added;
        if added > 0 {
            // An isolated run splits the reservation: itself and the gap after it. Next to one
            // run: itself. Between two: it takes the gap's place.
            let d = match (left, right) {
                (false, false) => 2,
                (true, true) => 0,
                _ => 1,
            };
            self.win_vmas[w] += d;
            self.mapped_vmas += d;
        }
    }

    /// Record pages `[a, b)` of window `w` as unmapped.
    fn unmark(&mut self, w: usize, a: usize, b: usize) {
        let m = &mut self.mapped[w];
        if m.is_empty() {
            return;
        }
        let total = m.len() * 64;
        let left = a > 0 && (m[(a - 1) / 64] >> ((a - 1) % 64)) & 1 == 1;
        let right = b < total && (m[b / 64] >> (b % 64)) & 1 == 1;
        let mut n = 0;
        for_words(a, b.min(total), |wi, mask| {
            n += (m[wi] & mask).count_ones() as usize;
            m[wi] &= !mask;
        });
        self.mapped_pages -= n;
        if n > 0 {
            if left && right {
                // Splitting an existing mapped run may split a host VMA.
                self.win_vmas[w] += 1;
                self.mapped_vmas += 1;
            } else if !left && !right && self.win_vmas[w] > 0 {
                // An isolated run goes: itself and the gap it split off.
                let d = self.win_vmas[w].min(2);
                self.win_vmas[w] -= d;
                self.mapped_vmas = self.mapped_vmas.saturating_sub(d);
            } else if left != right && self.win_vmas[w] > 0 {
                // A run's end goes back to the reservation next to it.
                self.win_vmas[w] -= 1;
                self.mapped_vmas = self.mapped_vmas.saturating_sub(1);
            }
        }
    }

    /// Keep the mapped VMA count under the kernel's limit: past `MAPPED_HIGH`, empty the least
    /// recently assigned windows (private ones first) down to `MAPPED_LOW`.
    fn make_room(&mut self, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<(), FillError> {
        // The process's real VMA count, from the watcher (`/proc/self/maps` a few times a
        // second), plus what the windows mapped since: the windows' own count drifts (a desktop
        // ran its GC at half the real limit), the GPU's mappings come and go.
        if let Some((total, at_gen)) = measured_vmas() {
            if at_gen != self.measure_gen {
                self.measure_gen = at_gen;
                self.measure_total = total;
                self.maps_since = 0;
                self.cleared_since = 0;
            }
            // Each mapping since the count adds at most two VMAs, ~1.4 on average; an emptied
            // window took at least one per mapping it held.
            let est = (self.measure_total + self.maps_since * 3 / 2).saturating_sub(self.cleared_since);
            if est >= PROCESS_HIGH - 5_000 {
                // Near the limit: a fresh count (the watcher otherwise counts every 2 s).
                request_count();
            }
            if est < PROCESS_HIGH {
                return Ok(());
            }
            let over = (est - PROCESS_LOW).max(1024);
            self.shrink_by(over, spaces)?;
            // Until the watcher counts again: as if those went.
            self.measure_total = est.saturating_sub(over);
            self.maps_since = 0;
            self.cleared_since = 0;
            return Ok(());
        }
        let high = self.high_now();
        if self.mapped_vmas < high {
            return Ok(());
        }
        // A tenth at a time: the working set of a desktop is past the limit, and emptying a third
        // (as before) made the running processes fault most of theirs back at once. After a
        // refusal, the old margin.
        let target = if self.enomem > 0 { self.low.min(high * 2 / 3) } else { high * 9 / 10 };
        self.shrink(target, spaces)
    }

    /// The mapped-VMA limit now: the current high mark, lower while the GPU holds many VMAs.
    fn high_now(&self) -> usize {
        let external = EXTERNAL_VMAS.load(std::sync::atomic::Ordering::Relaxed);
        self.high.min(VMA_BUDGET.saturating_sub(external).max(1024))
    }

    /// Empty the least recently used windows (private first, prioritizing dead/inactive spaces
    /// via `Space::last_used` and evicting largest dead windows first to minimize `mmap` churn)
    /// until at most `target` VMAs are mapped.
    fn shrink(&mut self, target: usize, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<(), FillError> {
        for w in self.gc_order(spaces) {
            if self.mapped_vmas <= target {
                break;
            }
            self.evict(w, spaces)?;
            self.release(w);
            self.gc_evictions += 1;
        }
        Ok(())
    }

    /// Pages a window holds (its share of the VMAs, as near as the bitmap tells: a scattered
    /// page is a mapping, a coalesced run fewer).
    fn window_pages(&self, w: usize) -> usize {
        self.mapped[w].iter().map(|x| x.count_ones() as usize).sum::<usize>() + self.aliases[w].len()
    }

    /// Empty windows, coldest first, until about `n` mapped pages have gone (each at most a VMA).
    fn shrink_by(&mut self, n: usize, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<(), FillError> {
        let mut freed = 0;
        for w in self.gc_order(spaces) {
            if freed >= n {
                break;
            }
            freed += self.window_pages(w);
            self.evict(w, spaces)?;
            self.release(w);
            self.gc_evictions += 1;
        }
        Ok(())
    }

    /// The windows holding pages, in the order the GC empties them.
    fn gc_order(&self, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Vec<usize> {
        let mut max_used = 0u64;
        let mut cand: Vec<(bool, u64, u64, usize, usize)> = (0..self.count)
            .filter(|&w| self.holders[w].is_some() && (self.win_vmas[w] > 0 || !self.aliases[w].is_empty() || self.mapped[w].iter().any(|&x| x != 0)))
            .map(|w| {
                let mut sp_used = 0u64;
                for &id in &self.users[w] {
                    if let Some(sp) = spaces(id) {
                        sp_used = sp_used.max(unsafe { (*sp).last_used });
                    }
                }
                max_used = max_used.max(sp_used);
                (self.shared(w), sp_used, self.stamps[w], self.window_pages(w), w)
            })
            .collect();
        let cold_cutoff = max_used.saturating_sub(self.cold_after);
        // Tier 0: private + cold/dead space (largest win_vmas first -> fewest rereserve syscalls).
        // Tier 1: private + active space (oldest sp_used/stamp first).
        // Tier 2: shared kernel windows (oldest first, only if private isn't enough).
        cand.sort_unstable_by_key(|&(shared, sp_used, stamp, vmas, _)| {
            if shared {
                (2u8, sp_used, stamp)
            } else if sp_used < cold_cutoff {
                (0u8, usize::MAX.saturating_sub(vmas) as u64, sp_used)
            } else {
                (1u8, sp_used, stamp)
            }
        });
        cand.into_iter().map(|c| c.4).collect()
    }

    /// A bias that sends every VA of the entry's segments into the guard reservation.
    fn guard_bias(&self, index: u64) -> u64 {
        (self.guard as u64).wrapping_sub(index << self.seg_log2)
    }

    fn bias(&self, w: usize, segment: u64) -> u64 {
        (self.window_base(w) as u64).wrapping_sub(segment << self.seg_log2)
    }

    /// The window holding `space`'s segment of `va`, assigning one (evicting the least recently
    /// assigned) when it has none.
    fn window_for(&mut self, space: &mut Space, va: u64, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<usize, FillError> {
        let segment = va >> self.seg_log2;
        let holder = Holder { owner: self.owner_of(space, segment), segment };
        if let Some(&w) = self.held.get(&holder) {
            self.clock += 1;
            self.stamps[w] = self.clock;
            self.attach(space, w, segment);
            return Ok(w);
        }
        let w = match self.take_free() {
            Some(w) => w,
            None => {
                // Private windows first: a shared one serves every space of the kernel regime.
                if self.grace.is_some() {
                    // Several vCPUs: a batch to quarantine (each window waits out its grace
                    // there), so the next ones needed are ready by then.
                    let mut held: Vec<usize> = (0..self.count).filter(|&w| self.holders[w].is_some()).collect();
                    held.sort_unstable_by_key(|&w| (self.shared(w), self.stamps[w]));
                    for &w in held.iter().take(32) {
                        self.evict(w, spaces)?;
                        self.evictions += 1;
                        self.release(w);
                    }
                    match self.take_free() {
                        Some(w) => w,
                        None => return Err(self.busy()),
                    }
                } else {
                    let Some(w) = (0..self.count).min_by_key(|&w| (self.shared(w), self.stamps[w])) else {
                        return Err(self.busy());
                    };
                    self.evict(w, spaces)?;
                    self.evictions += 1;
                    w
                }
            }
        };
        self.holders[w] = Some(holder);
        self.held.insert(holder, w);
        self.clock += 1;
        self.stamps[w] = self.clock;
        self.attach(space, w, segment);
        Ok(w)
    }

    /// An emptied window back to the free list (with other vCPUs: through quarantine).
    fn release(&mut self, w: usize) {
        match self.grace {
            None => self.free.push(w),
            Some(g) => self.quarantine.push_back((w, g.stamp())),
        }
    }

    /// A free window: from the free list, else the quarantine's oldest whose grace has passed
    /// (stamps only grow, so when the oldest has not passed, none has).
    fn take_free(&mut self) -> Option<usize> {
        if let Some(w) = self.free.pop() {
            return Some(w);
        }
        let g = self.grace?;
        while let Some(&(w, ref stamp)) = self.quarantine.front() {
            if !g.passed(stamp) {
                break;
            }
            self.quarantine.pop_front();
            self.free.push(w);
        }
        self.free.pop()
    }

    fn busy(&mut self) -> FillError {
        self.busy += 1;
        if let Some(g) = self.grace {
            g.hurry();
        }
        FillError::Busy
    }

    /// Empty window `w`: its pages unmapped (back to a reservation), its users' entries to the guard.
    fn evict(&mut self, w: usize, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<(), FillError> {
        if let Some(h) = self.holders[w] {
            // Emptied first: if the kernel refuses, the window stays as it was (held, its users'
            // entries live), never pointed at by entries of a segment it no longer holds.
            self.clear_window(w).map_err(FillError::Host)?;
            self.holders[w] = None;
            self.held.remove(&h);
            let bias = self.bias(w, h.segment);
            for id in std::mem::take(&mut self.users[w]) {
                if let Some(sp) = spaces(id) {
                    let sp = unsafe { &mut *sp };
                    let index = sp.index(h.segment << self.seg_log2, self.seg_log2);
                    if sp.table[index] == bias {
                        sp.table[index] = self.guard_bias(index as u64);
                    }
                }
            }
        }
        Ok(())
    }

    /// Map the guest page holding `va` into `space`'s window for it, with the permissions `m` gives
    /// at `el`, after a fault on `access`. Returns the host address of `va`.
    pub fn fill(&mut self, space: &mut Space, va: u64, m: &Mapping, el: u8, access: Access, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<usize, FillError> {
        self.fill_span(space, va, m, 0, 0, el, access, spaces)
    }

    /// Like [`fill`], and coalesces either a guest block mapping (`m.size_log2 > guest_page_log2`,
    /// up to 2 MB) or `before`/`after` contiguous L3 guest pages with identical permissions into a
    /// single `mmap` (1 SIGSEGV, 1 syscall, 1 host VMA).
    pub fn fill_span(&mut self, space: &mut Space, va: u64, m: &Mapping, before: usize, after: usize, el: u8, access: Access, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<usize, FillError> {
        if !m.allows(el, access) {
            return Err(FillError::Guest);
        }
        let page = 1u64 << self.guest_page_log2;
        let va_page = va & !(page - 1);
        let pa_page = m.pa & !(page - 1);
        let Some((reg_lo, reg_hi, reg_off)) = self.region_of(pa_page, page) else {
            return Err(FillError::NotRam);
        };
        self.make_room(spaces)?;
        let w = self.window_for(space, va, spaces)?;
        if m.non_global && !space.hi_shares_asid && self.shared(w) {
            self.shared_refused += 1;
            return Err(FillError::NotRam);
        }
        let seg_size = 1u64 << self.seg_log2;
        let seg_lo = va & !(seg_size - 1);
        let seg_hi = seg_lo + seg_size;
        let (span_va, span_pa, span_len) = if m.size_log2 > self.guest_page_log2 {
            // Block mapping (e.g. XNU 32 MB L2 block or MMU-off RAM): map up to 8 MB aligned.
            let blk = 1u64 << m.size_log2.min(23).min(self.seg_log2);
            let mut v0 = va_page & !(blk - 1);
            let mut v1 = v0 + blk;
            v0 = v0.max(seg_lo);
            v1 = v1.min(seg_hi);
            let p_base = pa_page.wrapping_sub(va_page - v0);
            // Clamp to the backing RAM/ROM region.
            let delta_lo = reg_lo.saturating_sub(p_base);
            let p0 = p_base + delta_lo;
            let v0 = v0 + delta_lo;
            let max_len = reg_hi.saturating_sub(p0);
            let len = (v1 - v0).min(max_len) & !(page - 1);
            if len >= page && va_page >= v0 && va_page < v0 + len {
                (v0, p0, len)
            } else {
                (va_page, pa_page, page)
            }
        } else if before > 0 || after > 0 {
            let max_b_seg = ((va_page - seg_lo) >> self.guest_page_log2) as usize;
            let max_a_seg = (((seg_hi - va_page) >> self.guest_page_log2) as usize).saturating_sub(1);
            let max_b_ram = ((pa_page - reg_lo) >> self.guest_page_log2) as usize;
            let max_a_ram = (((reg_hi - pa_page) >> self.guest_page_log2) as usize).saturating_sub(1);
            let mut b = before.min(max_b_seg).min(max_b_ram);
            let mut a = after.min(max_a_seg).min(max_a_ram);
            // On reads, stop coalescing before already-mapped neighbors to avoid redundant mmaps.
            if matches!(access, Access::Read) && !self.mapped[w].is_empty() {
                let bits = &self.mapped[w];
                let idx = ((va_page - seg_lo) >> self.guest_page_log2) as usize;
                let mut nb = 0;
                while nb < b && (bits[(idx - nb - 1) / 64] >> ((idx - nb - 1) % 64)) & 1 == 0 {
                    nb += 1;
                }
                let mut na = 0;
                while na < a && (bits[(idx + na + 1) / 64] >> ((idx + na + 1) % 64)) & 1 == 0 {
                    na += 1;
                }
                b = nb;
                a = na;
            }
            let v0 = va_page - (b as u64) * page;
            let p0 = pa_page - (b as u64) * page;
            let len = ((b + 1 + a) as u64) * page;
            (v0, p0, len)
        } else {
            (va_page, pa_page, page)
        };
        let file_off = span_pa - reg_lo + reg_off;
        let offset_in_window = span_va - seg_lo;
        let host = self.window_base(w) + offset_in_window as usize;
        let mut prot = 0;
        if m.allows(el, Access::Read) {
            prot |= libc::PROT_READ;
        }
        if m.allows(el, Access::Write) {
            prot |= libc::PROT_WRITE;
        }
        self.map_page(w, host, span_len as usize, prot, file_off, spaces)?;
        let start_idx = (offset_in_window >> self.guest_page_log2) as usize;
        let count = (span_len >> self.guest_page_log2) as usize;
        self.mark_range(w, start_idx, count);
        Ok(self.window_base(w) + (va - seg_lo) as usize)
    }

    /// Map the page of `va` relative to the window of `base`'s segment: at `bias + va`, which for a
    /// `va` outside that segment lies in the window's slack. For an access through a cached base
    /// (`bias + base` held in a host register). Returns the host address of `va`.
    pub fn fill_via(&mut self, space: &mut Space, base: u64, va: u64, m: &Mapping, el: u8, access: Access, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<usize, FillError> {
        self.fill_via_span(space, base, va, m, 0, 0, el, access, spaces)
    }

    pub fn fill_via_span(&mut self, space: &mut Space, base: u64, va: u64, m: &Mapping, before: usize, after: usize, el: u8, access: Access, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<usize, FillError> {
        if base >> self.seg_log2 == va >> self.seg_log2 {
            // Make sure the base's segment is the one its entry holds, then the ordinary fill.
            return self.fill_span(space, va, m, before, after, el, access, spaces);
        }
        if !m.allows(el, access) {
            return Err(FillError::Guest);
        }
        let page = 1u64 << self.guest_page_log2;
        let pa_page = m.pa & !(page - 1);
        let Some(file_off) = self.file_offset(pa_page, page) else {
            return Err(FillError::NotRam);
        };
        self.make_room(spaces)?;
        let w = self.window_for(space, base, spaces)?;
        if m.non_global && !space.hi_shares_asid && self.shared(w) {
            self.shared_refused += 1;
            return Err(FillError::NotRam);
        }
        let va_page = va & !(page - 1);
        let host = self.bias(w, base >> self.seg_log2).wrapping_add(va_page) as usize;
        let lo = self.window_base(w) - SLACK;
        if host < lo || host + page as usize > lo + self.stride() {
            return Err(FillError::Far);
        }
        let mut prot = 0;
        if m.allows(el, Access::Read) {
            prot |= libc::PROT_READ;
        }
        if m.allows(el, Access::Write) {
            prot |= libc::PROT_WRITE;
        }
        self.map_page(w, host, page as usize, prot, file_off, spaces)?;
        self.aliases[w].push((va_page, host));
        self.mapped_pages += 1;
        // An alias page sits alone in the slack: itself and the gap it splits off.
        self.win_vmas[w] += 2;
        self.mapped_vmas += 2;
        Ok(host + (va & (page - 1)) as usize)
    }

    /// TLBI by VA: the page of `va` in `space` goes back to inaccessible, in its own window and
    /// wherever a neighbour's slack holds it.
    pub fn invalidate_page(&mut self, space: &Space, va: u64) -> Result<(), i32> {
        let segment = va >> self.seg_log2;
        let page = 1usize << self.guest_page_log2;
        let va_page = va & !(page as u64 - 1);
        for s in [segment.wrapping_sub(1), segment, segment + 1] {
            let h = Holder { owner: self.owner_of(space, s), segment: s };
            let Some(&w) = self.held.get(&h) else { continue };
            if h.segment == segment {
                let off = ((va & ((1u64 << self.seg_log2) - 1)) as usize) & !(page - 1);
                rereserve(self.window_base(w) + off, page)?;
                let i = off >> self.guest_page_log2;
                self.unmark(w, i, i + 1);
            }
            if h.segment.abs_diff(segment) == 1 {
                let mut i = 0;
                while i < self.aliases[w].len() {
                    if self.aliases[w][i].0 == va_page {
                        let (_, host) = self.aliases[w].swap_remove(i);
                        rereserve(host, page)?;
                        self.mapped_pages -= 1;
                        self.win_vmas[w] = self.win_vmas[w].saturating_sub(2);
                        self.mapped_vmas = self.mapped_vmas.saturating_sub(2);
                    } else {
                        i += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// TLBI by ASID, or a TTBR change that reuses an ASID: everything `space` holds goes, and it
    /// stops using the shared windows it pointed at (they stay for the other spaces).
    pub fn drop_space(&mut self, space: &mut Space) -> Result<(), i32> {
        let id = space.id as u64;
        for w in std::mem::take(&mut space.used) {
            let w = w as usize;
            let Some(pos) = self.users[w].iter().position(|&u| u == space.id) else { continue };
            let Some(h) = self.holders[w] else { continue };
            // The entry that pointed here goes back to the guard.
            let index = space.index(h.segment << self.seg_log2, self.seg_log2);
            if space.table[index] == self.bias(w, h.segment) {
                space.table[index] = self.guard_bias(index as u64);
            }
            if h.owner == id {
                self.clear_window(w)?;
                self.holders[w] = None;
                self.users[w].clear();
                self.held.remove(&h);
                self.release(w);
            } else {
                self.users[w].swap_remove(pos);
            }
        }
        Ok(())
    }

    /// TLBI of a VA range: the pages of `[lo, hi)` in `space` go back to inaccessible, one unmap
    /// per window the range meets (and the aliases of those pages in neighbours' slack).
    pub fn invalidate_range(&mut self, space: &Space, lo: u64, hi: u64) -> Result<(), i32> {
        let page = 1u64 << self.guest_page_log2;
        let lo = lo & !(page - 1);
        let hi = hi.wrapping_add(page - 1) & !(page - 1);
        if hi <= lo {
            return Ok(());
        }
        let seg_lo = (lo >> self.seg_log2).saturating_sub(1);
        let seg_hi = ((hi - 1) >> self.seg_log2) + 1;
        // The windows to look at: by segment for a short range (no allocation: TLBIs are
        // frequent), else this space's own list.
        let mut short = [(Holder { owner: 0, segment: 0 }, 0usize); 10];
        let mut nshort = 0;
        let long: Vec<(Holder, usize)>;
        let ws: &[(Holder, usize)] = if seg_hi - seg_lo < short.len() as u64 {
            for s in seg_lo..=seg_hi {
                let h = Holder { owner: self.owner_of(space, s), segment: s };
                if let Some(&w) = self.held.get(&h) {
                    short[nshort] = (h, w);
                    nshort += 1;
                }
            }
            &short[..nshort]
        } else {
            long = space.used.iter().filter_map(|&w| {
                let w = w as usize;
                let h = self.holders[w]?;
                (self.users[w].contains(&space.id) && h.segment >= seg_lo && h.segment <= seg_hi).then_some((h, w))
            }).collect();
            &long
        };
        let size = 1u64 << self.seg_log2;
        for &(h, w) in ws {
            let win_lo = h.segment << self.seg_log2;
            let a = lo.max(win_lo);
            let b = hi.min(win_lo.wrapping_add(size));
            if a < b {
                let sh = self.guest_page_log2;
                let (pa, pb) = (((a - win_lo) >> sh) as usize, ((b - win_lo) >> sh) as usize);
                if self.unmap_runs(w, pa, pb).is_err() {
                    // At the kernel's VMA limit (a run's edge split a mapping): the whole window
                    // goes instead; its users fault its pages back in.
                    self.clear_window(w)?;
                    continue;
                }
                self.unmark(w, pa, pb);
            }
            let mut i = 0;
            while i < self.aliases[w].len() {
                let v = self.aliases[w][i].0;
                if v >= lo && v < hi {
                    let (_, host) = self.aliases[w].swap_remove(i);
                    rereserve(host, page as usize)?;
                    self.mapped_pages -= 1;
                    self.win_vmas[w] = self.win_vmas[w].saturating_sub(2);
                    self.mapped_vmas = self.mapped_vmas.saturating_sub(2);
                } else {
                    i += 1;
                }
            }
        }
        Ok(())
    }

    /// Every window of the shared owner `owner` goes (TLBI of the kernel's pages), and every
    /// space's entry pointing at one back to the guard.
    pub fn drop_owner(&mut self, owner: u64, spaces: &mut dyn FnMut(SpaceId) -> Option<*mut Space>) -> Result<(), i32> {
        let ws: Vec<usize> = self.held.iter().filter(|(h, _)| h.owner == owner).map(|(_, &w)| w).collect();
        for w in ws {
            self.evict(w, spaces).map_err(|e| match e {
                FillError::Host(e) => e,
                _ => -1,
            })?;
            self.release(w);
        }
        Ok(())
    }

    /// Whether a host address lies in a window or the guard (a fault there is ours).
    pub fn owns(&self, host: usize) -> bool {
        (host + SLACK >= self.base && host < self.base - SLACK + self.count * self.stride()) || (host + SLACK >= self.guard && host < self.guard - SLACK + self.stride())
    }
}

/// The words that bits `[a, b)` of a bitmap meet, with the mask of those bits in each.
fn for_words(a: usize, b: usize, mut f: impl FnMut(usize, u64)) {
    let mut i = a;
    while i < b {
        let wi = i / 64;
        let lo = i % 64;
        let hi = (b - wi * 64).min(64);
        let mask = if hi - lo == 64 { !0 } else { ((1u64 << (hi - lo)) - 1) << lo };
        f(wi, mask);
        i = wi * 64 + hi;
    }
}

fn reserve(len: usize) -> Result<usize, i32> {
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0) };
    if p == libc::MAP_FAILED {
        Err(errno())
    } else {
        Ok(p as usize)
    }
}

/// Put `[at, at + len)` back to an inaccessible reservation (dropping any guest pages mapped there).
fn rereserve(at: usize, len: usize) -> Result<(), i32> {
    let p = unsafe { libc::mmap(at as *mut _, len, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED, -1, 0) };
    if p == libc::MAP_FAILED {
        Err(errno())
    } else {
        Ok(())
    }
}

fn map_ram(at: usize, len: usize, prot: i32, fd: i32, offset: u64) -> Result<(), i32> {
    // A page or a few: their page-table entries now, in the same call (the access it answers
    // would otherwise fault into the kernel once more).
    let populate = if len <= 64 << 10 { libc::MAP_POPULATE } else { 0 };
    let p = unsafe { libc::mmap(at as *mut _, len, prot, libc::MAP_SHARED | libc::MAP_FIXED | populate, fd, offset as libc::off_t) };
    if p == libc::MAP_FAILED {
        Err(errno())
    } else {
        Ok(())
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

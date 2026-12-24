//! Henge for Android's GPU: replays what macOS sends its paravirtual GPU (devices/pvg_lite.c hands
//! it over) on Vulkan, through metal2vulkan-runtime. The Android counterpart of devices/pvg_metal.m,
//! which does the same on Apple's Metal; it keeps that file's structure and C entry points
//! (pvg_lite.h), so the engine links either.
//!
//! Commands are taken in order on one worker thread, as pvg_metal.m's serial dispatch queue does.
//! Guest RAM must be a memfd (`HV_RAM_FILE=memfd`) for buffers and surfaces to be made.

/// Whether environment variable NAME is set, read once: the debugging switches are set before the
/// VM starts, and `std::env::var_os` takes the environment's lock and walks it on every call (the
/// replay asked HV_PVG_TRACE once a record, tens of thousands of times a second).
macro_rules! env_on {
    ($name:literal) => {{
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os($name).is_some())
    }};
}

pub mod guest;
pub mod lite;
pub mod objects;
pub mod passdump;
pub mod pipeline;
pub mod replay;
pub mod screen;
mod state;
pub mod swapchain;

use lite::{HvPvgLite, Lite};
use metal2vulkan::device::{FramebufferFetchPolicy, RasterOrderGroupPolicy, VkFeature};
use metal2vulkan_runtime::{BlitCommandEncoder, Device, DeviceOptions, ShaderCacheOptions};
use objects::Objects;
use replay::Replay;
use screen::{Screen, Window};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::Arc;
use std::thread;

/// What the C side holds (`HvPvgMetal *`).
pub struct Replayer {
    work: Sender<Job>,
    gpu_frames: Arc<AtomicU64>,
    window: Window,
    /// A redraw for the pointer is queued and not yet done: further moves add nothing.
    redraw_queued: Arc<AtomicBool>,
    /// The worker, joined by `hv_pvg_metal_destroy`.
    thread: Option<thread::JoinHandle<()>>,
}

enum Job {
    Command { channel: u32, words: Vec<u32> },
    Unmap(u32),
    /// The frame again (the pointer moved, or a window came).
    Show,
    /// The GPU finished a command buffer the waiter thread was given: what is done goes back.
    GpuDone,
    /// The machine is paused to be saved (`state.rs`): done with everything, then said so.
    Quiesce(Sender<()>),
    Save(Sender<Vec<u8>>),
    Load(Vec<u8>, Sender<()>),
    /// The replayer is going: the loop ends (the waiter thread holds a sender too).
    Quit,
}

struct Worker {
    /// Every command not yet given back, in order: an exec the GPU may still be running (with what
    /// it leaves to do), or a command done already. Stamps go back in this order.
    pending: std::collections::VecDeque<(Work, u32, u32)>,
    /// The waiter thread: each command buffer pending, in order, to wait for and say `GpuDone`.
    waiter: Sender<metal2vulkan_runtime::CommandBuffer>,
    lite: Lite,
    replay: Replay,
    screen: Screen,
    gpu_frames: Arc<AtomicU64>,
    redraw_queued: Arc<AtomicBool>,
}

/// What a command not yet given back waits for.
enum Work {
    /// Nothing: done, given back in its turn.
    Done,
    /// An exec the GPU may still be running, with what it leaves to do.
    Exec(replay::InFlight),
    /// A present's conversion on the GPU: its frame goes to the screen once it is done, and its
    /// display command (`display_swap`) is applied then so the guest never sees the swap finish
    /// while `to_rgba8` is still reading the surface.
    Present(replay::PresentFlight, Vec<u32>),
}

impl Work {
    fn done(&self) -> bool {
        match self {
            Work::Done => true,
            Work::Exec(f) => f.done(),
            Work::Present(p, _) => p.done(),
        }
    }
}

/// HV_PVG_FRAME_LOG: repeated frames, the surface of each, presents of surfaces not drawn since.
fn frame_log() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on!("HV_PVG_FRAME_LOG"))
}

/// Whether a present waits for every exec before it (HV_PVG_PRESENT_WAIT=1, a debugging aid):
/// it did not stop the repeated frames HV_PVG_FRAME_LOG counts (27 in a one-vCPU boot) and costs
/// a fifth of the frame rate, so presents stay pipelined (at most two in flight).
fn present_wait() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on!("HV_PVG_PRESENT_WAIT"))
}

fn log(msg: &str) {
    eprintln!("hengevm: pvg-vk: {msg}");
}

impl Worker {
    fn run(mut self, jobs: std::sync::mpsc::Receiver<Job>) {
        loop {
            // A command, or the waiter's word that the GPU finished something: no polling, and never
            // blocked on the GPU while a command could be recorded.
            let Ok(job) = jobs.recv() else { break };
            match job {
                Job::Command { channel, words } => self.take(channel, &words),
                Job::Unmap(mapping) => self.replay.objects.unmap_surface(mapping),
                Job::GpuDone => self.give_back(0),
                Job::Quit => break,
                Job::Quiesce(done) => {
                    self.quiesce();
                    let _ = done.send(());
                }
                Job::Save(to) => {
                    let _ = to.send(self.save());
                }
                Job::Load(blob, done) => {
                    self.load(&blob);
                    let _ = done.send(());
                }
                Job::Show => {
                    self.redraw_queued.store(false, Ordering::Relaxed);
                    self.screen.show(&self.lite);
                }
            }
        }
        self.drain();
    }

    /// Gives back, in order, the commands whose GPU work is done, and waits for the oldest `wait` more.
    fn give_back(&mut self, mut wait: usize) {
        while let Some((w, _, _)) = self.pending.front() {
            let ready = w.done();
            if !ready {
                if wait == 0 {
                    break;
                }
                wait -= 1;
            }
            let (w, ch, stamp) = self.pending.pop_front().unwrap();
            match w {
                Work::Done => {}
                Work::Exec(f) => self.replay.complete(f),
                Work::Present(p, cmd) => {
                    self.screen.presenting = p.mapping;
                    if let Some(frame) = p.frame() {
                        self.screen.present_gpu(frame, p.width, p.height, &self.lite);
                        self.presented();
                    }
                    self.lite.command(&cmd);
                }
            }
            self.lite.complete(ch, stamp);
        }
    }

    /// A frame went to the screen: counted, and HV_PVG_PASSDUMP's dump ends with it.
    fn presented(&mut self) {
        self.gpu_frames.fetch_add(1, Ordering::Relaxed);
        if let Some(d) = self.replay.dump.as_mut().filter(|d| d.passes() > 0) {
            if d.presented(self.screen.width, self.screen.height, &screen::bgra_of(self.screen.pixels.bytes())) {
                self.replay.dump = None;
            }
        }
    }

    /// HV_PVG_COPYCHECK (debugging): once the GPU is done, each copy-forward draw's rects in its
    /// display surface hold the bytes of the surface it read (nothing drew there after it). A
    /// pixel that does not is told apart: one a neighbour of the source holds (a shifted or
    /// filtered read), one the source held at its present before last (a stale read), and whether
    /// the source changed since its own present; then the presented surface is kept for the next.
    fn check_copies(&mut self, presented: u64) {
        let list = std::mem::take(&mut self.replay.copy_checks);
        self.check_list(list, "");
        let mut snap = COPY_SNAP.lock().unwrap();
        let snap = snap.get_or_insert_with(Default::default);
        if let Some(s) = self.replay.objects.surfaces.get(&presented) {
            let len = s.row as usize * s.height as usize;
            let now = unsafe { std::slice::from_raw_parts(s.bytes() as *const u8, len) }.to_vec();
            let e = snap.entry(presented).or_default();
            e.1 = std::mem::replace(&mut e.0, now);
        }
    }

    /// The copy checks of `list`, once the GPU is done (`when` names the moment in the log).
    fn check_list(&mut self, list: Vec<(u64, u64, Vec<[u32; 4]>, u64, (u32, u32, u64, Vec<u8>))>, when: &str) {
        self.drain();
        let mut snap = COPY_SNAP.lock().unwrap();
        let snap = snap.get_or_insert_with(Default::default);
        let half = |p: *const u8, at: usize| -> [f32; 4] { std::array::from_fn(|c| replay::f16_to_f32(unsafe { (p.add(at + c * 2) as *const u16).read_unaligned() })) };
        for (dst, src, rects, exec, (task, vb, voff, verts)) in list {
            // Whether the vertex bytes the GPU read still hold what they held when the draw was recorded.
            let verts_now = self.replay.objects.known(task, vb).and_then(|o| {
                let p = o.guest_copy.as_ref().and_then(|g| g.contents()).map(|c| c.as_ptr() as *const u8).or_else(|| o.mapping.as_ref().map(|m| m.snapshot() as *const u8))?;
                Some(unsafe { std::slice::from_raw_parts(p.add(voff as usize), verts.len()) } == &verts[..])
            });
            let surfaces = &self.replay.objects.surfaces;
            let (Some(d), Some(s)) = (surfaces.get(&dst), surfaces.get(&src)) else { continue };
            let (pd, ps, row) = (d.bytes() as *const u8, s.bytes() as *const u8, d.row as usize);
            let len = row * d.height as usize;
            let dst_last = snap.get(&dst).filter(|(a, _)| a.len() == len).map(|(a, _)| a.as_ptr());
            let mut kept = 0usize;
            let mut magenta = 0usize;
            let (last, before) = snap.get(&src).map_or((None, None), |(a, b)| (Some(a.as_ptr()).filter(|_| a.len() == len), Some(b.as_ptr()).filter(|_| b.len() == len)));
            let (mut bad, mut area, mut first, mut big, mut shifted, mut stale, mut src_moved, mut maxd) = (0usize, 0usize, None, 0usize, 0usize, 0usize, 0usize, 0f32);
            let (mut bx0, mut by0, mut bx1, mut by1) = (u32::MAX, u32::MAX, 0u32, 0u32);
            let rd = |p: *const u8, at: usize| unsafe { (p.add(at) as *const u64).read_unaligned() };
            let mut per_rect: Vec<(usize, [u32; 4], usize, usize)> = Vec::new();
            for (ri, &[x0, y0, x1, y1]) in rects.iter().enumerate() {
                let (bad0, kept0) = (bad, kept);
                if ri > 0 {
                    if let Some(l) = per_rect.last_mut() {
                        l.2 = bad0 - l.2;
                        l.3 = kept0 - l.3;
                    }
                }
                per_rect.push((ri, [x0, y0, x1, y1], bad0, kept0));
                let (x1, y1) = (x1.min(d.width).min(s.width), y1.min(d.height).min(s.height));
                for y in y0..y1 {
                    for x in x0..x1 {
                        let at = y as usize * row + x as usize * 8;
                        let (a, b) = (rd(pd, at), rd(ps, at));
                        area += 1;
                        if let Some(l) = last {
                            if rd(l, at) != b {
                                src_moved += 1;
                            }
                        }
                        if a == b {
                            continue;
                        }
                        bad += 1;
                        first.get_or_insert((x, y, a, b));
                        let (fa, fb) = (half(pd, at), half(ps, at));
                        let dm = (0..4).map(|c| (fa[c] - fb[c]).abs()).fold(0f32, f32::max);
                        maxd = maxd.max(dm);
                        if dm > 0.02 {
                            big += 1;
                            (bx0, by0, bx1, by1) = (bx0.min(x), by0.min(y), bx1.max(x), by1.max(y));
                        }
                        let near = (-1i32..=1).any(|dy| (-1i32..=1).any(|dx| {
                            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                            (dx, dy) != (0, 0) && nx >= 0 && ny >= 0 && (nx as u32) < s.width && (ny as u32) < s.height && rd(ps, ny as usize * row + nx as usize * 8) == a
                        }));
                        if near {
                            shifted += 1;
                        }
                        if before.is_some_and(|p| rd(p, at) == a) {
                            stale += 1;
                        }
                        if dst_last.is_some_and(|p| rd(p, at) == a) {
                            kept += 1;
                        }
                        // f16 (1, 0, 1, 1): `pvg-copyclear`'s magenta, which no draw covered.
                        if a == 0x3c00_0000_3c00_u64 << 0 | 0x3c00_u64 << 48 {
                            magenta += 1;
                        }
                    }
                }
            }
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            if bad > 0 || n % 50 == 0 {
                eprintln!(
                    "copycheck{when}: exec {exec} surface {} from {}: {} rects, {area} px, {bad} differ ({big} by > 0.02, max {maxd:.3}, big in {bx0},{by0}..{bx1},{by1}), {shifted} a neighbour's, {stale} the source's older frame's, {kept} its own last frame's, {magenta} magenta, source moved since its present {src_moved}, serial {}, vertices unchanged {verts_now:?}, first {first:x?}",
                    dst & 0xffff_ffff, src & 0xffff_ffff, rects.len(), serial()
                );
            }
            if let Some(l) = per_rect.last_mut() {
                l.2 = bad - l.2;
                l.3 = kept - l.3;
            }
            if bad > 0 {
                // Each rect with texels that differ: its index, bounds, how many differ and how many
                // the copy left as they were; then the rects' vertices as recorded (x y u v each).
                let list: Vec<String> = per_rect.iter().filter(|r| r.2 > 0).take(24).map(|r| {
                    let area = (r.1[2] - r.1[0]) as usize * (r.1[3] - r.1[1]) as usize;
                    format!("#{} {:?} {}/{} kept {}", r.0, r.1, r.2, area, r.3)
                }).collect();
                eprintln!("copycheck{when}: exec {exec} rects that differ: {}", list.join(", "));
                let f: Vec<String> = verts.chunks_exact(4).take(6 * 40).map(|c| format!("{}", f32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect();
                eprintln!("copycheck{when}: exec {exec} vertices: {}", f.join(" "));
            }
        }
    }

    /// Everything given back: before a command that reads what the GPU wrote.
    fn drain(&mut self) {
        self.give_back(usize::MAX);
    }

    /// Waits for every in-flight exec (up to the newest) that reads or writes plain buffer `(task, b)`.
    /// Returns `true` if any in-flight work was waited for.
    fn wait_buffer(&mut self, task: u32, b: u32) -> bool {
        if let Some(pos) = self.pending.iter().rposition(|(w, _, _)| matches!(w, Work::Exec(f) if f.uses_buffer(task, b))) {
            self.give_back(pos + 1);
            true
        } else {
            false
        }
    }

    /// Waits for every in-flight exec or present (up to the newest) that reads or writes surface `m`.
    /// Returns `true` if any in-flight work was waited for.
    fn wait_surface(&mut self, m: u64) -> bool {
        if let Some(pos) = self.pending.iter().rposition(|(w, _, _)| match w {
            Work::Exec(f) => f.uses_surface(m),
            Work::Present(p, _) => p.mapping == m,
            Work::Done => false,
        }) {
            self.give_back(pos + 1);
            true
        } else {
            false
        }
    }

    /// Syncs an exec's resources from guest pages into their GPU copies before recording, waiting
    /// for any in-flight GPU work that uses a buffer or surface we are about to overwrite (and
    /// draining before an `info` segment that writes via `write_guest`).
    fn prepare_exec(&mut self, args: &[u32]) -> (Vec<u64>, Vec<u32>) {
        let (task, nres, nbuf) = (args[0], args[1] as usize, args[2] as usize);
        let bufs_at = 3 + nres * 2;
        if args.len() < bufs_at + nbuf * 4 {
            return (Vec::new(), Vec::new());
        }
        // If any command buffer segment is an `info` encoder (ty == 4), `write_guest` will mutate
        // a buffer's GPU copy immediately on the CPU; drain first so no in-flight GPU work reads it.
        if !self.pending.is_empty() {
            for b in 0..nbuf {
                let w = &args[bufs_at + b * 4..bufs_at + b * 4 + 4];
                let (off, len) = ((w[1] as u64) << 32 | w[0] as u64, (w[3] as u64) << 32 | w[2] as u64);
                if !(8..=64 << 20).contains(&len) {
                    continue;
                }
                if let Some(head) = self.replay.objects.lite.task_read(task, off, (len as usize).min(24)) {
                    let info = head.get(4..8).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
                    let ty = if info & 0xff == 5 {
                        head.get(20..24).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())) & 0xff
                    } else {
                        info & 0xff
                    };
                    if ty == 4 {
                        self.drain();
                        break;
                    }
                }
            }
        }
        let mut synced_surfaces: Vec<u64> = Vec::new();
        let mut synced_buffers: Vec<u32> = Vec::new();
        for i in 0..nres {
            let r = args[3 + i * 2];
            let guest_wrote = args[4 + i * 2] & 1 != 0;
            let t_get = std::time::Instant::now();
            let got = self.replay.objects.get(task, r).is_some();
            replay::prof::add(replay::prof::PHASE + 6, t_get);
            if !got {
                continue;
            }
            let t_in = std::time::Instant::now();
            let backing = self.replay.objects.backing(task, r);
            if let Some(m) = backing.surface.filter(|m| !synced_surfaces.contains(m)) {
                synced_surfaces.push(m);
                let prev = self.replay.objects.surfaces.get(&m).map(|s| s.copy_out_gen);
                let hash = self.replay.objects.surfaces.get_mut(&m).and_then(|s| s.needs_copy_in_flagged(guest_wrote));
                if let Some(h) = hash {
                    let waited = self.wait_surface(m);
                    if let Some(s) = self.replay.objects.surfaces.get_mut(&m) {
                        if waited && prev != Some(s.copy_out_gen) {
                            s.copy_in();
                        } else {
                            s.finish_copy_in(h);
                        }
                    }
                }
            }
            if let Some(b) = backing.buffer.filter(|b| !synced_buffers.contains(b)) {
                synced_buffers.push(b);
                let prev = self.replay.objects.known(task, b).map(|o| o.copy_out_gen);
                let hash = self.replay.objects.known(task, b).and_then(|o| o.needs_copy_in_flagged(guest_wrote));
                if let Some(h) = hash {
                    let waited = self.wait_buffer(task, b);
                    if let Some(o) = self.replay.objects.known(task, b) {
                        if waited && prev != Some(o.copy_out_gen) {
                            o.copy_in();
                        } else {
                            o.finish_copy_in(h);
                        }
                    }
                }
            }
            replay::prof::add(replay::prof::PHASE + 7, t_in);
        }
        (synced_surfaces, synced_buffers)
    }

    /// One command, as hv_pvg_metal_submit's block does: `op` in the low half of the first word,
    /// as many 8-byte barriers as its high half says, then the arguments; the stamp in word 2.
    fn take(&mut self, ch: u32, cmd: &[u32]) {
        if cmd.len() < 3 {
            return;
        }
        let op = cmd[0] & 0xffff;
        let skip = (cmd[0] >> 16) as usize * 2;
        let args = cmd.get(3 + skip..).unwrap_or(&[]);
        let stamp = cmd[2];
        // macOS 13's exec: as 0x43, but for its resource records.
        let newer;
        self.replay.unflagged |= op == 0x37;
        let (op, args) = if op == 0x37 {
            newer = exec_from_old(args);
            (0x43, &newer[..])
        } else {
            (op, args)
        };
        let mut flight: Option<replay::PresentFlight> = None;
        match op {
            0x43 | 0x45 if args.len() >= 3 => {
                let checks = self.replay.copy_checks.len();
                let (synced_surfaces, synced_buffers) = self.prepare_exec(args);
                let f = self.replay.exec(args, synced_surfaces, synced_buffers);
                if let Some(f) = f.as_ref() {
                    let _ = self.waiter.send(f.command_buffer());
                }
                self.pending.push_back((f.map_or(Work::Done, Work::Exec), ch, stamp));
                if serial() {
                    self.drain();
                }
                // HV_PVG_COPYCHECK: this exec's copy draws checked again as soon as it completes.
                if copycheck() && self.replay.copy_checks.len() > checks {
                    let list = self.replay.copy_checks[checks..].to_vec();
                    self.check_list(list, "-now");
                }
                // At most 8 in flight: the oldest is waited for past that.
                let over = self.pending.len().saturating_sub(8);
                self.give_back(over);
                let c = &self.replay.counts;
                if c.execs % 2000 == 0 {
                    // Where the time of the last 2000 execs went, in ms (and MB hashed).
                    let take = |a: &std::sync::atomic::AtomicU64| a.swap(0, Ordering::Relaxed);
                    let ms = |ns: u64| ns / 1_000_000;
                    log(&format!(
                        "time: exec {} ms (GPU wait {}, hash {} over {} MB, copy in {}, copy out {}), present {} ms, show {} ms",
                        ms(take(&replay::EXEC_NS)), ms(take(&replay::WAIT_NS)), ms(take(&objects::HASH_NS)),
                        take(&objects::HASH_BYTES) >> 20, ms(take(&objects::COPY_IN_NS)), ms(take(&objects::COPY_OUT_NS)),
                        ms(take(&screen::PRESENT_NS)), ms(take(&screen::SHOW_NS))
                    ));
                    {
                        // Wall time and frames shown since the last line: the frame rate.
                        static LAST: std::sync::Mutex<Option<(std::time::Instant, u64)>> = std::sync::Mutex::new(None);
                        let mut last = LAST.lock().unwrap();
                        let now = (std::time::Instant::now(), self.screen.frames);
                        if let Some((t, f)) = *last {
                            let secs = now.0.duration_since(t).as_secs_f64();
                            log(&format!("rate: {:.1} s, {} frames, {:.1} fps, {:.0} execs/s", secs, now.1 - f, (now.1 - f) as f64 / secs, 2000.0 / secs));
                        }
                        *last = Some(now);
                    }
                    log(&format!("time by part: {}", replay::prof::take()));
                    {
                        let (total, (us, exec, draws, passes)) = std::mem::take(&mut self.replay.gpu);
                        log(&format!("gpu: {} ms busy; longest exec {exec}: {:.1} ms, {draws} draws, {passes} passes, first into {}", total / 1000, us as f64 / 1000.0, self.replay.longest_target));
                    }
                    log(&format!("hashed (count/changed): {}; render pipeline sets kept (all along): {}", objects::hash_sizes_line(), c.pipelines_kept));
                    {
                        // The runtime's own work since the last line (WorkCounts deltas).
                        static LAST: std::sync::Mutex<Option<metal2vulkan_runtime::WorkCounts>> = std::sync::Mutex::new(None);
                        let now = self.replay.objects.device().work_counts();
                        let mut last = LAST.lock().unwrap();
                        if let Some(l) = last.as_ref() {
                            macro_rules! d {
                                ($($f:ident),*) => { vec![$(format!("{} {}", stringify!($f), now.$f.saturating_sub(l.$f))),*].join(", ") };
                            }
                            log(&format!("runtime: {}", d!(shadow_copies, shadow_texels_copied_in, shadow_texels_first_copied_in, shadow_texels_first_copied_in_images, shadow_texels_first_copied_in_private_buffers, shadow_texels_first_copied_in_mapped_buffers, shadow_texels_first_copied_in_host_pages, shadow_texels_first_copied_in_surfaces, shadow_texels_first_copied_in_large_surfaces, shadow_texels_first_copied_in_again, shadow_texels_recopied_after_writes, shadow_texels_copied_back, shadow_copies_in_dispatched, shadow_merge_copies_dispatched, command_barriers, render_passes_begun_instances, draw_states_recorded, set_zero_writes_pushed, descriptor_keys_built, variant_pipelines_made, queue_submissions, internal_submissions, draws_dropped_still_making, draws_dropped_unmade, dispatches_dropped_still_making, ycbcr_textures_in_place, ycbcr_planes_bound, ycbcr_planes_images_bound, ycbcr_late_images)));
                        }
                        *last = Some(now);
                    }
                    let s = &self.replay.objects.stats;
                    log(&format!(
                        "{} execs, {} passes, {} draws, {} dispatches (outputs {} MB), {} failed calls; made {} functions, {}+{}+{} pipelines, {} buffers, {} textures, {} surfaces ({} failed), {} remaps, {} revived, {} objects and {} surfaces alive; {} frames, {}x{}, pointer {:?}",
                        c.execs, c.passes, c.draws, c.dispatches, c.kernel_out_bytes >> 20, c.failed_calls, s.functions, s.render, s.tile, s.compute, s.buffers, s.textures, s.surfaces, s.failed, s.remaps, s.revived,
                        self.replay.objects.live().0, self.replay.objects.live().1, self.screen.frames, self.screen.width, self.screen.height, self.lite.pointer()
                    ));
                    log(&format!("live: {}", self.replay.objects.memory()));
                }
            }
            0x25 if args.len() >= 2 => self.replay.objects.release(args[0], args[1]),
            0x28 if args.len() >= 4 => self.replay.objects.release(args[0], args[3]),
            0x20 if !args.is_empty() => self.replay.objects.release_task(args[0] >> 1),
            0x35 | 0x3e => {
                self.drain();
                self.synchronize(args)
            }
            0x34 => self.invalidate(args),
            0x3b => self.compute_info(args),
            0x25 | 0x28 | 0x3f | 0x20 => {}
            _ => {
                // A present: its frame converted on the GPU after the execs before it, shown once
                // that is done, while the next execs are recorded; else (no conversion) read on the
                // CPU from the GPU's finished work.
                let mapping = (op == 8 && args.len() >= 4).then(|| (args[3] as u64) << 32 | args[2] as u64);
                if let Some(mapping) = mapping {
                    if let Some(s) = self.replay.objects.surfaces.get_mut(&mapping) {
                        s.scanout = true;
                        s.watch_present(self.replay.counts.execs);
                        if env_on!("HV_PVG_TRACE_SIZE") {
                            eprintln!("trace: present surface {} on ch {ch} after exec {}", mapping & 0xffff_ffff, self.replay.counts.execs);
                        }
                    }
                    if copycheck() {
                        self.check_copies(mapping);
                    }
                    let gpu_fmt = self.replay.objects.surfaces.get(&mapping).is_some_and(|s| matches!(&s.fourcc.to_be_bytes(), b"RGhA" | b"BGRA" | b"l10r"));
                    if frame_log() {
                        // A surface presented again with no exec writing it since: the guest's
                        // drawing of it arrives after its present (or never).
                        static LAST: std::sync::Mutex<Option<std::collections::HashMap<u64, u64>>> = std::sync::Mutex::new(None);
                        let mut last = LAST.lock().unwrap();
                        let last = last.get_or_insert_with(Default::default);
                        let now = self.replay.counts.execs;
                        let w = self.replay.last_write.get(&mapping).copied().unwrap_or(0);
                        if let Some(&p) = last.get(&mapping) {
                            if w <= p {
                                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                                let n = N.fetch_add(1, Ordering::Relaxed) + 1;
                                if n <= 100 || n % 100 == 0 {
                                    log(&format!("stale present {n}: surface {:x} on ch {ch} at exec {now}, last written at exec {w}, last presented at exec {p}; {} pending", mapping & 0xffff_ffff, self.pending.len()));
                                }
                            }
                        }
                        last.insert(mapping, now);
                    }
                    // At most two presents in flight (each holds a frame buffer until shown):
                    // past that, the oldest is waited for (`present_wait`: every exec first).
                    if gpu_fmt && present_wait() {
                        self.drain();
                    } else if gpu_fmt {
                        let presents: Vec<usize> = self.pending.iter().enumerate().filter(|(_, (w, _, _))| matches!(w, Work::Present(_, _))).map(|(i, _)| i).collect();
                        if presents.len() >= 2 {
                            self.give_back(presents[presents.len() - 2] + 1);
                        }
                    }
                    flight = if gpu_fmt { self.replay.frame_rgba8(mapping) } else { None };
                    if flight.is_none() {
                        self.drain();
                    }
                }
                if flight.is_none() {
                    self.lite.command(cmd);
                }
                if let (Some(mapping), None) = (mapping, flight.as_ref()) {
                    match self.replay.objects.surfaces.get(&mapping) {
                        Some(s) => {
                            self.screen.present(s, &self.lite);
                            self.presented();
                        }
                        None => self.replay.objects.complain(format!("swap to unknown surface {mapping}")),
                    }
                }
                if op == 4 {
                    self.screen.cursor_glyph(args, &self.lite);
                }
                if op == 5 && args.len() >= 2 {
                    self.screen.cursor_show(args[1] & 1 != 0, &self.lite);
                }
            }
        }
        if let Some(p) = flight {
            let _ = self.waiter.send(p.command_buffer());
            self.pending.push_back((Work::Present(p, cmd.to_vec()), ch, stamp));
        } else if !matches!(op, 0x43 | 0x45) || args.len() < 3 {
            if self.pending.is_empty() {
                self.lite.complete(ch, stamp);
            } else {
                self.pending.push_back((Work::Done, ch, stamp));
            }
        }
        self.give_back(0);
    }

    /// The guest asks to see what the GPU made: `{task, count, refs}`.
    fn synchronize(&mut self, a: &[u32]) {
        if a.len() < 2 || a.len() < 2 + a[1] as usize {
            return;
        }
        let task = a[0];
        let refs: Vec<u32> = a[2..2 + a[1] as usize].to_vec();
        let wanted: Vec<u32> = refs
            .into_iter()
            .filter(|&r| {
                if !self.replay.objects.known(task, r).is_some_and(|o| o.guest_backed && o.host_valid) {
                    return false;
                }
                // Only into the pages it was mapped from (Replay::moved).
                let there = !self.replay.unflagged || self.replay.objects.known(task, r).is_none_or(|o| o.mapping.is_none()) || self.replay.objects.object_in_place(task, r);
                if !there {
                    eprintln!("hengevm: pvg-vk: synchronize task {task}: ref {r} is no longer in the pages it was mapped from");
                }
                there
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let Some(cb) = self.replay.command_buffer() else { return };
        let mut blit: Option<BlitCommandEncoder> = None;
        for &r in &wanted {
            self.replay.page_down(task, r, &cb, &mut blit);
            if let Some(o) = self.replay.objects.known(task, r) {
                o.guest_stale = false;
            }
        }
        if let Some(b) = blit {
            let _ = b.end_encoding();
        }
        self.replay.finish(cb);
        for r in wanted {
            if let Some(o) = self.replay.objects.known(task, r) {
                o.copy_out();
            }
        }
    }

    /// macOS 13 asks for a compute pipeline's limits with a command of its own (later systems with an info
    /// encoder): `{task, ref, one past the last key it knows, room for pairs, u64 task offset}`. The answer is
    /// {key, value} pairs there, zeros after the last.
    fn compute_info(&mut self, a: &[u32]) {
        if a.len() < 6 {
            return;
        }
        let (task, r, keys, room, at) = (a[0], a[1], a[2], a[3] as usize, (a[5] as u64) << 32 | a[4] as u64);
        let (threads, width) = match self.replay.objects.made(task, r) {
            objects::Made::Compute(p) => (p.max_total_threads_per_threadgroup() as u32, p.thread_execution_width() as u32),
            _ => {
                self.replay.objects.complain(format!("compute info: ref {r} is no compute pipeline"));
                (512, 32)
            }
        };
        let mut out: Vec<u8> = Vec::new();
        for (key, value) in [(1u32, threads), (3, width), (4, 0)].into_iter().filter(|&(k, _)| k < keys).take(room) {
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        if out.len() / 8 < room {
            out.extend_from_slice(&[0; 8]);
        }
        if !self.lite.task_write(task, at, &out) {
            self.replay.objects.complain(format!("compute info: task {task} offset {at:#x} not mapped"));
        }
    }

    /// `{task, count, {ref, host invalid, host valid, guest invalid, guest valid}}`.
    fn invalidate(&mut self, a: &[u32]) {
        if a.len() < 2 || a.len() < 2 + a[1] as usize * 2 {
            return;
        }
        for i in 0..a[1] as usize {
            let (r, flags) = (a[2 + i * 2], a[3 + i * 2].to_le_bytes());
            if let Some(o) = self.replay.objects.known(a[0], r) {
                if flags[2] != 0 {
                    o.guest_stale = true;
                }
                if flags[3] != 0 {
                    o.guest_stale = false;
                }
                if flags[0] != 0 {
                    o.host_valid = false;
                }
                if flags[1] != 0 {
                    o.host_valid = true;
                }
            }
        }
    }
}

/// The arguments of macOS 13's exec (op 0x37) as those of 0x43. Its resource records are 24 bytes: the ref, four
/// bytes as an invalidate's (clear host valid, set host valid, clear guest valid, set guest valid), 16 unused.
fn exec_from_old(a: &[u32]) -> Vec<u32> {
    if a.len() < 3 {
        return a.to_vec();
    }
    let n = a[1] as usize;
    let Some(rest) = n.checked_mul(6).and_then(|w| a.get(3 + w..)) else { return vec![a[0], 0, 0] };
    let mut out = a[..3].to_vec();
    for r in a[3..3 + n * 6].chunks_exact(6) {
        let ops = r[1].to_le_bytes();
        out.push(r[0]);
        out.push((ops[0] != 0) as u32 | ((ops[2] != 0) as u32) << 1);
    }
    out.extend_from_slice(rest);
    out
}

/// `hv_pvg_metal_create`: a replayer on the system's Vulkan device, or NULL (pvg_lite then
/// completes every command itself and nothing is drawn).
#[unsafe(no_mangle)]
pub extern "C" fn hv_pvg_metal_create(lite: *mut HvPvgLite) -> *mut Replayer {
    let mut options = DeviceOptions::default();
    let cache = std::env::var("HV_PVG_VK_CACHE").unwrap_or_else(|_| "/data/local/tmp/henge/vkcache".into());
    options.shader_cache = ShaderCacheOptions::in_directory(cache);
    options.shader_cache.memory_capacity = 48 << 20;
    options.shader_cache.capacity = 1 << 30;
    if !env_on!("HV_PVG_NO_SWAPCHAIN") {
        options.instance_extensions.push(std::ffi::CString::new("VK_KHR_surface").unwrap());
        #[cfg(target_os = "android")]
        options.instance_extensions.push(std::ffi::CString::new("VK_KHR_android_surface").unwrap());
        options.optional_device_extensions.push(std::ffi::CString::new("VK_KHR_swapchain").unwrap());
    }
    // GPU times from the host's clock: no timestamp queries reset, written and read back for every
    // command buffer (hundreds a second). Only the stats line's "gpu busy" reads them (the window
    // each exec ran in, then); HV_PVG_GPU_TIMESTAMPS=1 measures on the GPU again.
    options.gpu_times_from_host = !env_on!("HV_PVG_GPU_TIMESTAMPS");
    // Adreno has no fragment interlock: CoreAnimation's in-place copies (`inplace_copy_lph`, a texture
    // written in a raster order group, which backdrop blurs and vibrancy then sample) compile unordered
    // rather than not at all. The draws that use them rarely overlap within a pixel.
    options.policy.raster_order_groups = RasterOrderGroupPolicy::Unordered;
    // Drivers with neither rasterization-order access nor the interlock (Xclipse, PowerVR, some Adreno ones):
    // CoreAnimation's blends that read the color attachment are ordered by barriers between draws,
    // where they would not compile at all. HV_PVG_FETCH_REFUSE: as before.
    if !env_on!("HV_PVG_FETCH_REFUSE") {
        options.policy.framebuffer_fetch = FramebufferFetchPolicy::BetweenDraws;
    }
    // HV_PVG_WITHHOLD=<feature>,...: this GPU as one without them, to see on one phone what another
    // draws (names of metal2vulkan's VkFeature).
    if let Ok(names) = std::env::var("HV_PVG_WITHHOLD") {
        for name in names.split(',').filter(|n| !n.is_empty()) {
            match VkFeature::ALL.iter().find(|f| format!("{f:?}") == name) {
                Some(f) => {
                    options.withheld_features.insert(*f);
                }
                None => log(&format!("HV_PVG_WITHHOLD: no feature {name}")),
            }
        }
        log(&format!("without {:?}", options.withheld_features));
    }
    // How long a draw waits for its pipeline before it runs nothing (4.5 s by default). The phone's
    // driver compiles slowly while the guest's CPUs hold the cores, and CoreAnimation keeps what a
    // dropped draw left out (a layer drawn once). HV_PVG_PIPELINE_WAIT_MS sets it.
    let wait_ms: u64 = std::env::var("HV_PVG_PIPELINE_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(4500);
    options.policy.pipeline_creation_wait = std::time::Duration::from_millis(wait_ms);
    options.policy.pipeline_commit_wait = std::time::Duration::from_millis(wait_ms);
    // HV_PVG_SHADOW_LOG: every texture the runtime shadows (copies in and back around its uses),
    // with why, rather than the first alone.
    if env_on!("HV_PVG_SHADOW_LOG") {
        options.announce_each.insert(metal2vulkan_runtime::Degradation::ShadowedTexture);
    }
    let custom_loader = std::env::var("HV_PVG_VK_LOADER").ok().filter(|s| !s.is_empty());
    if let Some(ref loader_path) = custom_loader {
        log(&format!("trying custom Vulkan loader: {loader_path}"));
        options.loader = Some(std::path::PathBuf::from(loader_path));
    }
    let device = match Device::system_default_with(&options) {
        Ok(d) => d,
        Err(e) if custom_loader.is_some() => {
            log(&format!("custom Vulkan driver failed ({e}); falling back to system default"));
            options.loader = None;
            match Device::system_default_with(&options) {
                Ok(d) => d,
                Err(_) if !options.instance_extensions.is_empty() => {
                    options.instance_extensions.clear();
                    options.optional_device_extensions.clear();
                    match Device::system_default_with(&options) {
                        Ok(d) => d,
                        Err(e2) => {
                            log(&format!("no Vulkan device ({e2}); nothing is drawn"));
                            return std::ptr::null_mut();
                        }
                    }
                }
                Err(e2) => {
                    log(&format!("no Vulkan device ({e2}); nothing is drawn"));
                    return std::ptr::null_mut();
                }
            }
        }
        Err(_) if !options.instance_extensions.is_empty() => {
            options.instance_extensions.clear();
            options.optional_device_extensions.clear();
            match Device::system_default_with(&options) {
                Ok(d) => d,
                Err(e2) => {
                    log(&format!("no Vulkan device ({e2}); nothing is drawn"));
                    return std::ptr::null_mut();
                }
            }
        }
        Err(e) => {
            log(&format!("no Vulkan device ({e}); nothing is drawn"));
            return std::ptr::null_mut();
        }
    };
    let desc = &device.properties().description;
    log(&format!("drawing on {} (driver: {:?} ver {}, api {}.{})",
        device.name(), desc.driver_id, desc.driver_version,
        desc.api_version.major, desc.api_version.minor));
    if guest::ram().is_none() {
        log("guest RAM is not a memfd (HV_RAM_FILE=memfd): no buffer or surface can be made, so nothing is drawn");
    }
    let replay = match Replay::new(Objects::new(Lite(lite), device)) {
        Ok(r) => r,
        Err(e) => {
            log(&e);
            return std::ptr::null_mut();
        }
    };
    let gpu_frames = Arc::new(AtomicU64::new(0));
    let (tx, rx) = channel();
    // The waiter: waits for each command buffer the worker commits, in order, and wakes the worker.
    let (wtx, wrx) = channel::<metal2vulkan_runtime::CommandBuffer>();
    {
        let tx = tx.clone();
        let _ = thread::Builder::new().name("hengevm.gpuwait".into()).spawn(move || {
            while let Ok(cb) = wrx.recv() {
                let _ = cb.wait_until_completed();
                if tx.send(Job::GpuDone).is_err() {
                    break;
                }
            }
        });
    }
    let window = Window::default();
    window.init_swapchain(replay.objects.device().clone(), replay.queue());
    let redraw_queued = Arc::new(AtomicBool::new(false));
    let worker =
        Worker { waiter: wtx, pending: Default::default(), lite: Lite(lite), replay, screen: Screen::new(window.clone()), gpu_frames: gpu_frames.clone(), redraw_queued: redraw_queued.clone() };
    let Ok(thread) = thread::Builder::new().name("hengevm.pvg".into()).spawn(move || worker.run(rx)) else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(Replayer { work: tx, gpu_frames, window, redraw_queued, thread: Some(thread) }))
}

/// `hv_pvg_metal_destroy` (Henge 0.3, when a Mac stops): the worker takes what is queued, ends as the
/// queue closes, and is joined; its device, objects and window go with it.
///
/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`, and nothing uses it after this.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_destroy(m: *mut Replayer) {
    if m.is_null() {
        return;
    }
    let mut r = unsafe { Box::from_raw(m) };
    r.window.set(0);
    let thread = r.thread.take();
    let _ = r.work.send(Job::Quit);
    drop(r); // the worker's loop ends (and with it the waiter's channel)
    if let Some(t) = thread {
        let _ = t.join();
    }
}

/// `hv_pvg_metal_submit`: takes the command (pvg_lite's malloc'd copy, freed here) to the worker.
///
/// # Safety
/// `m` comes from `hv_pvg_metal_create`; `cmd` is a malloc'd block of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_submit(m: *mut Replayer, _lite: *mut HvPvgLite, ch: u32, cmd: *mut u32, len: u32) {
    let words = unsafe { std::slice::from_raw_parts(cmd, len as usize / 4) }.to_vec();
    unsafe { libc::free(cmd.cast()) };
    if let Some(r) = unsafe { m.as_ref() } {
        let _ = r.work.send(Job::Command { channel: ch, words });
    }
}

/// The machine is paused to be saved: waits until everything submitted is done and given back. Not to be
/// called with a lock the command's end takes (pvg_lite's).
///
/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_quiesce(m: *mut Replayer) {
    if let Some(r) = unsafe { m.as_ref() } {
        let (tx, rx) = channel();
        if r.work.send(Job::Quiesce(tx)).is_ok() {
            let _ = rx.recv();
        }
    }
}

/// What only the GPU holds, as a malloc'd block the caller frees; nonzero when it could not be had.
///
/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`; `out` and `len` take the block.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_save(m: *mut Replayer, out: *mut *mut u8, len: *mut usize) -> i32 {
    unsafe {
        *out = std::ptr::null_mut();
        *len = 0;
    }
    let Some(r) = (unsafe { m.as_ref() }) else { return 0 };
    let (tx, rx) = channel();
    if r.work.send(Job::Save(tx)).is_err() {
        return -1;
    }
    let Ok(blob) = rx.recv() else { return -1 };
    let p = unsafe { libc::malloc(blob.len().max(1)) }.cast::<u8>();
    if p.is_null() {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(blob.as_ptr(), p, blob.len());
        *out = p;
        *len = blob.len();
    }
    0
}

/// The other way round, once the guest's memory and pvg_lite's state are back. Never fails the resume: what
/// is missing is drawn again.
///
/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`; `blob` holds `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_load(m: *mut Replayer, blob: *const u8, len: usize) -> i32 {
    if let Some(r) = unsafe { m.as_ref() }.filter(|_| !blob.is_null() && len > 0) {
        let (tx, rx) = channel();
        if r.work.send(Job::Load(unsafe { std::slice::from_raw_parts(blob, len) }.to_vec(), tx)).is_ok() {
            let _ = rx.recv();
        }
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn hv_pvg_metal_snapshot(_m: *mut Replayer, _bgra: *mut u8, _w: u32, _h: u32) -> i32 {
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn hv_pvg_metal_frame(_m: *mut Replayer, _pixels: *mut *const u8, _w: *mut u32, _h: *mut u32) -> i32 {
    -1
}

/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_unmap(m: *mut Replayer, mapping: u32) {
    if let Some(r) = unsafe { m.as_ref() } {
        let _ = r.work.send(Job::Unmap(mapping));
    }
}

/// The pointer moved (the display's doorbell): the frame is shown again with it where it is now.
///
/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_cursor_moved(m: *mut Replayer) {
    if let Some(r) = unsafe { m.as_ref() } {
        if !r.redraw_queued.swap(true, Ordering::Relaxed) {
            let _ = r.work.send(Job::Show);
        }
    }
}

/// Android: `layer` is the app's `ANativeWindow *`, or NULL. Once a NULL has returned, nothing draws
/// to the old window any more and the app may release it.
///
/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`; `layer` is NULL or a live `ANativeWindow`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_set_layer(m: *mut Replayer, layer: *mut std::ffi::c_void) {
    if let Some(r) = unsafe { m.as_ref() } {
        r.window.set(layer as usize);
        if !layer.is_null() {
            let _ = r.work.send(Job::Show);
        }
    }
}

/// # Safety
/// `m` is NULL or comes from `hv_pvg_metal_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hv_pvg_metal_gpu_frames(m: *mut Replayer) -> u64 {
    unsafe { m.as_ref() }.map_or(0, |r| r.gpu_frames.load(Ordering::Relaxed))
}

/// HV_PVG_COPYCHECK: each display surface as presented (last, the one before), by surface.
static COPY_SNAP: std::sync::Mutex<Option<std::collections::HashMap<u64, (Vec<u8>, Vec<u8>)>>> = std::sync::Mutex::new(None);

/// HV_PVG_COPYCHECK (debugging): copy-forward draws are checked at each present.
fn copycheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on!("HV_PVG_COPYCHECK"))
}

/// Debugging: while the file `pvg-serial` is in the app's files folder, each exec is waited for
/// before the next is taken, so nothing on the GPU overlaps.
fn serial() -> bool {
    toggle("pvg-serial")
}

/// Debugging: whether the file `name` is in the app's files folder (looked at twice a second).
/// Disabled in release unless `HV_PVG_DEBUG_TOGGLES` is set to avoid unnecessary filesystem stats.
pub(crate) fn toggle(name: &'static str) -> bool {
    if !env_on!("HV_PVG_DEBUG_TOGGLES") {
        return false;
    }
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| {
        std::env::var_os("HV_PVG_VK_CACHE")
            .and_then(|p| std::path::PathBuf::from(p).parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::path::PathBuf::from("/data/local/tmp/henge"))
    });
    static STATE: std::sync::Mutex<Option<std::collections::HashMap<&'static str, (std::time::Instant, bool)>>> = std::sync::Mutex::new(None);
    let mut st = STATE.lock().unwrap();
    let st = st.get_or_insert_with(Default::default);
    if let Some(&(t, on)) = st.get(name) {
        if t.elapsed() < std::time::Duration::from_millis(500) {
            return on;
        }
    }
    let on = dir.join(name).exists();
    st.insert(name, (std::time::Instant::now(), on));
    on
}

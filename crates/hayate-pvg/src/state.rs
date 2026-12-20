//! Saving and resuming a running Mac (henge-next's host/state.c): what only the GPU holds. Everything
//! else is made again from the guest's memory at its first use, as after any release.
//!
//! - Display surfaces (the GPU draws them and the screen reads them, so their guest pages are never
//!   written): put into their guest pages while the machine is paused, before its memory is saved.
//! - Textures and heaps in the GPU's own memory whose guest pages do not hold the same: in the blob.
//! - Functions the guest released before their pipeline's first use (`Objects::graveyard`), the
//!   pointer's picture and the surface on the screen: in the blob.

use crate::objects::{Made, copy_to_guest};
use crate::{Work, Worker, log};
use metal2vulkan::metal::format::{block_extent, byte_format, is_depth_stencil};
use metal2vulkan::metal::TextureType;
use metal2vulkan_runtime::{BlitOption, Buffer, Origin, ResourceOptions, Size, StorageMode, Texture};

const MAGIC: u32 = 0x3147_5648; // "HVG1"
/// What one command buffer copies at most (its staging memory is host memory on top of the guest's).
const BATCH: u64 = 64 << 20;
/// The blob's limit: host/state.c takes 1 GB at most.
const MOST: usize = 768 << 20;

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u64()?;
        self.take(usize::try_from(n).ok()?)
    }
}

/// One object's GPU memory: a texture, or a heap's buffer over all of it.
#[derive(Clone)]
enum Held {
    Texture(Texture),
    Whole(Buffer),
}

/// A slice of a level in the saved bytes.
struct Part {
    slice: u64,
    level: u64,
    size: Size,
    at: u64,
    row: u64,
    image: u64,
}

/// A texture's slices and levels one after the other, and their bytes in all; none where a blit does not reach it.
fn parts(t: &Texture) -> Option<(Vec<Part>, u64)> {
    let pf = t.pixel_format();
    if t.sample_count() > 1 || t.storage_mode() == StorageMode::Memoryless || is_depth_stencil(pf) {
        return None;
    }
    let bytes = byte_format(pf)?.block()?.size as u64;
    let [bw, bh] = block_extent(pf).unwrap_or([1, 1]).map(u64::from);
    let faces = if matches!(t.texture_type(), TextureType::Cube | TextureType::CubeArray) { 6 } else { 1 };
    let (mut v, mut at) = (Vec::new(), 0u64);
    for slice in 0..t.array_length().max(1) * faces {
        for level in 0..t.mipmap_level_count().max(1) {
            let d = |n: u64| (n >> level).max(1);
            let size = Size::new(d(t.width()), d(t.height()), d(t.depth()));
            let row = d(t.width()).div_ceil(bw) * bytes;
            let image = row * d(t.height()).div_ceil(bh);
            v.push(Part { slice, level, size, at, row, image });
            at = (at + image * d(t.depth())).next_multiple_of(16);
        }
    }
    Some((v, at))
}

impl Held {
    fn length(&self) -> Option<u64> {
        match self {
            Held::Texture(t) => parts(t).map(|p| p.1),
            Held::Whole(b) => Some(b.length()),
        }
    }
}

impl Worker {
    /// `to_host`: each of `what`'s bytes into `stage` at its offset; else the other way round.
    fn copy_held(&mut self, what: &[(Held, u64)], stage: &Buffer, to_host: bool) -> bool {
        let Some(cb) = self.replay.command_buffer() else { return false };
        let Ok(mut b) = cb.blit_command_encoder() else { return false };
        let mut good = true;
        for (held, base) in what {
            match held {
                Held::Whole(w) => {
                    let r = if to_host { b.copy_from_buffer_to_buffer(w, 0, stage, *base, w.length()) } else { b.copy_from_buffer_to_buffer(stage, *base, w, 0, w.length()) };
                    good &= r.is_ok();
                }
                Held::Texture(t) => {
                    for p in parts(t).map(|p| p.0).unwrap_or_default() {
                        let r = if to_host {
                            b.copy_from_texture_to_buffer(t, p.slice, p.level, Origin::new(0, 0, 0), p.size, stage, base + p.at, p.row, p.image, BlitOption::None)
                        } else {
                            b.copy_from_buffer_to_texture(stage, base + p.at, p.row, p.image, p.size, t, p.slice, p.level, Origin::new(0, 0, 0), BlitOption::None)
                        };
                        if let Err(e) = r {
                            self.replay.objects.complain(format!("state: {:?} {}x{}: {e}", t.pixel_format(), t.width(), t.height()));
                            good = false;
                        }
                    }
                }
            }
        }
        good &= b.end_encoding().is_ok();
        self.replay.finish(cb);
        good
    }

    fn stage(&mut self, length: u64) -> Option<Buffer> {
        match self.replay.objects.device().new_buffer(length.max(16), ResourceOptions::shared()) {
            Ok(b) => Some(b),
            Err(e) => {
                self.replay.objects.complain(format!("state: {} MB to copy through: {e}", length >> 20));
                None
            }
        }
    }

    /// The machine is paused and its memory about to be saved: every command given back, and the display
    /// surfaces' pictures in their guest pages.
    pub(crate) fn quiesce(&mut self) {
        self.drain();
        debug_assert!(!self.pending.iter().any(|(w, _, _)| !matches!(w, Work::Done)));
        let ids: Vec<u64> = self.replay.objects.surfaces.iter().filter(|(_, s)| s.scanout).map(|(&m, _)| m).collect();
        let mut kept = 0;
        for m in ids {
            if !self.replay.objects.surface_in_place(m) {
                continue;
            }
            let Some(s) = self.replay.objects.surfaces.get(&m) else { continue };
            let Some(t) = s.present_texture.clone().or_else(|| s.textures.iter().find(|(p, _, _)| *p == 0).map(|(_, _, t)| t.clone())) else { continue };
            let (row, first, mapping) = (s.row, s.first, s.mapping.clone());
            let length = row * t.height();
            if (first + length) as usize > mapping.len {
                continue;
            }
            let Some(stage) = self.stage(length) else { continue };
            let Some(cb) = self.replay.command_buffer() else { continue };
            let Ok(mut b) = cb.blit_command_encoder() else { continue };
            let r = b.copy_from_texture_to_buffer(&t, 0, 0, Origin::new(0, 0, 0), Size::new(t.width(), t.height(), 1), &stage, 0, row, length, BlitOption::None);
            let _ = b.end_encoding();
            self.replay.finish(cb);
            match (r, stage.contents()) {
                (Ok(()), Some(p)) => {
                    copy_to_guest(&mapping, first as usize, unsafe { std::slice::from_raw_parts(p.as_ptr(), length as usize) });
                    kept += 1;
                }
                (Err(e), _) => self.replay.objects.complain(format!("state: surface {m}: {e}")),
                _ => {}
            }
        }
        log(&format!("state: {kept} display surfaces put into the guest's memory"));
    }

    pub(crate) fn save(&mut self) -> Vec<u8> {
        let t0 = std::time::Instant::now();
        let mut out = Out::default();
        out.u32(MAGIC);
        out.u32(self.replay.unflagged as u32);
        out.u64(self.screen.presenting);
        self.screen.save_cursor(&mut out.0);
        let graves = self.replay.objects.graves();
        out.u32(graves.len() as u32);
        for (task, r, bytes) in &graves {
            out.u32(*task);
            out.u32(*r);
            out.bytes(bytes);
        }
        let functions = out.0.len();

        let mut list: Vec<(u32, u32, u32, Held, u64)> = Vec::new();
        let (mut skipped, mut total) = (0u32, 0usize);
        for (task, r, stale, made, whole) in self.replay.objects.only_on_gpu() {
            let held = match (made, whole) {
                (_, Some(b)) => Held::Whole(b),
                (Made::Texture(t), None) => Held::Texture(t),
                _ => continue,
            };
            match held.length() {
                Some(n) if total + (n as usize) < MOST => {
                    total += n as usize;
                    list.push((task, r, stale as u32, held, n));
                }
                _ => skipped += 1,
            }
        }
        // Parents before what is made of them is the load's own work (`Objects::get`); the order is the refs'.
        list.sort_by_key(|e| (e.0, e.1));
        let (mut i, mut kept, mut empty) = (0, 0u32, 0u32);
        while i < list.len() {
            let (mut what, mut at, from) = (Vec::new(), 0u64, i);
            while i < list.len() && (what.is_empty() || at + list[i].4 <= BATCH) {
                what.push((list[i].3.clone(), at));
                at = (at + list[i].4).next_multiple_of(256);
                i += 1;
            }
            let Some(stage) = self.stage(at) else { break };
            if !self.copy_held(&what, &stage, true) {
                skipped += what.len() as u32;
                continue;
            }
            let Some(p) = stage.contents() else { break };
            for ((_, at), e) in what.iter().zip(&list[from..i]) {
                let b = unsafe { std::slice::from_raw_parts(p.as_ptr().add(*at as usize), e.4 as usize) };
                let zero = b.iter().all(|&x| x == 0);
                out.u32(1);
                out.u32(e.0);
                out.u32(e.1);
                out.u32(e.2 | (zero as u32) << 1);
                out.u64(e.4);
                if zero {
                    empty += 1;
                } else {
                    out.0.extend_from_slice(b);
                }
                kept += 1;
            }
        }
        out.u32(0);
        log(&format!(
            "state: {kept} textures and heaps ({empty} empty, {skipped} left out), {} MB; {} released functions, {} KB; {:.0} ms",
            (out.0.len() - functions) >> 20, graves.len(), functions >> 10, t0.elapsed().as_secs_f64() * 1e3
        ));
        out.0
    }

    /// The other way round, in a new process, with the guest's memory and pvg_lite's state back. What does not
    /// fit is left to be made and drawn again.
    pub(crate) fn load(&mut self, blob: &[u8]) {
        let t0 = std::time::Instant::now();
        match self.load_of(blob) {
            Some((n, missed)) => log(&format!("state: {n} textures and heaps back, {missed} not; {:.0} ms", t0.elapsed().as_secs_f64() * 1e3)),
            None => log("state: the GPU's part of the state is cut short"),
        }
    }

    fn load_of(&mut self, blob: &[u8]) -> Option<(u32, u32)> {
        let mut r = In(blob);
        if r.u32()? != MAGIC {
            return None;
        }
        self.replay.unflagged = r.u32()? != 0;
        let shown = r.u64()?;
        let cursor = r.bytes()?;
        self.screen.load_cursor(cursor);
        for _ in 0..r.u32()? {
            let (task, f) = (r.u32()?, r.u32()?);
            let bytes = r.bytes()?;
            self.replay.objects.add_grave(task, f, bytes);
        }
        // The picture first: the rest may take a moment.
        if shown != 0 && self.replay.objects.show_surface(shown) {
            if let Some(s) = self.replay.objects.surfaces.get(&shown) {
                self.screen.presenting = shown;
                self.screen.present(s, &self.lite);
            }
        }
        let (mut n, mut missed) = (0, 0);
        let mut batch: Vec<(u32, u32, bool, Held, Option<&[u8]>, u64)> = Vec::new();
        let mut size = 0u64;
        loop {
            let more = r.u32()? != 0;
            if more {
                let (task, rf, flags, length) = (r.u32()?, r.u32()?, r.u32()?, r.u64()?);
                let bytes = if flags & 2 != 0 { None } else { Some(r.take(length as usize)?) };
                let objects = &mut self.replay.objects;
                let held = match objects.made(task, rf) {
                    Made::Texture(t) => Some(Held::Texture(t)),
                    Made::Heap(_) | Made::LazyHeap(_) => {
                        objects.heap(task, rf);
                        objects.known(task, rf).and_then(|o| o.heap_whole.clone()).map(Held::Whole)
                    }
                    _ => None,
                };
                match held.filter(|h| h.length() == Some(length)) {
                    Some(h) => {
                        batch.push((task, rf, flags & 1 != 0, h, bytes, length));
                        size += length.next_multiple_of(256);
                    }
                    None => missed += 1,
                }
            }
            if !batch.is_empty() && (!more || size >= BATCH) {
                let stage = self.stage(size)?;
                let p = stage.contents()?;
                let mut what = Vec::new();
                let mut at = 0u64;
                for (_, _, _, h, bytes, length) in &batch {
                    let to = unsafe { p.as_ptr().add(at as usize) };
                    match bytes {
                        Some(b) => unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), to, b.len()) },
                        None => unsafe { std::ptr::write_bytes(to, 0, *length as usize) },
                    }
                    what.push((h.clone(), at));
                    at = (at + length).next_multiple_of(256);
                }
                let good = self.copy_held(&what, &stage, false);
                for (task, rf, stale, ..) in batch.drain(..) {
                    if let Some(o) = self.replay.objects.known(task, rf).filter(|_| good) {
                        o.host_valid = true;
                        o.guest_stale = stale;
                        n += 1;
                    } else {
                        missed += 1;
                    }
                }
                size = 0;
            }
            if !more {
                return Some((n, missed));
            }
        }
    }
}

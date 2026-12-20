//! The guest's GPU objects, made on the device the first time a command names them (pvg_metal.m's
//! `object:task:`): each task has an object list, an array of 12-byte entries
//! `{u8 type | u24 size << 8, u64 offset}` in its memory, and a command names an object by its index
//! (ref). A ref whose entry changed is a new object.

use crate::guest::{Mapping, PAGE};
use crate::lite::Lite;
use crate::pipeline::{self, ColorAttachment, Pipeline};
use metal2vulkan::bind::SamplerDescriptor;
use metal2vulkan::metal::{BindingAccess, BindingType};
use metal2vulkan::metal::{
    BlendFactor, BlendOperation, ColorWriteMask, CompareFunction, PixelFormat, SamplerAddressMode, SamplerBorderColor,
    SamplerMinMagFilter, SamplerMipFilter, StencilOperation, TextureSwizzle, TextureSwizzleChannels, TextureType, TextureUsage,
    VertexFormat,
};
use metal2vulkan::metal::state::{DepthStencilDescriptor, StencilDescriptor};
use metal2vulkan::pipeline::{
    ColorAttachmentDescriptor, ComputePipelineDescriptor, RenderPipelineDescriptor, StageSource, TileRenderPipelineDescriptor,
    VertexAttributeDescriptor, VertexBufferLayoutDescriptor, VertexDescriptor,
};
use metal2vulkan_runtime::{
    IoSurfacePlane, IoSurfaceYCbCr, SurfaceYCbCrMatrix,
    Buffer, ComputePipelineState, DepthStencilState, Device, Fence, Function, Heap, HeapDescriptor, HeapType, HostMemory,
    PipelineOptions, RenderPipelineState, ResourceOptions, SamplerState, Texture, TextureDescriptor,
};
use std::collections::{BTreeSet, HashMap};
use std::ptr::NonNull;

pub const OBJ_BUFFER: u32 = 1;
pub const OBJ_TEXTURE: u32 = 2;
/// A texture of which the guest has the first level only (macOS 13): the host makes the others from it.
pub const OBJ_TEXTURE_MIPMAPPED: u32 = 3;
pub const OBJ_FUNCTION: u32 = 6;
pub const OBJ_SERIALIZED: u32 = 7;
pub const OBJ_LINEAR_TEXTURE: u32 = 8;
pub const OBJ_MAPPED_TEXTURE: u32 = 0xb;

#[derive(Clone)]
pub enum Made {
    Function(Function),
    Render(RenderPipelineState),
    Compute(ComputePipelineState),
    Buffer(Buffer),
    Texture(Texture),
    Sampler(SamplerState),
    DepthStencil(DepthStencilState),
    Heap(Heap),
    /// Heap not yet materialized on Vulkan until a heap buffer or `info 463` needs it.
    LazyHeap(u64),
    Fence(Fence),
    /// Not made: a kind this replayer does not make yet, or one that failed (said once).
    Nothing,
}

/// Where a texture lies in guest memory (the guest's layout table), to copy it in and out.
#[derive(Clone, Default)]
pub struct TexLayout {
    pub mips: u32,
    pub slices: u32,
    pub base: u64,
    pub stride: u64,
    pub block_h: u8,
    /// 36 bytes per mip: offset u64 at 0, row u64 at 0x10, width, height, depth u32 at 0x18.
    pub table: Vec<u8>,
    /// The levels after these are made from the first one whenever it comes in.
    pub generate: bool,
}

pub struct Object {
    entry: [u32; 3],
    pub made: Made,
    /// The object's guest pages, mapped: a buffer's bytes, a heap's or a private texture's copy.
    pub mapping: Option<std::sync::Arc<Mapping>>,
    pub pages: Vec<u32>,
    pub vpage: u32,
    pub length: u64,
    /// A buffer over `mapping` (a plain buffer's object, or the guest copy of a heap or texture).
    pub guest_copy: Option<Buffer>,
    pub plain_buffer: bool,
    /// The GPU has its own memory for this object, filled from and written back to the guest's.
    pub guest_backed: bool,
    pub host_valid: bool,
    pub guest_stale: bool,
    pub parent: Option<u32>,
    pub tex: Option<TexLayout>,
    /// A heap's buffer over all of it.
    pub heap_whole: Option<Buffer>,
    /// A texture over a display surface: the surface's mapping id.
    pub surface: Option<u64>,
    /// A plain buffer's guest pages as last synced with its copy ([`guest_hash`]), or `None` when
    /// the GPU copy was modified outside `copy_in` (e.g. `write_guest` or `remap`) and must resync.
    pub synced: Option<u64>,
    /// Bumped whenever [`Object::copy_out`] writes GPU output back to guest pages.
    pub copy_out_gen: u64,
    /// Consecutive execs where guest pages did not change, and when the last hash ran.
    pub quiet: u32,
    pub checked: Option<std::time::Instant>,
    /// Cached linear textures (`tag 9 | 0x37`) over this plain buffer: `(offset, row, descriptor, texture)`.
    pub linear_textures: Vec<(u64, u64, TextureDescriptor, Texture)>,
    /// Consecutive execs where guest pages changed (used to fuse hash + copy into one pass).
    pub hot: u8,
    /// A pipeline's label (HV_PVG_PASSDUMP's index).
    pub label: Option<String>,
    /// A render pipeline's colors it writes (a write mask with a channel), a bit per index.
    pub color_writes: Option<u8>,
    /// A render pipeline's color attachments with a declared pixel format (even if write_mask is 0).
    pub color_bound: Option<u8>,
    /// A render pipeline whose fragment function is the window server's `SimpleTextureFragment`
    /// (its frame's copy of the last one's rects, `Replay`'s copy blits).
    pub simple_texture: bool,
    /// A compute pipeline's buffer indices its kernel may write.
    pub kernel_writes: std::sync::Arc<[u32]>,
    /// The same of its texture indices.
    pub kernel_texture_writes: std::sync::Arc<[u32]>,
    /// A function's library as the guest gave it (kept for `graveyard`: the guest's pages may be gone by then).
    library: Option<std::sync::Arc<[u8]>>,
}

impl Object {
    /// The guest's object type (`OBJ_*`).
    pub fn entry_type(&self) -> u32 {
        self.entry[0] & 0xff
    }

    fn new(entry: [u32; 3]) -> Object {
        Object {
            entry,
            made: Made::Nothing,
            mapping: None,
            pages: Vec::new(),
            vpage: 0,
            length: 0,
            guest_copy: None,
            plain_buffer: false,
            guest_backed: false,
            host_valid: false,
            guest_stale: false,
            parent: None,
            tex: None,
            heap_whole: None,
            surface: None,
            synced: None,
            copy_out_gen: 0,
            quiet: 0,
            checked: None,
            linear_textures: Vec::new(),
            hot: 0,
            label: None,
            color_writes: None,
            color_bound: None,
            simple_texture: false,
            kernel_writes: Vec::new().into(),
            kernel_texture_writes: Vec::new().into(),
            library: None,
        }
    }

    /// Checks whether a plain buffer's guest pages differ from its GPU copy, returning the new
    /// fingerprint when a copy is needed.
    pub fn needs_copy_in(&mut self) -> Option<u64> {
        self.needs_copy_in_flagged(true)
    }

    /// [`Object::needs_copy_in`], backing off repeated hashes of large static buffers when
    /// `!guest_wrote` (the exec's resource flags did not mark the buffer as CPU-written).
    pub fn needs_copy_in_flagged(&mut self, guest_wrote: bool) -> Option<u64> {
        if let (true, Some(b), Some(m)) = (self.plain_buffer, &self.guest_copy, &self.mapping) {
            if is_copy(b, m) {
                static NO_QUIET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                let no_quiet = *NO_QUIET.get_or_init(|| env_on!("HV_PVG_NO_QUIET"));
                if !no_quiet && !guest_wrote && self.synced.is_some() && self.quiet >= 16 && m.len >= (512 << 10) {
                    let quiet_ms = if m.len >= (4 << 20) { 60 } else { 30 };
                    if self.checked.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(quiet_ms)) {
                        return None;
                    }
                }
                let h = guest_hash(m);
                self.checked = Some(std::time::Instant::now());
                if self.synced != Some(h) {
                    self.quiet = 0;
                    self.hot = self.hot.saturating_add(1);
                    return Some(h);
                }
                self.quiet = self.quiet.saturating_add(1);
                self.hot = 0;
            }
        }
        None
    }

    /// True when this plain buffer is a CPU-written streaming buffer that changed on recent execs,
    /// so copying + hashing in a single pass saves a full memory read pass.
    pub fn is_hot_copy(&self) -> bool {
        self.hot >= 2
            && self.copy_out_gen == 0
            && self.plain_buffer
            && matches!((&self.guest_copy, &self.mapping), (Some(b), Some(m)) if is_copy(b, m))
    }

    /// Single-pass fused copy + fingerprint for hot CPU-written plain buffers (caller must wait on
    /// any in-flight GPU work using this buffer first).
    pub fn sync_hot_copy_in(&mut self) {
        if let (true, Some(b), Some(m)) = (self.plain_buffer, &self.guest_copy, &self.mapping) {
            if let Some(h) = copy_in_fingerprinted(b, m) {
                if self.synced != Some(h) {
                    note_change(m.len);
                    self.synced = Some(h);
                    self.hot = self.hot.saturating_add(1);
                } else {
                    self.hot = 0;
                }
            }
        }
    }

    /// Completes a `copy_in` whose fingerprint `h` was returned by [`Object::needs_copy_in`].
    pub fn finish_copy_in(&mut self, h: u64) {
        if let (true, Some(b), Some(m)) = (self.plain_buffer, &self.guest_copy, &self.mapping) {
            if is_copy(b, m) {
                note_change(m.len);
                copy_in(b, m);
                self.synced = Some(h);
            }
        }
    }

    /// The guest wrote it: its copy (a plain buffer's) takes the guest's bytes again.
    /// A plain buffer's guest pages into its copy, if they changed since the last sync: what the
    /// guest's CPU wrote, whether or not the exec flags it (on a Mac the GPU reads the pages
    /// themselves, so the guest has no reason to say).
    pub fn copy_in(&mut self) {
        if let Some(h) = self.needs_copy_in() {
            self.finish_copy_in(h);
        }
    }

    /// The GPU wrote it: its guest pages take the copy's bytes.
    pub fn copy_out(&mut self) {
        if let (Some(b), Some(m)) = (&self.guest_copy, &self.mapping) {
            if let Some(h) = copy_out(b, m) {
                self.synced = Some(h);
                self.quiet = 0;
                self.copy_out_gen = self.copy_out_gen.wrapping_add(1);
            }
        }
    }

    /// A plain buffer's bytes from `at` on as the GPU's copy holds them; none where it is not a copy.
    pub fn copy_held(&self, at: u64) -> Option<Vec<u8>> {
        let (true, Some(b), Some(m)) = (self.plain_buffer, &self.guest_copy, &self.mapping) else { return None };
        let p = b.contents().filter(|_| is_copy(b, m))?;
        let n = b.length().min(m.len as u64).checked_sub(at)? as usize;
        Some(unsafe { std::slice::from_raw_parts(p.as_ptr().add(at as usize), n) }.to_vec())
    }

    /// What the GPU's copy holds from `at` on that differs from `before` goes back to the guest's pages.
    pub fn copy_out_changed(&mut self, at: u64, before: &[u8]) {
        // Runs of changed 64-byte blocks, then their changed ends, so bytes the GPU left alone are not written.
        const BLOCK: usize = 64;
        let Some(now) = self.copy_held(at).filter(|n| n.len() == before.len()) else { return };
        let mut i = 0;
        while i < now.len() {
            let end = (i + BLOCK).min(now.len());
            if now[i..end] != before[i..end] {
                let mut j = i;
                while j < end {
                    if now[j] != before[j] {
                        let from = j;
                        while j < end && now[j] != before[j] {
                            j += 1;
                        }
                        self.copy_out_range(at + from as u64, (j - from) as u64);
                    } else {
                        j += 1;
                    }
                }
            }
            i = end;
        }
    }

    /// The GPU wrote `len` bytes of a plain buffer at `at`: its guest pages take those.
    pub fn copy_out_range(&mut self, at: u64, len: u64) {
        if let (true, Some(b), Some(m)) = (self.plain_buffer, &self.guest_copy, &self.mapping) {
            if copy_out_range(b, m, at, len) {
                self.copy_out_gen = self.copy_out_gen.wrapping_add(1);
            }
        }
    }

    /// The guest copy of a heap or texture, refreshed from the guest's pages before it is paged in.
    pub fn guest_copy_in(&self) {
        if let (Some(b), Some(m)) = (&self.guest_copy, &self.mapping) {
            copy_in(b, m);
        }
    }
}

impl Surface {
    /// Checks whether the guest's pages changed since the last sync, returning the new fingerprint
    /// when a copy into `self.buffer` is needed.
    pub fn needs_copy_in(&mut self) -> Option<u64> {
        self.needs_copy_in_flagged(false)
    }

    pub fn needs_copy_in_flagged(&mut self, guest_wrote: bool) -> Option<u64> {
        if self.scanout && !scanout_sync() {
            return None;
        }
        // Back off repeated hashing of large surfaces whose guest pages haven't changed across
        // consecutive frames (GPU-drawn surfaces, multi-plane wallpapers, and static CPU-drawn
        // app windows). Any detected change or explicit guest-write flag checks immediately.
        const QUIET_BYTES: usize = 1 << 20;
        const STATIC_CPU_BYTES: usize = 256 << 10;
        static NO_QUIET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let no_quiet = *NO_QUIET.get_or_init(|| env_on!("HV_PVG_NO_QUIET"));
        if !no_quiet && !guest_wrote && !self.scanout {
            let backoff_ms = if (self.gpu_drawn || self.planes.len() >= 2) && self.quiet >= 8 && self.mapping.len >= QUIET_BYTES {
                Some(if self.gpu_drawn && self.mapping.len >= (4 << 20) { 250 } else { 100 })
            } else if !self.gpu_drawn && self.planes.is_empty() && self.quiet >= 16 && self.mapping.len >= STATIC_CPU_BYTES {
                Some(50)
            } else {
                None
            };
            if let Some(quiet_ms) = backoff_ms {
                if self.checked.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(quiet_ms)) {
                    return None;
                }
            }
        }
        if is_copy(&self.buffer, &self.mapping) {
            let h = guest_hash(&self.mapping);
            self.checked = Some(std::time::Instant::now());
            if h == self.synced {
                self.quiet = self.quiet.saturating_add(1);
                self.hot = 0;
            } else {
                self.quiet = 0;
                self.hot = self.hot.saturating_add(1);
            }
            if self.quiet == 8 && self.mapping.len >= 8 << 20 {
                eprintln!("hengevm: pvg-vk: quiet surface {}x{} {:08x} row {} drawn by the GPU {}", self.width, self.height, self.fourcc, self.row, self.gpu_drawn);
            }
            if h != self.synced {
                return Some(h);
            }
        }
        None
    }

    /// True when this CPU-written surface (e.g. active video decode plane or animating window)
    /// changed on consecutive frames and benefits from fused single-pass copy + hash.
    pub fn is_hot_copy(&self) -> bool {
        !(self.scanout && !scanout_sync())
            && !self.gpu_drawn
            && self.hot >= 2
            && is_copy(&self.buffer, &self.mapping)
    }

    /// Single-pass fused copy + fingerprint for hot CPU-written surfaces (caller must wait on any
    /// in-flight GPU work using this surface first).
    pub fn sync_hot_copy_in(&mut self) {
        if self.scanout && !scanout_sync() {
            return;
        }
        if let Some(h) = copy_in_fingerprinted(&self.buffer, &self.mapping) {
            self.checked = Some(std::time::Instant::now());
            if h != self.synced {
                note_change(self.mapping.len);
                self.synced = h;
                self.quiet = 0;
                self.hot = self.hot.saturating_add(1);
                if !self.planes.is_empty() {
                    self.changes += 1;
                    if matches!(self.changes, 20 | 60 | 150) {
                        dump_frame(self, "cpu", self.changes);
                    }
                }
            } else {
                self.hot = 0;
                self.quiet = self.quiet.saturating_add(1);
            }
        }
    }

    /// Completes a surface `copy_in` whose fingerprint `h` was returned by [`Surface::needs_copy_in`].
    pub fn finish_copy_in(&mut self, h: u64) {
        note_change(self.mapping.len);
        copy_in(&self.buffer, &self.mapping);
        self.synced = h;
        if !self.planes.is_empty() {
            self.changes += 1;
            if matches!(self.changes, 20 | 60 | 150) {
                dump_frame(self, "cpu", self.changes);
            }
        }
    }

    /// The guest's pages into the GPU's copy, if they changed since the last sync: an app's CPU drawing
    /// (a window's contents) as well as what an exec flags.
    pub fn copy_in(&mut self) {
        if let Some(h) = self.needs_copy_in() {
            self.finish_copy_in(h);
        }
    }
    pub fn copy_out(&mut self) {
        // HV_PVG_SCANOUT_SYNC (testing): a surface the guest swaps to also gets what the GPU drew
        // in its guest pages, as a window server that reads its own screen back would see on a Mac.
        if self.scanout && !scanout_sync() {
            return;
        }
        if let Some(h) = copy_out(&self.buffer, &self.mapping) {
            self.synced = h;
            self.gpu_drawn = true;
            self.copy_out_gen = self.copy_out_gen.wrapping_add(1);
        }
    }

    /// HV_PVG_SCANOUT_WATCH (debugging): at a present of it, whether its guest pages changed since
    /// its last present. Nothing on the host writes a scanout surface's pages (but under
    /// HV_PVG_SCANOUT_SYNC), so a change is the guest's CPU writing its frame.
    pub fn watch_present(&mut self, exec: u64) {
        static WATCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if !*WATCH.get_or_init(|| env_on!("HV_PVG_SCANOUT_WATCH")) {
            return;
        }
        let h = guest_hash(&self.mapping);
        if self.watch != 0 && h != self.watch {
            let n = CHANGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 200 || n % 100 == 0 {
                eprintln!("hengevm: pvg-vk: scanout watch {n}: surface {}x{} pages changed since its last present (exec {exec}, synced {})", self.width, self.height, h == self.synced);
            }
        }
        self.watch = h;
    }

    /// HV_PVG_DUMP: after an exec that used this multi-plane surface, its GPU copy (what the
    /// replayer's shaders read), the 5th and 40th time.
    pub fn after_use(&mut self) {
        if !self.planes.is_empty() {
            self.drawn += 1;
            if matches!(self.drawn, 5 | 40) {
                dump_frame(self, "gpu", self.drawn);
            }
        }
    }

    /// The surface's bytes as the GPU last left them (its copy), else the guest's pages.
    pub fn bytes(&self) -> *mut u8 {
        self.buffer.contents().map_or(self.mapping.as_mut_ptr(), |p| p.as_ptr())
    }
}

/// HV_PVG_SCANOUT_SYNC (testing): a scanout surface is synced as any other surface: what the GPU
/// drew goes back to its guest pages after an exec, and what the guest's CPU wrote there comes in
/// before one (a window server that copies its frames' regions on the CPU sees them as on a Mac).
pub fn scanout_sync() -> bool {
    static SCANOUT_SYNC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SCANOUT_SYNC.get_or_init(|| env_on!("HV_PVG_SCANOUT_SYNC"))
}

/// A fingerprint of guest pages: their 64-bit words folded in four lanes (a few GB/s), to tell
/// whether the guest wrote them since they were last synced with their copy.
/// HV_PVG_TRACE: how many of its 64-bit words are nonzero (all of them read: tracing only).
pub fn nonzero(p: *const u8, len: usize) -> usize {
    (0..len / 8).filter(|i| unsafe { (p.add(i * 8) as *const u64).read_unaligned() } != 0).count()
}

/// Time spent, in nanoseconds, for the stats line: hashing guest pages, copying them in, copying
/// them out, and waiting for the GPU (replay.rs), and the bytes hashed.
pub static HASH_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static HASH_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static COPY_IN_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static COPY_OUT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Adds the time since `t` to `counter`.
pub fn spent(counter: &std::sync::atomic::AtomicU64, t: std::time::Instant) {
    counter.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// The stats line's hashing by size: per power of two of bytes (from 4 KB), how many fingerprints,
/// and how many found the bytes changed (`note_change`).
pub static HASH_SIZES: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];
pub static HASH_CHANGED: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

fn size_class(len: usize) -> usize {
    ((usize::BITS - (len >> 12).leading_zeros()) as usize).min(15)
}

fn note_change(len: usize) {
    HASH_CHANGED[size_class(len)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// `HASH_SIZES` and `HASH_CHANGED` as a line, and a fresh start.
pub fn hash_sizes_line() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    (0..16)
        .filter_map(|i| {
            let n = HASH_SIZES[i].swap(0, Relaxed);
            let c = HASH_CHANGED[i].swap(0, Relaxed);
            (n > 0).then(|| format!("<{}K {n}/{c}", 4u64 << i))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn guest_hash(m: &Mapping) -> u64 {
    HASH_SIZES[size_class(m.len)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::Instant::now();
    let h = guest_hash_of(m);
    spent(&HASH_NS, t);
    HASH_BYTES.fetch_add(m.len as u64, std::sync::atomic::Ordering::Relaxed);
    h
}

/// Runs `0..n_chunks` in parallel across the calling thread and a persistent 3-worker pool.
pub(crate) fn parallel_for_chunks<F>(n_chunks: usize, f: F)
where
    F: Fn(usize) + Sync,
{
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};

    if n_chunks <= 1 {
        if n_chunks == 1 {
            f(0);
        }
        return;
    }

    struct ActiveJob {
        func: AtomicPtr<()>,
        call: AtomicUsize,
        n_chunks: AtomicUsize,
        next: AtomicUsize,
        pending: AtomicUsize,
    }

    struct Pool {
        job: ActiveJob,
        wake_mu: Mutex<u64>,
        wake_cv: Condvar,
        done_mu: Mutex<()>,
        done_cv: Condvar,
    }

    unsafe fn invoke<F: Fn(usize) + Sync>(ptr: *const (), idx: usize) {
        unsafe { (&*(ptr as *const F))(idx) };
    }

    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    let pool = *POOL.get_or_init(|| {
        let p: &'static Pool = Box::leak(Box::new(Pool {
            job: ActiveJob {
                func: AtomicPtr::new(std::ptr::null_mut()),
                call: AtomicUsize::new(0),
                n_chunks: AtomicUsize::new(0),
                next: AtomicUsize::new(0),
                pending: AtomicUsize::new(0),
            },
            wake_mu: Mutex::new(0),
            wake_cv: Condvar::new(),
            done_mu: Mutex::new(()),
            done_cv: Condvar::new(),
        }));
        for i in 0..3 {
            let _ = std::thread::Builder::new().name(format!("hengevm.hash{i}")).spawn(move || {
                let mut seen = 0u64;
                loop {
                    {
                        let mut g = p.wake_mu.lock().unwrap();
                        while *g == seen {
                            g = p.wake_cv.wait(g).unwrap();
                        }
                        seen = *g;
                    }
                    let func = p.job.func.load(Ordering::Acquire) as *const ();
                    let call_addr = p.job.call.load(Ordering::Acquire);
                    let call: unsafe fn(*const (), usize) = unsafe { std::mem::transmute(call_addr) };
                    let n = p.job.n_chunks.load(Ordering::Acquire);
                    loop {
                        let idx = p.job.next.fetch_add(1, Ordering::Relaxed);
                        if idx >= n {
                            break;
                        }
                        unsafe { call(func, idx) };
                    }
                    if p.job.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let _d = p.done_mu.lock().unwrap();
                        p.done_cv.notify_one();
                    }
                }
            });
        }
        p
    });

    static CALL_LOCK: Mutex<()> = Mutex::new(());
    let _guard = CALL_LOCK.lock().unwrap();

    pool.job.func.store(std::ptr::from_ref(&f) as *mut (), Ordering::Release);
    pool.job.call.store(invoke::<F> as *const () as usize, Ordering::Release);
    pool.job.n_chunks.store(n_chunks, Ordering::Release);
    pool.job.next.store(1, Ordering::Release);
    pool.job.pending.store(3, Ordering::Release);
    {
        let mut g = pool.wake_mu.lock().unwrap();
        *g = g.wrapping_add(1);
    }
    pool.wake_cv.notify_all();

    f(0);
    loop {
        let idx = pool.job.next.fetch_add(1, Ordering::Relaxed);
        if idx >= n_chunks {
            break;
        }
        f(idx);
    }
    if pool.job.pending.load(Ordering::Acquire) != 0 {
        let mut d = pool.done_mu.lock().unwrap();
        while pool.job.pending.load(Ordering::Acquire) != 0 {
            d = pool.done_cv.wait(d).unwrap();
        }
    }
}

fn guest_hash_of(m: &Mapping) -> u64 {
    if m.gathered() {
        if m.pages.len() >= GATHERED_PARALLEL_PAGES {
            let pages_addr = m.pages.as_ptr() as usize;
            let n_pages = m.pages.len();
            let mut prints = vec![0u64; n_pages];
            let band = n_pages.div_ceil(PARTS);
            let bands: Vec<(usize, usize)> = prints.chunks_mut(band).map(|s| (s.as_mut_ptr() as usize, s.len())).collect();
            parallel_for_chunks(bands.len(), |c| {
                let start = c * band;
                let (dst_addr, len) = bands[c];
                let pages = unsafe { std::slice::from_raw_parts(pages_addr as *const Option<*mut u8>, n_pages) };
                let dst = unsafe { std::slice::from_raw_parts_mut(dst_addr as *mut u64, len) };
                for (j, p) in pages[start..start + len].iter().enumerate() {
                    dst[j] = page_print(*p);
                }
            });
            return combine(prints.into_iter());
        }
        return combine(m.pages.iter().map(|p| page_print(*p)));
    }
    fingerprint(unsafe { std::slice::from_raw_parts(m.base.as_ptr(), m.len) })
}

/// A gathered object's fingerprint, page by page (a hole: a constant).
fn page_print(p: Option<*mut u8>) -> u64 {
    p.map_or(0x5eed, |p| fingerprint_part(unsafe { std::slice::from_raw_parts(p, PAGE) }))
}

/// Objects at least this big are fingerprinted (and copied back) by `PARTS` threads at once.
const PARALLEL_BYTES: usize = 4 << 20;
const GATHERED_PARALLEL_PAGES: usize = 128; // 2 MB: avoid waking 3 workers on small video/UI buffers
const PARTS: usize = 4;

/// ARMv8 CRC32C 4-lane hardware fingerprint (~5x fewer instructions than scalar on mobile ARM64).
/// Mixes each 4 KB block index so content moved by a multiple of 4 KB always changes the digest.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn fingerprint_part_crc(bytes: &[u8]) -> u64 {
    use std::arch::aarch64::{__crc32cb, __crc32cd};
    let words = unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u64, bytes.len() / 8) };
    let (mut c0, mut c1, mut c2, mut c3) = (0x1234_5678u32, 0x9abc_def0u32, 0x0fed_cba9u32, 0x8765_4321u32);
    let mut block_idx = 0u64;
    let mut blocks = words.chunks_exact(512);
    for block in &mut blocks {
        block_idx = block_idx.wrapping_add(1);
        c0 = __crc32cd(c0, block_idx);
        for q in block.chunks_exact(4) {
            c0 = __crc32cd(c0, q[0]);
            c1 = __crc32cd(c1, q[1]);
            c2 = __crc32cd(c2, q[2]);
            c3 = __crc32cd(c3, q[3]);
        }
    }
    let mut fours = blocks.remainder().chunks_exact(4);
    for q in &mut fours {
        c0 = __crc32cd(c0, q[0]);
        c1 = __crc32cd(c1, q[1]);
        c2 = __crc32cd(c2, q[2]);
        c3 = __crc32cd(c3, q[3]);
    }
    for (i, &w) in fours.remainder().iter().enumerate() {
        match i {
            0 => c0 = __crc32cd(c0, w),
            1 => c1 = __crc32cd(c1, w),
            _ => c2 = __crc32cd(c2, w),
        }
    }
    for &b in &bytes[words.len() * 8..] {
        c3 = __crc32cb(c3, b);
    }
    let lo = ((c1 as u64) << 32) | (c0 as u64);
    let hi = ((c3 as u64) << 32) | (c2 as u64);
    (lo ^ hi.rotate_left(17) ^ (bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        .wrapping_mul(0xff51_afd7_ed55_8ccd)
}

fn fingerprint_part_scalar(bytes: &[u8]) -> u64 {
    let words = unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u64, bytes.len() / 8) };
    let mut h = [0u64; 8];
    let mut blocks = words.chunks_exact(512);
    for block in &mut blocks {
        for q in block.chunks_exact(8) {
            for i in 0..8 {
                h[i] = h[i].rotate_left(5).wrapping_add(q[i]);
            }
        }
        for lane in &mut h {
            *lane = lane.wrapping_mul(0xff51_afd7_ed55_8ccd);
        }
    }
    let mut eights = blocks.remainder().chunks_exact(8);
    for q in &mut eights {
        for i in 0..8 {
            h[i] = h[i].rotate_left(5).wrapping_add(q[i]);
        }
    }
    let mut out = (bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for (i, &w) in eights.remainder().iter().enumerate() {
        h[i] = h[i].rotate_left(5).wrapping_add(w);
    }
    for &b in &bytes[words.len() * 8..] {
        out = out.rotate_left(8) ^ b as u64;
    }
    for lane in h {
        out = (out ^ lane).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(31);
    }
    out
}

fn fingerprint_part(bytes: &[u8]) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("crc") {
            return unsafe { fingerprint_part_crc(bytes) };
        }
    }
    fingerprint_part_scalar(bytes)
}

/// The parts of `len` bytes: one, or `PARTS` of whole 64-byte lines for a big object. The same
/// length always splits the same way, so a fingerprint does not depend on how it was made.
fn parts(len: usize) -> usize {
    if len < PARALLEL_BYTES { len } else { (len / PARTS).next_multiple_of(64) }
}

fn combine(parts: impl Iterator<Item = u64>) -> u64 {
    parts.fold(0u64, |a, h| (a.rotate_left(13) ^ h).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// A fingerprint of guest bytes, to tell whether the CPU changed them since the last.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let n = parts(bytes.len());
    if n >= bytes.len() {
        return combine(std::iter::once(fingerprint_part(bytes)));
    }
    let chunks: Vec<&[u8]> = bytes.chunks(n).collect();
    let mut hs = vec![0u64; chunks.len()];
    let out_addr = hs.as_mut_ptr() as usize;
    parallel_for_chunks(chunks.len(), |i| {
        let h = fingerprint_part(chunks[i]);
        unsafe { *((out_addr as *mut u64).add(i)) = h };
    });
    combine(hs.into_iter())
}

/// Copies `from` into `to` and fingerprints what was copied, in one pass (`fingerprint(to)` after).
fn copy_fingerprinted(from: &[u8], to: &mut [u8]) -> u64 {
    let n = parts(from.len());
    if n >= from.len() {
        to.copy_from_slice(from);
        return combine(std::iter::once(fingerprint_part(to)));
    }
    let in_chunks: Vec<&[u8]> = from.chunks(n).collect();
    let out_chunks: Vec<(usize, usize)> = to.chunks_mut(n).map(|t| (t.as_mut_ptr() as usize, t.len())).collect();
    let mut hs = vec![0u64; in_chunks.len()];
    let hs_addr = hs.as_mut_ptr() as usize;
    parallel_for_chunks(in_chunks.len(), |i| {
        let (addr, len) = out_chunks[i];
        let t = unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) };
        t.copy_from_slice(in_chunks[i]);
        let h = fingerprint_part(t);
        unsafe { *((hs_addr as *mut u64).add(i)) = h };
    });
    combine(hs.into_iter())
}

/// A display surface: its pages (from its descriptor's page list) as one buffer.
pub struct Surface {
    pub buffer: Buffer,
    pub mapping: std::sync::Arc<Mapping>,
    pub row: u64,
    pub first: u64,
    pub width: u32,
    pub height: u32,
    /// The OSType, as IOSurface keeps it (`'420v'` is `0x3432_3076`).
    pub fourcc: u32,
    /// A multi-plane (video) surface's planes, as the guest laid them out; empty for one plane.
    pub planes: Vec<SurfacePlane>,
    /// The guest's pages as last synced with the copy ([`guest_hash`]).
    pub synced: u64,
    /// How often the guest's pages changed, and the GPU drew it (HV_PVG_DUMP's frames of a video surface).
    pub changes: u32,
    pub drawn: u32,
    /// The display shows it (a present names it): WindowServer's frame, which only the GPU draws and
    /// only the GPU and the screen read, so it neither goes back to the guest's pages after a draw
    /// nor is checked for the CPU's writes (16.6 MB each at 1920x1080 RGBA16Float, every frame).
    pub scanout: bool,
    /// HV_PVG_SCANOUT_WATCH: its guest pages' fingerprint at its last present (0: none yet).
    pub watch: u64,
    /// A texture over it as the display reads it (RGBA16Float), made at its first present.
    pub present_texture: Option<Texture>,
    /// Cached textures created over this surface's planes: `(plane, descriptor, texture)`.
    /// Reusing these across transient guest `ref` IDs avoids recreating thousands of `VkImage`s
    /// and lets WindowServer, app renderers, and `frame_rgba8` share the same shadow image.
    pub textures: Vec<(usize, TextureDescriptor, Texture)>,
    /// Its pages' host addresses (HV_PVG_TRACE's sharers).
    pub page_ptrs: Vec<usize>,
    /// An exec drew into it (its copy went back to the guest's pages).
    pub gpu_drawn: bool,
    /// Checks for the CPU's writes in a row that found none, and when the last ran.
    pub quiet: u32,
    pub hot: u8,
    pub checked: Option<std::time::Instant>,
    /// Bumped whenever [`Surface::copy_out`] writes GPU output back to guest pages.
    pub copy_out_gen: u64,
}

/// One plane of a multi-plane surface: its bytes from `offset` past the surface's first byte, rows
/// `row` apart (the descriptor's plane records, from +0x80, 0x80 apart: pvg_metal.m's `make_iosurface`).
#[derive(Clone, Copy, Debug)]
pub struct SurfacePlane {
    pub offset: u64,
    pub row: u64,
    pub width: u64,
    pub height: u64,
}

#[derive(Default)]
pub struct Stats {
    pub functions: u64,
    pub render: u64,
    pub tile: u64,
    pub compute: u64,
    pub buffers: u64,
    pub textures: u64,
    pub surfaces: u64,
    pub failed: u64,
    /// Guest page tables that changed under a mapped object.
    pub remaps: u64,
    /// Render pipelines made of a function released under one of their refs (see `graveyard`).
    pub revived: u64,
}

/// A function released under its ref: the library it came as, and the function once one is asked for (a
/// resumed Mac has the bytes alone).
struct Grave {
    library: std::sync::Arc<[u8]>,
    made: Option<Function>,
}

fn function_from(device: &Device, bytes: &[u8]) -> Result<(String, Function), String> {
    let library = device.new_library_with_data(bytes).map_err(|e| format!("library: {e}"))?;
    let name = library.function_names().into_iter().next().ok_or("library has no function")?;
    let f = library.new_function_with_name(&name).map_err(|e| format!("function {name}: {e}"))?;
    Ok((name, f))
}

/// `bytes` into a mapping's guest pages from `at` on.
pub fn copy_to_guest(m: &Mapping, at: usize, bytes: &[u8]) {
    if !m.gathered() {
        let n = bytes.len().min(m.len.saturating_sub(at));
        return unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), m.as_mut_ptr().add(at), n) };
    }
    let mut done = 0;
    while done < bytes.len() {
        let (page, inside) = ((at + done) / PAGE, (at + done) % PAGE);
        let n = (PAGE - inside).min(bytes.len() - done);
        if let Some(Some(to)) = m.pages.get(page) {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(done), to.add(inside), n) };
        }
        done += n;
    }
}

pub struct Objects {
    /// Debugging (`pvg-nearest`): a pixel-coordinate sampler that filters linearly, by `(task, ref)`,
    /// made again with nearest filtering.
    pub pixel_nearest: HashMap<(u32, u32), SamplerState>,
    pub lite: Lite,
    device: Device,
    tasks: HashMap<u32, HashMap<u32, Object>>,
    pub surfaces: HashMap<u64, Surface>,
    complaints: BTreeSet<String>,
    pub stats: Stats,
    scratch_pages: Vec<u32>,
    /// Functions released (or replaced) under a ref, newest last, a few each: macOS 27 releases a
    /// pipeline's functions once it is made and makes others under the same refs, while the
    /// replay makes the pipeline only at its first use, so its refs may name other functions by then.
    graveyard: HashMap<(u32, u32), Vec<Grave>>,
    /// The libraries of `Object::library`, by fingerprint: the guest makes the same one under many refs.
    libraries: HashMap<u64, std::sync::Weak<[u8]>>,
    /// The images of a heap's textures, by (task, heap ref), oldest first: (offset, description,
    /// size, image). A texture the guest makes again at an offset and of a description an earlier
    /// one had is that image again, as a Metal heap texture is those bytes again: CoreImage makes its
    /// blurs' textures anew each run, and a new image each time churned some 40 MB a run (the VM
    /// grew until Android killed it). At most the heap's length of images is kept per heap.
    heap_images: HashMap<(u32, u32), std::collections::VecDeque<(u64, TextureDescriptor, u64, Texture)>>,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |w| u16::from_le_bytes(w.try_into().unwrap()))
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |w| u32::from_le_bytes(w.try_into().unwrap()))
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).map_or(0, |w| u64::from_le_bytes(w.try_into().unwrap()))
}
fn f32_at(b: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(b, at))
}

pub fn pixel_format(raw: u32) -> Result<PixelFormat, String> {
    PixelFormat::try_from(raw).map_err(|_| format!("pixel format {raw}"))
}

fn usage(raw: u32) -> TextureUsage {
    let mut u = TextureUsage::UNKNOWN;
    for (bit, flag) in [
        (1, TextureUsage::SHADER_READ),
        (2, TextureUsage::SHADER_WRITE),
        (4, TextureUsage::RENDER_TARGET),
        (0x10, TextureUsage::PIXEL_FORMAT_VIEW),
        (0x20, TextureUsage::SHADER_ATOMIC),
    ] {
        if raw & bit != 0 {
            u = u.union(flag);
        }
    }
    u
}

fn swizzle(sw: &[u8]) -> TextureSwizzleChannels {
    let ok = sw.len() >= 4 && sw[..4].iter().any(|&c| c != 0) && sw[..4].iter().all(|&c| c <= 5);
    let ch = |c: u8| TextureSwizzle::try_from(c as u32).unwrap_or(TextureSwizzle::Zero);
    if ok {
        TextureSwizzleChannels { red: ch(sw[0]), green: ch(sw[1]), blue: ch(sw[2]), alpha: ch(sw[3]) }
    } else {
        TextureSwizzleChannels::DEFAULT
    }
}

/// pvg_metal.m's `descriptor_v1` / `descriptor_v2`: the two serialized texture descriptions.
pub fn texture_descriptor(d: &[u8], v2: bool) -> Result<TextureDescriptor, String> {
    let mut t = TextureDescriptor::default();
    let ty = (d.first().copied().unwrap_or(0) & 0xf) as u32;
    t.texture_type = TextureType::try_from(ty).map_err(|_| format!("texture type {ty}"))?;
    let (format, use_bits, w, h, depth, mips, samples, array, options) = if v2 {
        (
            u16_at(d, 1) as u32,
            u32_at(d, 3),
            u32_at(d, 7),
            u32_at(d, 11),
            u32_at(d, 15),
            u16_at(d, 19),
            u16_at(d, 21),
            u16_at(d, 23),
            u16_at(d, 25),
        )
    } else {
        (u16_at(d, 2) as u32, d.get(1).copied().unwrap_or(0) as u32, u32_at(d, 4), u32_at(d, 8), u32_at(d, 12), u16_at(d, 16), u16_at(d, 18), u16_at(d, 20), u16_at(d, 22))
    };
    t.pixel_format = pixel_format(format)?;
    t.usage = usage(use_bits);
    t.width = w.max(1) as u64;
    t.height = h.max(1) as u64;
    t.depth = depth.max(1) as u64;
    t.mipmap_level_count = mips.max(1) as u64;
    t.sample_count = samples.max(1) as u64;
    t.array_length = array.max(1) as u64;
    t.resource_options = ResourceOptions::from_raw((options & 0x3ff) as u64).unwrap_or_default();
    t.framebuffer_only = false;
    if v2 && !t.usage.contains(TextureUsage::RENDER_TARGET) {
        t.swizzle = swizzle(d.get(0x23..0x27).unwrap_or(&[]));
        if t.swizzle != TextureSwizzleChannels::DEFAULT && env_on!("HV_PVG_SWIZZLE_LOG") {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 40 {
                let hex: String = d.iter().take(0x30).map(|b| format!("{b:02x}")).collect();
                eprintln!("hengevm: pvg-vk: swizzle {:?} on {:?} {}x{} usage {:?}: descriptor {hex}", t.swizzle, t.pixel_format, t.width, t.height, t.usage);
            }
        }
    }
    Ok(t)
}

fn write_mask(raw: u32) -> ColorWriteMask {
    let mut m = ColorWriteMask::NONE;
    for (bit, flag) in [(8, ColorWriteMask::RED), (4, ColorWriteMask::GREEN), (2, ColorWriteMask::BLUE), (1, ColorWriteMask::ALPHA)] {
        if raw & bit != 0 {
            m = m.union(flag);
        }
    }
    m
}

/// `Object::kernel_writes` holds every index below this where the kernel's reflection was refused.
pub const ANY_BUFFER: u32 = 31;

/// Whether a listed color attachment is one: `MTLPixelFormatInvalid` (0) is Metal's "none", which the
/// guest still lists for a slot an app touched, and metal2vulkan refuses a descriptor that has it.
fn attached(a: &ColorAttachment) -> bool {
    a.pixel_format != 0
}

fn attachment(a: &ColorAttachment) -> Result<ColorAttachmentDescriptor, String> {
    let mut d = ColorAttachmentDescriptor::new(pixel_format(a.pixel_format)?);
    let factor = |v: u32| BlendFactor::try_from(v).map_err(|_| format!("blend factor {v}"));
    let op = |v: u32| BlendOperation::try_from(v).map_err(|_| format!("blend operation {v}"));
    d.blending_enabled = a.blending_enabled;
    d.source_rgb_blend_factor = factor(a.source_rgb)?;
    d.destination_rgb_blend_factor = factor(a.destination_rgb)?;
    d.rgb_blend_operation = op(a.rgb_operation)?;
    d.source_alpha_blend_factor = factor(a.source_alpha)?;
    d.destination_alpha_blend_factor = factor(a.destination_alpha)?;
    d.alpha_blend_operation = op(a.alpha_operation)?;
    d.write_mask = write_mask(a.write_mask);
    // Debugging (HV_PVG_BLEND_ONE_ZERO): an unblended color that writes every channel blends
    // source One, destination Zero instead (the same answer where the destination is finite).
    static ONE_ZERO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ONE_ZERO.get_or_init(|| env_on!("HV_PVG_BLEND_ONE_ZERO")) && !a.blending_enabled && a.write_mask & 15 == 15 {
        d.blending_enabled = true;
        (d.source_rgb_blend_factor, d.source_alpha_blend_factor) = (BlendFactor::One, BlendFactor::One);
        (d.destination_rgb_blend_factor, d.destination_alpha_blend_factor) = (BlendFactor::Zero, BlendFactor::Zero);
        (d.rgb_blend_operation, d.alpha_blend_operation) = (BlendOperation::Add, BlendOperation::Add);
    }
    Ok(d)
}

/// A buffer for a mapping's bytes. Where the device imports host memory (`VK_EXT_external_memory_host`)
/// it is the guest's pages themselves, as on Apple's platforms; elsewhere (Adreno) a buffer of the
/// device's own that `copy_in` and `copy_out` keep in step with them, around each exec that the guest's
/// resource flags say wrote or reads it.
fn buffer_over(device: &Device, m: &std::sync::Arc<Mapping>) -> Result<Buffer, String> {
    let keep = m.clone();
    let memory = unsafe { HostMemory::new(m.base) };
    // A gathered object's `base` is not its pages: always a copy.
    let direct = if m.gathered() { Err(metal2vulkan_runtime::Error::DeviceLost) } else { unsafe {
        device.new_buffer_with_bytes_no_copy(memory, m.len as u64, ResourceOptions::shared(), Some(Box::new(move |_: NonNull<u8>, _| drop(keep))))
    } };
    if let Ok(b) = direct {
        return Ok(b);
    }
    let b = device.new_buffer(m.len as u64, ResourceOptions::shared()).map_err(|e| format!("buffer for guest pages ({} KB): {e}", m.len >> 10))?;
    b.enable_explicit_cpu_writes();
    copy_in(&b, m);
    Ok(b)
}

/// Whether a buffer is a copy of guest pages rather than the pages themselves.
fn is_copy(b: &Buffer, m: &Mapping) -> bool {
    b.contents().is_some_and(|p| p.as_ptr() != m.as_mut_ptr())
}

/// Guest pages into their copy (what the guest wrote since).
pub fn copy_in(b: &Buffer, m: &Mapping) {
    let t = std::time::Instant::now();
    copy_in_of(b, m);
    spent(&COPY_IN_NS, t);
}

/// Copies guest pages into their GPU copy and computes the exact same fingerprint as [`guest_hash`]
/// in a single pass (reading each guest page once while hot in L1).
pub fn copy_in_fingerprinted(b: &Buffer, m: &Mapping) -> Option<u64> {
    let p = b.contents().filter(|_| is_copy(b, m))?;
    HASH_SIZES[size_class(m.len)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    HASH_BYTES.fetch_add(m.len as u64, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::Instant::now();
    let n = (b.length() as usize).min(m.len);
    let h = if m.gathered() {
        let n_pages = m.pages.len();
        if n_pages >= GATHERED_PARALLEL_PAGES {
            let pages_addr = m.pages.as_ptr() as usize;
            let base_to = p.as_ptr() as usize;
            let mut prints = vec![0u64; n_pages];
            let band = n_pages.div_ceil(PARTS);
            let bands: Vec<(usize, usize)> = prints.chunks_mut(band).map(|s| (s.as_mut_ptr() as usize, s.len())).collect();
            parallel_for_chunks(bands.len(), |c| {
                let s = c * band;
                let (dst_addr, len) = bands[c];
                let pages = unsafe { std::slice::from_raw_parts(pages_addr as *const Option<*mut u8>, n_pages) };
                let dst = unsafe { std::slice::from_raw_parts_mut(dst_addr as *mut u64, len) };
                for j in 0..len {
                    let i = s + j;
                    let at = i * PAGE;
                    let k = PAGE.min(n.saturating_sub(at));
                    let to = unsafe { (base_to as *mut u8).add(at) };
                    dst[j] = match pages[i] {
                        Some(from) => {
                            if k > 0 {
                                unsafe { std::ptr::copy_nonoverlapping(from, to, k) };
                            }
                            fingerprint_part(unsafe { std::slice::from_raw_parts(from, PAGE) })
                        }
                        None => {
                            if k > 0 {
                                unsafe { std::ptr::write_bytes(to, 0, k) };
                            }
                            0x5eed
                        }
                    };
                }
            });
            combine(prints.into_iter())
        } else {
            let mut prints = Vec::with_capacity(n_pages);
            for (i, page) in m.pages.iter().enumerate() {
                let at = i * PAGE;
                let k = PAGE.min(n.saturating_sub(at));
                let to = unsafe { p.as_ptr().add(at) };
                let h = match *page {
                    Some(from) => {
                        if k > 0 {
                            unsafe { std::ptr::copy_nonoverlapping(from, to, k) };
                        }
                        fingerprint_part(unsafe { std::slice::from_raw_parts(from, PAGE) })
                    }
                    None => {
                        if k > 0 {
                            unsafe { std::ptr::write_bytes(to, 0, k) };
                        }
                        0x5eed
                    }
                };
                prints.push(h);
            }
            combine(prints.into_iter())
        }
    } else {
        let from = unsafe { std::slice::from_raw_parts(m.as_mut_ptr(), n) };
        let to = unsafe { std::slice::from_raw_parts_mut(p.as_ptr(), n) };
        to.copy_from_slice(from);
        let h = guest_hash_of(m);
        h
    };
    b.note_cpu_write();
    spent(&COPY_IN_NS, t);
    Some(h)
}

fn copy_in_of(b: &Buffer, m: &Mapping) {
    if let Some(p) = b.contents().filter(|_| is_copy(b, m)) {
        b.note_cpu_write();
        let n = (b.length() as usize).min(m.len);
        if m.gathered() {
            if m.pages.len() >= GATHERED_PARALLEL_PAGES {
                let pages_addr = m.pages.as_ptr() as usize;
                let total_pages = m.pages.len();
                let base_to = p.as_ptr() as usize;
                let n_pages = total_pages.min(n.div_ceil(PAGE));
                let band = n_pages.div_ceil(PARTS);
                let chunks = n_pages.div_ceil(band);
                parallel_for_chunks(chunks, |c| {
                    let s = c * band;
                    let e = (s + band).min(n_pages);
                    let pages = unsafe { std::slice::from_raw_parts(pages_addr as *const Option<*mut u8>, total_pages) };
                    for i in s..e {
                        let at = i * PAGE;
                        let k = PAGE.min(n - at);
                        let to = unsafe { (base_to as *mut u8).add(at) };
                        match pages[i] {
                            Some(from) => unsafe { std::ptr::copy_nonoverlapping(from, to, k) },
                            None => unsafe { std::ptr::write_bytes(to, 0, k) },
                        }
                    }
                });
                return;
            }
            for (i, page) in m.pages.iter().enumerate() {
                let at = i * PAGE;
                if at >= n {
                    break;
                }
                let k = PAGE.min(n - at);
                let to = unsafe { p.as_ptr().add(at) };
                match page {
                    Some(from) => unsafe { std::ptr::copy_nonoverlapping(*from, to, k) },
                    None => unsafe { std::ptr::write_bytes(to, 0, k) },
                }
            }
            return;
        }
        unsafe { std::ptr::copy_nonoverlapping(m.as_mut_ptr(), p.as_ptr(), n) };
    }
}

/// A copy back into its guest pages (what the GPU wrote), and the pages' fingerprint after it
/// (`guest_hash`), made in the same pass; `None` where the buffer is not a copy.
pub fn copy_out(b: &Buffer, m: &Mapping) -> Option<u64> {
    let t = std::time::Instant::now();
    let h = copy_out_of(b, m);
    spent(&COPY_OUT_NS, t);
    h
}

/// `len` bytes at `at` of a copy back into its guest pages; false where the buffer is not a copy. The pages'
/// fingerprint is left as it was, so the next exec that uses the buffer reads them in again.
fn copy_out_range(b: &Buffer, m: &Mapping, at: u64, len: u64) -> bool {
    let Some(p) = b.contents().filter(|_| is_copy(b, m)) else { return false };
    let end = at.saturating_add(len).min(b.length()).min(m.len as u64) as usize;
    let mut at = at.min(end as u64) as usize;
    while at < end {
        // Page by page: a gathered mapping's pages are apart.
        let k = (PAGE - at % PAGE).min(end - at);
        let to = if m.gathered() { m.pages[at / PAGE].map(|q| unsafe { q.add(at % PAGE) }) } else { Some(unsafe { m.as_mut_ptr().add(at) }) };
        if let Some(to) = to {
            unsafe { std::ptr::copy_nonoverlapping(p.as_ptr().add(at), to, k) };
        }
        at += k;
    }
    true
}

fn copy_out_of(b: &Buffer, m: &Mapping) -> Option<u64> {
    let p = b.contents().filter(|_| is_copy(b, m))?;
    let n = (b.length() as usize).min(m.len);
    if m.gathered() {
        if m.pages.len() >= GATHERED_PARALLEL_PAGES {
            let pages_addr = m.pages.as_ptr() as usize;
            let n_pages = m.pages.len();
            let base_from = p.as_ptr() as usize;
            let mut prints = vec![0u64; n_pages];
            let band = n_pages.div_ceil(PARTS);
            let bands: Vec<(usize, usize)> = prints.chunks_mut(band).map(|s| (s.as_mut_ptr() as usize, s.len())).collect();
            parallel_for_chunks(bands.len(), |c| {
                let s = c * band;
                let (dst_addr, len) = bands[c];
                let pages = unsafe { std::slice::from_raw_parts(pages_addr as *const Option<*mut u8>, n_pages) };
                let dst = unsafe { std::slice::from_raw_parts_mut(dst_addr as *mut u64, len) };
                for j in 0..len {
                    let i = s + j;
                    let at = i * PAGE;
                    let k = PAGE.min(n.saturating_sub(at));
                    if let (Some(to), true) = (pages[i], k > 0) {
                        unsafe { std::ptr::copy_nonoverlapping((base_from as *const u8).add(at), to, k) };
                    }
                    dst[j] = page_print(pages[i]);
                }
            });
            return Some(combine(prints.into_iter()));
        }
        let mut prints = Vec::with_capacity(m.pages.len());
        for (i, page) in m.pages.iter().enumerate() {
            let at = i * PAGE;
            let k = PAGE.min(n.saturating_sub(at));
            if let (Some(to), true) = (page, k > 0) {
                unsafe { std::ptr::copy_nonoverlapping(p.as_ptr().add(at), *to, k) };
            }
            prints.push(page_print(*page));
        }
        return Some(combine(prints.into_iter()));
    }
    let from = unsafe { std::slice::from_raw_parts(p.as_ptr(), n) };
    let to = unsafe { std::slice::from_raw_parts_mut(m.as_mut_ptr(), n) };
    let h = copy_fingerprinted(from, to);
    // The pages past the buffer's bytes are part of the guest's fingerprint too.
    Some(if n == m.len { h } else { guest_hash(m) })
}

/// What an object's bytes finally lie in, through its parents (a view's texture, a texture's buffer):
/// the display surface, and the plain buffer with a guest copy, that the GPU's copy stands for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backing {
    pub surface: Option<u64>,
    /// The ref of a plain buffer (`plain_buffer` with a guest copy) in the object's own task.
    pub buffer: Option<u32>,
}

impl Objects {
    /// [`Backing`] of `r` in `task`: its own surface or buffer, else its parent's, and so on up.
    pub fn backing(&self, task: u32, r: u32) -> Backing {
        let mut b = Backing::default();
        let Some(objs) = self.tasks.get(&task) else { return b };
        let mut at = Some(r);
        for _ in 0..16 {
            let Some(o) = at.and_then(|x| objs.get(&x)) else { break };
            if b.surface.is_none() {
                b.surface = o.surface;
            }
            if b.buffer.is_none() && o.plain_buffer && o.guest_copy.is_some() {
                b.buffer = at;
            }
            at = o.parent;
        }
        b
    }

    pub fn new(lite: Lite, device: Device) -> Objects {
        Objects { pixel_nearest: HashMap::new(), lite, device, tasks: HashMap::new(), surfaces: HashMap::new(), complaints: BTreeSet::new(), stats: Stats::default(), scratch_pages: Vec::new(), graveyard: HashMap::new(), libraries: HashMap::new(), heap_images: HashMap::new() }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Says `what` once.
    pub fn complain(&mut self, what: String) {
        if self.complaints.len() < 4096 && self.complaints.insert(what.clone()) {
            eprintln!("hengevm: pvg-vk: {what}");
        }
    }

    /// The object a ref names in a task, made now if it is new or its entry changed.
    pub fn get(&mut self, task: u32, r#ref: u32) -> Option<&mut Object> {
        if r#ref == 0 {
            return None;
        }
        // Every lookup reads the entry again: the guest remakes objects under the same ref within
        // one exec (a per-exec cache of them handed out stale functions, so pipelines paired the
        // wrong stages and macOS 27's iconservicesagent crashed in a loop).
        let list = self.lite.task_objects(task);
        if list == 0 {
            return None;
        }
        let mut raw = [0u8; 12];
        if !self.lite.task_read_into(task, list + r#ref as u64 * 12, &mut raw) {
            return None;
        }
        let entry = [0, 4, 8].map(|i| u32_at(&raw, i));
        let fresh = self.tasks.get(&task).and_then(|t| t.get(&r#ref)).is_none_or(|o| o.entry != entry);
        if fresh {
            if let Some(old) = self.tasks.get_mut(&task).and_then(|t| t.remove(&r#ref)) {
                self.bury(task, r#ref, &old);
            }
            let mut o = Object::new(entry);
            if let Err(why) = self.make(task, &mut o) {
                self.stats.failed += 1;
                self.complain(why);
            }
            self.tasks.entry(task).or_default().insert(r#ref, o);
        } else if let Some(o) = self.tasks.get_mut(&task).and_then(|t| t.get_mut(&r#ref)) {
            if o.mapping.is_some() {
                // The guest's page table for the range against what is mapped: a change is a new mapping.
                self.lite.task_pages_into(task, o.vpage as u64, o.pages.len(), &mut self.scratch_pages);
                if self.scratch_pages != o.pages {
                    self.stats.remaps += 1;
                    let (lite, device) = (self.lite, self.device.clone());
                    let _ = remap(&lite, &device, task, o);
                }
            }
        }
        self.tasks.get_mut(&task).and_then(|t| t.get_mut(&r#ref))
    }

    pub fn made(&mut self, task: u32, r#ref: u32) -> Made {
        self.get(task, r#ref).map_or(Made::Nothing, |o| o.made.clone())
    }
    pub fn buffer(&mut self, task: u32, r#ref: u32) -> Option<Buffer> {
        match self.made(task, r#ref) {
            Made::Buffer(b) => Some(b),
            _ => None,
        }
    }
    pub fn texture(&mut self, task: u32, r#ref: u32) -> Option<Texture> {
        match self.made(task, r#ref) {
            Made::Texture(t) => Some(t),
            _ => None,
        }
    }
    pub fn sampler(&mut self, task: u32, r#ref: u32) -> Option<SamplerState> {
        match self.made(task, r#ref) {
            Made::Sampler(s) => Some(s),
            _ => None,
        }
    }
    pub fn fence(&mut self, task: u32, r#ref: u32) -> Option<Fence> {
        match self.made(task, r#ref) {
            Made::Fence(f) => Some(f),
            _ => None,
        }
    }
    pub fn is_heap(&mut self, task: u32, r#ref: u32) -> bool {
        matches!(self.made(task, r#ref), Made::Heap(_) | Made::LazyHeap(_))
    }

    pub fn heap(&mut self, task: u32, r#ref: u32) -> Option<Heap> {
        match self.made(task, r#ref) {
            Made::Heap(h) => Some(h),
            Made::LazyHeap(length) => {
                let mut d = HeapDescriptor::default();
                d.heap_type = HeapType::Placement;
                d.size = length;
                d.resource_options = ResourceOptions::private();
                match self.device.new_heap(&d) {
                    Ok(heap) => {
                        if let Some(o) = self.known(task, r#ref) {
                            o.heap_whole = heap.new_buffer_at_offset(length, ResourceOptions::private(), 0).ok();
                            o.made = Made::Heap(heap.clone());
                        }
                        Some(heap)
                    }
                    Err(e) => {
                        self.complain(format!("heap of {length} bytes: {e}"));
                        None
                    }
                }
            }
            _ => None,
        }
    }
    /// The object's cached state without making anything.
    pub fn known(&mut self, task: u32, r#ref: u32) -> Option<&mut Object> {
        self.tasks.get_mut(&task).and_then(|t| t.get_mut(&r#ref))
    }

    /// Forgets an object (ops 0x25 / 0x28) or a whole task (op 0x20).
    pub fn release(&mut self, task: u32, r#ref: u32) {
        self.pixel_nearest.remove(&(task, r#ref));
        let gone = self.tasks.get_mut(&task).and_then(|t| t.remove(&r#ref));
        match gone {
            Some(o) => {
                if matches!(o.made, Made::Heap(_) | Made::LazyHeap(_)) {
                    self.heap_images.remove(&(task, r#ref));
                }
                self.bury(task, r#ref, &o)
            }
            None => {
                // Never looked up: a function still is what its entry says (the slot is not reused yet).
                let entry = self.lite.task_read(task, self.lite.task_objects(task) + r#ref as u64 * 12, 12);
                if let Some(raw) = entry.filter(|_| self.lite.task_objects(task) != 0) {
                    let entry = [0, 4, 8].map(|i| u32_at(&raw, i));
                    if entry[0] & 0xff == OBJ_FUNCTION {
                        let mut o = Object::new(entry);
                        if self.make(task, &mut o).is_ok() {
                            self.bury(task, r#ref, &o);
                        }
                    }
                }
            }
        }
    }

    fn bury(&mut self, task: u32, r#ref: u32, o: &Object) {
        if let (Made::Function(f), Some(library)) = (&o.made, &o.library) {
            let list = self.graveyard.entry((task, r#ref)).or_default();
            list.push(Grave { library: library.clone(), made: Some(f.clone()) });
            if list.len() > 4 {
                list.remove(0);
            }
        }
    }
    /// `bytes`, shared with the other functions that came as the same.
    fn shared_library(&mut self, bytes: Vec<u8>) -> std::sync::Arc<[u8]> {
        let key = fingerprint(&bytes);
        if let Some(old) = self.libraries.get(&key).and_then(|w| w.upgrade()).filter(|o| o[..] == bytes[..]) {
            return old;
        }
        if self.libraries.len() >= 8192 {
            self.libraries.retain(|_, w| w.strong_count() > 0);
        }
        let new: std::sync::Arc<[u8]> = bytes.into();
        self.libraries.insert(key, std::sync::Arc::downgrade(&new));
        new
    }

    /// The released functions to save: (task, ref, library), in each ref's order.
    pub fn graves(&self) -> Vec<(u32, u32, std::sync::Arc<[u8]>)> {
        self.graveyard.iter().flat_map(|(&(t, r), l)| l.iter().map(move |g| (t, r, g.library.clone()))).collect()
    }

    pub fn add_grave(&mut self, task: u32, r#ref: u32, bytes: &[u8]) {
        let library = self.shared_library(bytes.to_vec());
        self.graveyard.entry((task, r#ref)).or_default().push(Grave { library, made: None });
    }

    /// The objects whose bytes only the GPU holds, to save: (task, ref, newer than the guest's copy, what it is,
    /// a heap's buffer over all of it). Objects the guest has replaced since are left out.
    pub fn only_on_gpu(&self) -> Vec<(u32, u32, bool, Made, Option<Buffer>)> {
        let mut v = Vec::new();
        for (&task, objs) in &self.tasks {
            let list = self.lite.task_objects(task);
            if list == 0 {
                continue;
            }
            for (&r, o) in objs {
                let mut raw = [0u8; 12];
                if !self.lite.task_read_into(task, list + r as u64 * 12, &mut raw) || [0, 4, 8].map(|i| u32_at(&raw, i)) != o.entry {
                    continue;
                }
                let at = (o.entry[2] as u64) << 32 | o.entry[1] as u64;
                let keep = match (&o.made, o.entry_type()) {
                    (Made::Heap(_), _) => o.heap_whole.is_some(),
                    // Its guest copy holds the same, unless the GPU drew on it or the guest took the pages back.
                    (Made::Texture(_), OBJ_TEXTURE | OBJ_TEXTURE_MIPMAPPED) => {
                        o.host_valid && (o.guest_stale || {
                            let n = o.length.div_ceil(PAGE as u64) as usize;
                            self.lite.task_pages(task, o.vpage as u64, n).contains(&0)
                        })
                    }
                    // No guest memory: a texture of its own or of a heap (not a view, nor one over a buffer).
                    (Made::Texture(_), _) if o.surface.is_none() => {
                        self.lite.task_read(task, at, 4).is_some_and(|t| matches!(u32_at(&t, 0), 0x34 | 0x14 | 1 | 0x15 | 0x38))
                    }
                    _ => false,
                };
                if keep {
                    v.push((task, r, o.guest_stale, o.made.clone(), o.heap_whole.clone().filter(|_| matches!(o.made, Made::Heap(_)))));
                }
            }
        }
        v
    }

    /// The surface a resumed Mac had on the screen, made again from its guest pages.
    pub fn show_surface(&mut self, mapping: u64) -> bool {
        if !self.surfaces.contains_key(&mapping) {
            match self.make_surface(mapping) {
                Ok(s) => {
                    self.surfaces.insert(mapping, s);
                }
                Err(e) => {
                    self.complain(format!("state: {e}"));
                    return false;
                }
            }
        }
        true
    }

    /// HV_PVG_TRACE: the objects (task, ref, type) and surfaces whose pages include any of `pages`'.
    pub fn sharers(&self, pages: &[u32]) -> Vec<String> {
        let ptr = |p: u32| if p == 0 { 0 } else { self.lite.page(p).map_or(0, |x| x as usize) };
        let mine: std::collections::HashSet<usize> = pages.iter().map(|&p| ptr(p)).filter(|&p| p != 0).collect();
        let mut out = Vec::new();
        for (task, objects) in &self.tasks {
            for (r, o) in objects {
                let n = o.pages.iter().filter(|&&p| mine.contains(&ptr(p))).count();
                if n > 0 {
                    out.push(format!("task {task} ref {r} type {} ({n} pages of {})", o.entry_type(), o.pages.len()));
                }
            }
        }
        for (m, s) in &self.surfaces {
            let n = s.page_ptrs.iter().filter(|p| mine.contains(p)).count();
            if n > 0 {
                out.push(format!("surface {m} {}x{} fourcc {:08x} ({n} pages of {})", s.width, s.height, s.fourcc, s.page_ptrs.len()));
            }
        }
        out
    }

    /// A texture's or heap's guest copy, mapped at its first page in or out (pvg_metal.m's
    /// `guest_copy`): `make_texture` and `make_heap` map nothing, so without this `page` found no
    /// copy and the guest's bytes never reached them (the Dock's icons, the wallpaper's dither and
    /// lookup textures, all read as magenta).
    pub fn map_guest_copy(&mut self, task: u32, r#ref: u32) {
        let (lite, device) = (self.lite, self.device.clone());
        let Some(o) = self.tasks.get_mut(&task).and_then(|t| t.get_mut(&r#ref)) else { return };
        if o.mapping.is_some() || o.vpage == 0 || o.length == 0 {
            return;
        }
        if let Err(why) = remap(&lite, &device, task, o) {
            self.complain(format!("guest copy of ref {ref}: {why}"));
        }
    }

    /// Objects alive (all tasks) and surfaces mapped.
    pub fn live(&self) -> (usize, usize) {
        (self.tasks.values().map(|t| t.len()).sum(), self.surfaces.len())
    }

    /// What the live objects hold, for the periodic stats: heaps and their bytes, textures and an
    /// estimate of theirs (8 bytes a texel), and the heap textures' kept images.
    pub fn memory(&self) -> String {
        let (mut heaps, mut heap_bytes, mut textures, mut texels) = (0u64, 0u64, 0u64, 0u64);
        for o in self.tasks.values().flat_map(|t| t.values()) {
            match &o.made {
                Made::Heap(h) => {
                    heaps += 1;
                    heap_bytes += h.size();
                }
                Made::Texture(t) => {
                    textures += 1;
                    texels += t.width() as u64 * t.height() as u64 * t.depth().max(1) as u64 * t.array_length().max(1) as u64;
                }
                _ => {}
            }
        }
        let kept: usize = self.heap_images.values().map(|v| v.len()).sum();
        let kept_bytes: u64 = self.heap_images.values().flat_map(|v| v.iter().map(|e| e.2)).sum();
        format!(
            "{heaps} heaps ({} MB), {textures} textures (~{} MB), {kept} heap images kept ({} MB) over {} heaps",
            heap_bytes >> 20, (texels * 8) >> 20, kept_bytes >> 20, self.heap_images.len()
        )
    }

    pub fn release_task(&mut self, task: u32) {
        self.tasks.remove(&task);
        self.graveyard.retain(|&(t, _), _| t != task);
        self.heap_images.retain(|&(t, _), _| t != task);
        self.pixel_nearest.retain(|&(t, _), _| t != task);
    }
    /// Whether surface `m` still lies in the pages it was mapped from, as its descriptor now has them.
    pub fn surface_in_place(&self, m: u64) -> bool {
        let Some(s) = self.surfaces.get(&m) else { return false };
        let Some(desc) = self.lite.surface(m as u32) else { return false };
        let (list, n) = (u32_at(desc, 0), s.page_ptrs.len());
        if list & 1 == 0 {
            return false;
        }
        surface_pages(&self.lite, list, n).is_some_and(|now| now.iter().zip(&s.page_ptrs).all(|(q, &p)| q.map_or(0, |q| q as usize) == p))
    }

    /// Whether an object still lies in the pages it was mapped from.
    pub fn object_in_place(&self, task: u32, r#ref: u32) -> bool {
        let Some(o) = self.tasks.get(&task).and_then(|t| t.get(&r#ref)) else { return false };
        self.lite.task_pages(task, o.vpage as u64, o.pages.len()) == o.pages
    }

    pub fn unmap_surface(&mut self, mapping: u32) {
        self.surfaces.remove(&(mapping as u64));
    }

    fn function_of(&mut self, task: u32, r#ref: Option<u32>) -> Result<Function, String> {
        let r#ref = r#ref.ok_or("no function")?;
        match self.made(task, r#ref) {
            Made::Function(f) => Ok(f),
            _ => Err(format!("function {ref} not made")),
        }
    }

    fn make(&mut self, task: u32, o: &mut Object) -> Result<(), String> {
        let e = o.entry;
        let (ty, size, at) = (e[0] & 0xff, e[0] >> 8, (e[2] as u64) << 32 | e[1] as u64);
        match ty {
            OBJ_BUFFER | 19 => self.make_buffer(task, at, o),
            OBJ_TEXTURE | OBJ_TEXTURE_MIPMAPPED => self.make_texture(task, at, size, o),
            OBJ_FUNCTION => self.make_function(task, at, o),
            OBJ_SERIALIZED => self.make_serialized(task, at, size, o),
            OBJ_LINEAR_TEXTURE | 9 => self.make_linear_texture(task, at, size, o),
            OBJ_MAPPED_TEXTURE => self.make_mapped_texture(task, at, o),
            13 => self.make_heap(task, at, o),
            14 => self.make_heap_buffer(task, at, o),
            0 => Ok(()),
            other => Err(format!("object type {other} (size {size}) not made yet")),
        }
    }

    /// `{u64 length, u32 page, u32 flags}`: the guest's pages as a buffer (`makeBuffer:`).
    fn make_buffer(&mut self, task: u32, at: u64, o: &mut Object) -> Result<(), String> {
        let h = self.lite.task_read(task, at, 16).ok_or("buffer entry unreadable")?;
        o.length = u64_at(&h, 0).div_ceil(PAGE as u64) * PAGE as u64;
        o.vpage = u32_at(&h, 8);
        o.plain_buffer = true;
        let (lite, device) = (self.lite, self.device.clone());
        remap(&lite, &device, task, o)?;
        self.stats.buffers += 1;
        Ok(())
    }

    /// `{length, page}`, a layout table, `{tag, size, ref}`, the description (`makeTexture:`): a
    /// private texture whose guest copy is filled in and written back as the guest asks.
    fn make_texture(&mut self, task: u32, at: u64, size: u32, o: &mut Object) -> Result<(), String> {
        let d = self.lite.task_read(task, at, size as usize).ok_or("texture entry unreadable")?;
        o.length = u64_at(&d, 0);
        o.vpage = u32_at(&d, 8);
        let layout = &d[12..];
        let generate = o.entry[0] & 0xff == OBJ_TEXTURE_MIPMAPPED;
        let mips = if generate { 1 } else { (u16_at(layout, 0) & 0x3fff) as u32 };
        let table = mips as usize * 36;
        if 12 + 0x18 + table + 12 > d.len() {
            return Err("texture entry too small".into());
        }
        o.tex = Some(TexLayout {
            mips,
            slices: u16_at(layout, 2) as u32,
            base: u64_at(layout, 4),
            stride: u64_at(layout, 12),
            block_h: layout.get(0x15).copied().unwrap_or(1),
            table: layout[0x18..0x18 + table].to_vec(),
            generate,
        });
        let rec = &layout[0x18 + table..];
        let tag = u32_at(rec, 0);
        let mut t = texture_descriptor(&rec[12..], tag == 0x34 || tag == 0x39)?;
        if env_on!("HV_PVG_DUMP") {
            self.complain(format!("texture kind: guest-backed {:?} {:?} block rows {}", t.pixel_format, t.texture_type, o.tex.as_ref().map_or(0, |l| l.block_h)));
        }
        t.resource_options = ResourceOptions::private();
        t.usage = t.usage.union(TextureUsage::SHADER_READ);
        let tex = self.device.new_texture(&t).map_err(|e| format!("texture {:?} {}x{}: {e}", t.pixel_format, t.width, t.height))?;
        o.made = Made::Texture(tex);
        o.guest_backed = true;
        self.stats.textures += 1;
        Ok(())
    }

    /// pvg_metal.m's `makeLinearTexture:`: a texture with no guest memory, in a heap, a view, or over a buffer.
    fn make_linear_texture(&mut self, task: u32, at: u64, size: u32, o: &mut Object) -> Result<(), String> {
        let h = self.lite.task_read(task, at, (size as usize).min(96)).ok_or("texture entry unreadable")?;
        let (tag, buffer) = (u32_at(&h, 0), u32_at(&h, 12));
        let made = match tag {
            0x34 | 0x14 | 1 | 0x15 | 0x38 | 9 | 0x37 if env_on!("HV_PVG_DUMP") => {
                let off = match tag { 0x15 | 0x38 => 16, 9 | 0x37 => 32, _ => 12 };
                if let Ok(t) = texture_descriptor(&h[off..], matches!(tag, 0x34 | 0x38 | 0x37)) {
                    self.complain(format!("texture kind: tag {tag:#x} {:?} {:?}", t.pixel_format, t.texture_type));
                }
                return self.make_linear_texture_made(task, &h, tag, buffer, o);
            }
            _ => return self.make_linear_texture_made(task, &h, tag, buffer, o),
        };
        #[allow(unreachable_code)]
        {
            o.made = Made::Texture(made);
        }
        Ok(())
    }

    fn make_linear_texture_made(&mut self, task: u32, h: &[u8], tag: u32, buffer: u32, o: &mut Object) -> Result<(), String> {
        let made = match tag {
            0x34 | 0x14 | 1 => {
                let mut t = texture_descriptor(&h[12..], tag == 0x34)?;
                t.resource_options = ResourceOptions::private();
                self.device.new_texture(&t).map_err(|e| format!("texture {:?}: {e}", t.pixel_format))?
            }
            0x15 | 0x38 => {
                let desc = &h[16..];
                let offset = u64_at(desc, if tag == 0x38 { 0x2c } else { 0x24 });
                let mut t = texture_descriptor(desc, tag == 0x38)?;
                o.parent = Some(buffer);
                // A heap texture is an image in memory of its own, not bound into its heap's memory
                // at the guest's offset. Bound there (HV_PVG_HEAP_PLACED), CoreImage's blurs, which
                // make their stages' textures anew each run over the bytes of the last run's, came
                // out black from some row down, a different row each time, on Adreno: the hello's
                // glass sampled a black wallpaper. Apart, every run is whole. The guest's heaps are
                // private, so no CPU write of their bytes is lost; a texture over bytes another
                // resource of the heap wrote does not see them (CoreImage never reads them so).
                let placed = env_on!("HV_PVG_HEAP_PLACED");
                match self.heap(task, buffer).filter(|_| placed) {
                    Some(heap) => {
                        t.resource_options = ResourceOptions::private();
                        // Metal binds a heap texture beyond its declared usage (CoreAnimation's
                        // blurs do); the runtime serves that for no heap texture, so its image
                        // gets both shader usages where it still fits the guest's offset.
                        let mut wide = t.clone();
                        wide.usage = wide.usage.union(TextureUsage::SHADER_READ).union(TextureUsage::SHADER_WRITE);
                        let narrow = env_on!("HV_PVG_HEAP_NARROW");
                        match if narrow { heap.new_texture_at_offset(&t, offset) } else { heap.new_texture_at_offset(&wide, offset) } {
                            Ok(made) => made,
                            Err(e) => {
                                self.complain(format!("heap texture {:?} {}x{} usage {:?}: not widened: {e}", t.pixel_format, t.width, t.height, t.usage));
                                heap.new_texture_at_offset(&t, offset).map_err(|e| format!("heap texture {:?} at {offset}: {e}", t.pixel_format))?
                            }
                        }
                    }
                    None if !placed && self.is_heap(task, buffer) => {
                        t.resource_options = ResourceOptions::private();
                        t.usage = t.usage.union(TextureUsage::SHADER_READ).union(TextureUsage::SHADER_WRITE);
                        let length = self.known(task, buffer).map_or(0, |h| h.length);
                        let images = self.heap_images.entry((task, buffer)).or_default();
                        if let Some(&(_, _, _, ref image)) = images.iter().find(|(at, d, _, _)| *at == offset && *d == t) {
                            image.clone()
                        } else {
                            let image = self.device.new_texture(&t).map_err(|e| format!("texture {:?}: {e}", t.pixel_format))?;
                            let size = self.device.heap_texture_size_and_align(&t).map_or(t.width * t.height * 8, |s| s.size);
                            let images = self.heap_images.entry((task, buffer)).or_default();
                            images.retain(|(at, _, _, _)| *at != offset);
                            images.push_back((offset, t, size, image.clone()));
                            while images.len() > 1 && images.iter().map(|e| e.2).sum::<u64>() > length.max(size) {
                                images.pop_front();
                            }
                            image
                        }
                    }
                    None => {
                        t.resource_options = ResourceOptions::private();
                        t.usage = t.usage.union(TextureUsage::SHADER_READ).union(TextureUsage::SHADER_WRITE);
                        self.device.new_texture(&t).map_err(|e| format!("texture {:?}: {e}", t.pixel_format))?
                    }
                }
            }
            7 | 8 | 0x1b => {
                let v = &h[16..];
                let format = pixel_format(u16_at(v, 0) as u32)?;
                let ty = TextureType::try_from(u16_at(v, 2) as u32).map_err(|_| "view type")?;
                let (levels, slices) = (u64_at(v, 4)..u64_at(v, 4) + u64_at(v, 12), u64_at(v, 20)..u64_at(v, 20) + u64_at(v, 28));
                o.parent = Some(buffer);
                let from = self.texture(task, buffer).ok_or_else(|| format!("view (tag {tag}) of nothing (ref {buffer})"))?;
                let made = match tag {
                    7 => from.new_texture_view(format),
                    8 => from.new_texture_view_with_levels_slices(format, ty, levels, slices),
                    _ => from.new_texture_view_with_swizzle(format, ty, levels, slices, swizzle(&v[36..40])),
                };
                made.map_err(|e| format!("view tag {tag} as {format:?}: {e}"))?
            }
            9 | 0x37 => {
                let (offset, row) = (u64_at(&h, 16), u64_at(&h, 24));
                let mut t = texture_descriptor(&h[32..], tag == 0x37)?;
                t.resource_options = ResourceOptions::shared();
                t.usage = t.usage.union(TextureUsage::SHADER_READ);
                o.parent = Some(buffer);
                let b = self.buffer(task, buffer).ok_or("linear texture without a buffer")?;
                if let Some(cached) = self
                    .known(task, buffer)
                    .and_then(|bo| bo.linear_textures.iter().find(|(off, r, d, _)| *off == offset && *r == row && *d == t).map(|(_, _, _, tex)| tex.clone()))
                {
                    o.made = Made::Texture(cached);
                    return Ok(());
                }
                let tex = b.new_texture(&t, offset, row).map_err(|e| format!("linear texture {:?} row {row}: {e}", t.pixel_format))?;
                if let Some(bo) = self.known(task, buffer) {
                    if bo.linear_textures.len() >= 16 {
                        bo.linear_textures.remove(0);
                    }
                    bo.linear_textures.push((offset, row, t, tex.clone()));
                }
                tex
            }
            other => return Err(format!("serialized texture tag {other}")),
        };
        o.made = Made::Texture(made);
        self.stats.textures += 1;
        Ok(())
    }

    /// A texture over a display surface (`makeMappedTexture:`): `{u64 mapping, u32 tag, size, ref}`
    /// and the description; the surface's pages come from its descriptor in the mapper's table.
    fn make_mapped_texture(&mut self, task: u32, at: u64, o: &mut Object) -> Result<(), String> {
        let h = self.lite.task_read(task, at, 20 + 0x38).or_else(|| self.lite.task_read(task, at, 20 + 32)).ok_or("surface entry unreadable")?;
        let (mapping, tag) = (u64_at(&h, 0), u32_at(&h, 8));
        let mut t = texture_descriptor(&h[20..], tag == 0x39)?;
        if !self.surfaces.contains_key(&mapping) {
            let s = self.make_surface(mapping)?;
            eprintln!(
                "hengevm: pvg-vk: surface {mapping}: {}x{} {:?}, row {}, fourcc {:08x}",
                s.width, s.height, t.pixel_format, s.row, s.fourcc
            );
            self.surfaces.insert(mapping, s);
            self.stats.surfaces += 1;
        }
        // The plane the texture is over, after the description (PGSerializedTextureDescriptor, then plane and
        // rotation, 16 bits each): pvg_metal.m reads it at the description +0x20 (v1) or +0x28 (v2).
        let plane = h.get(20 + if tag == 0x39 { 0x28 } else { 0x20 }..).filter(|b| b.len() >= 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
        let s = &self.surfaces[&mapping];
        t.resource_options = ResourceOptions::shared();
        t.usage = t.usage.union(TextureUsage::SHADER_READ);
        if s.planes.len() < 2 {
            t.usage = t.usage.union(TextureUsage::RENDER_TARGET);
        }
        t.swizzle = TextureSwizzleChannels::DEFAULT;
        if let Some((_, _, cached)) = s.textures.iter().find(|(p, d, _)| *p == plane && *d == t) {
            o.made = Made::Texture(cached.clone());
            o.surface = Some(mapping);
            return Ok(());
        }
        if s.planes.len() >= 2 {
            dump_planes(mapping, plane, &t, s, self.lite.surface(mapping as u32));
        }
        let tex = if s.planes.len() >= 2 {
            // newTextureWithDescriptor:iosurface:plane: over the guest's planes: one plane as R8/RG8 (a decoder's
            // or Safari's tiles), or the two-plane YCbCr formats, which the runtime converts from both planes.
            let p = if plane < s.planes.len() { plane } else { 0 };
            let (at, chroma) = (&s.planes[p], &s.planes[1]);
            let matrix = if s.width >= 1280 || s.height >= 720 { SurfaceYCbCrMatrix::Itu709 } else { SurfaceYCbCrMatrix::Itu601 };
            let facts = IoSurfaceYCbCr::new(s.fourcc, p as u64, [s.width as u64, s.height as u64], s.first + chroma.offset, chroma.row).with_matrix(matrix);
            let over = IoSurfacePlane::new(s.first + at.offset, at.row, true).with_ycbcr(facts);
            let made = s.buffer.new_texture_with_iosurface_plane(&t, over).or_else(|e| {
                eprintln!("hengevm: pvg-vk: surface {mapping}: {:?} on plane {p} cannot be drawn into ({e}): read only", t.pixel_format);
                // Video formats cannot be drawn into: read only, as pvg_metal.m retries.
                let mut read = t.clone();
                read.usage = TextureUsage::SHADER_READ;
                s.buffer.new_texture_with_iosurface_plane(&read, over)
            });
            made.map_err(|e| format!("surface {mapping}: {:?} on plane {p} of {} ({}x{} row {}): {e}", t.pixel_format, s.planes.len(), at.width, at.height, at.row))?
        } else {
            s.buffer.new_texture(&t, s.first, s.row).map_err(|e| format!("surface {mapping}: {:?} row {}: {e}", t.pixel_format, s.row))?
        };
        if let Some(sm) = self.surfaces.get_mut(&mapping) {
            if sm.textures.len() >= 8 {
                sm.textures.remove(0);
            }
            sm.textures.push((plane, t, tex.clone()));
        }
        self.stats.textures += 1;
        o.made = Made::Texture(tex);
        o.surface = Some(mapping);
        Ok(())
    }

    fn make_surface(&mut self, mapping: u64) -> Result<Surface, String> {
        let desc = self.lite.surface(mapping as u32).ok_or_else(|| format!("surface {mapping} has no descriptor"))?;
        let (list, alloc, row, first) = (u32_at(desc, 0), u64_at(desc, 0x18), u64_at(desc, 0x30), u32_at(desc, 0x60) as u64);
        // Video and Safari's tiles: luma, chroma (and alpha) planes, each drawn or sampled on its own,
        // or both together through a two-plane YCbCr format (make_mapped_texture).
        let planes: Vec<SurfacePlane> = if desc[0x3e] >= 2 {
            (0..(desc[0x3e] as usize).min(4))
                .map(|i| {
                    let p = &desc[0x80 + i * 0x80..];
                    SurfacePlane { offset: u64_at(p, 8), width: u64_at(p, 0x20), height: u64_at(p, 0x28), row: u64_at(p, 0x30) }
                })
                .collect()
        } else {
            Vec::new()
        };
        let length = (alloc + first).div_ceil(PAGE as u64) * PAGE as u64;
        let n = (length / PAGE as u64) as usize;
        if list & 1 == 0 {
            return Err(format!("surface {mapping} has no pages"));
        }
        let ptrs = surface_pages(&self.lite, list, n).ok_or_else(|| format!("surface {mapping}: page list of {n} pages unreadable"))?;
        let page_ptrs: Vec<usize> = ptrs.iter().map(|p| p.map_or(0, |p| p as usize)).collect();
        let m = std::sync::Arc::new(Mapping::of_pages(&ptrs).ok_or("surface pages: no memfd guest RAM (HV_RAM_FILE=memfd)")?);
        let buffer = buffer_over(&self.device, &m)?;
        let synced = guest_hash(&m);
        Ok(Surface {
            buffer,
            mapping: m,
            row,
            first,
            width: u64_at(desc, 0x20) as u32,
            height: u64_at(desc, 0x28) as u32,
            fourcc: u32_at(desc, 4),
            planes,
            synced,
            changes: 0,
            page_ptrs,
            drawn: 0,
            scanout: false,
            watch: 0,
            present_texture: None,
            textures: Vec::new(),
            gpu_drawn: false,
            quiet: 0,
            hot: 0,
            checked: None,
            copy_out_gen: 0,
        })
    }

    /// `{u32 page, u64 length, u8 flags}`: deferred GPU heap; materialized on demand only if a heap
    /// buffer or `info 463` requires it (standalone `heap_images` textures skip allocation).
    fn make_heap(&mut self, task: u32, at: u64, o: &mut Object) -> Result<(), String> {
        let h = self.lite.task_read(task, at, 13).ok_or("heap entry unreadable")?;
        let length = u64_at(&h, 4);
        o.heap_whole = None;
        o.made = Made::LazyHeap(length);
        o.length = length.div_ceil(PAGE as u64) * PAGE as u64;
        o.vpage = u32_at(&h, 0);
        o.guest_backed = true;
        Ok(())
    }

    /// `{u32 heap, u64 offset, u64 length}`.
    fn make_heap_buffer(&mut self, task: u32, at: u64, o: &mut Object) -> Result<(), String> {
        let h = self.lite.task_read(task, at, 20).ok_or("heap buffer entry unreadable")?;
        let (heap_ref, offset, length) = (u32_at(&h, 0), u64_at(&h, 4), u64_at(&h, 12));
        o.parent = Some(heap_ref);
        let b = match self.heap(task, heap_ref) {
            Some(heap) => heap.new_buffer_at_offset(length, ResourceOptions::private(), offset),
            None => self.device.new_buffer(length, ResourceOptions::private()),
        }
        .map_err(|e| format!("heap buffer {length} at {offset}: {e}"))?;
        o.made = Made::Buffer(b);
        Ok(())
    }

    fn make_function(&mut self, task: u32, at: u64, o: &mut Object) -> Result<(), String> {
        let h = self.lite.task_read(task, at, 20).ok_or("function header unreadable")?;
        let (off, len) = (u64_at(&h, 0), u32_at(&h, 8) as usize);
        if len == 0 || len > 64 << 20 {
            return Err(format!("function library of {len} bytes"));
        }
        let bytes = self.lite.task_read(task, off, len).ok_or("function library unreadable")?;
        let (name, f) = function_from(&self.device, &bytes)?;
        dump_function(&name, &bytes);
        o.library = Some(self.shared_library(bytes));
        o.made = Made::Function(f);
        self.stats.functions += 1;
        Ok(())
    }

    fn make_serialized(&mut self, task: u32, at: u64, size: u32, o: &mut Object) -> Result<(), String> {
        if !(12..=1 << 20).contains(&size) {
            return Ok(());
        }
        let data = self.lite.task_read(task, at, size as usize).ok_or("serialized object unreadable")?;
        let tag = u32_at(&data, 0);
        o.made = match tag {
            0xe | 0x33 | 0xb => {
                let decoded = pipeline::decode(&data).map_err(|e| format!("pipeline (tag {tag:#x}): {e}"))?;
                let (label, unknown) = match &decoded {
                    Pipeline::Render(r) => (r.label.clone(), r.unknown.clone()),
                    Pipeline::Compute(c) => (None, c.unknown.clone()),
                    Pipeline::Tile(t) => (t.label.clone(), Vec::new()),
                };
                o.label = label.clone();
                o.color_writes = match &decoded {
                    Pipeline::Render(r) => Some(r.color_attachments.iter().filter(|a| a.write_mask & 15 != 0 && a.index < 8).fold(0u8, |m, a| m | 1 << a.index)),
                    _ => None,
                };
                o.color_bound = match &decoded {
                    Pipeline::Render(r) => Some(r.color_attachments.iter().filter(|a| a.pixel_format != 0 && a.index < 8).fold(0u8, |m, a| m | 1 << a.index)),
                    _ => None,
                };
                if let Pipeline::Render(r) = &decoded {
                    o.simple_texture = self.function_of(task, r.fragment_function).is_ok_and(|f| f.name() == "SimpleTextureFragment");
                }
                if let Pipeline::Compute(c) = &decoded {
                    // Compute pipelines carry no label: their kernel's name (debug logs, HV_PVG_SKIP).
                    o.label = self.function_of(task, c.compute_function).ok().map(|f| format!("kernel {}", f.name()));
                }
                if !unknown.is_empty() {
                    // Made without them; their bytes, to work them out (henge-android notes/phase2-gpu.md).
                    let hex: String = data.iter().take(256).map(|b| format!("{b:02x}")).collect();
                    self.complain(format!("pipeline {} (tag {tag:#x}): keys not known yet {unknown:?}, made without them; bytes {hex}",
                        label.unwrap_or_default()));
                }
                let made = self.make_pipeline(task, &decoded)?;
                if let Made::Compute(state) = &made {
                    o.kernel_texture_writes = if state.writes_textures() {
                        state.compiled_reflection().map(|r| {
                            r.bindings().iter().filter(|b| b.binding_type() == BindingType::Texture && b.access() != BindingAccess::ReadOnly).map(|b| b.index()).collect()
                        }).unwrap_or_else(|_| (0..128).collect())
                    } else {
                        Vec::new().into()
                    };
                    o.kernel_writes = state.compiled_reflection().map(|r| {
                        r.bindings().iter().filter(|b| b.binding_type() == BindingType::Buffer && b.access() != BindingAccess::ReadOnly).map(|b| b.index()).collect()
                    }).unwrap_or_else(|_| (0..ANY_BUFFER).collect()); // not known (a `void` argument, say)
                }
                made
            }
            3 => Made::Sampler(self.make_sampler(task, &data)?),
            4 => Made::DepthStencil(self.make_depth_stencil(&data)?),
            0xd => Made::Fence(self.device.new_fence()),
            other => return Err(format!("serialized object tag {other}")),
        };
        Ok(())
    }

    /// `{tag, size, ref, u64 bits, f32 lod min, f32 lod max}` (pvg_metal.m's sampler).
    fn make_sampler(&mut self, task: u32, w: &[u8]) -> Result<SamplerState, String> {
        let bits = u64_at(w, 12);
        let field = |shift: u32, mask: u64| ((bits >> shift) & mask) as u32;
        let mut d = SamplerDescriptor::default();
        d.min_filter = SamplerMinMagFilter::try_from(field(0, 3)).map_err(|_| "min filter")?;
        d.mag_filter = SamplerMinMagFilter::try_from(field(2, 3)).map_err(|_| "mag filter")?;
        d.lod_average = field(4, 1) != 0;
        d.compare_function = CompareFunction::try_from(field(5, 7)).map_err(|_| "compare")?;
        let mode = |v| SamplerAddressMode::try_from(v).map_err(|_| format!("address mode {v}"));
        d.s_address_mode = mode(field(8, 15))?;
        d.t_address_mode = mode(field(12, 15))?;
        d.r_address_mode = mode(field(16, 15))?;
        d.border_color = SamplerBorderColor::try_from(field(20, 15)).map_err(|_| "border color")?;
        d.mip_filter = SamplerMipFilter::try_from(field(24, 3)).map_err(|_| "mip filter")?;
        d.max_anisotropy = field(26, 31).max(1);
        d.normalized_coordinates = field(31, 1) != 0;
        d.lod_min_clamp = f32_at(w, 20);
        d.lod_max_clamp = f32_at(w, 24);
        if env_on!("HV_PVG_SAMPLER_LOG") {
            eprintln!("hengevm: pvg-vk: sampler ref {} bits {bits:#x}: min {:?} mag {:?} mip {:?} lod {}..{} average {} address {:?}/{:?} normalized {}",
                u32_at(w, 8), d.min_filter, d.mag_filter, d.mip_filter, d.lod_min_clamp, d.lod_max_clamp, d.lod_average,
                d.s_address_mode, d.t_address_mode, d.normalized_coordinates);
        }
        if !d.normalized_coordinates && (d.min_filter == SamplerMinMagFilter::Linear || d.mag_filter == SamplerMinMagFilter::Linear) {
            let mut n = d;
            n.min_filter = SamplerMinMagFilter::Nearest;
            n.mag_filter = SamplerMinMagFilter::Nearest;
            if let Ok(st) = self.device.new_sampler_state(&n) {
                self.pixel_nearest.insert((task, u32_at(w, 8)), st);
            }
        }
        self.device.new_sampler_state(&d).map_err(|e| format!("sampler: {e}"))
    }

    /// `{tag, size, ref, flags, front {ops, read, write}, back {...}}` (pvg_metal.m's depth-stencil).
    fn make_depth_stencil(&mut self, w: &[u8]) -> Result<DepthStencilState, String> {
        let f = u32_at(w, 12);
        let mut d = DepthStencilDescriptor::default();
        d.depth_compare_function = CompareFunction::try_from(f & 7).map_err(|_| "depth compare")?;
        d.depth_write_enabled = (f >> 3) & 1 != 0;
        for side in 0..2 {
            if (f >> (4 + side)) & 1 == 0 {
                continue;
            }
            let t = 16 + side as usize * 12;
            let ops = u32_at(w, t);
            let op = |v: u32| StencilOperation::try_from(v).map_err(|_| format!("stencil op {v}"));
            let mut s = StencilDescriptor::default();
            s.stencil_compare_function = CompareFunction::try_from(ops & 7).map_err(|_| "stencil compare")?;
            s.stencil_failure_operation = op((ops >> 3) & 7)?;
            s.depth_failure_operation = op((ops >> 6) & 7)?;
            s.depth_stencil_pass_operation = op((ops >> 9) & 7)?;
            s.read_mask = u32_at(w, t + 4);
            s.write_mask = u32_at(w, t + 8);
            if side == 0 {
                d.front_face_stencil = s;
            } else {
                d.back_face_stencil = s;
            }
        }
        self.device.new_depth_stencil_state(&d).map_err(|e| format!("depth-stencil: {e}"))
    }

    fn render_state(&self, r: &pipeline::RenderPipeline, vertex: &Function, fragment: Option<&Function>, options: &PipelineOptions)
        -> Result<RenderPipelineState, String> {
                let mut d = RenderPipelineDescriptor::new(StageSource::Function(vertex.function_descriptor()));
                if let Some(f) = fragment {
                    d.fragment = Some(StageSource::Function(f.function_descriptor()));
                }

                if !r.attributes.is_empty() {
                    let mut vd = VertexDescriptor::new();
                    for a in &r.attributes {
                        let format = VertexFormat::try_from(a.format).map_err(|_| format!("vertex format {}", a.format))?;
                        vd.attributes.insert(a.index, VertexAttributeDescriptor::new(format, a.offset, a.buffer_index));
                    }
                    for l in &r.layouts {
                        let mut ld = VertexBufferLayoutDescriptor::new(Some(l.stride));
                        ld.step_function = metal2vulkan::metal::VertexStepFunction::try_from(l.step_function)
                            .map_err(|_| format!("vertex step function {}", l.step_function))?;
                        ld.step_rate = l.step_rate;
                        vd.layouts.insert(l.buffer_index, ld);
                    }
                    d.vertex_descriptor = Some(vd);
                }
                for a in r.color_attachments.iter().filter(|a| attached(a)) {
                    if let Some(slot) = d.color_attachments.get_mut(a.index as usize) {
                        *slot = Some(attachment(a)?);
                    }
                }
                if r.depth_format != 0 {
                    d.depth_format = Some(pixel_format(r.depth_format)?);
                }
                if r.stencil_format != 0 {
                    d.stencil_format = Some(pixel_format(r.stencil_format)?);
                }
                if r.raster_samples > 1 {
                    d.raster_sample_count = r.raster_samples; // a pass of as many samples refuses a state of one
                }
                let label = r.label.clone().unwrap_or_default();
                if label.is_empty() && env_on!("HV_PVG_TRACE_SIZE") {
                    eprintln!("trace: unlabeled render pipeline: vertex {} fragment {} {r:?}", vertex.name(), fragment.map_or("-", |f| f.name()));
                }
                if std::env::var("HV_PVG_FDUMP_LABEL").is_ok_and(|w| !w.is_empty() && label.contains(&w)) {
                    let formats: Vec<_> = d.color_attachments.iter().flatten().map(|a| format!("{:?}", a.pixel_format)).collect();
                    eprintln!("hengevm: pvg-vk: fdump pipeline {label}: vertex {} fragment {} colors {formats:?}",
                        vertex.name(), fragment.map_or("-", |f| f.name()));
                }
                self.device.new_render_pipeline_state(&d, options).map_err(|e| format!("render pipeline {label}: {e}"))
    }

    fn make_pipeline(&mut self, task: u32, p: &Pipeline) -> Result<Made, String> {
        let options = PipelineOptions::default();
        match p {
            Pipeline::Render(r) => {
                // The functions its refs name now first, then those released under them, newest first:
                // the first pair the device makes a pipeline of (see `graveyard`).
                let candidates = |me: &mut Self, f: Option<u32>| -> Vec<Option<Function>> {
                    let Some(f) = f else { return vec![None] };
                    let mut v: Vec<Option<Function>> = me.function_of(task, Some(f)).ok().map(Some).into_iter().collect();
                    let device = me.device.clone();
                    if let Some(old) = me.graveyard.get_mut(&(task, f)) {
                        v.extend(old.iter_mut().rev().filter_map(|g| {
                            if g.made.is_none() {
                                g.made = function_from(&device, &g.library).ok().map(|f| f.1);
                            }
                            g.made.clone().map(Some)
                        }));
                    }
                    v
                };
                let (vs, fs) = (candidates(self, r.vertex_function), candidates(self, r.fragment_function));
                if vs.is_empty() || fs.is_empty() {
                    return Err(format!("render pipeline {}: function not made", r.label.clone().unwrap_or_default()));
                }
                let mut first_err = None;
                for (i, v) in vs.iter().enumerate() {
                    for (j, f) in fs.iter().enumerate() {
                        match self.render_state(r, v.as_ref().unwrap(), f.as_ref(), &options) {
                            Ok(state) => {
                                if i + j > 0 {
                                    self.stats.revived += 1;
                                }
                                self.stats.render += 1;
                                return Ok(Made::Render(state));
                            }
                            Err(e) => {
                                first_err.get_or_insert(e);
                            }
                        }
                    }
                }
                Err(first_err.unwrap())
            }
            Pipeline::Tile(t) => {
                let tile = self.function_of(task, t.tile_function)?;
                let mut d = TileRenderPipelineDescriptor::new(StageSource::Function(tile.function_descriptor()));
                for a in t.color_attachments.iter().filter(|a| attached(a)) {
                    if let Some(slot) = d.color_attachment_formats.get_mut(a.index as usize) {
                        *slot = Some(pixel_format(a.pixel_format)?);
                    }
                }
                if t.max_threads > 0 {
                    d.max_total_threads_per_threadgroup = Some(t.max_threads as u32);
                }
                let label = t.label.clone().unwrap_or_default();
                let state = self.device.new_tile_render_pipeline_state(&d, &options).map_err(|e| format!("tile pipeline {label}: {e}"))?;
                self.stats.tile += 1;
                Ok(Made::Render(state))
            }
            Pipeline::Compute(c) => {
                let kernel = self.function_of(task, c.compute_function)?;
                let mut d = ComputePipelineDescriptor::new(StageSource::Function(kernel.function_descriptor()));
                d.threadgroup_size_is_multiple_of_execution_width = c.threadgroup_multiple;
                let state = self.device.new_compute_pipeline_state(&d, &options).map_err(|e| format!("compute pipeline: {e}"))?;
                self.stats.compute += 1;
                Ok(Made::Compute(state))
            }
        }
    }
}

/// Page list entries in one guest page.
const LIST_ENTRIES: usize = PAGE / 4;

/// A surface's `n` pages from its page list (`None` in it: a hole).
fn surface_pages(lite: &Lite, list: u32, n: usize) -> Option<Vec<Option<*mut u8>>> {
    let entries = |list: u32, n: usize| {
        let table = lite.phys(((list & !3) as u64) << 12, n as u64 * 4).filter(|_| list & 1 != 0)?;
        Some(unsafe { std::slice::from_raw_parts(table as *const u32, n) }.to_vec())
    };
    let all = flat_list(n, |of, count| entries(of.unwrap_or(list), count))?;
    Some(all.iter().map(|&e| if e & 1 == 0 { None } else { lite.phys(((e & !3) as u64) << 12, PAGE as u64) }).collect())
}

/// The `n` entries of a page list; `read(None, k)` gives the first `k` of its first page, `read(Some(e), k)`
/// those of the page `e` names. An entry is a 16 KB page's address >> 12, bit 0 set where there is one. One page
/// holds [`LIST_ENTRIES`] of them; a larger surface's list has two levels, the first page naming, with bit 1
/// set too, the pages that hold the entries. Anything else is refused: what follows the list in guest RAM is
/// not part of it, and an entry misread there is a page of something else that a write-back would destroy.
fn flat_list(n: usize, read: impl Fn(Option<u32>, usize) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let all = if n <= LIST_ENTRIES {
        read(None, n)?
    } else {
        let lists = n.div_ceil(LIST_ENTRIES);
        let top = read(None, LIST_ENTRIES)?;
        if lists > LIST_ENTRIES || top[..lists].iter().any(|&e| e & 3 != 3) || top[lists..].iter().any(|&e| e & 1 != 0) {
            return None;
        }
        let mut all = Vec::with_capacity(n);
        for (i, &e) in top[..lists].iter().enumerate() {
            all.extend(read(Some(e), (n - i * LIST_ENTRIES).min(LIST_ENTRIES))?);
        }
        all
    };
    (!all.iter().any(|&e| e & 3 == 3)).then_some(all)
}

/// Maps (again) an object's guest pages; a plain buffer's object is a buffer over them.
///
/// Where the buffer is a copy of the pages (Adreno), a new mapping keeps it: the textures and views
/// made over the buffer go on reading it, and the next exec copies the new pages in (`synced` 0).
/// A new copy for each change of the guest's page table (its pages appear as it first touches
/// them) left those textures reading the first copy, never filled again (the login screen's 4K
/// wallpaper read as zeros), and kept every old copy alive under them.
fn remap(lite: &Lite, device: &Device, task: u32, o: &mut Object) -> Result<(), String> {
    let (m, pages) = Mapping::of_task(lite, task, o.vpage as u64, o.length).ok_or("guest pages: no memfd guest RAM (HV_RAM_FILE=memfd)")?;
    let m = std::sync::Arc::new(m);
    if let (Some(b), Some(old)) = (&o.guest_copy, &o.mapping) {
        if is_copy(b, old) && b.length() as usize >= m.len {
            if o.plain_buffer {
                // Defer the copy until the exec's hazard-checked sync so an in-flight GPU command
                // buffer reading `b` is never clobbered mid-execution.
                o.synced = None;
                o.quiet = 0;
            }
            o.pages = pages;
            o.mapping = Some(m);
            return Ok(());
        }
    }
    let b = buffer_over(device, &m)?;
    o.linear_textures.clear();
    o.pages = pages;
    o.mapping = Some(m);
    if o.plain_buffer {
        o.made = Made::Buffer(b.clone());
        o.synced = None;
        o.quiet = 0;
    }
    o.guest_copy = Some(b);
    Ok(())
}

/// HV_PVG_DUMP=DIR (debugging): a multi-plane surface's descriptor, plane layout and plane bytes as
/// the first texture over it is made (once per surface and plane asked), to DIR/surface-MAPPING-*.
fn dump_planes(mapping: u64, plane: usize, t: &TextureDescriptor, s: &Surface, desc: Option<&[u8]>) {
    use std::io::Write;
    static DONE: std::sync::Mutex<Vec<(u64, usize)>> = std::sync::Mutex::new(Vec::new());
    let Ok(dir) = std::env::var("HV_PVG_DUMP") else { return };
    let mut done = DONE.lock().unwrap();
    if done.contains(&(mapping, plane)) || done.len() > 64 {
        return;
    }
    done.push((mapping, plane));
    let _ = std::fs::create_dir_all(&dir);
    let base = format!("{dir}/surface-{mapping}");
    let mut info = format!(
        "surface {mapping}: {}x{} fourcc {:08x} first {} row {} mapping {} bytes\ntexture on plane {plane}: {:?} {}x{} usage {:?}\n",
        s.width, s.height, s.fourcc, s.first, s.row, s.mapping.len, t.pixel_format, t.width, t.height, t.usage
    );
    for (i, p) in s.planes.iter().enumerate() {
        info += &format!("plane {i}: offset {} row {} {}x{}\n", p.offset, p.row, p.width, p.height);
        let from = (s.first + p.offset) as usize;
        let n = (p.row * p.height) as usize;
        if plane == 0 && from + n <= s.mapping.len {
            let bytes = unsafe { std::slice::from_raw_parts(s.mapping.snapshot().add(from), n) };
            let _ = std::fs::write(format!("{base}-plane{i}.bin"), bytes);
        }
    }
    if let Some(d) = desc {
        let _ = std::fs::write(format!("{base}-desc.bin"), &d[..0x280.min(d.len())]);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{base}.txt")) {
        let _ = f.write_all(info.as_bytes());
    }
}

/// HV_PVG_DUMP=DIR: a multi-plane surface's planes as the guest wrote them, its Nth change.
fn dump_frame(s: &Surface, why: &str, nth: u32) {
    let Ok(dir) = std::env::var("HV_PVG_DUMP") else { return };
    let _ = std::fs::create_dir_all(&dir);
    let id = s.mapping.as_mut_ptr() as usize;
    for (i, p) in s.planes.iter().enumerate() {
        let from = (s.first + p.offset) as usize;
        let n = (p.row * p.height) as usize;
        if from + n <= s.mapping.len {
            let base = if why == "gpu" { s.bytes() } else { s.mapping.snapshot() };
            let bytes = unsafe { std::slice::from_raw_parts(base.add(from), n) };
            let _ = std::fs::write(format!("{dir}/frame-{id:x}-{why}{nth}-plane{i}-{}x{}-row{}.bin", p.width, p.height, p.row), bytes);
        }
    }
}

/// HV_PVG_FDUMP=DIR (debugging): each function's library as the guest sent it, once per name, to
/// DIR/NAME.metallib. Apple's shaders: keep the files local.
fn dump_function(name: &str, bytes: &[u8]) {
    static DONE: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    let Ok(dir) = std::env::var("HV_PVG_FDUMP") else { return };
    let mut done = DONE.lock().unwrap();
    let done = done.get_or_insert_with(Default::default);
    // Stitched functions share a name ("air.vertexFetchFunction"): those are told apart by content.
    let name = if name.starts_with("air.") {
        format!("{name}-{:016x}", bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3)))
    } else {
        name.to_string()
    };
    if done.len() > 4000 || !done.insert(name.clone()) {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '.' { c } else { '_' }).take(180).collect();
    let _ = std::fs::write(format!("{dir}/{safe}.metallib"), bytes);
}

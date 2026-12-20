//! One exec replayed on the runtime: pvg_metal.m's `exec:`, `beginPass:`, `render:`, `compute:`,
//! `blit:`, `info:` and `page:toGuest:`, call for call. Tags and record layouts are the guest
//! driver's, as that file lists them.

use crate::objects::{texture_descriptor, Made, Object, Objects};
use metal2vulkan::metal::{ResourceUsage, BarrierScope, CullMode, DepthClipMode, IndexType, RenderStages, TriangleFillMode, Winding};
use metal2vulkan_runtime::{
    BlitCommandEncoder, BlitOption, Buffer, ClearColor, CommandBuffer, CommandQueue, ComputeCommandEncoder, DrawPrimitiveType, LoadAction,
    Origin, RenderCommandEncoder, RenderPassDescriptor, ResourceRef, ScissorRect, Size, StoreAction, Texture, Viewport,
};

enum Encoder {
    Render(RenderCommandEncoder),
    Compute(ComputeCommandEncoder),
    Blit(BlitCommandEncoder),
}

impl Encoder {
    fn end(self, objects: &mut Objects) {
        let r = match self {
            Encoder::Render(e) => e.end_encoding(),
            Encoder::Compute(e) => e.end_encoding(),
            Encoder::Blit(e) => e.end_encoding(),
        };
        if let Err(e) = r {
            objects.complain(format!("end encoding: {e}"));
        }
    }
}

/// A pass of the window server's copies of the last frame's rects, made blits after it
/// (`Replay::copy_draw`): its color 0, the texture its draws sample, its vertex buffers
/// (`index -> (ref, offset)`) and the rects so far.
struct BlitPass {
    /// A scissor or viewport set that is not the whole of color 0: its draws are drawn.
    clipped: bool,
    dst: Texture,
    src: Option<Texture>,
    vbufs: std::collections::HashMap<u32, (u32, u64)>,
    rects: Vec<(Texture, [u64; 4])>,
}

/// Debugging: why a copy was drawn, not made a blit (the first 40).
fn copy_drawn(why: &str) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 40 {
        eprintln!("hengevm: pvg-vk: copy drawn: {why}");
    }
}

/// A record's payload.
struct Rec<'a>(&'a [u8]);

impl Rec<'_> {
    fn u16(&self, at: usize) -> u16 {
        self.0.get(at..at + 2).map_or(0, |w| u16::from_le_bytes(w.try_into().unwrap()))
    }
    fn u32(&self, at: usize) -> u32 {
        self.0.get(at..at + 4).map_or(0, |w| u32::from_le_bytes(w.try_into().unwrap()))
    }
    fn u64(&self, at: usize) -> u64 {
        self.0.get(at..at + 8).map_or(0, |w| u64::from_le_bytes(w.try_into().unwrap()))
    }
    fn f32(&self, at: usize) -> f32 {
        f32::from_bits(self.u32(at))
    }
    fn f64(&self, at: usize) -> f64 {
        f64::from_bits(self.u64(at))
    }
    fn size3(&self, at: usize) -> Size {
        Size::new(self.u64(at), self.u64(at + 8), self.u64(at + 16))
    }
    fn origin(&self, at: usize) -> Origin {
        Origin::new(self.u64(at), self.u64(at + 8), self.u64(at + 16))
    }
    fn len(&self) -> usize {
        self.0.len()
    }
}

#[derive(Default)]
struct PrePass {
    raster_samples: u32,
    imageblock: u32,
    threadgroup: u32,
    tile: (u32, u32),
}

#[derive(Default)]
pub struct Counts {
    pub execs: u64,
    /// Render pipeline sets skipped as the one already set.
    pub pipelines_kept: u64,
    pub draws: u64,
    pub dispatches: u64,
    /// Bytes of the buffers its kernels write, kept to compare (`Replay::kernel_outputs`).
    pub kernel_out_bytes: u64,
    pub passes: u64,
    pub failed_calls: u64,
    /// Passes of copies made blits (`Replay::copy_blits`).
    pub copy_blit_passes: u64,
}

/// HV_PVG_TRACE_TASKS=FROM-TO: every pass and blit of those execs, with its task.
fn trace_tasks(exec: u64) -> bool {
    static RANGE: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
    RANGE
        .get_or_init(|| {
            let v = std::env::var("HV_PVG_TRACE_TASKS").ok()?;
            let (a, b) = v.split_once('-')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .is_some_and(|(a, b)| (a..=b).contains(&exec))
}

/// The present's conversion on the GPU: pvg-vk's own kernel (kernels/to_rgba8.ll) and the buffer it
/// writes the frame into, 8-bit RGBA.
pub struct ToRgba8 {
    state: metal2vulkan_runtime::ComputePipelineState,
    /// The frames' buffers: one the screen may still be reading while the GPU writes the
    /// next into another.
    outs: Vec<std::sync::Arc<GpuFrame>>,
}

/// A frame the GPU converted, in its own buffer, shown from there (`screen::Bytes`).
pub struct GpuFrame {
    buf: Buffer,
    len: usize,
}

impl crate::screen::Bytes for GpuFrame {
    fn bytes(&self) -> &[u8] {
        match self.buf.contents() {
            Some(p) => unsafe { std::slice::from_raw_parts(p.as_ptr(), self.len) },
            None => &[],
        }
    }
    fn vk_buffer(&self) -> Option<(ash::vk::Buffer, u64)> {
        Some(unsafe { self.buf.vk_buffer() })
    }
}

/// A present converting on the GPU, queued after the execs before it: its frame, once `cb` is done.
pub struct PresentFlight {
    cb: CommandBuffer,
    out: std::sync::Arc<GpuFrame>,
    pub width: u32,
    pub height: u32,
    /// The surface presented (its guest mapping).
    pub mapping: u64,
}

impl PresentFlight {
    pub fn done(&self) -> bool {
        matches!(self.cb.status(), metal2vulkan_runtime::CommandBufferStatus::Completed | metal2vulkan_runtime::CommandBufferStatus::Error)
    }
    /// The frame's 8-bit RGBA words, once the GPU wrote them (waits for it).
    pub fn frame(&self) -> Option<std::sync::Arc<dyn crate::screen::Bytes>> {
        let t = std::time::Instant::now();
        self.cb.wait_until_completed().ok()?;
        crate::objects::spent(&WAIT_NS, t);
        Some(self.out.clone())
    }
}

pub struct Replay {
    /// HV_PVG_FRAME_LOG: the exec that last wrote each surface (by mapping).
    pub last_write: std::collections::HashMap<u64, u64>,
    pub objects: Objects,
    queue: CommandQueue,
    pub counts: Counts,
    pipeline_set: bool,
    /// Draws recorded in the current render encoder (HV_PVG_DRAW_BARRIER).
    pass_draws: u32,
    /// HV_PVG_TRACE_SIZE: the open pass draws into a display surface of the traced size, so its
    /// scissors, viewports, pipelines and draws are logged.
    scan_trace: bool,
    /// HV_PVG_COPYCHECK: the open traced pass's display surface, the one its fragment texture 0
    /// reads, and each copy-forward draw's rects (dst, src, rects, exec), checked at the present.
    scan_target: Option<u64>,
    scan_src: Option<u64>,
    /// The pass beginning is a pass of copies alone, its records say (`begin_pass`).
    copy_pass: bool,
    /// The pass's copies, made blits after it (`copy_blits`).
    blit_pass: Option<BlitPass>,
    pub copy_checks: Vec<(u64, u64, Vec<[u32; 4]>, u64, (u32, u32, u64, Vec<u8>))>,
    /// The render pipeline the open encoder has set (its ref), 0 for none: setting it again is skipped.
    last_pipeline: u32,
    /// HV_PVG_PASSDUMP: the fragment buffers bound (index -> ref, offset) and the pipeline's label.
    frag_bufs: std::collections::HashMap<u32, (u32, u64)>,
    vert_bufs: std::collections::HashMap<u32, (u32, u64)>,
    label: String,
    skip_label: String,
    pre: PrePass,
    /// HV_PVG_PASSDUMP: one frame's passes, while armed.
    pub dump: Option<crate::passdump::PassDump>,
    /// Made at the first present of a half-float frame; `Err` once it could not be.
    to_rgba8: Option<Result<ToRgba8, ()>>,
    /// Plain buffers already synced in the current exec (by ref), so any buffer bound outside `res`
    /// is synced once on first bind too.
    synced_buffers: Vec<u32>,
    /// The current exec's `InFlight::out_ranges` so far.
    blit_ranges: Vec<(u32, u64, u64)>,
    /// The current exec's `InFlight::out_kernel` so far.
    kernel_outs: Vec<KernelOut>,
    /// The compute encoder's buffers (index, ref, offset), and the indices its kernel writes.
    kernel_bufs: Vec<(u32, u32, u64)>,
    kernel_writes: std::sync::Arc<[u32]>,
    /// The same of its textures (index, ref).
    kernel_textures: Vec<(u32, u32)>,
    kernel_texture_writes: std::sync::Arc<[u32]>,
    /// The exec came as macOS 13 sends them: its resources' flags do not say what it writes. The textures it
    /// was found to write are in `wrote`.
    pub unflagged: bool,
    wrote: Vec<u32>,
    /// The current exec's {ref, flags}.
    cur_res: Vec<(u32, u32)>,
    /// GPU time of the execs completed since the stats line (us), and the longest (us, exec, draws, passes).
    pub gpu: (u64, (u64, u64, u64, u64)),
    pub longest_target: String,
    /// Draws and passes when the current exec began.
    at_start: (u64, u64),
    /// The current exec's first pass's first color attachment (the stats line's longest exec).
    first_target: String,
}

fn primitive(raw: u32) -> DrawPrimitiveType {
    DrawPrimitiveType::from_raw(raw as u64).unwrap_or(DrawPrimitiveType::from_raw(3).unwrap())
}

fn index_type(raw: u16) -> IndexType {
    IndexType::try_from(raw as u32).unwrap_or(IndexType::try_from(1).unwrap())
}

/// Time in `exec` and waiting for the GPU there, in nanoseconds (the stats line).
pub static EXEC_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static WAIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Where an exec's recording goes (the stats line): per phase, and per command by its encoder and tag.
/// Slots: encoder type * 1024 + tag for commands, PHASE + n for the phases. The replay's one thread.
pub mod prof {
    use std::cell::RefCell;
    pub const PHASE: usize = 3 * 1024;
    pub const PHASES: [&str; 9] = ["command buffer", "resource sync", "begin pass", "end encoder", "commit", "read buffer", "object lookup", "copy in check", "page in"];
    thread_local! {
        static T: RefCell<Vec<(u64, u64)>> = RefCell::new(vec![(0, 0); PHASE + 8]);
    }
    pub fn add(slot: usize, t: std::time::Instant) {
        let ns = t.elapsed().as_nanos() as u64;
        T.with(|v| {
            if let Some(e) = v.borrow_mut().get_mut(slot) {
                e.0 += 1;
                e.1 += ns;
            }
        });
    }
    /// The costliest slots since the last call, as a line, and a fresh start.
    pub fn take() -> String {
        T.with(|v| {
            let mut v = v.borrow_mut();
            let mut all: Vec<(usize, (u64, u64))> = v.iter().copied().enumerate().filter(|(_, e)| e.0 > 0).collect();
            all.sort_by_key(|(_, e)| std::cmp::Reverse(e.1));
            let line = all
                .iter()
                .take(12)
                .map(|&(slot, (n, ns))| {
                    let name = if slot >= PHASE {
                        PHASES.get(slot - PHASE).copied().unwrap_or("?").to_string()
                    } else {
                        format!("{}{}", ["render ", "compute ", "blit "][slot / 1024], slot % 1024)
                    };
                    format!("{name} {} ms/{n}", ns / 1_000_000)
                })
                .collect::<Vec<_>>()
                .join(", ");
            v.iter_mut().for_each(|e| *e = (0, 0));
            line
        })
    }
}

/// A plain buffer a kernel or a pass (through a texture over it) writes somewhere from `at` on, with the
/// bytes it held before: only what differs afterwards goes back to the guest's pages.
struct KernelOut {
    r: u32,
    at: u64,
    before: Vec<u8>,
}

/// An exec committed and not yet completed: its command buffer, and what goes back to the guest's
/// pages once the GPU is done with it (`Replay::complete`).
pub struct InFlight {
    cb: CommandBuffer,
    /// Which exec, and its draws and passes (the stats line's heaviest on the GPU).
    exec: u64,
    draws: u64,
    passes: u64,
    /// Its first pass's first color attachment: format, width, height.
    target: String,
    task: u32,
    /// Objects written (plain buffers) or paged down (guest-backed) by the exec.
    out_objects: Vec<u32>,
    /// The display surfaces and plain buffers the exec wrote through a view or a texture over them.
    out_surfaces: Vec<u64>,
    out_buffers: Vec<u32>,
    /// What its blits wrote into plain buffers: ref, offset, length (see `Replay::blit_wrote`).
    out_ranges: Vec<(u32, u64, u64)>,
    /// Plain buffers its kernels and passes write.
    out_kernel: Vec<KernelOut>,
    used_surfaces: Vec<u64>,
    used_buffers: Vec<u32>,
    dumped: bool,
}

impl InFlight {
    /// The GPU is done with it.
    pub fn done(&self) -> bool {
        matches!(self.cb.status(), metal2vulkan_runtime::CommandBufferStatus::Completed | metal2vulkan_runtime::CommandBufferStatus::Error)
    }

    /// Whether this in-flight exec reads or writes plain buffer `(task, b)`.
    pub fn uses_buffer(&self, task: u32, b: u32) -> bool {
        self.task == task && (self.used_buffers.contains(&b) || self.out_objects.contains(&b) || self.out_buffers.contains(&b))
    }

    /// Whether this in-flight exec reads or writes display/window surface `m`.
    pub fn uses_surface(&self, m: u64) -> bool {
        self.used_surfaces.contains(&m) || self.out_surfaces.contains(&m)
    }
}

/// HV_PVG_TRACE=ref,ref,... (debugging): what happens to those objects, exec by exec.
fn traced(r: u32) -> bool {
    static REFS: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    REFS.get_or_init(|| std::env::var("HV_PVG_TRACE").map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default())
        .contains(&r)
}

/// HV_PVG_TRACE_SIZE=WxH (debugging): every texture of that size is traced as HV_PVG_TRACE's refs are.
fn traced_size(t: Option<&metal2vulkan_runtime::Texture>) -> bool {
    static SIZE: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
    let want = SIZE.get_or_init(|| {
        let v = std::env::var("HV_PVG_TRACE_SIZE").ok()?;
        let (w, h) = v.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    matches!((want, t), (Some((w, h)), Some(t)) if t.width() == *w && t.height() == *h)
}

impl Replay {
    /// Ends an encoder; after a render pass, HV_PVG_PASSDUMP copies its attachments out.
    fn end_encoder(&mut self, enc: Encoder, cb: &CommandBuffer) {
        let render = matches!(enc, Encoder::Render(_) | Encoder::Compute(_));
        let t = std::time::Instant::now();
        let ended_render = matches!(enc, Encoder::Render(_));
        enc.end(&mut self.objects);
        if ended_render {
            if let Some(bp) = self.blit_pass.take() {
                self.copy_blits(bp, cb);
            }
        }
        prof::add(prof::PHASE + 3, t);
        if render {
            if let Some(dump) = self.dump.as_mut() {
                dump.end(cb, self.objects.device());
            }
        }
    }

    pub fn new(objects: Objects) -> Result<Replay, String> {
        let queue = objects.device().new_command_queue().map_err(|e| format!("queue: {e}"))?;
        Ok(Replay { last_write: Default::default(), objects, queue, counts: Counts::default(), pipeline_set: false, pass_draws: 0, scan_trace: false, scan_target: None, scan_src: None, copy_pass: false, blit_pass: None, copy_checks: Vec::new(), last_pipeline: 0, pre: PrePass::default(), dump: None, frag_bufs: Default::default(), vert_bufs: Default::default(), label: String::new(), skip_label: String::new(), to_rgba8: None, synced_buffers: Vec::new(), blit_ranges: Vec::new(), kernel_outs: Vec::new(), kernel_bufs: Vec::new(), kernel_writes: Vec::new().into(), kernel_textures: Vec::new(), kernel_texture_writes: Vec::new().into(), unflagged: false, wrote: Vec::new(), cur_res: Vec::new(), gpu: (0, (0, 0, 0, 0)), at_start: (0, 0), first_target: String::new(), longest_target: String::new() })
    }

    fn note<T>(&mut self, what: &str, r: Result<T, metal2vulkan_runtime::Error>) {
        if let Err(e) = r {
            self.counts.failed_calls += 1;
            self.objects.complain(format!("{what}: {e}"));
        }
    }

    pub fn command_buffer(&mut self) -> Option<CommandBuffer> {
        match self.queue.command_buffer() {
            Ok(cb) => Some(cb),
            Err(e) => {
                self.objects.complain(format!("command buffer: {e}"));
                None
            }
        }
    }

    /// Commits and waits: the guest is told it is done only after (its stamp then goes back).
    pub fn finish(&mut self, cb: CommandBuffer) {
        let r = cb.commit();
        self.note("commit", r);
        let t = std::time::Instant::now();
        let r = cb.wait_until_completed();
        crate::objects::spent(&WAIT_NS, t);
        self.note("wait", r);
    }

    /// `{task, resources, buffers}`, `{ref, flags}` per resource, `{u64 offset, u64 length}` per command buffer.
    /// A presented RGBA16Float surface converted on the GPU to 8-bit RGBA words (the window's order),
    /// queued after the execs committed before it and not waited for; `None` where the conversion
    /// cannot run (the screen then converts on the CPU, once those execs are done).
    /// Returns a handle to the underlying command queue for swapchain interop.
    pub fn queue(&self) -> CommandQueue {
        self.queue.clone()
    }

    pub fn frame_rgba8(&mut self, mapping: u64) -> Option<PresentFlight> {
        if self.to_rgba8.is_none() {
            let made = (|| {
                let library = metal2vulkan::library::Library::from_air(include_bytes!("../kernels/to_rgba8.air")).map_err(|e| e.to_string())?;
                let device = self.objects.device();
                let function = device.new_library_with_compile_library(library).new_function_with_name("to_rgba8").map_err(|e| e.to_string())?;
                let state = device
                    .new_compute_pipeline_state_with_function(&function, &metal2vulkan_runtime::PipelineOptions::default())
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(ToRgba8 { state, outs: Vec::new() })
            })();
            if let Err(e) = &made {
                self.objects.complain(format!("present on the GPU: {e}; on the CPU instead"));
            }
            self.to_rgba8 = Some(made.map_err(|_| ()));
        }
        let device = self.objects.device().clone();
        let s = self.objects.surfaces.get_mut(&mapping)?;
        let fmt = match &s.fourcc.to_be_bytes() {
            b"RGhA" => metal2vulkan::metal::PixelFormat::RGBA16Float,
            b"BGRA" => metal2vulkan::metal::PixelFormat::BGRA8Unorm,
            b"l10r" => metal2vulkan::metal::PixelFormat::BGR10A2Unorm,
            _ => return None,
        };
        let (w, h) = (s.width as u64, s.height as u64);
        if s.present_texture.is_none() {
            // Share the exact same `Texture` (and shadow `VkImage`) that WindowServer renders into
            // whenever possible so `to_rgba8` reads the rendered image directly without a round-trip
            // `VkImage -> s.buffer -> present_texture` copy on every frame.
            let existing = s
                .textures
                .iter()
                .find(|(p, d, _)| {
                    *p == 0
                        && d.pixel_format == fmt
                        && d.width == w
                        && d.height == h
                        && d.swizzle == metal2vulkan::metal::TextureSwizzleChannels::DEFAULT
                })
                .map(|(_, _, tex)| tex.clone());
            s.present_texture = existing.or_else(|| {
                let mut t = metal2vulkan_runtime::TextureDescriptor::texture_2d(fmt, w, h, false);
                t.usage = metal2vulkan::metal::TextureUsage::SHADER_READ;
                if s.planes.len() < 2 {
                    t.usage = t.usage.union(metal2vulkan::metal::TextureUsage::RENDER_TARGET);
                }
                t.resource_options = metal2vulkan_runtime::ResourceOptions::shared();
                let made = s.buffer.new_texture(&t, s.first, s.row).ok()?;
                if s.textures.len() < 8 {
                    s.textures.push((0, t, made.clone()));
                }
                Some(made)
            });
        }
        let tex = s.present_texture.clone()?;
        let conv = self.to_rgba8.as_mut()?.as_mut().ok()?;
        if conv.outs.first().is_none_or(|b| b.len != (w * h * 4) as usize) {
            conv.outs.clear();
        }
        // Keep at most 4 spare conversion frames to bound shared buffer memory.
        if conv.outs.len() > 4 {
            let mut spare = conv.outs.len() - 4;
            conv.outs.retain(|b| {
                let drop = spare > 0 && std::sync::Arc::strong_count(b) == 1;
                spare -= drop as usize;
                !drop
            });
        }
        let free = conv.outs.iter().position(|b| std::sync::Arc::strong_count(b) == 1);
        let out = match free {
            Some(i) => conv.outs[i].clone(),
            None => {
                let buf = device.new_buffer(w * h * 4, metal2vulkan_runtime::ResourceOptions::shared()).ok()?;
                let f = std::sync::Arc::new(GpuFrame { buf, len: (w * h * 4) as usize });
                conv.outs.push(f.clone());
                f
            }
        };
        let cb = self.queue.command_buffer().ok()?;
        let mut e = cb.compute_command_encoder().ok()?;
        e.set_compute_pipeline_state(&conv.state).ok()?;
        e.set_texture(Some(&tex), 0).ok()?;
        e.set_buffer(Some(&out.buf), 0, 0).ok()?;
        e.dispatch_threads(Size::new(w, h, 1), Size::new(16, 16, 1)).ok()?;
        e.end_encoding().ok()?;
        cb.commit().ok()?;
        Some(PresentFlight { cb, out, width: w as u32, height: h as u32, mapping })
    }

    /// Records and commits an exec without waiting for the GPU: what it leaves to do once the GPU is
    /// done ([`Replay::complete`]), or `None` for an exec dropped.
    /// `synced_surfaces` and `synced_buffers` hold the surfaces and plain buffers already synced
    /// (with GPU hazard waits) by the caller before recording.
    pub fn exec(&mut self, args: &[u32], synced_surfaces: Vec<u64>, synced_buffers: Vec<u32>) -> Option<InFlight> {
        let t = std::time::Instant::now();
        let f = self.exec_of(args, synced_surfaces, synced_buffers);
        crate::objects::spent(&EXEC_NS, t);
        f
    }

    /// Ensures a plain buffer bound outside `res` has its guest pages synced into `guest_copy`.
    fn buffer_synced(&mut self, task: u32, r#ref: u32) -> Option<Buffer> {
        let b = self.objects.buffer(task, r#ref)?;
        if !self.synced_buffers.contains(&r#ref) {
            self.synced_buffers.push(r#ref);
            if let Some(o) = self.objects.known(task, r#ref) {
                o.copy_in();
            }
        }
        Some(b)
    }

    /// An exec the GPU has finished: what it wrote goes back to the guest's pages (what it writes,
    /// bit 1, and what the guest wants back, bit 2, paged down into its guest copy), and the pass
    /// dump's copies are written.
    pub fn complete(&mut self, f: InFlight) {
        let t = std::time::Instant::now();
        let r = f.cb.wait_until_completed();
        crate::objects::spent(&WAIT_NS, t);
        self.note("wait", r);
        if let (Ok(a), Ok(b)) = (f.cb.gpu_start_time(), f.cb.gpu_end_time()) {
            let us = ((b - a) * 1e6).max(0.0) as u64;
            self.gpu.0 += us;
            if us > self.gpu.1 .0 {
                self.gpu.1 = (us, f.exec, f.draws, f.passes);
                self.longest_target = f.target.clone();
            }
        }
        if f.dumped {
            if let Some(dump) = self.dump.as_mut() {
                dump.written();
            }
        }
        if env_on!("HV_PVG_DUMP") {
            for m in &f.used_surfaces {
                if let Some(s) = self.objects.surfaces.get_mut(m) {
                    s.after_use();
                }
            }
        }
        for &r in &f.out_objects {
            if self.moved(&f, r) {
                continue;
            }
            if let Some(o) = self.objects.known(f.task, r) {
                o.copy_out();
            }
        }
        for &m in &f.out_surfaces {
            if self.unflagged && !self.objects.surface_in_place(m) {
                eprintln!("hengevm: pvg-vk: exec {}: surface {m} is no longer in the pages it was drawn for", f.exec);
                continue;
            }
            if let Some(s) = self.objects.surfaces.get_mut(&m) {
                s.copy_out();
            }
        }
        for &b in &f.out_buffers {
            if self.moved(&f, b) {
                continue;
            }
            if let Some(o) = self.objects.known(f.task, b) {
                o.copy_out();
            }
        }
        for &(b, at, len) in &f.out_ranges {
            if f.out_objects.contains(&b) || f.out_buffers.contains(&b) {
                continue;
            }
            if self.moved(&f, b) {
                continue;
            }
            if let Some(o) = self.objects.known(f.task, b) {
                o.copy_out_range(at, len);
            }
        }
        for k in &f.out_kernel {
            if f.out_objects.contains(&k.r) || f.out_buffers.contains(&k.r) {
                continue;
            }
            if self.moved(&f, k.r) {
                continue;
            }
            if let Some(o) = self.objects.known(f.task, k.r) {
                o.copy_out_changed(k.at, &k.before);
            }
        }
    }

    /// macOS 13: an object whose pages are not those an exec drew it for, so nothing of it may go back.
    fn moved(&self, f: &InFlight, r: u32) -> bool {
        let moved = self.unflagged && !self.objects.object_in_place(f.task, r);
        if moved {
            eprintln!("hengevm: pvg-vk: exec {} task {}: ref {r} is no longer in the pages it was drawn for", f.exec, f.task);
        }
        moved
    }

    fn exec_of(&mut self, args: &[u32], mut synced_surfaces: Vec<u64>, synced_buffers: Vec<u32>) -> Option<InFlight> {
        let (task, nres, nbuf) = (args[0], args[1] as usize, args[2] as usize);
        let bufs_at = 3 + nres * 2;
        if args.len() < bufs_at + nbuf * 4 {
            self.objects.complain(format!("exec dropped: {nres} resources, {nbuf} buffers in {} words", args.len()));
            return None;
        }
        let t_cb = std::time::Instant::now();
        let cb = self.command_buffer()?;
        prof::add(prof::PHASE, t_cb);
        let t_sync = std::time::Instant::now();
        self.counts.execs += 1;
        self.at_start = (self.counts.draws, self.counts.passes);
        self.first_target.clear();
        if self.dump.is_none() && env_on!("HV_PVG_PASSDUMP") {
            self.dump = crate::passdump::PassDump::check(self.counts.execs);
        }
        // The resources: bit 0 the guest wrote it, bit 1 this exec writes it, bit 2 the guest wants it back after.
        let res: Vec<(u32, u32)> = (0..nres).map(|i| (args[3 + i * 2], args[4 + i * 2])).collect();
        self.cur_res.clear();
        self.cur_res.extend_from_slice(&res);
        self.blit_ranges.clear();
        self.kernel_outs.clear();
        self.wrote.clear();
        let mut blit: Option<BlitCommandEncoder> = None;
        let mut sync_after = false;
        self.synced_buffers = synced_buffers;
        // Fallback sync if the caller passed empty lists (e.g. unit tests calling Replay::exec directly).
        if synced_surfaces.is_empty() && self.synced_buffers.is_empty() {
            for &(r, _) in &res {
                let t_get = std::time::Instant::now();
                let got = self.objects.get(task, r).is_some();
                prof::add(prof::PHASE + 6, t_get);
                if !got {
                    continue;
                }
                let t_in = std::time::Instant::now();
                let backing = self.objects.backing(task, r);
                if let Some(m) = backing.surface.filter(|m| !synced_surfaces.contains(m)) {
                    synced_surfaces.push(m);
                    if let Some(s) = self.objects.surfaces.get_mut(&m) {
                        s.copy_in();
                    }
                }
                if let Some(b) = backing.buffer.filter(|b| !self.synced_buffers.contains(b)) {
                    self.synced_buffers.push(b);
                    if let Some(o) = self.objects.known(task, b) {
                        o.copy_in();
                    }
                }
                prof::add(prof::PHASE + 7, t_in);
            }
        }
        // HV_PVG_TRACE_LEN=BYTES: every exec naming an object of that many guest bytes, with its flags.
        static TRACE_LEN: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        if let Some(len) = *TRACE_LEN.get_or_init(|| std::env::var("HV_PVG_TRACE_LEN").ok().and_then(|v| v.parse().ok())) {
            for &(r, flags) in &res {
                if let Some(o) = self.objects.known(task, r).filter(|o| o.mapping.as_ref().is_some_and(|m| m.len == len)) {
                    eprintln!("trace: exec {} task {task} names ref {r} (type {}) flags {flags:x}", self.counts.execs, o.entry_type());
                }
            }
        }
        for &(r, flags) in &res {
            let by_size = traced_size(self.objects.texture(task, r).as_ref());
            if traced(r) || by_size {
                let made = self.objects.texture(task, r).is_some() as u8;
                let o = self.objects.known(task, r);
                eprintln!(
                    "trace: exec {} task {task} ref {r} flags {flags:x} made {made} {}",
                    self.counts.execs,
                    o.map_or("unknown".into(), |o| format!(
                        "entry {:x} backed {} host_valid {} guest_stale {} parent {:?} pages {} guest nonzero {} copy nonzero {}",
                        o.entry_type(), o.guest_backed, o.host_valid, o.guest_stale, o.parent, o.pages.iter().filter(|&&p| p != 0).count(),
                        o.mapping.as_ref().map_or(0, |m| crate::objects::nonzero(m.snapshot(), m.len)),
                        o.guest_copy.as_ref().and_then(|b| b.contents().map(|c| crate::objects::nonzero(c.as_ptr(), b.length() as usize))).unwrap_or(0)
                    ) + &o.tex.as_ref().map_or(String::new(), |l| format!(
                        " layout mips {} slices {} base {} stride {} block rows {} mip0 {:02x?} length {}",
                        l.mips, l.slices, l.base, l.stride, l.block_h, &l.table[..36.min(l.table.len())], o.length
                    )))
                );
            }
            if by_size && flags & 1 != 0 {
                // The guest's bytes as it hands them over, whole, for a look at what it wrote.
                if let (Ok(dir), Some(m)) = (std::env::var("HV_PVG_PASSDUMP"), self.objects.known(task, r).and_then(|o| o.mapping.as_ref())) {
                    let bytes = unsafe { std::slice::from_raw_parts(m.snapshot(), m.len) };
                    let _ = std::fs::write(format!("{dir}/guest-ref{r}-exec{}.bin", self.counts.execs), bytes);
                }
            }
            if traced(r) && !by_size {
                if let (Ok(dir), Some(m)) = (std::env::var("HV_PVG_PASSDUMP"), self.objects.known(task, r).and_then(|o| o.mapping.clone())) {
                    let file = format!("{dir}/ref-{r}.bin");
                    if let Some(pages) = self.objects.known(task, r).map(|o| o.pages.clone()) {
                        static SHOWN: std::sync::Mutex<Vec<(u32, usize)>> = std::sync::Mutex::new(Vec::new());
                        let sharers = self.objects.sharers(&pages);
                        let mut shown = SHOWN.lock().unwrap();
                        if !shown.contains(&(r, sharers.len())) {
                            shown.push((r, sharers.len()));
                            eprintln!("trace: exec {} ref {r} shares its pages with: {}", self.counts.execs, sharers.join("; "));
                        }
                    }
                    if !std::path::Path::new(&file).exists() {
                        let _ = std::fs::write(&file, unsafe { std::slice::from_raw_parts(m.snapshot(), m.len) });
                    }
                }
            }
            let Some(o) = self.objects.known(task, r) else { continue };
            if flags & 1 != 0 {
                o.guest_stale = false;
                o.host_valid = false;
            }
            let page_in = o.guest_backed && !o.host_valid;
            let mut fill = false;
            if page_in {
                let stale = o.guest_stale;
                o.host_valid = true;
                if !stale {
                    o.guest_copy_in();
                    fill = true;
                }
            }
            if fill {
                let t_page = std::time::Instant::now();
                self.page(task, r, false, &cb, &mut blit);
                prof::add(prof::PHASE + 8, t_page);
            }
            sync_after |= flags & 4 != 0;
        }
        if let Some(b) = blit.take() {
            Encoder::Blit(b).end(&mut self.objects);
        }
        for &(r, flags) in &res {
            if flags & 2 != 0 {
                let mut at = Some(r);
                while let Some(x) = at {
                    let Some(o) = self.objects.known(task, x) else { break };
                    o.guest_stale = true;
                    at = o.parent;
                }
            }
        }
        prof::add(prof::PHASE + 1, t_sync);
        let mut e: Option<Encoder> = None;
        for b in 0..nbuf {
            let w = &args[bufs_at + b * 4..bufs_at + b * 4 + 4];
            let (off, len) = ((w[1] as u64) << 32 | w[0] as u64, (w[3] as u64) << 32 | w[2] as u64);
            if !(8..=64 << 20).contains(&len) {
                continue;
            }
            let t_read = std::time::Instant::now();
            let read = self.objects.lite.task_read(task, off, len as usize);
            prof::add(prof::PHASE + 5, t_read);
            let Some(buf) = read else {
                self.objects.complain("command buffer unreadable".into());
                continue;
            };
            let rec_u32 = |at: usize| buf.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().unwrap()));
            let (mut p, mut seglen, mut info) = (8usize, rec_u32(0).unwrap_or(0), rec_u32(4).unwrap_or(0));
            if info & 0xff == 5 {
                p += 8;
                let (Some(l), Some(i)) = (rec_u32(p), rec_u32(p + 4)) else { continue };
                (seglen, info) = (l, i);
                p += 8;
            }
            let (ty, cont, more) = (info & 0xff, (info >> 8) & 0xff, (info >> 16) & 0xff);
            let end = (p + seglen as usize).min(buf.len());
            if cont == 0 {
                if let Some(old) = e.take() {
                    self.end_encoder(old, &cb);
                }
            }
            if ty > 2 {
                while p + 8 <= end {
                    let (tag, size) = (rec_u32(p).unwrap(), rec_u32(p + 4).unwrap() as usize);
                    if size < 8 || p + size > end {
                        break;
                    }
                    if ty == 4 {
                        self.info(tag, Rec(&buf[p + 8..p + size]), task);
                    } else {
                        self.objects.complain(format!("encoder type {ty} command {tag} skipped"));
                    }
                    p += size;
                }
                continue;
            }
            if e.is_none() && ty == 1 {
                self.vert_bufs.retain(|&k, _| k < 1000);
                self.kernel_bufs.clear();
                self.kernel_writes = Vec::new().into();
                self.kernel_textures.clear();
                self.kernel_texture_writes = Vec::new().into();
                match cb.compute_command_encoder() {
                    Ok(c) => {
                        e = Some(Encoder::Compute(c));
                        if let Some(dump) = self.dump.as_mut() {
                            dump.begin_compute(self.counts.execs);
                        }
                    }
                    Err(err) => self.objects.complain(format!("compute encoder: {err}")),
                }
                self.pipeline_set = false;
                    self.last_pipeline = 0;
            }
            if e.is_none() && ty == 2 {
                match cb.blit_command_encoder() {
                    Ok(c) => e = Some(Encoder::Blit(c)),
                    Err(err) => self.objects.complain(format!("blit encoder: {err}")),
                }
            }
            while p + 8 <= end {
                let (tag, size) = (rec_u32(p).unwrap(), rec_u32(p + 4).unwrap() as usize);
                if size < 8 || p + size > end {
                    break;
                }
                let r = Rec(&buf[p + 8..p + size]);
                if env_on!("HV_PVG_TRACE") {
                    let words: Vec<u32> = (0..r.len() / 4).map(|i| r.u32(i * 4)).collect();
                    if let Some(w) = words.iter().position(|&w| traced(w)) {
                        let head: Vec<String> = words.iter().take(12).map(|w| format!("{w:x}")).collect();
                        eprintln!("trace: exec {} encoder {ty} command {tag} names {} at word {w}: {}", self.counts.execs, words[w], head.join(" "));
                    }
                }
                if ty == 0 && (30..=36).contains(&tag) {
                    match tag {
                        30 => self.pre.raster_samples = r.u32(0),
                        34 => self.pre.imageblock = r.u32(0),
                        35 => self.pre.threadgroup = r.u32(0),
                        36 => self.pre.tile = (r.u32(0) & 0xffff, r.u32(0) >> 16),
                        _ => self.objects.complain(format!("pass description {tag} not done")),
                    }
                } else if ty == 0 && tag == 26 {
                    if let Some(old) = e.take() {
                        self.end_encoder(old, &cb);
                    }
                    let t = std::time::Instant::now();
                    if env_on!("HV_PVG_TRACE_SIZE") {
                        for i in 0..8usize {
                            let at = 0x4c + i * 0x3c;
                            if at + 4 > r.len() {
                                break;
                            }
                            let rf = r.u32(at);
                            if rf != 0 && traced_size(self.objects.texture(task, rf).as_ref()) {
                                eprintln!("trace: exec {} pass draws into ref {rf} (color {i})", self.counts.execs);
                            }
                        }
                    }
                    if trace_tasks(self.counts.execs) {
                        let c0 = self.objects.texture(task, r.u32(0x4c));
                        eprintln!("trace: exec {} task {task} pass color0 ref {} {:?}", self.counts.execs, r.u32(0x4c),
                            c0.map(|t| (t.pixel_format(), t.width(), t.height())));
                    }
                    if self.first_target.is_empty() {
                        if let Some(t) = self.objects.texture(task, r.u32(0x4c)) {
                            self.first_target = format!("{:?} {}x{}", t.pixel_format(), t.width(), t.height());
                        }
                    }
                    // The colors the pass's pipelines declare a format for, where its records up to its end say.
                    let mut bound: Option<u8> = Some(0);
                    let mut copy_only = true;
                    let mut q = p + size;
                    let mut ended = false;
                    while q + 8 <= end {
                        let (t, n) = (rec_u32(q).unwrap(), rec_u32(q + 4).unwrap() as usize);
                        if n < 8 || q + n > end {
                            break;
                        }
                        match t {
                            26 => {
                                ended = true;
                                break;
                            }
                            116 => {
                                let rf = rec_u32(q + 8).unwrap_or(0);
                                let o = self.objects.known(task, rf);
                                let b = o.as_ref().and_then(|o| o.color_bound);
                                copy_only &= o.is_some_and(|o| o.label.is_none() && o.color_writes == Some(1) && o.simple_texture);
                                bound = bound.zip(b).map(|(a, b)| a | b);
                            }
                            // Tile dispatches and the tile size: tile pipelines' writes.
                            155 | 162 | 164 => {
                                bound = None;
                                copy_only = false;
                            }
                            1 => {}
                            // Any other draw: not a pass of copies alone.
                            t if t <= 19 || t == 28 || t == 29 => copy_only = false,
                            _ => {}
                        }
                        q += n;
                    }
                    if !ended && more != 0 {
                        bound = None;
                    }
                    self.copy_pass = (ended || more == 0) && copy_only;
                    e = self.begin_pass(&r, task, &cb, bound).map(Encoder::Render);
                    prof::add(prof::PHASE + 2, t);
                    self.pipeline_set = false;
                    self.last_pipeline = 0;
                } else if let Some(enc) = e.as_mut() {
                    let t = std::time::Instant::now();
                    let kind = match enc {
                        Encoder::Render(re) => {
                            self.render(re, tag, &r, task);
                            0
                        }
                        Encoder::Compute(ce) => {
                            self.compute(ce, tag, &r, task);
                            1
                        }
                        Encoder::Blit(be) => {
                            self.blit(be, tag, &r, task);
                            2
                        }
                    };
                    prof::add(kind * 1024 + (tag as usize).min(1023), t);
                }
                p += size;
            }
            if more == 0 {
                if let Some(old) = e.take() {
                    self.end_encoder(old, &cb);
                }
            }
        }
        if let Some(old) = e.take() {
            old.end(&mut self.objects);
        }
        if sync_after {
            let mut back: Option<BlitCommandEncoder> = None;
            for &(r, flags) in &res {
                if flags & 4 == 0 {
                    continue;
                }
                let backed = self.objects.known(task, r).is_some_and(|o| o.guest_backed);
                if backed {
                    self.page(task, r, true, &cb, &mut back);
                    if let Some(o) = self.objects.known(task, r) {
                        o.guest_stale = false;
                    }
                }
            }
            if let Some(b) = back {
                Encoder::Blit(b).end(&mut self.objects);
            }
        }
        // What goes back to the guest's pages once the GPU is done (`complete`).
        let mut out_objects: Vec<u32> = Vec::new();
        let mut out_surfaces: Vec<u64> = Vec::new();
        let mut out_buffers: Vec<u32> = Vec::new();
        for &(r, flags) in &res {
            if flags & 6 == 0 {
                continue;
            }
            let backing = self.objects.backing(task, r);
            let Some(o) = self.objects.known(task, r) else { continue };
            if flags & 2 != 0 && o.plain_buffer || flags & 4 != 0 && o.guest_backed {
                out_objects.push(r);
            }
            if flags & 2 != 0 {
                // Written through a view or a texture over it: the surface or buffer it lies in.
                if let Some(m) = backing.surface.filter(|m| !out_surfaces.contains(m)) {
                    out_surfaces.push(m);
                }
                if let Some(b) = backing.buffer.filter(|&b| b != r && !out_buffers.contains(&b)) {
                    out_buffers.push(b);
                }
            }
        }
        for r in std::mem::take(&mut self.wrote) {
            let backing = self.objects.backing(task, r);
            if let Some(m) = backing.surface.filter(|m| !out_surfaces.contains(m)) {
                out_surfaces.push(m);
            }
            if let Some(b) = backing.buffer.filter(|b| !out_buffers.contains(b)) {
                out_buffers.push(b);
            }
        }
        for &m in &out_surfaces {
            self.last_write.insert(m, self.counts.execs);
        }
        let t = std::time::Instant::now();
        let r = cb.commit();
        prof::add(prof::PHASE + 4, t);
        self.note("commit", r);
        let used_buffers = std::mem::take(&mut self.synced_buffers);
        let out_ranges = std::mem::take(&mut self.blit_ranges);
        let out_kernel = std::mem::take(&mut self.kernel_outs);
        Some(InFlight { cb, target: std::mem::take(&mut self.first_target), exec: self.counts.execs, draws: self.counts.draws - self.at_start.0, passes: self.counts.passes - self.at_start.1, task, out_objects, out_surfaces, out_buffers, out_ranges, out_kernel, used_surfaces: synced_surfaces, used_buffers, dumped: self.dump.is_some() })
    }

    /// Writes what the GPU holds of an object back to its guest pages (the guest's synchronize).
    pub fn page_down(&mut self, task: u32, r: u32, cb: &CommandBuffer, blit: &mut Option<BlitCommandEncoder>) {
        self.page(task, r, true, cb, blit);
    }

    /// Between an object's guest copy and the GPU's own memory, in the layout the guest was told
    /// (`page:toGuest:`): a heap whole, a texture mip by mip and slice by slice.
    fn page(&mut self, task: u32, r: u32, down: bool, cb: &CommandBuffer, blit: &mut Option<BlitCommandEncoder>) {
        self.objects.map_guest_copy(task, r);
        let watch = traced(r) || traced_size(self.objects.texture(task, r).as_ref());
        let Some(o) = self.objects.known(task, r) else { return };
        if watch {
            eprintln!(
                "trace: page {} ref {r}: guest copy {}, {} of {} pages present, vpage {:#x}, length {}",
                if down { "down" } else { "in" }, o.guest_copy.is_some(), o.pages.iter().filter(|&&p| p != 0).count(), o.pages.len(), o.vpage, o.length
            );
        }
        let (Some(copy), length) = (o.guest_copy.clone(), o.length) else { return };
        if !o.pages.iter().any(|&p| p != 0) {
            return;
        }
        let whole = o.heap_whole.clone();
        let tex = match &o.made {
            Made::Texture(t) => Some(t.clone()),
            _ => None,
        };
        let layout = o.tex.clone();
        if blit.is_none() {
            match cb.blit_command_encoder() {
                Ok(b) => *blit = Some(b),
                Err(e) => return self.objects.complain(format!("blit encoder: {e}")),
            }
        }
        let b = blit.as_mut().unwrap();
        if let Some(whole) = whole {
            let bytes = copy.length().min(whole.length());
            let res = if down { b.copy_from_buffer_to_buffer(&whole, 0, &copy, 0, bytes) } else { b.copy_from_buffer_to_buffer(&copy, 0, &whole, 0, bytes) };
            return self.note("heap copy", res);
        }
        let (Some(tex), Some(l)) = (tex, layout) else { return };
        if tex.sample_count() > 1 {
            return;
        }
        let faces = if matches!(tex.texture_type(), metal2vulkan::metal::TextureType::Cube | metal2vulkan::metal::TextureType::CubeArray) { 6 } else { 1 };
        for s in 0..l.slices.max(1) * faces {
            for m in 0..l.mips {
                let mip = Rec(&l.table[m as usize * 36..m as usize * 36 + 36]);
                let (off, row, w, h, d) = (mip.u64(0), mip.u64(0x10), mip.u32(0x18) as u64, mip.u32(0x1c) as u64, mip.u32(0x20) as u64);
                let bh = l.block_h.max(1) as u64;
                let from = l.base + l.stride * s as u64 + off;
                let image = row * h.div_ceil(bh);
                if traced(r) || traced_size(Some(&tex)) {
                    eprintln!("trace: page {} ref {r} {:?} {}x{}x{} mip {m} slice {s}: at {from} row {row} image {image} of {length} bytes, block rows {bh}",
                        if down { "down" } else { "in" }, tex.pixel_format(), w, h, d);
                }
                if from + image * d > length || w == 0 || h == 0 {
                    let what = format!(
                        "texture page copy skipped: {:?} {}x{}x{} mip {m} slice {s}, at {from} row {row} image {image} block rows {bh}, of {length} bytes",
                        tex.pixel_format(), w, h, d, 
                    );
                    self.objects.complain(what);
                    continue;
                }
                let size = Size::new(w, h, d.max(1));
                let res = if down {
                    b.copy_from_texture_to_buffer(&tex, s as u64, m as u64, Origin::new(0, 0, 0), size, &copy, from, row, image, BlitOption::None)
                } else {
                    b.copy_from_buffer_to_texture(&copy, from, row, image, size, &tex, s as u64, m as u64, Origin::new(0, 0, 0), BlitOption::None)
                };
                self.note("texture page copy", res);
            }
        }
        if l.generate && !down && tex.mipmap_level_count() > 1 {
            let res = b.generate_mipmaps(&tex);
            self.note("mipmaps of a paged texture", res);
        }
    }

    /// The pass that follows (tag 26): depth at 0, stencil at 0x28, colors from 0x4c, 0x3c apart.
    /// In a pass of copies (`blit_pass`): the bindings a copy reads, kept; and whether the record
    /// is a draw made blits instead (`true`): triangles of 6 vertices each, two per rect, every
    /// vertex's texture coordinates its position (in pixels, `float4 x y u v`), through the
    /// window server's pixel-to-clip transform, sampling the texture at fragment index 0.
    fn copy_draw(&mut self, tag: u32, r: &Rec, task: u32) -> bool {
        let Some(bp) = self.blit_pass.as_mut() else { return false };
        match tag {
            125 => {
                for i in 0..r.u32(4).min(31) {
                    bp.vbufs.insert(r.u32(0) + i, (r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12)));
                }
                false
            }
            126 => {
                if let Some(b) = bp.vbufs.get_mut(&r.u32(0)) {
                    b.1 = r.u64(4);
                }
                false
            }
            114 => {
                if r.u32(0) == 0 && r.u32(4) >= 1 {
                    bp.src = self.objects.texture(task, r.u32(8));
                }
                false
            }
            117 => {
                bp.clipped |= [r.u64(0), r.u64(8), r.u64(16), r.u64(24)] != [0, 0, bp.dst.width(), bp.dst.height()];
                false
            }
            118 | 131 => {
                bp.clipped = true;
                false
            }
            130 => {
                let v = viewport(r, 0);
                bp.clipped |= (v.origin_x, v.origin_y, v.width, v.height) != (0.0, 0.0, bp.dst.width() as f64, bp.dst.height() as f64) || v.znear != 0.0 || v.zfar != 1.0;
                false
            }
            1 => {
                let (prim, start, count) = (r.u32(0), r.u16(4) as usize, r.u16(6) as usize);
                let (Some(&(vb, voff)), Some(&(mb, moff))) = (bp.vbufs.get(&0), bp.vbufs.get(&1)) else {
                    copy_drawn(&format!("vertex buffers {:?}", bp.vbufs));
                    return false;
                };
                // The bytes the GPU reads: the buffer's copy, else its pages.
                let bytes = |objects: &mut Objects, b: u32, off: u64, len: usize| -> Option<Vec<u8>> {
                    let o = objects.known(task, b)?;
                    let total = o.mapping.as_ref().map_or(0, |m| m.len);
                    if off as usize + len > total {
                        return None;
                    }
                    let p = match o.guest_copy.as_ref().and_then(|g| g.contents()) {
                        Some(c) => c.as_ptr() as *const u8,
                        None => o.mapping.as_ref()?.snapshot() as *const u8,
                    };
                    Some(unsafe { std::slice::from_raw_parts(p.add(off as usize), len) }.to_vec())
                };
                let (dw, dh) = (bp.dst.width() as f32, bp.dst.height() as f32);
                let Some(m) = bytes(&mut self.objects, mb, moff, 64) else {
                    copy_drawn("transform unreadable");
                    return false;
                };
                let mf = |i: usize| f32::from_le_bytes(m[i * 4..i * 4 + 4].try_into().unwrap());
                let near = |a: f32, b: f32| (a - b).abs() <= 1e-6 * b.abs().max(1.0);
                // Pixels to clip space: x * 2/w - 1, 1 - y * 2/h.
                let pixels = near(mf(0), 2.0 / dw) && near(mf(5), -2.0 / dh) && near(mf(12), -1.0) && near(mf(13), 1.0)
                    && [1, 2, 3, 4, 6, 7, 8, 9, 11, 14].iter().all(|&i| mf(i) == 0.0) && mf(15) == 1.0;
                if prim != 3 || count % 6 != 0 || !pixels || bp.src.is_none() || bp.clipped {
                    if env_on!("HV_PVG_COPY_LOG") {
                        // The transform in the guest's pages beside the GPU's, and the buffer's sync state.
                        let pages = self.objects.known(task, mb).and_then(|o| o.mapping.as_ref().map(|m| unsafe { std::slice::from_raw_parts((m.snapshot() as *const u8).add(moff as usize), 16) }.to_vec()));
                        let st = self.objects.known(task, mb).map(|o| format!("ref {mb} copy {} plain {} backed {} host_valid {} stale {} len {} map {:?}", o.guest_copy.is_some(), o.plain_buffer, o.guest_backed, o.host_valid, o.guest_stale, o.length, o.mapping.as_ref().map(|m| m.len)));
                        copy_drawn(&format!("prim {prim} count {count} pixels {pixels} gpu {:02x?} pages {pages:02x?} {st:?} src {} clipped {}", &m[..16], bp.src.is_some(), bp.clipped));
                    } else {
                        copy_drawn(&format!("prim {prim} count {count} pixels {pixels} src {} clipped {}", bp.src.is_some(), bp.clipped));
                    }
                    return false;
                }
                let Some(v) = bytes(&mut self.objects, vb, voff + start as u64 * 16, count * 16) else {
                    copy_drawn("vertices unreadable");
                    return false;
                };
                let vf = |i: usize| f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap());
                let mut rects = Vec::new();
                for t in 0..count / 6 {
                    let vs: Vec<[f32; 4]> = (0..6).map(|k| std::array::from_fn(|c| vf((t * 6 + k) * 4 + c))).collect();
                    let (x0, x1) = vs.iter().fold((f32::MAX, f32::MIN), |(a, b), q| (a.min(q[0]), b.max(q[0])));
                    let (y0, y1) = vs.iter().fold((f32::MAX, f32::MIN), |(a, b), q| (a.min(q[1]), b.max(q[1])));
                    let whole = |f: f32| f.fract() == 0.0 && f >= 0.0;
                    // Every vertex a corner, its texture coordinates its position; both triangles
                    // the rect's halves (the corners not shared, opposite each other).
                    let corners = vs.iter().all(|q| (q[0] == x0 || q[0] == x1) && (q[1] == y0 || q[1] == y1) && q[2] == q[0] && q[3] == q[1]);
                    let tri = |a: &[[f32; 4]]| {
                        let mut c: Vec<(u32, u32)> = a.iter().map(|q| ((q[0] == x1) as u32, (q[1] == y1) as u32)).collect();
                        c.sort();
                        c.dedup();
                        c.len() == 3
                    };
                    let half = |a: &[[f32; 4]]| -> u32 { a.iter().map(|q| 1u32 << (((q[0] == x1) as u32) * 2 + (q[1] == y1) as u32)).fold(0, |m, b| m | b) };
                    if !(corners && whole(x0) && whole(y0) && whole(x1) && whole(y1) && x1 <= dw && y1 <= dh && tri(&vs[..3]) && tri(&vs[3..]) && half(&vs[..3]) | half(&vs[3..]) == 15) {
                        copy_drawn(&format!("rect {t}: {vs:?}"));
                        return false;
                    }
                    if x1 > x0 && y1 > y0 {
                        rects.push([x0 as u64, y0 as u64, x1 as u64, y1 as u64]);
                    }
                }
                let src = bp.src.clone().unwrap();
                bp.rects.extend(rects.into_iter().map(|rect| (src.clone(), rect)));
                true
            }
            _ => false,
        }
    }

    /// A pass's copies (`copy_draw`), each rect copied from the texture they sampled into the
    /// pass's color 0, in a blit encoder after the pass.
    fn copy_blits(&mut self, bp: BlitPass, cb: &CommandBuffer) {
        if bp.rects.is_empty() {
            return;
        }
        let mut b = match cb.blit_command_encoder() {
            Ok(b) => b,
            Err(err) => return self.objects.complain(format!("copy blits: {err}")),
        };
        for (src, [x0, y0, x1, y1]) in bp.rects {
            let r = b.copy_from_texture_to_texture(&src, 0, 0, Origin::new(x0, y0, 0), Size::new(x1 - x0, y1 - y0, 1), &bp.dst, 0, 0, Origin::new(x0, y0, 0));
            self.note("copy blit", r);
        }
        Encoder::Blit(b).end(&mut self.objects);
        self.counts.copy_blit_passes += 1;
        if self.counts.copy_blit_passes % 500 == 1 {
            eprintln!("hengevm: pvg-vk: copy passes made blits: {}", self.counts.copy_blit_passes);
        }
    }

    fn begin_pass(&mut self, r: &Rec, task: u32, cb: &CommandBuffer, written: Option<u8>) -> Option<RenderCommandEncoder> {
        let mut d = RenderPassDescriptor::new();
        macro_rules! attach {
            ($a:expr, $o:expr) => {{
                let o = $o;
                $a.texture = self.objects.texture(task, r.u32(o));
                $a.resolve_texture = self.objects.texture(task, r.u32(o + 4));
                $a.level = r.u16(o + 8) as u64;
                $a.slice = r.u16(o + 10) as u64;
                $a.depth_plane = r.u16(o + 12) as u64;
                $a.resolve_level = r.u16(o + 14) as u64;
                $a.resolve_slice = r.u16(o + 16) as u64;
                $a.resolve_depth_plane = r.u16(o + 18) as u64;
                $a.load_action = LoadAction::from_raw(r.u16(o + 20) as u64).unwrap_or(LoadAction::DontCare);
                $a.store_action = StoreAction::from_raw(r.u16(o + 22) as u64).unwrap_or(StoreAction::Store);
                if $a.texture.is_none() {
                    $a.load_action = LoadAction::DontCare;
                    $a.store_action = StoreAction::DontCare;
                } else if $a.resolve_texture.is_none()
                    && matches!($a.store_action, StoreAction::MultisampleResolve | StoreAction::StoreAndMultisampleResolve)
                {
                    $a.store_action = StoreAction::Store;
                }
            }};
        }
        attach!(d.depth_attachment, 0);
        d.depth_attachment.clear_depth = r.f64(0x1c);
        attach!(d.stencil_attachment, 0x28);
        d.stencil_attachment.clear_stencil = r.u32(0x44);
        let color_ref: Vec<u32> = (0..8).map(|i| 0x4c + i * 0x3c).take_while(|&o| o + 0x3c <= r.len()).map(|o| r.u32(o)).collect();
        for i in 0..8 {
            let o = 0x4c + i * 0x3c;
            if o + 0x3c > r.len() {
                break;
            }
            attach!(d.color_attachments[i], o);
            d.color_attachments[i].clear_color = ClearColor::new(r.f64(o + 0x1c), r.f64(o + 0x24), r.f64(o + 0x2c), r.f64(o + 0x34));
        }
        for o in (0..color_ref.len()).map(|i| 0x4c + i * 0x3c) {
            self.wrote_texture(r.u32(o));
            self.wrote_texture(r.u32(o + 4));
        }
        // A color in a texture over a plain buffer: its pixels go back as a kernel's output does.
        for &rf in color_ref.iter().filter(|&&rf| rf != 0) {
            if let Some(b) = self.objects.backing(task, rf).buffer {
                if b != rf {
                    self.written_from(task, b, 0);
                }
            }
        }
        // A pass into a display surface renders without its other colors that neither load nor
        // store and no draw of it writes (`written`, from its records): their texels are undefined
        // throughout, whatever the pass does. On Adreno (830) such a color (the window server's
        // scratch, a new optimal texture each pass) beside the linear surface kept the frame's copy
        // of the last one's undamaged rects from landing in the surface (HV_PVG_COPYCHECK: every
        // texel of its rects held the surface's own old texels once the GPU was done, whatever the
        // scratch's load, store or the draw's blend), which was the flicker and the genie's debris.
        // Debugging: file `pvg-keepscratch` keeps them.
        let display = color_ref.first().is_some_and(|&rf| self.objects.known(task, rf).is_some_and(|o| o.surface.is_some()));
        if let Some(written) = written.filter(|_| display && !crate::toggle("pvg-keepscratch")) {
            for i in 1..8 {
                let a = &mut d.color_attachments[i];
                if a.texture.is_some() && written & 1 << i == 0 && a.load_action == LoadAction::DontCare && a.store_action == StoreAction::DontCare {
                    a.texture = None;
                }
            }
        }
        // A pass of the window server's copies of the last frame's rects into a display surface
        // (`SimpleTextureFragment` alone, writing color 0) is made blits after it (`copy_blits`).
        self.blit_pass = None;
        if display && self.copy_pass && crate::toggle("pvg-copydraw") {
            copy_drawn("pvg-copydraw");
        }
        if display && self.copy_pass && !crate::toggle("pvg-copydraw") {
            if let Some(dst) = d.color_attachments[0].texture.clone().filter(|_| d.color_attachments[0].level == 0 && d.color_attachments[0].slice == 0) {
                self.blit_pass = Some(BlitPass { clipped: false, dst, src: None, vbufs: Default::default(), rects: Vec::new() });
            }
        }
        if r.len() >= 0x248 {
            if r.u32(0x22c) != 0 {
                d.visibility_result_buffer = self.objects.buffer(task, r.u32(0x22c));
            }
            let (layers, w, h) = (r.u64(0x230), r.u64(0x238), r.u64(0x240));
            if layers != 0 {
                d.render_target_array_length = layers;
            }
            if w != 0 {
                d.render_target_width = w;
            }
            if h != 0 {
                d.render_target_height = h;
            }
        }
        let pre = std::mem::take(&mut self.pre);
        if pre.raster_samples != 0 {
            d.default_raster_sample_count = pre.raster_samples as u64;
        }
        if pre.imageblock != 0 {
            d.imageblock_sample_length = pre.imageblock as u64;
        }
        if pre.threadgroup != 0 {
            d.threadgroup_memory_length = pre.threadgroup as u64;
        }
        if pre.tile.0 != 0 {
            (d.tile_width, d.tile_height) = (pre.tile.0 as u64, pre.tile.1 as u64);
        }
        self.counts.passes += 1;
        if let Some(dump) = self.dump.as_mut() {
            let mut colors = Vec::new();
            for (i, a) in d.color_attachments.iter().enumerate() {
                if let Some(t) = a.texture.clone() {
                    let rf = color_ref.get(i).copied().unwrap_or(0);
                    colors.push((i, t, format!("{:?}/{:?} ref {rf}", a.load_action, a.store_action)));
                }
            }
            dump.begin(self.counts.execs, colors);
        }
        self.pass_draws = 0;
        self.scan_trace = false;
        if env_on!("HV_PVG_TRACE_SIZE") {
            let mut on_surface = |rf: u32| self.objects.known(task, rf).and_then(|o| o.surface);
            let scan = (0..8).any(|i| d.color_attachments[i].texture.is_some() && traced_size(d.color_attachments[i].texture.as_ref()) && color_ref.get(i).is_some_and(|&rf| on_surface(rf).is_some()));
            if scan {
                self.scan_trace = true;
                self.scan_src = None;
                self.scan_target = (0..8).find_map(|i| color_ref.get(i).and_then(|&rf| on_surface(rf)).filter(|_| traced_size(d.color_attachments[i].texture.as_ref())));
                let mut cs = Vec::new();
                for (i, a) in d.color_attachments.iter().enumerate() {
                    if let Some(t) = a.texture.as_ref() {
                        let rf = color_ref.get(i).copied().unwrap_or(0);
                        cs.push(format!("c{i} ref {rf} surface {:?} {}x{} {:?}/{:?} level {} slice {}", on_surface(rf), t.width(), t.height(), a.load_action, a.store_action, a.level, a.slice));
                    }
                }
                eprintln!("trace: exec {} scanpass begin rt {}x{} {} copy pass {} blits {}", self.counts.execs, d.render_target_width, d.render_target_height, cs.join("; "), self.copy_pass, self.blit_pass.is_some());
            }
        }
        match cb.render_command_encoder(&d) {
            Ok(e) => Some(e),
            Err(err) => {
                self.objects.complain(format!("render pass: {err}"));
                None
            }
        }
    }

    fn render(&mut self, e: &mut RenderCommandEncoder, tag: u32, r: &Rec, task: u32) {
        let draw = tag <= 19 || tag == 28 || tag == 29 || tag == 155 || tag == 162;
        let copied = self.blit_pass.is_some() && self.copy_draw(tag, r, task);
        if self.scan_trace {
            let x = self.counts.execs;
            match tag {
                117 => eprintln!("trace: exec {x} scanpass scissor {} {} {}x{}", r.u64(0), r.u64(8), r.u64(16), r.u64(24)),
                118 => eprintln!("trace: exec {x} scanpass scissors ({} bytes) first {} {} {}x{}", r.len(), r.u64(r.len() % 32), r.u64(r.len() % 32 + 8), r.u64(r.len() % 32 + 16), r.u64(r.len() % 32 + 24)),
                130 => {
                    let v = viewport(r, 0);
                    eprintln!("trace: exec {x} scanpass viewport {} {} {}x{}", v.origin_x, v.origin_y, v.width, v.height)
                }
                116 => {
                    self.label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_default();
                    let label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_else(|| format!("ref {}", r.u32(0)));
                    eprintln!("trace: exec {x} scanpass pipeline {label}")
                }
                125 => {
                    let (index, count) = (r.u32(0), r.u32(4).min(31));
                    let mut t = Vec::new();
                    for i in 0..count {
                        let (b, off) = (r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12));
                        self.vert_bufs.insert(index + i, (b, off));
                        t.push(format!("{}:{b}@{off}", index + i));
                    }
                    eprintln!("trace: exec {x} scanpass vbuf {}", t.join(" "))
                }
                126 => {
                    if let Some(b) = self.vert_bufs.get_mut(&r.u32(0)) {
                        b.1 = r.u64(4);
                    }
                    eprintln!("trace: exec {x} scanpass vbuf offset {}:{}", r.u32(0), r.u64(4))
                }
                _ if draw && self.label.is_empty() => {
                    eprintln!("trace: exec {x} scanpass draw tag {tag} words {:x?}", (0..(r.len() / 4).min(8)).map(|i| r.u32(i * 4)).collect::<Vec<_>>());
                    // An unlabeled pipeline's draw (a frame's copy of the last one's rects): its vertices.
                    let n = if tag == 1 { r.u16(6) as usize } else { 36 };
                    static CHECK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                    if tag == 1 && *CHECK.get_or_init(|| env_on!("HV_PVG_COPYCHECK")) {
                        if let (Some(dst), Some(src), Some(&(b, off))) = (self.scan_target, self.scan_src, self.vert_bufs.get(&0)) {
                            if let Some(m) = self.objects.known(task, b).and_then(|o| o.mapping.as_ref()) {
                                let p = unsafe { m.snapshot().add(off as usize) };
                                let f = |i: usize| unsafe { (p.add(i * 4) as *const f32).read_unaligned() };
                                let avail = m.len.saturating_sub(off as usize) / 16;
                                let mut rects = Vec::new();
                                for t in (0..n.min(avail) / 6).map(|t| t * 6) {
                                    let xs: Vec<f32> = (0..6).map(|k| f((t + k) * 4)).collect();
                                    let ys: Vec<f32> = (0..6).map(|k| f((t + k) * 4 + 1)).collect();
                                    let (x0, x1) = (xs.iter().cloned().fold(f32::MAX, f32::min), xs.iter().cloned().fold(f32::MIN, f32::max));
                                    let (y0, y1) = (ys.iter().cloned().fold(f32::MAX, f32::min), ys.iter().cloned().fold(f32::MIN, f32::max));
                                    if x1 > x0 && y1 > y0 && x0 >= 0.0 && y0 >= 0.0 {
                                        rects.push([x0.round() as u32, y0.round() as u32, x1.round() as u32, y1.round() as u32]);
                                    }
                                }
                                // The vertices as the GPU will read them (the buffer's copy, else its pages).
                                let o = self.objects.known(task, b).unwrap();
                                let len = (n * 16).min(avail * 16);
                                let gpu = o.guest_copy.as_ref().and_then(|g| g.contents()).map_or(p as *const u8, |c| unsafe { c.as_ptr().add(off as usize) as *const u8 });
                                let verts = unsafe { std::slice::from_raw_parts(gpu, len) }.to_vec();
                                self.copy_checks.push((dst, src, rects, x, (task, b, off, verts)));
                            }
                        }
                    }
                    for idx in 0..3u32 {
                        let Some(&(b, off)) = self.vert_bufs.get(&idx) else { continue };
                        let Some(o) = self.objects.known(task, b) else { continue };
                        let Some(m) = o.mapping.as_ref() else { continue };
                        let bytes = (n * 16).min(2048).min(m.len.saturating_sub(off as usize));
                        let p = unsafe { m.snapshot().add(off as usize) };
                        let f: Vec<String> = (0..bytes / 4).map(|i| format!("{}", unsafe { (p.add(i * 4) as *const f32).read_unaligned() })).collect();
                        let same = o.guest_copy.as_ref().and_then(|g| g.contents()).map(|c| {
                            let q = unsafe { c.as_ptr().add(off as usize) };
                            (0..bytes).all(|i| unsafe { *p.add(i) == *q.add(i) })
                        });
                        eprintln!("trace: exec {x} scanpass verts {idx}:{b}@{off} len {} copy same {same:?}: {}", m.len, f.join(" "));
                    }
                }
                _ if !draw && !matches!(tag, 117 | 118 | 130 | 114 | 116 | 125 | 126) => eprintln!("trace: exec {x} scanpass tag {tag} len {} words {:x?}", r.len(), (0..(r.len() / 4).min(6)).map(|i| r.u32(i * 4)).collect::<Vec<_>>()),
                114 => {
                    let (index, count) = (r.u32(0), r.u32(4).min(8));
                    let t: Vec<String> = (0..count).map(|i| {
                        let rf = r.u32(8 + i as usize * 4);
                        let k = self.objects.texture(task, rf).map_or(String::from("-"), |t| format!("{}x{}", t.width(), t.height()));
                        let sf = self.objects.known(task, rf).and_then(|o| o.surface);
                        if index + i == 0 {
                            self.scan_src = sf;
                        }
                        format!("{}:{rf}({k}{})", index + i, sf.map_or(String::new(), |s| format!(" surface {s}")))
                    }).collect();
                    eprintln!("trace: exec {x} scanpass ftex {}", t.join(" "))
                }
                _ if draw => eprintln!("trace: exec {x} scanpass draw tag {tag} words {:x?}", (0..(r.len() / 4).min(8)).map(|i| r.u32(i * 4)).collect::<Vec<_>>()),
                _ => {}
            }
        }
        // HV_PVG_SKIP=a,b (debugging): draws whose pipeline label holds any of these run nothing.
        static SKIP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let skip = SKIP.get_or_init(|| std::env::var("HV_PVG_SKIP").map(|v| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default());
        if !skip.is_empty() {
            if tag == 116 {
                self.skip_label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_default();
            }
            if draw && skip.iter().any(|x| self.skip_label.contains(x.as_str())) {
                return;
            }
        }
        if let Some(dump) = self.dump.as_mut() {
            if draw && self.pipeline_set {
                dump.draw();
            }
            if tag == 116 {
                let label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_else(|| format!("ref {}", r.u32(0)));
                dump.pipeline(label);
            }
        }
        // HV_PVG_VCOLOR=LABEL (debugging): a draw whose pipeline label ends with LABEL logs its first
        // vertices' half4 at byte 32 of 48 in vertex buffer 1, guest pages and GPU copy (once per exec).
        static VCOLOR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if let Some(want) = VCOLOR.get_or_init(|| std::env::var("HV_PVG_VCOLOR").ok()) {
            match tag {
                125 => {
                    let (index, count) = (r.u32(0), r.u32(4).min(31));
                    for i in 0..count {
                        self.vert_bufs.insert(index + i, (r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12)));
                    }
                }
                126 => {
                    if let Some(b) = self.vert_bufs.get_mut(&r.u32(0)) {
                        b.1 = r.u64(4);
                    }
                }
                110 if self.dump.is_none() => {
                    let (index, count) = (r.u32(0), r.u32(4).min(31));
                    for i in 0..count {
                        self.frag_bufs.insert(index + i, (r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12)));
                    }
                }
                111 if self.dump.is_none() => {
                    if let Some(b) = self.frag_bufs.get_mut(&r.u32(0)) {
                        b.1 = r.u64(4);
                    }
                }
                116 => self.label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_default(),
                _ => {}
            }
            // HV_PVG_UNIF=LABEL: CoreAnimation's uniforms (fragment buffer 1) of such draws, decoded.
            static UNIF: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
            static ULOGGED: std::sync::Mutex<u32> = std::sync::Mutex::new(0);
            if let Some(u) = UNIF.get_or_init(|| std::env::var("HV_PVG_UNIF").ok()) {
                if draw && self.counts.execs > 1500 && self.label.contains(u.as_str()) && *ULOGGED.lock().unwrap() < 12 {
                    *ULOGGED.lock().unwrap() += 1;
                    let mut out = format!("unif: exec {} {}", self.counts.execs, self.label);
                    for (index, len) in [(1u32, 272usize), (9, 28), (6, 2)] {
                        let Some(&(b, off)) = self.frag_bufs.get(&index) else { continue };
                        let Some(m) = self.objects.known(task, b).and_then(|o| o.mapping.as_ref()) else { continue };
                        let len = len.min(m.len.saturating_sub(off as usize));
                        let p = unsafe { m.snapshot().add(off as usize) };
                        let hex: String = (0..len).map(|i| format!("{:02x}", unsafe { *p.add(i) })).collect();
                        out += &format!("
  buf{index} ref {b} off {off}: {hex}");
                    }
                    eprintln!("{out}");
                }
            }
            static LOGGED: std::sync::Mutex<u32> = std::sync::Mutex::new(0);
            if draw && self.label.ends_with(want.as_str()) && *LOGGED.lock().unwrap() < 60 {
                // Search the bound vertex data for a half4 whose green is 0x3DE4 (1.4727) and alpha 1.0.
                if let Some(&(b, off)) = self.vert_bufs.get(&1) {
                    if let Some(m) = self.objects.known(task, b).and_then(|o| o.mapping.as_ref()) {
                        let (p, len) = (m.snapshot(), m.len);
                        let u = |i: usize| unsafe { (p.add(i) as *const u16).read_unaligned() };
                        let (mut i, end, mut hits) = (off as usize, (off as usize + (64 << 10)).min(len.saturating_sub(8)), Vec::new());
                        while i < end && hits.len() < 4 {
                            if (0x3de0..=0x3de8).contains(&u(i + 2)) && u(i + 6) == 0x3c00 {
                                hits.push((i - off as usize, [f16_to_f32(u(i)), f16_to_f32(u(i + 2)), f16_to_f32(u(i + 4)), f16_to_f32(u(i + 6))]));
                            }
                            i += 2;
                        }
                        let n = (end.saturating_sub(off as usize) / 48).min(4);
                        let first: Vec<[f32; 4]> = (0..n).map(|v| { let q = off as usize + v * 48 + 32; [f16_to_f32(u(q)), f16_to_f32(u(q + 2)), f16_to_f32(u(q + 4)), f16_to_f32(u(q + 6))] }).collect();
                        if !hits.is_empty() || self.counts.execs > 2000 {
                            *LOGGED.lock().unwrap() += 1;
                            eprintln!("vcolor: exec {} {} vb ref {b} off {off}: green hits {hits:?} first colors {first:?}", self.counts.execs, self.label);
                        }
                    }
                }
            }
        }
        if self.dump.is_some() {
            match tag {
                110 => {
                    let (index, count) = (r.u32(0), r.u32(4).min(31));
                    for i in 0..count {
                        self.frag_bufs.insert(index + i, (r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12)));
                    }
                }
                111 => {
                    if let Some(b) = self.frag_bufs.get_mut(&r.u32(0)) {
                        b.1 = r.u64(4);
                    }
                }
                116 => self.label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_default(),
                _ => {}
            }
            if draw && self.label.contains("N3Oc3mtc4") {
                if let Some(&(b, off)) = self.frag_bufs.get(&4) {
                    let backing = self.objects.backing(task, b);
                    let floats = |p: *const u8| -> Vec<f32> { (0..88).map(|i| unsafe { (p.add(off as usize + i * 4) as *const f32).read_unaligned() }).collect() };
                    let o = self.objects.known(task, b);
                    let guest = o.as_ref().and_then(|o| o.mapping.as_ref().map(|m| floats(m.snapshot())));
                    let copy = o.as_ref().and_then(|o| o.guest_copy.as_ref().and_then(|c| c.contents()).map(|c| floats(c.as_ptr())));
                    eprintln!("colorP: {} ref {b} off {off} backing {:?}/{:?} entry {:?}
  guest {guest:?}
  copy {copy:?}", self.label, backing.buffer, backing.surface, o.map(|o| o.entry_type()));
                }
            }
        }
        if tag == 112 {
            if let Some(dump) = self.dump.as_mut() {
                let (index, count) = (r.u32(0), r.u32(4).min(16));
                for i in 0..count {
                    dump.note(format!("fragment sampler index {} ref {}", index + i, r.u32(8 + i as usize * 4)));
                }
            }
        }
        if matches!(tag, 135 | 137 | 129 | 161) && self.dump.is_some() {
            let (first, count) = if matches!(tag, 135 | 137) { (8usize, (r.u32(0) as usize).min(64)) } else { (8usize, (r.u32(4) as usize).min(64)) };
            let mut seen = Vec::new();
            for i in 0..count {
                let rf = r.u32(first + i * 4);
                let what = match self.objects.known(task, rf) {
                    Some(o) => {
                        let shape = match &o.made { Made::Texture(t) => format!("texture {:?} {}x{}", t.pixel_format(), t.width(), t.height()), Made::Buffer(b) => format!("buffer {} bytes", b.length()), _ => "other".into() };
                        let from = match (o.surface, o.parent) { (Some(s), _) => format!(" surface {s}"), (None, Some(p)) => format!(" over {p}"), _ => String::new() };
                        format!("{rf} {shape}{from}")
                    }
                    None => format!("{rf} unknown"),
                };
                seen.push(what);
            }
            if let Some(dump) = self.dump.as_mut() {
                dump.note(format!("{} {}", if matches!(tag, 135 | 137) { "uses" } else if tag == 129 { "vertex textures" } else { "tile textures" }, seen.join(", ")));
            }
        }
        if tag == 114 && self.dump.is_some() {
                let (index, count) = (r.u32(0), r.u32(4).min(128));
                for i in 0..count {
                    let rf = r.u32(8 + i as usize * 4);
                    if let Some(t) = self.objects.texture(task, rf) {
                        let from = self.objects.known(task, rf).map_or(String::new(), |o| match (o.surface, o.parent) {
                            (Some(s), _) => format!("surface {s}"),
                            (None, Some(p)) => format!("over {p}"),
                            _ if o.guest_backed => "guest".into(),
                            _ => "private".into(),
                        });
                        let what = format!("ref {rf} slot {} {from}", index + i);
                        if let Some(dump) = self.dump.as_mut() {
                            dump.sampled(what, t);
                        }
                    }
                }
        }
        if !self.pipeline_set && draw {
            return;
        }
        // HV_PVG_DRAW_BARRIER (testing): a memory barrier before each draw of a pass but its first, so a
        // draw sees what the draws before it wrote (raster order groups compile unordered on Adreno):
        // "rt" the render targets alone (inside the pass), "all" buffers, textures and render targets
        // (which splits the pass there).
        if draw {
            static DRAW_BARRIER: std::sync::OnceLock<Option<BarrierScope>> = std::sync::OnceLock::new();
            let scope = *DRAW_BARRIER.get_or_init(|| match std::env::var("HV_PVG_DRAW_BARRIER").as_deref() {
                Ok("rt") => Some(BarrierScope::RENDER_TARGETS),
                Ok("all") => Some(BarrierScope::BUFFERS.union(BarrierScope::TEXTURES).union(BarrierScope::RENDER_TARGETS)),
                Ok("tex") => Some(BarrierScope::BUFFERS.union(BarrierScope::TEXTURES)),
                _ => None,
            });
            if let Some(scope) = scope {
                if self.pass_draws > 0 {
                    e.memory_barrier_with_scope(scope, RenderStages::FRAGMENT, RenderStages::FRAGMENT);
                }
                self.pass_draws += 1;
            }
        }
        let res: Result<(), metal2vulkan_runtime::Error> = match tag {
            24 => match self.objects.fence(task, r.u32(0)) {
                Some(f) => e.update_fence(&f, stages(r.u32(4) & 0xffff)),
                None => Ok(()),
            },
            25 => match self.objects.fence(task, r.u32(0)) {
                Some(f) => e.wait_for_fence(&f, stages(r.u32(4) & 0xffff)),
                None => Ok(()),
            },
            27 | 134 => {
                let (n, at) = (r.u32(0) as usize, if tag == 27 { 8 } else { 4 });
                let heaps: Vec<_> = (0..n.min(64)).filter_map(|i| self.objects.heap(task, r.u32(at + i * 4))).collect();
                let refs: Vec<_> = heaps.iter().collect();
                if refs.is_empty() { Ok(()) } else { e.use_heaps(&refs, stages(if tag == 27 { r.u32(4) & 0xffff } else { 3 })) }
            }
            116 if self.pipeline_set && r.u32(0) != 0 && r.u32(0) == self.last_pipeline => {
                self.counts.pipelines_kept += 1;
                Ok(())
            }
            116 => {
                match self.objects.made(task, r.u32(0)) {
                    Made::Render(state) => {
                        self.pipeline_set = true;
                        self.last_pipeline = r.u32(0);
                        e.set_render_pipeline_state(&state)
                    }
                    _ => {
                        self.pipeline_set = false;
                    self.last_pipeline = 0;
                        Ok(())
                    }
                }
            }
            125 | 110 | 157 => {
                let (index, count) = (r.u32(0), r.u32(4).min(31));
                let mut out = Ok(());
                for i in 0..count {
                    let b = self.buffer_synced(task, r.u32(8 + i as usize * 12));
                    let off = r.u64(12 + i as usize * 12);
                    let x = match tag {
                        125 => e.set_vertex_buffer(b.as_ref(), off, index + i),
                        110 => e.set_fragment_buffer(b.as_ref(), off, index + i),
                        _ => e.set_tile_buffer(b.as_ref(), off, index + i),
                    };
                    out = out.and(x);
                }
                out
            }
            126 => e.set_vertex_buffer_offset(r.u64(4), r.u32(0)),
            111 => e.set_fragment_buffer_offset(r.u64(4), r.u32(0)),
            114 | 161 | 129 => {
                let (index, count) = (r.u32(0), r.u32(4).min(128));
                let mut out = Ok(());
                for i in 0..count {
                    let t = self.objects.texture(task, r.u32(8 + i as usize * 4));
                    if traced_size(t.as_ref()) {
                        self.trace_sampled(task, r.u32(8 + i as usize * 4));
                    }
                    let x = match tag {
                        114 => e.set_fragment_texture(t.as_ref(), index + i),
                        161 => e.set_tile_texture(t.as_ref(), index + i),
                        _ => e.set_vertex_texture(t.as_ref(), index + i),
                    };
                    out = out.and(x);
                }
                out
            }
            112 | 127 | 113 | 128 => {
                let (index, count) = (r.u32(0), r.u32(4).min(16));
                let mut out = Ok(());
                for i in 0..count {
                    let rf = r.u32(8 + i as usize * 4);
                    let s = match self.objects.pixel_nearest.get(&(task, rf)) {
                        Some(n) if crate::toggle("pvg-nearest") => Some(n.clone()),
                        _ => self.objects.sampler(task, rf),
                    };
                    let x = if tag == 112 || tag == 113 { e.set_fragment_sampler_state(s.as_ref(), index + i) } else { e.set_vertex_sampler_state(s.as_ref(), index + i) };
                    out = out.and(x);
                }
                out
            }
            117 => e.set_scissor_rect(ScissorRect { x: r.u64(0), y: r.u64(8), width: r.u64(16), height: r.u64(24) }),
            118 => {
                let head = r.len() % 32;
                let rects: Vec<_> =
                    (0..(r.len() - head) / 32).map(|i| ScissorRect { x: r.u64(head + i * 32), y: r.u64(head + i * 32 + 8), width: r.u64(head + i * 32 + 16), height: r.u64(head + i * 32 + 24) }).collect();
                if rects.is_empty() { Ok(()) } else { e.set_scissor_rects(&rects) }
            }
            130 => e.set_viewport(viewport(r, 0)),
            131 => {
                let head = r.len() % 48;
                let v: Vec<_> = (0..(r.len() - head) / 48).map(|i| viewport(r, head + i * 48)).collect();
                if v.is_empty() { Ok(()) } else { e.set_viewports(&v) }
            }
            104 => match self.objects.made(task, r.u32(0)) {
                Made::DepthStencil(s) => e.set_depth_stencil_state(&s),
                _ => e.set_depth_stencil_state(None),
            },
            107 => {
                if let Ok(m) = CullMode::try_from(r.u32(0)) {
                    e.set_cull_mode(m);
                }
                Ok(())
            }
            108 => e.set_depth_bias(r.f32(0), r.f32(4), r.f32(8)),
            109 => match DepthClipMode::try_from(r.u32(0)) {
                Ok(m) => e.set_depth_clip_mode(m),
                Err(_) => Ok(()),
            },
            115 => {
                if let Ok(w) = Winding::try_from(r.u32(0)) {
                    e.set_front_facing_winding(w);
                }
                Ok(())
            }
            124 => match TriangleFillMode::try_from(r.u32(0)) {
                Ok(m) => e.set_triangle_fill_mode(m),
                Err(_) => Ok(()),
            },
            119 => {
                e.set_stencil_reference_values(r.u32(0), r.u32(4));
                Ok(())
            }
            101 => {
                e.set_blend_color(r.f32(0), r.f32(4), r.f32(8), r.f32(12));
                Ok(())
            }
            // useResources: {count, usage} (135), or {count, usage 16, stages 16} (137), then the refs. What a
            // function reaches through an argument buffer: the runtime brings each in for it (a shadowed
            // texture's texels, a YCbCr texture's conversion from its planes) as for a bound one.
            135 | 137 => {
                let count = r.u32(0) as usize;
                if count == 0 || count > 256 || r.len() < 8 + count * 4 {
                    return;
                }
                let (usage_bits, st) = if tag == 135 { (r.u32(4), 3) } else { (r.u16(4) as u32, r.u16(6) as u32) };
                let mut buffers = Vec::new();
                let mut textures = Vec::new();
                for i in 0..count {
                    match self.objects.made(task, r.u32(8 + i * 4)) {
                        Made::Buffer(b) => buffers.push(b),
                        Made::Texture(t) => textures.push(t),
                        _ => {}
                    }
                }
                let refs: Vec<ResourceRef<'_>> =
                    buffers.iter().map(ResourceRef::Buffer).chain(textures.iter().map(ResourceRef::Texture)).collect();
                if refs.is_empty() {
                    Ok(())
                } else {
                    e.use_resources(&refs, resource_usage(usage_bits), stages(st))
                }
            }
            // A copy made a blit after the pass (`copy_draw`).
            1 if copied => Ok(()),
            1 => e.draw_primitives(primitive(r.u32(0)), r.u16(4) as u32, r.u16(6) as u32, 1, 0),
            3 => e.draw_primitives(primitive(r.u16(6) as u32), r.u16(0) as u32, r.u16(2) as u32, r.u16(4) as u32, 0),
            0 => e.draw_primitives(primitive(r.u32(0)), r.u64(4) as u32, r.u64(12) as u32, 1, 0),
            2 => e.draw_primitives(primitive(r.u16(24) as u32), r.u64(0) as u32, r.u64(8) as u32, r.u64(16) as u32, 0),
            4 => e.draw_primitives(primitive(r.u16(32) as u32), r.u64(0) as u32, r.u64(8) as u32, r.u64(16) as u32, r.u64(24) as u32),
            5 => e.draw_primitives(primitive(r.u16(8) as u32), r.u16(0) as u32, r.u16(2) as u32, r.u16(4) as u32, r.u16(6) as u32),
            6 | 7 | 8 | 9 | 10 | 11 | 28 | 29 => {
                let Some(b) = self.objects.buffer(task, r.u32(4)) else { return };
                let (count, offset, instances, base_vertex, base_instance) = match tag {
                    7 => (r.u16(8) as u32, r.u16(10) as u64, 1, 0, 0),
                    6 => (r.u64(8) as u32, r.u64(16), 1, 0, 0),
                    9 => (r.u16(8) as u32, r.u16(10) as u64, r.u16(12) as u32, 0, 0),
                    8 => (r.u64(8) as u32, r.u64(16), r.u64(24) as u32, 0, 0),
                    10 | 28 => (r.u64(16) as u32, r.u64(8), r.u64(24) as u32, r.u64(32) as i32, r.u64(40) as u32),
                    29 => (r.u16(10) as u32, r.u16(8) as u64, r.u16(12) as u32, r.u16(14) as i16 as i32, r.u16(16) as u32),
                    _ => (r.u16(10) as u32, r.u16(8) as u64, r.u16(12) as u32, r.u16(14) as i32, r.u16(16) as u32),
                };
                e.draw_indexed_primitives(primitive(r.u16(0) as u32), count, index_type(r.u16(2)), &b, offset, instances, base_vertex, base_instance)
            }
            16 => match self.objects.buffer(task, r.u32(0)) {
                Some(b) => e.draw_primitives_indirect(primitive(r.u16(4) as u32), &b, r.u64(8)),
                None => Ok(()),
            },
            17 => match (self.objects.buffer(task, r.u32(4)), self.objects.buffer(task, r.u32(8))) {
                (Some(i), Some(ind)) => e.draw_indexed_primitives_indirect(primitive(r.u16(0) as u32), index_type(r.u16(2)), &i, r.u64(12), &ind, r.u64(20)),
                _ => Ok(()),
            },
            // Tessellation (pvg_metal.m's cases): the factor buffer and scale, and patch draws.
            122 => {
                let b = self.objects.buffer(task, r.u32(0));
                e.set_tessellation_factor_buffer(b.as_ref(), r.u64(4), r.u64(12))
            }
            123 => {
                e.set_tessellation_factor_scale(r.f32(0));
                Ok(())
            }
            13 => {
                let b = self.objects.buffer(task, r.u32(4));
                e.draw_patches(r.u16(14) as u32, r.u16(0) as u32, r.u16(2) as u32, b.as_ref(), r.u16(8) as u64, r.u16(10) as u32, r.u16(12) as u32)
            }
            12 => {
                let b = self.objects.buffer(task, r.u32(16));
                e.draw_patches(r.u16(44) as u32, r.u64(0) as u32, r.u64(8) as u32, b.as_ref(), r.u64(20), r.u64(28) as u32, r.u64(36) as u32)
            }
            14 => match self.objects.buffer(task, r.u32(28)) {
                Some(points) => {
                    let patches = self.objects.buffer(task, r.u32(16));
                    e.draw_indexed_patches(r.u16(56) as u32, r.u64(0) as u32, r.u64(8) as u32, patches.as_ref(), r.u64(20), &points, r.u64(32),
                        r.u64(40) as u32, r.u64(48) as u32)
                }
                None => Ok(()),
            },
            15 => match self.objects.buffer(task, r.u32(10)) {
                Some(points) => {
                    let patches = self.objects.buffer(task, r.u32(4));
                    e.draw_indexed_patches(r.u16(20) as u32, r.u16(0) as u32, r.u16(2) as u32, patches.as_ref(), r.u16(8) as u64, &points,
                        r.u16(14) as u64, r.u16(16) as u32, r.u16(18) as u32)
                }
                None => Ok(()),
            },
            18 => match self.objects.buffer(task, r.u32(4)) {
                Some(indirect) => {
                    let patches = self.objects.buffer(task, r.u32(0));
                    e.draw_patches_indirect(r.u16(24) as u32, patches.as_ref(), r.u64(8), &indirect, r.u64(16))
                }
                None => Ok(()),
            },
            19 => match (self.objects.buffer(task, r.u32(4)), self.objects.buffer(task, r.u32(8))) {
                (Some(points), Some(indirect)) => {
                    let patches = self.objects.buffer(task, r.u32(0));
                    e.draw_indexed_patches_indirect(r.u16(36) as u32, patches.as_ref(), r.u64(12), &points, r.u64(20), &indirect, r.u64(28))
                }
                _ => Ok(()),
            },
            155 => e.dispatch_threads_per_tile(r.size3(0)),
            162 => e.dispatch_threads_per_tile(r.size3(0)),
            164 => {
                // where to write the tile size: {buffer ref, offset}
                let (w, h) = (e.tile_width().unwrap_or(0) as u16, e.tile_height().unwrap_or(0) as u16);
                let off = r.u64(4);
                if let Some(o) = self.objects.get(task, r.u32(0)) {
                    write_guest(o, off, &[w.to_le_bytes(), h.to_le_bytes()].concat());
                }
                Ok(())
            }
            other => {
                self.objects.complain(format!("render command {other} ({} bytes) skipped", r.len()));
                Ok(())
            }
        };
        if draw {
            self.counts.draws += 1;
        }
        self.note("render call", res);
    }

    /// Before a dispatch: the plain buffers its kernel writes, with what they hold (as `blit_wrote`, the
    /// guest does not say that a kernel writes a shared buffer).
    fn kernel_outputs(&mut self, task: u32) {
        if trace_tasks(self.counts.execs) {
            eprintln!("trace: exec {} task {task} dispatch ({}) writes {:?} buffers {:?}", self.counts.execs, self.label, self.kernel_writes, self.kernel_bufs);
        }
        for i in 0..self.kernel_textures.len() {
            let (index, r) = self.kernel_textures[i];
            if self.kernel_texture_writes.contains(&index) {
                self.wrote_texture(r);
            }
        }
        for i in 0..self.kernel_bufs.len() {
            let (index, r, at) = self.kernel_bufs[i];
            // A kernel that may write any of them (its reflection refused): a large one is more likely
            // its input, and copying that for every exec would cost more than the GPU's work.
            const LARGE: u64 = 16 << 20;
            let any = self.kernel_writes.len() == crate::objects::ANY_BUFFER as usize;
            if self.kernel_writes.contains(&index) && !(any && self.objects.known(task, r).is_some_and(|o| o.length > LARGE)) {
                self.written_from(task, r, at);
            }
        }
    }

    /// The exec writes texture `r`, which only a macOS 13 guest leaves to be found out.
    fn wrote_texture(&mut self, r: u32) {
        if self.unflagged && r != 0 && !self.wrote.contains(&r) {
            self.wrote.push(r);
        }
    }

    /// The exec writes plain buffer `r` somewhere from `at` on: what it holds now is kept to compare.
    fn written_from(&mut self, task: u32, r: u32, at: u64) {
        // Flagged as written: it goes back whole.
        if self.kernel_outs.iter().any(|k| k.r == r && k.at <= at) || self.cur_res.iter().any(|&(x, f)| x == r && f & 2 != 0) {
            return;
        }
        if let Some(before) = self.objects.known(task, r).and_then(|o| o.copy_held(at)) {
            self.counts.kernel_out_bytes += before.len() as u64;
            self.kernel_outs.push(KernelOut { r, at, before });
        }
    }

    fn compute(&mut self, e: &mut ComputeCommandEncoder, tag: u32, r: &Rec, task: u32) {
        if tag == 208 {
            self.label = self.objects.known(task, r.u32(0)).and_then(|o| o.label.clone()).unwrap_or_default();
            if self.dump.is_none() {
                if let Some(d) = crate::passdump::PassDump::at_kernel(&self.label, self.counts.execs) {
                    self.dump = Some(d);
                }
            }
        }
        self.trace_size_command("compute", tag, r, task);
        if self.dump.is_some() {
            self.dump_compute(tag, r, task);
        }
        if (tag == 200 || tag == 202) && env_on!("HV_PVG_TRACE_SIZE") {
            // The dispatch's kernel and the textures bound to it (indices 0..8).
            let bound: Vec<String> = (0..8).filter_map(|i| self.vert_bufs.get(&(1000 + i)).map(|&(rf, _)| {
                let shape = self.objects.known(task, rf).and_then(|o| match &o.made { Made::Texture(t) => Some(format!("{}x{}", t.width(), t.height())), _ => None }).unwrap_or_default();
                format!("{i}:{rf}({shape})")
            })).collect();
            eprintln!("trace: exec {} dispatch ({}) textures {}", self.counts.execs, self.label, bound.join(" "));
        }
        // HV_PVG_SKIP also names compute kernels ("kernel NAME" labels): their dispatches run nothing.
        static SKIP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let skip = SKIP.get_or_init(|| std::env::var("HV_PVG_SKIP").map(|v| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default());
        if (tag == 200 || tag == 202) && skip.iter().any(|x| self.label.contains(x.as_str())) {
            return;
        }
        if !self.pipeline_set && (tag == 200 || tag == 202) {
            return;
        }
        if tag == 200 || tag == 202 {
            self.kernel_outputs(task);
        }
        let res = match tag {
            208 => match self.objects.made(task, r.u32(0)) {
                Made::Compute(state) => {
                    self.pipeline_set = true;
                    self.kernel_texture_writes = self.objects.known(task, r.u32(0)).map(|o| o.kernel_texture_writes.clone()).unwrap_or_else(|| Vec::new().into());
                    self.kernel_writes = self.objects.known(task, r.u32(0)).map(|o| o.kernel_writes.clone()).unwrap_or_else(|| Vec::new().into());
                    e.set_compute_pipeline_state(&state)
                }
                _ => {
                    self.pipeline_set = false;
                    self.last_pipeline = 0;
                    Ok(())
                }
            },
            203 => {
                let (index, count) = (r.u32(0), r.u32(4).min(31));
                let mut out = Ok(());
                for i in 0..count {
                    let b = self.buffer_synced(task, r.u32(8 + i as usize * 12));
                    self.kernel_bufs.retain(|b| b.0 != index + i);
                    if b.is_some() {
                        self.kernel_bufs.push((index + i, r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12)));
                    }
                    out = out.and(e.set_buffer(b.as_ref(), r.u64(12 + i as usize * 12), index + i));
                }
                out
            }
            207 => {
                if let Some(b) = self.kernel_bufs.iter_mut().find(|b| b.0 == r.u32(0)) {
                    b.2 = r.u64(4);
                }
                e.set_buffer_offset(r.u64(4), r.u32(0))
            }
            206 => {
                let (index, count) = (r.u32(0), r.u32(4).min(128));
                let mut out = Ok(());
                for i in 0..count {
                    let t = self.objects.texture(task, r.u32(8 + i as usize * 4));
                    self.vert_bufs.insert(1000 + index + i, (r.u32(8 + i as usize * 4), 0));
                    self.kernel_textures.retain(|t| t.0 != index + i);
                    self.kernel_textures.push((index + i, r.u32(8 + i as usize * 4)));
                    out = out.and(e.set_texture(t.as_ref(), index + i));
                }
                out
            }
            204 => {
                let (index, count) = (r.u32(0), r.u32(4).min(16));
                let mut out = Ok(());
                for i in 0..count {
                    let s = self.objects.sampler(task, r.u32(8 + i as usize * 4));
                    out = out.and(e.set_sampler_state(s.as_ref(), index + i));
                }
                out
            }
            211 => e.set_threadgroup_memory_length(r.u64(0) as u32, r.u32(8)),
            200 => {
                self.counts.dispatches += 1;
                e.dispatch_threadgroups(r.size3(0), r.size3(24))
            }
            202 => {
                self.counts.dispatches += 1;
                e.dispatch_threads(r.size3(0), r.size3(24))
            }
            214 | 215 => {
                e.memory_barrier_with_scope(BarrierScope::BUFFERS.union(BarrierScope::TEXTURES));
                Ok(())
            }
            212 => match self.objects.fence(task, r.u32(0)) {
                Some(f) => e.update_fence(&f),
                None => Ok(()),
            },
            213 => match self.objects.fence(task, r.u32(0)) {
                Some(f) => e.wait_for_fence(&f),
                None => Ok(()),
            },
            216 if r.len() >= 8 && r.u32(0) > 0 && r.u32(4) > 0 && r.u32(0) <= 256 && r.u32(4) <= 256 => e.set_imageblock_size(r.u32(0) as u64, r.u32(4) as u64),
            216 | 219 => Ok(()),
            other => {
                self.objects.complain(format!("compute command {other} ({} bytes) skipped", r.len()));
                Ok(())
            }
        };
        self.note("compute call", res);
    }

    /// HV_PVG_PASSDUMP: a compute command's kernel, textures, samplers and dispatch size.
    fn dump_compute(&mut self, tag: u32, r: &Rec, task: u32) {
        let mut textures = Vec::new();
        let mut notes = Vec::new();
        match tag {
            206 => {
                let (index, count) = (r.u32(0), r.u32(4).min(128));
                for i in 0..count {
                    let rf = r.u32(8 + i as usize * 4);
                    if let Some(t) = self.objects.texture(task, rf) {
                        let from = self.objects.known(task, rf).map_or(String::new(), |o| match (o.surface, o.parent) {
                            (Some(s), _) => format!("surface {s}"),
                            (None, Some(p)) => format!("over {p}"),
                            _ if o.guest_backed => "guest".into(),
                            _ => "private".into(),
                        });
                        let level = t.parent_relative_level();
                        textures.push((format!("ref {rf} index {} {from} level {level}", index + i), t));
                    }
                }
            }
            204 => {
                let (index, count) = (r.u32(0), r.u32(4).min(16));
                for i in 0..count {
                    notes.push(format!("sampler index {} ref {}", index + i, r.u32(8 + i as usize * 4)));
                }
            }
            203 => {
                // A buffer bound: its first words, in the guest's pages and in the GPU's copy (a
                // kernel's parameters the guest's CPU wrote: the two differ if a sync was missed).
                let (index, count) = (r.u32(0), r.u32(4).min(31));
                for i in 0..count {
                    let (rf, off) = (r.u32(8 + i as usize * 12), r.u64(12 + i as usize * 12));
                    let words = |p: *const u8, len: usize| -> Vec<String> {
                        (0..12).filter(|k| off as usize + k * 4 + 4 <= len).map(|k| {
                            let v = unsafe { (p.add(off as usize + k * 4) as *const u32).read_unaligned() };
                            format!("{:08x}", v)
                        }).collect()
                    };
                    let (guest, copy, len) = self.objects.known(task, rf).map_or((vec![], vec![], 0), |o| (
                        o.mapping.as_ref().map_or(vec![], |m| words(m.snapshot(), m.len)),
                        o.guest_copy.as_ref().and_then(|b| b.contents().map(|c| words(c.as_ptr(), b.length() as usize))).unwrap_or_default(),
                        o.mapping.as_ref().map_or(0, |m| m.len),
                    ));
                    notes.push(format!("buffer index {} ref {rf} offset {off} of {len}: guest {} copy {}", index + i, guest.join(" "), copy.join(" ")));
                }
            }
            200 | 202 => {
                let (g, t) = (r.size3(0), r.size3(24));
                let what = if tag == 200 { "threadgroups" } else { "threads" };
                notes.push(format!("dispatch ({}) {what} {}x{}x{} per group {}x{}x{}", self.label, g.width, g.height, g.depth, t.width, t.height, t.depth));
            }
            _ => {}
        }
        let label = self.label.clone();
        if let Some(dump) = self.dump.as_mut() {
            if tag == 208 {
                dump.pipeline(label);
            }
            if tag == 200 || tag == 202 {
                dump.draw();
            }
            for (what, t) in textures {
                dump.sampled(what, t);
            }
            for n in notes {
                dump.note(n);
            }
        }
    }

    fn blit(&mut self, e: &mut BlitCommandEncoder, tag: u32, r: &Rec, task: u32) {
        self.trace_size_command("blit", tag, r, task);
        let res = self.blit_of(e, tag, r, task);
        res
    }

    /// HV_PVG_TRACE_SIZE: a draw samples a texture of the traced size: what backs it, and how many
    /// nonzero words its guest bytes and its GPU copy hold (once per exec and ref).
    fn trace_sampled(&mut self, task: u32, r: u32) {
        static SEEN: std::sync::Mutex<Vec<(u64, u32)>> = std::sync::Mutex::new(Vec::new());
        {
            let mut seen = SEEN.lock().unwrap();
            if seen.contains(&(self.counts.execs, r)) || seen.len() > 4000 {
                return;
            }
            seen.push((self.counts.execs, r));
        }
        let backing = self.objects.backing(task, r);
        // Mean of each byte lane over every 997th 4-byte texel: guest pages, then the GPU copy.
        let mean = |p: *const u8, len: usize| -> [u32; 4] {
            let (mut sum, mut n) = ([0u64; 4], 0u64);
            let mut i = 0;
            while i + 4 <= len {
                for k in 0..4 {
                    sum[k] += unsafe { *p.add(i + k) } as u64;
                }
                n += 1;
                i += 4 * 997;
            }
            sum.map(|x| (x / n.max(1)) as u32)
        };
        let nz = |o: &crate::objects::Object| (
            o.mapping.as_ref().map_or([0; 4], |m| mean(m.snapshot(), m.len)),
            o.guest_copy.as_ref().and_then(|b| b.contents().map(|c| mean(c.as_ptr(), b.length() as usize))).unwrap_or([0; 4]),
            o.mapping.as_ref().map_or(0, |m| m.len),
        );
        let own = self.objects.known(task, r).map(|o| (o.entry_type(), o.parent, nz(o)));
        let buf = backing.buffer.and_then(|b| self.objects.known(task, b).map(|o| (b, nz(o))));
        let surf = backing.surface.and_then(|m| self.objects.surfaces.get(&m).map(|s| (m, s.width, s.height, s.fourcc)));
        eprintln!("trace: exec {} sampled ref {r}: own {own:?} buffer {buf:?} surface {surf:?}", self.counts.execs);
        // HV_PVG_TRACE_DUMP=DIR: a small backing buffer's bytes, guest pages and GPU copy, to compare.
        if let Ok(dir) = std::env::var("HV_PVG_TRACE_DUMP") {
            // The texture's own guest pages (a guest-backed texture) and their GPU-side copy.
            if let Some(o) = self.objects.known(task, r) {
                let _ = std::fs::create_dir_all(&dir);
                let n = self.counts.execs;
                if let Some(m) = o.mapping.as_ref().filter(|m| m.len <= 4 << 20) {
                    let bytes = unsafe { std::slice::from_raw_parts(m.snapshot(), m.len) };
                    let _ = std::fs::write(format!("{dir}/e{n}-r{r}-own-guest.bin"), bytes);
                }
                if let Some(c) = o.guest_copy.as_ref().filter(|c| c.length() <= 4 << 20).and_then(|c| c.contents().map(|p| (p, c.length() as usize))) {
                    let bytes = unsafe { std::slice::from_raw_parts(c.0.as_ptr(), c.1) };
                    let _ = std::fs::write(format!("{dir}/e{n}-r{r}-own-copy.bin"), bytes);
                }
                if let Some(l) = o.tex.as_ref() {
                    eprintln!("trace: ref {r} layout mips {:?} slices {} base {} stride {} block_h {} table {:02x?}", l.mips, l.slices, l.base, l.stride, l.block_h, l.table);
                }
            }
        }
        if let (Ok(dir), Some(b)) = (std::env::var("HV_PVG_TRACE_DUMP"), backing.buffer) {
            if let Some(o) = self.objects.known(task, b) {
                let _ = std::fs::create_dir_all(&dir);
                let n = self.counts.execs;
                if let Some(m) = o.mapping.as_ref().filter(|m| m.len <= 1 << 20) {
                    let bytes = unsafe { std::slice::from_raw_parts(m.snapshot(), m.len) };
                    let _ = std::fs::write(format!("{dir}/e{n}-r{r}-b{b}-guest.bin"), bytes);
                }
                if let Some(c) = o.guest_copy.as_ref().filter(|c| c.length() <= 1 << 20).and_then(|c| c.contents().map(|p| (p, c.length() as usize))) {
                    let bytes = unsafe { std::slice::from_raw_parts(c.0.as_ptr(), c.1) };
                    let _ = std::fs::write(format!("{dir}/e{n}-r{r}-b{b}-copy.bin"), bytes);
                }
            }
        }
    }

    /// HV_PVG_TRACE_SIZE: a command naming a texture of the traced size in one of its first words.
    fn trace_size_command(&mut self, kind: &str, tag: u32, r: &Rec, task: u32) {
        if kind == "blit" && trace_tasks(self.counts.execs) {
            let words: Vec<u32> = (0..(r.len() / 4).min(24)).map(|i| r.u32(i * 4)).collect();
            let desc: Vec<String> = words.iter().take(2).map(|&x| {
                self.objects.known(task, x).map_or(format!("{x}"), |o| {
                    let what = match &o.made {
                        Made::Texture(t) => format!("tex {:?} {}x{} mips {}", t.pixel_format(), t.width(), t.height(), t.mipmap_level_count()),
                        Made::Buffer(b) => format!("buf {}", b.length()),
                        _ => "other".into(),
                    };
                    format!("{x}({what} entry {:x} backed {} plain {} vpage {:#x})", o.entry_type(), o.guest_backed, o.plain_buffer, o.vpage)
                })
            }).collect();
            let flags: Vec<String> = words.iter().take(2).filter_map(|w| self.cur_res.iter().find(|(r, _)| r == w)).map(|(r, f)| format!("{r}:{f:x}")).collect();
            eprintln!("trace: exec {} task {task} blit {tag} {} flags [{}] words {:x?}", self.counts.execs, desc.join(" "), flags.join(" "), words.get(2..words.len().min(22)).unwrap_or(&[]));
        }
        if env_on!("HV_PVG_TRACE_SIZE") {
            // A blit naming a texture of the traced size, in any of its first words.
            let words: Vec<u32> = (0..(r.len() / 4).min(24)).map(|i| r.u32(i * 4)).collect();
            for (i, &w) in words.iter().enumerate() {
                if w != 0 && w < 1 << 20 && traced_size(self.objects.known(task, w).and_then(|o| match &o.made { Made::Texture(t) => Some(t.clone()), _ => None }).as_ref()) {
                    let kinds: Vec<String> = words.iter().take(8).map(|&x| {
                        let k = self.objects.known(task, x).map(|o| match &o.made {
                            Made::Texture(t) => format!("tex {:?} {}x{}", t.pixel_format(), t.width(), t.height()),
                            Made::Buffer(b) => format!("buf {}", b.length()),
                            _ => "other".into(),
                        });
                        format!("{x:x}{}", k.map_or(String::new(), |k| format!("({k})")))
                    }).collect();
                    eprintln!("trace: exec {} {kind} {tag} names ref {w} at word {i} ({}): {}", self.counts.execs, self.label, kinds.join(" "));
                    break;
                }
            }
        }
    }

    /// A blit writes `len` bytes of buffer `r` at `at`. On Apple's hosts the GPU writes a shared buffer in the
    /// guest's own pages, so the guest does not flag such a write (bit 1 of the exec's resource flags); here
    /// the pages need those bytes back. Only those: the guest may be writing the rest meanwhile.
    fn blit_wrote(&mut self, r: u32, at: u64, len: u64) {
        self.blit_ranges.push((r, at, len));
    }

    fn blit_of(&mut self, e: &mut BlitCommandEncoder, tag: u32, r: &Rec, task: u32) {
        match tag {
            301 => self.blit_wrote(r.u32(4), r.u64(0x10), r.u64(0x18)),
            302 => {
                let (row, image, size) = (r.u64(0x40), r.u64(0x48), r.size3(0x20));
                let image = if image != 0 { image } else { row.saturating_mul(size.height as u64) };
                self.blit_wrote(r.u32(4), r.u64(0x38), image.saturating_mul(size.depth as u64));
            }
            306 => self.blit_wrote(r.u32(0), r.u64(4), r.u64(12)),
            300 | 303 => self.wrote_texture(r.u32(4)),
            307 => self.wrote_texture(r.u32(0)),
            _ => {}
        }
        let res = match tag {
            316 => match self.objects.fence(task, r.u32(0)) {
                Some(f) => e.update_fence(&f),
                None => Ok(()),
            },
            317 => match self.objects.fence(task, r.u32(0)) {
                Some(f) => e.wait_for_fence(&f),
                None => Ok(()),
            },
            300 => match (self.objects.buffer(task, r.u32(0)), self.objects.texture(task, r.u32(4))) {
                (Some(b), Some(t)) => e.copy_from_buffer_to_texture(
                    &b, r.u64(8), r.u64(0x10), r.u64(0x18), r.size3(0x20), &t, r.u16(0x50) as u64, r.u16(0x52) as u64, r.origin(0x38), blit_option(r.u32(0x54)),
                ),
                _ => Ok(()),
            },
            301 => match (self.objects.buffer(task, r.u32(0)), self.objects.buffer(task, r.u32(4))) {
                (Some(a), Some(b)) => e.copy_from_buffer_to_buffer(&a, r.u64(8), &b, r.u64(0x10), r.u64(0x18)),
                _ => Ok(()),
            },
            302 => match (self.objects.texture(task, r.u32(0)), self.objects.buffer(task, r.u32(4))) {
                (Some(t), Some(b)) => e.copy_from_texture_to_buffer(
                    &t, r.u16(0x50) as u64, r.u16(0x52) as u64, r.origin(8), r.size3(0x20), &b, r.u64(0x38), r.u64(0x40), r.u64(0x48), blit_option(r.u16(0x54) as u32),
                ),
                _ => Ok(()),
            },
            303 => match (self.objects.texture(task, r.u32(0)), self.objects.texture(task, r.u32(4))) {
                (Some(a), Some(b)) => e.copy_from_texture_to_texture(&a, r.u16(0x50) as u64, r.u16(0x52) as u64, r.origin(8), r.size3(0x20), &b, r.u16(0x54) as u64, r.u16(0x56) as u64, r.origin(0x38)),
                _ => Ok(()),
            },
            306 => match self.objects.buffer(task, r.u32(0)) {
                Some(b) => e.fill_buffer(&b, r.u64(4)..r.u64(4) + r.u64(12), r.0.get(20).copied().unwrap_or(0)),
                None => Ok(()),
            },
            307 => match self.objects.texture(task, r.u32(0)) {
                Some(t) => e.generate_mipmaps(&t),
                None => Ok(()),
            },
            308..=311 | 314 | 315 => Ok(()),
            other => {
                self.objects.complain(format!("blit command {other} ({} bytes) skipped", r.len()));
                Ok(())
            }
        };
        self.note("blit call", res);
    }

    /// What the guest asks about objects, answered in its own buffers (tags from 450, `{ref, buffer ref,
    /// offset}`): its Metal puts these host values into its argument buffers.
    fn info(&mut self, tag: u32, r: Rec, task: u32) {
        if tag == 451 || tag == 469 {
            let at = if tag == 451 { 0x20 } else { 0x28 };
            if r.len() < at + 12 {
                return;
            }
            let Ok(t) = texture_descriptor(r.0, tag == 469) else { return };
            // A heap texture placed in its heap (HV_PVG_HEAP_PLACED) is made with both shader usages
            // (objects.rs' make_linear_texture_made): the guest places it, and what follows it in the
            // heap, by the larger of the two answers.
            let narrow = self.objects.device().heap_texture_size_and_align(&t);
            let mut wide = t.clone();
            wide.usage = wide.usage.union(metal2vulkan::metal::TextureUsage::SHADER_READ).union(metal2vulkan::metal::TextureUsage::SHADER_WRITE);
            let sa = match (narrow, self.objects.device().heap_texture_size_and_align(&wide)) {
                (Ok(mut n), Ok(w)) if !env_on!("HV_PVG_HEAP_NARROW") => {
                    n.size = n.size.max(w.size);
                    n.align = n.align.max(w.align);
                    Ok(n)
                }
                (n, _) => n,
            };
            let (bufref, where_) = (r.u32(at), r.u64(at + 4));
            if let (Ok(sa), Some(o)) = (sa, self.objects.get(task, bufref)) {
                let bytes = [sa.size.to_le_bytes(), sa.align.to_le_bytes()].concat();
                write_guest(o, where_, &bytes);
            }
            return;
        }
        let (r#ref, bufref, off) = if tag == 460 { (r.u32(0), r.u32(8), r.u64(12)) } else { (r.u32(0), r.u32(4), r.u64(8)) };
        let obj = self.objects.made(task, r#ref);
        let mut out = [0u8; 28];
        let n = match (tag, &obj) {
            (460, _) => {
                out[..8].copy_from_slice(&((task as u64) << 32 | r#ref as u64).to_le_bytes());
                8
            }
            (457, Made::Render(p)) => {
                out[..4].copy_from_slice(&p.max_total_threads_per_threadgroup().to_le_bytes());
                out[4..8].copy_from_slice(&(p.imageblock_sample_length().unwrap_or(0) as u32).to_le_bytes());
                out[8] = p.threadgroup_size_matches_tile_size() as u8;
                out[9] = p.support_indirect_command_buffers() as u8;
                10
            }
            (450, Made::Compute(p)) => {
                out[..8].copy_from_slice(&(p.max_total_threads_per_threadgroup() as u64).to_le_bytes());
                out[8..16].copy_from_slice(&(p.thread_execution_width() as u64).to_le_bytes());
                out[16..24].copy_from_slice(&(p.static_threadgroup_memory_length() as u64).to_le_bytes());
                out[24] = p.support_indirect_command_buffers() as u8;
                25
            }
            (463, Made::Heap(_) | Made::LazyHeap(_)) => {
                let _ = self.objects.heap(task, r#ref);
                let a = self.objects.known(task, r#ref).and_then(|o| o.heap_whole.as_ref().map(|b| b.gpu_address().0)).unwrap_or(0);
                out[..8].copy_from_slice(&a.to_le_bytes());
                8
            }
            (461, Made::Buffer(b)) => {
                out[..8].copy_from_slice(&b.gpu_address().0.to_le_bytes());
                8
            }
            (462, Made::Texture(t)) => id_and_index(&mut out, t.gpu_resource_id().0, 0),
            (464, Made::Sampler(s)) => id_and_index(&mut out, s.gpu_resource_id().0, 0),
            (466, Made::Render(p)) => id_and_index(&mut out, p.gpu_resource_id().0, p.resource_index()),
            (467, Made::Compute(p)) => id_and_index(&mut out, p.gpu_resource_id().0, p.resource_index()),
            (468, Made::DepthStencil(d)) => id_and_index(&mut out, d.gpu_resource_id().map(|x| x.0).unwrap_or(0), 0),
            _ => {
                self.objects.complain(format!("info {tag}: ref {ref} buffer {bufref}: no object of that kind"));
                return;
            }
        };
        match self.objects.get(task, bufref) {
            Some(o) if o.mapping.is_some() => write_guest(o, off, &out[..n]),
            _ => self.objects.complain(format!("info {tag}: buffer {bufref} not mapped")),
        }
    }
}

fn id_and_index(out: &mut [u8; 28], id: u64, index: u64) -> usize {
    out[..8].copy_from_slice(&id.to_le_bytes());
    out[8..16].copy_from_slice(&index.to_le_bytes());
    16
}

fn viewport(r: &Rec, at: usize) -> Viewport {
    Viewport { origin_x: r.f64(at), origin_y: r.f64(at + 8), width: r.f64(at + 16), height: r.f64(at + 24), znear: r.f64(at + 32), zfar: r.f64(at + 40) }
}

/// `MTLBlitOption`: 1 depth from depth/stencil, 2 stencil from it, 4 PVRTC rows.
fn blit_option(raw: u32) -> BlitOption {
    match raw {
        1 => BlitOption::DepthFromDepthStencil,
        2 => BlitOption::StencilFromDepthStencil,
        4 => BlitOption::RowLinearPVRTC,
        _ => BlitOption::None,
    }
}

/// `MTLRenderStages` from its bits.
/// `MTLResourceUsage`: read 1, write 2 (sample 4, read's alias). Read when none is named.
fn resource_usage(raw: u32) -> ResourceUsage {
    let mut u = ResourceUsage::empty();
    if raw & 5 != 0 {
        u = u.union(ResourceUsage::READ);
    }
    if raw & 2 != 0 {
        u = u.union(ResourceUsage::WRITE);
    }
    if u.is_empty() { ResourceUsage::READ } else { u }
}

fn stages(raw: u32) -> RenderStages {
    let mut s = RenderStages::empty();
    for (bit, flag) in [(1, RenderStages::VERTEX), (2, RenderStages::FRAGMENT), (4, RenderStages::TILE), (8, RenderStages::OBJECT), (0x10, RenderStages::MESH)] {
        if raw & bit != 0 {
            s = s.union(flag);
        }
    }
    s
}

/// Writes into an object's guest pages (its mapping), as pvg_metal.m writes `to->mapped + where`.
/// (Into the GPU's copy of them too, where the object has one: the GPU reads its argument buffers there.)
/// Invalidates `o.synced` so the next `copy_in` cannot falsely skip a guest rewrite that restores
/// the pre-`write_guest` bytes (e.g. WindowServer reusing its 128 KB transform buffer after `info`).
fn write_guest(o: &mut Object, off: u64, bytes: &[u8]) {
    if let Some(m) = &o.mapping {
        if off as usize + bytes.len() <= m.len {
            m.write(off as usize, bytes);
            if let Some(b) = o.guest_copy.as_ref() {
                if let Some(p) = b.contents().filter(|p| p.as_ptr() != m.as_mut_ptr()) {
                    if off as usize + bytes.len() <= b.length() as usize {
                        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.as_ptr().add(off as usize), bytes.len()) };
                        b.note_cpu_write();
                    }
                }
            }
            o.synced = None;
            o.quiet = 0;
        }
    }
}

pub fn texture_of(m: &Made) -> Option<&Texture> {
    match m {
        Made::Texture(t) => Some(t),
        _ => None,
    }
}

pub fn buffer_of(m: &Made) -> Option<&Buffer> {
    match m {
        Made::Buffer(b) => Some(b),
        _ => None,
    }
}

impl InFlight {
    /// Its command buffer (the waiter thread waits for it).
    pub fn command_buffer(&self) -> CommandBuffer {
        self.cb.clone()
    }
}

impl PresentFlight {
    pub fn command_buffer(&self) -> CommandBuffer {
        self.cb.clone()
    }
}

/// An IEEE half's value (debug logs).
pub fn f16_to_f32(h: u16) -> f32 {
    let (sign, exp, frac) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
    let m = match exp {
        0 => frac / 1024.0 * 2f32.powi(-14),
        31 => if frac == 0.0 { f32::INFINITY } else { f32::NAN },
        e => (1.0 + frac / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -m } else { m }
}


//! HV_PVG_PASSDUMP=DIR (debugging): one frame, pass by pass. Creating DIR/trigger arms it: from the
//! next exec until the guest's next present (at most 400 passes), each render pass's color
//! attachments are copied right after the pass, in its own command buffer, and written to
//! DIR/pass-NNNN-cI.png once the exec completes; DIR/index.txt says, per pass, its attachments
//! (format, size, load and store), the pipelines it set and the draws it made; DIR/present.png is
//! the frame the guest then showed. A compute encoder is dumped as one too ("compute NNNN"): its
//! kernels, dispatches and every texture bound to it, after it ran. A texture with mipmaps is
//! dumped level by level (`-mL`), and the samplers bound are listed.

use crate::screen::{half_byte, write_png};
use metal2vulkan_runtime::{Buffer, CommandBuffer, Device, Origin, ResourceOptions, Size, Texture};
use std::io::Write;

struct Attachment {
    index: usize,
    texture: Texture,
    actions: String,
}

struct Pass {
    n: u32,
    compute: bool,
    /// Dispatch sizes, samplers bound: free notes for the index.
    notes: Vec<String>,
    exec: u64,
    attachments: Vec<Attachment>,
    pipelines: Vec<String>,
    draws: u32,
    /// The textures its draws sampled: (what it is, the texture).
    sampled: Vec<(String, Texture)>,
}

struct Pending {
    file: String,
    buffer: Buffer,
    width: u32,
    height: u32,
    format: String,
    bytes_per_pixel: u32,
}

pub struct PassDump {
    dir: String,
    next: u32,
    current: Option<Pass>,
    pending: Vec<Pending>,
    lines: Vec<String>,
    /// Frames still to dump (DIR/trigger's number, 1 if none).
    pub frames: u32,
}

impl PassDump {
    /// Armed: DIR/trigger exists (it is removed), or the exec is one of HV_PVG_PASSDUMP_AT's
    /// (comma-separated exec numbers: work done once or rarely, like a wallpaper's processing).
    pub fn check(exec: u64) -> Option<PassDump> {
        let dir = std::env::var("HV_PVG_PASSDUMP").ok()?;
        let at = std::env::var("HV_PVG_PASSDUMP_AT").unwrap_or_default();
        let frames = if at.split(',').any(|v| v.trim().parse::<u64>().ok() == Some(exec)) {
            let _ = std::fs::create_dir_all(&dir);
            1
        } else {
            let trigger = format!("{dir}/trigger");
            let frames = std::fs::read_to_string(&trigger).ok()?.trim().parse::<u32>().unwrap_or(1).clamp(1, 60);
            std::fs::remove_file(&trigger).ok()?;
            frames
        };
        eprintln!("hengevm: pvg-vk: dumping the passes of the next {frames} frame(s) to {dir}");
        Some(PassDump { dir, next: 0, current: None, pending: Vec::new(), lines: Vec::new(), frames })
    }

    /// HV_PVG_PASSDUMP_KERNEL=NAME: armed, once, in the middle of the compute encoder whose kernel
    /// `label` names first (its exec's passes from there on, until the next present).
    pub fn at_kernel(label: &str, exec: u64) -> Option<PassDump> {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let want = std::env::var("HV_PVG_PASSDUMP_KERNEL").ok()?;
        if want.is_empty() || !label.contains(want.as_str()) || DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let dir = std::env::var("HV_PVG_PASSDUMP").ok()?;
        let _ = std::fs::create_dir_all(&dir);
        eprintln!("hengevm: pvg-vk: dumping from {label} (exec {exec}) to {dir}");
        let mut d = PassDump { dir, next: 0, current: None, pending: Vec::new(), lines: Vec::new(), frames: 1 };
        d.begin_compute(exec);
        Some(d)
    }

    pub fn passes(&self) -> u32 {
        self.next
    }

    /// A pass began (its color attachments, with "load/store" each).
    pub fn begin(&mut self, exec: u64, attachments: Vec<(usize, Texture, String)>) {
        if self.next >= 400 {
            return;
        }
        let attachments = attachments.into_iter().map(|(index, texture, actions)| Attachment { index, texture, actions }).collect();
        self.current = Some(Pass { n: self.next, compute: false, notes: Vec::new(), exec, attachments, pipelines: Vec::new(), draws: 0, sampled: Vec::new() });
        self.next += 1;
    }

    /// A compute encoder began.
    pub fn begin_compute(&mut self, exec: u64) {
        self.begin(exec, Vec::new());
        if let Some(p) = self.current.as_mut() {
            p.compute = true;
        }
    }

    /// A note for the index line (a dispatch's size, a sampler bound).
    pub fn note(&mut self, s: String) {
        if let Some(p) = self.current.as_mut() {
            if p.notes.len() < 64 && !p.notes.contains(&s) {
                p.notes.push(s);
            }
        }
    }

    pub fn pipeline(&mut self, label: String) {
        if let Some(p) = self.current.as_mut() {
            if !p.pipelines.contains(&label) {
                p.pipelines.push(label);
            }
        }
    }

    /// A fragment texture was bound (`what`: its ref, slot and where it comes from).
    pub fn sampled(&mut self, what: String, texture: Texture) {
        if let Some(p) = self.current.as_mut() {
            if !p.sampled.iter().any(|(w, _)| *w == what) && p.sampled.len() < 24 {
                p.sampled.push((what, texture));
            }
        }
    }

    pub fn draw(&mut self) {
        if let Some(p) = self.current.as_mut() {
            p.draws += 1;
        }
    }

    /// The pass ended: a blit after it copies each attachment out.
    pub fn end(&mut self, cb: &CommandBuffer, device: &Device) {
        let Some(p) = self.current.take() else { return };
        let kind = if p.compute { "compute" } else { "pass" };
        let mut line = format!("{kind} {:04} exec {} draws {} pipelines {:?}", p.n, p.exec, p.draws, p.pipelines);
        for n in &p.notes {
            line += &format!("\n    {n}");
        }
        let Ok(mut blit) = cb.blit_command_encoder() else { return };
        let mut all: Vec<(String, String, &Texture)> =
            p.attachments.iter().map(|a| (format!("color {} ", a.index), format!("c{}", a.index), &a.texture)).collect();
        for (k, (what, t)) in p.sampled.iter().enumerate() {
            all.push((format!("texture {k} {what} "), format!("t{k}"), t));
        }
        for (i, (head, name, t)) in all.into_iter().enumerate() {
            let format = format!("{:?}", t.pixel_format());
            let actions = p.attachments.get(i).filter(|_| i < p.attachments.len()).map_or(String::new(), |a| a.actions.clone());
            let levels = t.mipmap_level_count().clamp(1, 16);
            line += &format!("\n    {head}{format} {:?} {}x{} levels {levels} {actions}", t.texture_type(), t.width(), t.height());
          for level in 0..levels {
            let (w, h) = ((t.width() as u32 >> level).max(1), (t.height() as u32 >> level).max(1));
            let name = if level == 0 { name.clone() } else { format!("{name}-m{level}") };
            let bpp = match format.as_str() {
                f if f.starts_with("BGRA8") || f.starts_with("RGBA8") => 4,
                "RGBA16Float" | "RGBA16Unorm" => 8,
                "R8Unorm" | "A8Unorm" => 1,
                "RG8Unorm" => 2,
                _ => {
                    line += " (not dumped)";
                    continue;
                }
            };
            let len = w as u64 * h as u64 * bpp as u64;
            if len == 0 || len > 160 << 20 {
                continue;
            }
            let Ok(buffer) = device.new_buffer(len, ResourceOptions::shared()) else { continue };
            if t.texture_type() != metal2vulkan::metal::TextureType::Type2D {
                line += " (not dumped)";
                continue;
            }
            let r = blit.copy_from_texture_to_buffer(t, 0, level, Origin::new(0, 0, 0), Size::new(w as u64, h as u64, 1), &buffer, 0,
                w as u64 * bpp as u64, len, metal2vulkan_runtime::BlitOption::None);
            if let Err(e) = r {
                line += &format!(" (copy: {e})");
                continue;
            }
            let file = format!("{}/{kind}-{:04}-{name}.png", self.dir, p.n);
            self.pending.push(Pending { file, buffer, width: w, height: h, format: format.clone(), bytes_per_pixel: bpp });
          }
        }
        let _ = blit.end_encoding();
        self.lines.push(line);
    }

    /// The exec completed: the copies to PNG files, and the index.
    pub fn written(&mut self) {
        for p in self.pending.drain(..) {
            let Some(src) = p.buffer.contents() else { continue };
            let n = (p.width * p.height) as usize;
            let bytes = unsafe { std::slice::from_raw_parts(src.as_ptr(), n * p.bytes_per_pixel as usize) };
            // The raw half floats too, where PNG bytes would hide NaNs, infinities and values past 1.
            if p.format == "RGBA16Float" && (p.file.contains("-c0") || p.file.contains("compute")) {
                let _ = std::fs::write(p.file.replace(".png", &format!("-{}x{}.rgba16f", p.width, p.height)), bytes);
            }
            let mut bgra = vec![0u8; n * 4];
            for i in 0..n {
                let o = &mut bgra[i * 4..i * 4 + 4];
                match p.bytes_per_pixel {
                    4 if p.format.starts_with("BGRA") => o.copy_from_slice(&bytes[i * 4..i * 4 + 4]),
                    4 => o.copy_from_slice(&[bytes[i * 4 + 2], bytes[i * 4 + 1], bytes[i * 4], bytes[i * 4 + 3]]),
                    2 => o.copy_from_slice(&[0, bytes[i * 2 + 1], bytes[i * 2], 255]),
                    8 if p.format == "RGBA16Unorm" => o.copy_from_slice(&[bytes[i * 8 + 5], bytes[i * 8 + 3], bytes[i * 8 + 1], bytes[i * 8 + 7]]),
                    8 => {
                        let c = |k: usize| u16::from_le_bytes([bytes[i * 8 + k * 2], bytes[i * 8 + k * 2 + 1]]);
                        o.copy_from_slice(&[half_byte(c(2)), half_byte(c(1)), half_byte(c(0)), half_byte(c(3))]);
                    }
                    _ => o.copy_from_slice(&[bytes[i], bytes[i], bytes[i], 255]),
                }
            }
            let _ = write_png(&p.file, p.width, p.height, &bgra);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}/index.txt", self.dir)) {
            for l in self.lines.drain(..) {
                let _ = writeln!(f, "{l}");
            }
        }
    }

    /// The guest presented: the frame it showed; true when the dump is over.
    pub fn presented(&mut self, width: u32, height: u32, bgra: &[u8]) -> bool {
        self.written();
        self.frames -= 1;
        let _ = write_png(&format!("{}/present-{:04}.png", self.dir, self.next), width, height, bgra);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}/index.txt", self.dir)) {
            let _ = writeln!(f, "present after pass {}", self.next);
        }
        let over = self.frames == 0 || self.next >= 400;
        if over {
            eprintln!("hengevm: pvg-vk: {} passes dumped to {}", self.next, self.dir);
        }
        over
    }
}

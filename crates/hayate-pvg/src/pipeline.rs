//! The pipeline descriptors macOS's paravirtual GPU driver serializes (object type 7, tags 0xe render,
//! 0x33 tile, 0xb compute). pvg_metal.m hands them to Metal's own deserializer
//! (`newRenderPipelineDescriptorWithSerializedData:`); here they are read directly. The format was
//! worked out from what macOS 15.6.1 sends (henge-android notes/phase2-gpu.md, "パイプラインの
//! シリアライズ形式") and checked against Apple's deserializer's answers on an iPhone.
//!
//! After `{u32 tag, u32 size, u32 ref, u32 payload length}` the payload is a tree:
//! a dictionary is `u8 count` and `count` packed `{u8 key, u8 type (4), u32 value}`, a value being a
//! scalar or an offset from the dictionary's start; an array is `u32 count` and `count` u32 offsets
//! from the array's start; a label is a NUL-terminated string. Keys at their default are left out.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Short(usize),
    EntryType { at: usize, ty: u8 },
    UnknownKey { node: &'static str, key: u8, value: u32 },
    Tag(u32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Short(at) => write!(f, "payload ends before byte {at}"),
            Error::EntryType { at, ty } => write!(f, "entry of type {ty} at byte {at}"),
            Error::UnknownKey { node, key, value } => write!(f, "{node} key {key} (value {value}) not known yet"),
            Error::Tag(t) => write!(f, "serialized object tag {t:#x} is not a pipeline"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColorAttachment {
    pub index: u32,
    /// `MTLPixelFormat`.
    pub pixel_format: u32,
    pub blending_enabled: bool,
    /// `MTLBlendFactor` / `MTLBlendOperation`; Metal's defaults where left out.
    pub source_rgb: u32,
    pub destination_rgb: u32,
    pub rgb_operation: u32,
    pub source_alpha: u32,
    pub destination_alpha: u32,
    pub alpha_operation: u32,
    /// `MTLColorWriteMask`, all four by default.
    pub write_mask: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VertexAttribute {
    pub index: u32,
    /// `MTLVertexFormat`.
    pub format: u32,
    pub offset: u32,
    pub buffer_index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VertexLayout {
    pub buffer_index: u32,
    pub stride: u32,
    /// `MTLVertexStepFunction` (key 1): per vertex by default; per patch control point (4) for a
    /// post-tessellation vertex function's control points.
    pub step_function: u32,
    /// Key 2: 1 by default.
    pub step_rate: u32,
}

impl Default for VertexLayout {
    fn default() -> Self {
        VertexLayout { buffer_index: 0, stride: 0, step_function: 1, step_rate: 1 }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderPipeline {
    pub label: Option<String>,
    /// Object refs of the task's function objects.
    pub vertex_function: Option<u32>,
    pub fragment_function: Option<u32>,
    pub attributes: Vec<VertexAttribute>,
    /// One per layout the descriptor lists; the driver repeats a buffer's layout per attribute.
    pub layouts: Vec<VertexLayout>,
    pub color_attachments: Vec<ColorAttachment>,
    /// Keys 9 and 10: `depthAttachmentPixelFormat` and `stencilAttachmentPixelFormat` (0 for none).
    pub depth_format: u32,
    pub stencil_format: u32,
    /// Key 4: `rasterSampleCount` (0 where unset: one sample). Maps draws its map with 4.
    pub raster_samples: u32,
    /// Root keys not known yet, with their values: the pipeline is made without them (logged).
    pub unknown: Vec<(u8, u32)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TilePipeline {
    pub label: Option<String>,
    pub tile_function: Option<u32>,
    pub color_attachments: Vec<ColorAttachment>,
    /// Key 6 (macOS 27): `maxTotalThreadsPerThreadgroup`, 0 for none.
    pub max_threads: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComputePipeline {
    pub compute_function: Option<u32>,
    /// Key 1: `threadGroupSizeIsMultipleOfThreadExecutionWidth`.
    pub threadgroup_multiple: bool,
    /// Keys not known yet, with their values: the pipeline is made without them (logged).
    pub unknown: Vec<(u8, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pipeline {
    Render(RenderPipeline),
    Tile(TilePipeline),
    Compute(ComputePipeline),
}

struct Tree<'a>(&'a [u8]);

impl Tree<'_> {
    fn u8(&self, at: usize) -> Result<u8, Error> {
        self.0.get(at).copied().ok_or(Error::Short(at + 1))
    }
    fn u32(&self, at: usize) -> Result<u32, Error> {
        let b = self.0.get(at..at + 4).ok_or(Error::Short(at + 4))?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// A dictionary at `at`: key to value, in the order written.
    fn dict(&self, at: usize) -> Result<BTreeMap<u8, u32>, Error> {
        let n = self.u8(at)? as usize;
        let mut out = BTreeMap::new();
        for i in 0..n {
            let e = at + 1 + 6 * i;
            let ty = self.u8(e + 1)?;
            if ty != 4 {
                return Err(Error::EntryType { at: e, ty });
            }
            out.insert(self.u8(e)?, self.u32(e + 2)?);
        }
        Ok(out)
    }
    /// An array at `at`: the absolute offsets of its elements.
    fn array(&self, at: usize) -> Result<Vec<usize>, Error> {
        let n = self.u32(at)? as usize;
        (0..n).map(|i| Ok(at + self.u32(at + 4 + 4 * i)? as usize)).collect()
    }
    fn string(&self, at: usize) -> Result<String, Error> {
        let rest = self.0.get(at..).ok_or(Error::Short(at))?;
        let end = rest.iter().position(|&b| b == 0).ok_or(Error::Short(self.0.len() + 1))?;
        Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
    }
}

fn unknown(node: &'static str, key: u8, value: u32) -> Error {
    Error::UnknownKey { node, key, value }
}

fn color_attachments(t: &Tree, at: usize) -> Result<Vec<ColorAttachment>, Error> {
    t.array(at)?
        .into_iter()
        .map(|e| {
            let mut a = ColorAttachment { source_rgb: 1, source_alpha: 1, write_mask: 0xf, ..Default::default() };
            for (k, v) in t.dict(e)? {
                match k {
                    0 => a.index = v,
                    1 => a.pixel_format = v,
                    2 => a.blending_enabled = v != 0,
                    3 => a.source_rgb = v,
                    4 => a.destination_rgb = v,
                    5 => a.rgb_operation = v,
                    6 => a.source_alpha = v,
                    7 => a.destination_alpha = v,
                    8 => a.alpha_operation = v,
                    9 => a.write_mask = v,
                    _ => return Err(unknown("color attachment", k, v)),
                }
            }
            Ok(a)
        })
        .collect()
}

/// Reads a serialized pipeline object (its whole data, header included).
pub fn decode(data: &[u8]) -> Result<Pipeline, Error> {
    let header = Tree(data);
    let tag = header.u32(0)?;
    let len = header.u32(12)? as usize;
    let payload = data.get(16..16 + len).ok_or(Error::Short(16 + len))?;
    let t = Tree(payload);
    let root = t.dict(0)?;
    match tag {
        0xe => {
            let mut p = RenderPipeline::default();
            for (&k, &v) in &root {
                match k {
                    0 => p.label = Some(t.string(v as usize)?),
                    1 => p.vertex_function = Some(v),
                    2 => p.fragment_function = Some(v),
                    3 => {
                        let vd_at = v as usize;
                        for (vk, vv) in t.dict(vd_at)? {
                            let list = t.array(vd_at + vv as usize)?;
                            match vk {
                                0 => {
                                    for e in list {
                                        let mut a = VertexAttribute::default();
                                        for (ak, av) in t.dict(e)? {
                                            match ak {
                                                0 => a.index = av,
                                                1 => a.format = av,
                                                2 => a.offset = av,
                                                3 => a.buffer_index = av,
                                                _ => return Err(unknown("vertex attribute", ak, av)),
                                            }
                                        }
                                        p.attributes.push(a);
                                    }
                                }
                                1 => {
                                    for e in list {
                                        let mut l = VertexLayout::default();
                                        for (lk, lv) in t.dict(e)? {
                                            match lk {
                                                0 => l.buffer_index = lv,
                                                1 => l.step_function = lv,
                                                2 => l.step_rate = lv,
                                                3 => l.stride = lv,
                                                _ => return Err(unknown("vertex layout", lk, lv)),
                                            }
                                        }
                                        p.layouts.push(l);
                                    }
                                }
                                _ => return Err(unknown("vertex descriptor", vk, vv)),
                            }
                        }
                    }
                    8 => p.color_attachments = color_attachments(&t, v as usize)?,
                    4 => p.raster_samples = v,
                    9 => p.depth_format = v,
                    10 => p.stencil_format = v,
                    _ => p.unknown.push((k, v)),
                }
            }
            Ok(Pipeline::Render(p))
        }
        0x33 => {
            let mut p = TilePipeline::default();
            for (&k, &v) in &root {
                match k {
                    0 => p.label = Some(t.string(v as usize)?),
                    1 => p.tile_function = Some(v),
                    3 => p.color_attachments = color_attachments(&t, v as usize)?,
                    6 => p.max_threads = v as u64,
                    _ => return Err(unknown("tile pipeline", k, v)),
                }
            }
            Ok(Pipeline::Tile(p))
        }
        0xb => {
            let mut p = ComputePipeline::default();
            for (&k, &v) in &root {
                match k {
                    0 => p.compute_function = Some(v),
                    1 => p.threadgroup_multiple = v != 0,
                    _ => p.unknown.push((k, v)),
                }
            }
            Ok(Pipeline::Compute(p))
        }
        other => Err(Error::Tag(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A render pipeline written by hand in the format: label, both functions, one attribute and
    /// layout, two attachments (blending on the first, no writes to the second).
    fn sample() -> Vec<u8> {
        fn entry(out: &mut Vec<u8>, k: u8, v: u32) {
            out.push(k);
            out.push(4);
            out.extend_from_slice(&v.to_le_bytes());
        }
        let mut p = Vec::new();
        // root at 0: 5 entries = 31 bytes; label at 31 ("x\0"), padding to 36
        let root_entries = [(0u8, 31u32), (1, 12), (2, 25), (3, 36), (8, 0)];
        p.push(5);
        for (k, v) in root_entries {
            entry(&mut p, k, v);
        }
        p.extend_from_slice(b"x\0");
        p.resize(36, 0);
        // vertex descriptor at 36: {0 -> +16, 1 -> +40}, 13 bytes, pad to 52
        p.push(2);
        entry(&mut p, 0, 16);
        entry(&mut p, 1, 40);
        p.resize(52, 0);
        // attributes array at 52: one element at +8 -> 60
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(&8u32.to_le_bytes());
        p.push(2); // attribute: format Float4, buffer 1
        entry(&mut p, 1, 31);
        entry(&mut p, 3, 1);
        p.resize(76, 0);
        // layouts array at 76: one element at +8 -> 84
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(&8u32.to_le_bytes());
        p.push(2);
        entry(&mut p, 0, 1);
        entry(&mut p, 3, 16);
        p.resize(100, 0);
        // attachments array at 100: two elements
        let atts_at = p.len() as u32;
        p.extend_from_slice(&2u32.to_le_bytes());
        p.extend_from_slice(&12u32.to_le_bytes());
        p.extend_from_slice(&37u32.to_le_bytes());
        p.push(4);
        entry(&mut p, 1, 80);
        entry(&mut p, 2, 1);
        entry(&mut p, 4, 5);
        entry(&mut p, 7, 5);
        p.push(3);
        entry(&mut p, 0, 1);
        entry(&mut p, 1, 115);
        entry(&mut p, 9, 0);
        // point root key 8 at the array
        p[1 + 6 * 4 + 2..1 + 6 * 4 + 6].copy_from_slice(&atts_at.to_le_bytes());
        let mut data = Vec::new();
        for w in [0xe, 16 + p.len() as u32, 7, p.len() as u32] {
            data.extend_from_slice(&w.to_le_bytes());
        }
        data.extend_from_slice(&p);
        data
    }

    #[test]
    fn render_pipeline() {
        let Pipeline::Render(p) = decode(&sample()).unwrap() else { panic!("not render") };
        assert_eq!(p.label.as_deref(), Some("x"));
        assert_eq!((p.vertex_function, p.fragment_function), (Some(12), Some(25)));
        assert_eq!(p.attributes, vec![VertexAttribute { index: 0, format: 31, offset: 0, buffer_index: 1 }]);
        assert_eq!(p.layouts, vec![VertexLayout { buffer_index: 1, stride: 16, ..VertexLayout::default() }]);
        assert_eq!(p.color_attachments.len(), 2);
        let a = &p.color_attachments[0];
        assert_eq!((a.pixel_format, a.blending_enabled, a.source_rgb, a.destination_rgb, a.write_mask), (80, true, 1, 5, 0xf));
        let b = &p.color_attachments[1];
        assert_eq!((b.index, b.pixel_format, b.blending_enabled, b.write_mask), (1, 115, false, 0));
    }

    #[test]
    fn unknown_key_is_named() {
        let mut d = sample();
        d[16 + 1] = 5; // root's first key 0 -> 5
        assert!(matches!(decode(&d), Err(Error::UnknownKey { node: "render pipeline", key: 5, .. })));
    }
}

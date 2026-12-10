//! Load and store decoder (ARM ARM C4.1.66).
//!
//! Covers every A64 load/store encoding class in ARMv8.6-A + LSE + PAC:
//! - Single register (GPR & SIMD/FP): unsigned immediate, unscaled immediate,
//!   pre-indexed, post-indexed, register offset, literal, unprivileged (`LDTR`/`STTR`)
//! - Register pair (GPR & SIMD/FP): `LDP`, `STP`, `LDPSW`, non-temporal `LDNP`/`STNP`
//! - Exclusive & ordered: `LDXR`/`LDAXR`/`STXR`/`STLXR` (`B`/`H`/`W`/`X`),
//!   `LDXP`/`LDAXP`/`STXP`/`STLXP`, `LDAR`/`STLR`/`LDLAR`/`STLLR` (`B`/`H`/`W`/`X`),
//!   `LDAPR` (`B`/`H`/`W`/`X`), `LDAPUR`/`STLUR` (and sub-word/signed forms)
//! - LSE atomics: `LDADD`, `LDCLR`, `LDEOR`, `LDSET`, `LDSMAX`, `LDSMIN`,
//!   `LDUMAX`, `LDUMIN`, `SWP`, `CAS`, `CASP` (with acquire/release variants)
//! - Pointer-authenticated loads: `LDRAA`, `LDRAB` (offset and pre-indexed)
//! - Advanced SIMD structure loads/stores: `LD1`..`LD4` / `ST1`..`ST4` (multiple
//!   structures, single structure, and replicate `LD1R`..`LD4R`, with post-index)
//! - Prefetch: `PRFM` (unsigned immediate, literal, register offset) and `PRFUM`

use crate::dec::{sign_extend, Insn};
use crate::types::MemExtend;

/// High-level memory operation category.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MemKind {
    /// Standard single-register load or store (GPR or SIMD/FP).
    Single,
    /// Register pair (`LDP`, `STP`, `LDPSW`, `LDNP`, `STNP`).
    Pair { non_temporal: bool },
    /// Load/store exclusive (`LDXR`/`STXR`/`LDAXR`/`STLXR` or pair `LDXP`/`STXP`/`LDAXP`/`STLXP`).
    Exclusive { pair: bool },
    /// Load-acquire / store-release / RCpc (`LDAR`, `STLR`, `LDLAR`, `STLLR`, `LDAPR`, `LDAPUR`, `STLUR`).
    Ordered { rcpc: bool },
    /// LSE atomic read-modify-write (`LDADD`..`LDUMIN`, `SWP`, `CAS`, `CASP`).
    Atomic(AtomicOp),
    /// Pointer-authenticated load (`LDRAA`, `LDRAB`).
    PacLoad { key_b: bool },
    /// Advanced SIMD structure load/store (`LD1`..`LD4`, `ST1`..`ST4`, `LD1R`..`LD4R`).
    SimdStruct(SimdStructInfo),
    /// Prefetch (`PRFM`, `PRFUM`).
    Prefetch { prfop: u8 },
}

/// Specific LSE atomic RMW operation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AtomicOp {
    Add,
    Clr,
    Eor,
    Set,
    Smax,
    Smin,
    Umax,
    Umin,
    Swp,
    Cas,
    Casp,
}

/// Metadata for Advanced SIMD structure loads/stores (`LD1`..`LD4` / `ST1`..`ST4`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SimdStructInfo {
    /// Elements per structure (`1..=4` for `LD1`..`LD4` / `ST1`..`ST4`).
    pub structure_elements: u8,
    /// Number of consecutive vector registers accessed (`1..=4`).
    pub reg_count: u8,
    /// Size of a single lane element in bytes (`1`, `2`, `4`, or `8`).
    pub elem_size: u8,
    /// True for 128-bit Q vectors, false for 64-bit D vectors.
    pub q: bool,
    /// Target lane index for single-structure forms; `None` for multiple or replicate.
    pub lane: Option<u8>,
    /// True for `LD1R`..`LD4R` (load and replicate across all lanes).
    pub replicate: bool,
}

/// Effective address calculation and writeback mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AddrMode {
    /// Base register `[Xn|SP]` with zero offset and no writeback.
    Base,
    /// Immediate signed byte offset `[Xn|SP, #offset]`, no writeback.
    ImmOffset(i32),
    /// Pre-indexed `[Xn|SP, #offset]!` (writes back `Xn + offset`).
    PreIndex(i32),
    /// Post-indexed `[Xn|SP], #offset` (writes back `Xn + offset`).
    PostIndex(i32),
    /// Post-indexed by register `[Xn|SP], Xm` (SIMD structures; writes back `Xn + Xm`).
    PostIndexReg(u8),
    /// Register offset `[Xn|SP, Rm{, extend {#shift}}]`.
    RegOffset {
        rm: u8,
        extend: MemExtend,
        shift: u8,
        scaled: bool,
    },
    /// PC-relative literal `PC + offset` (signed byte distance).
    Literal(i32),
}

/// Decoded AArch64 memory instruction.
///
/// Invariant: `access_size == elem_size * elem_count` (all `0` for prefetches).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MemOp {
    pub kind: MemKind,
    /// Primary target register (`0..=31`; for prefetch, equals `prfop`).
    pub rt: u8,
    /// Secondary target register (`LDP`/`STP`/`LDXP`/`STXP`/`CASP`).
    pub rt2: Option<u8>,
    /// Status register (`STXR`/`STLXR`/`STXP`/`STLXP`) or operand/compare register
    /// (`LDADD`..`LDUMIN`, `SWP`, `CAS`, `CASP`).
    pub rs: Option<u8>,
    /// Base register (`0..=31`, where `31 = SP`); `None` for PC-relative literals.
    pub rn: Option<u8>,
    /// Index register (`RegOffset` or `PostIndexReg`).
    pub rm: Option<u8>,
    /// Total bytes transferred by the instruction (`0` for prefetch).
    pub access_size: u8,
    /// Size in bytes of one element / register (`1`, `2`, `4`, `8`, or `16`; `0` for prefetch).
    pub elem_size: u8,
    /// Number of elements transferred (`1` for single, `2` for pair/CASP, `1..=64` for SIMD
    /// structures, `0` for prefetch).
    pub elem_count: u8,
    /// True if `rt` (and `rt2`) are SIMD/FP vector registers (`V0..=V31`).
    pub fp: bool,
    /// True if a GPR load/store operates on 64-bit `X` registers (e.g. `LDRSW` has `dst_64 = true`,
    /// `LDRSB Wt` has `dst_64 = false`, `LDRSB Xt` has `dst_64 = true`).
    pub dst_64: bool,
    /// True for sign-extending loads (`LDRSB`, `LDRSH`, `LDRSW`, `LDPSW`, `LDTRSB/H/W`, `LDAPURSB/H/W`).
    pub signed: bool,
    pub is_load: bool,
    pub is_store: bool,
    pub acquire: bool,
    pub release: bool,
    pub unprivileged: bool,
    pub prefetch: bool,
    pub writeback: bool,
    pub addr: AddrMode,
}

impl MemOp {
    const fn blank(kind: MemKind, rt: u8, rn: Option<u8>, addr: AddrMode) -> Self {
        Self {
            kind,
            rt,
            rt2: None,
            rs: None,
            rn,
            rm: None,
            access_size: 0,
            elem_size: 0,
            elem_count: 0,
            fp: false,
            dst_64: false,
            signed: false,
            is_load: false,
            is_store: false,
            acquire: false,
            release: false,
            unprivileged: false,
            prefetch: false,
            writeback: false,
            addr,
        }
    }
}

/// Top-level load/store decoder (`bits[28:25] == x1x0`).
///
/// ARM ARM C4.1.66: Loads and Stores.
pub(crate) fn decode_mem(word: u32) -> Insn {
    let bits29_28 = (word >> 28) & 0b11;
    let v = ((word >> 26) & 1) != 0;
    let bits24_23 = (word >> 23) & 0b11;

    match bits29_28 {
        // Exclusive / Ordered / CAS / CASP (V=0) or Advanced SIMD structures (V=1)
        0b00 => {
            if !v {
                decode_exclusive_or_ordered(word)
            } else {
                decode_simd_struct(word)
            }
        }
        // Literal loads (bit24=0) or LDAPUR/STLUR (bit24=1, V=0)
        0b01 => {
            if (bits24_23 & 0b10) == 0 {
                decode_literal(word, v)
            } else if !v {
                decode_ldapur_stlur(word)
            } else {
                Insn::Undefined
            }
        }
        // Register pair (LDNP/STNP, LDP/STP/LDPSW)
        0b10 => decode_pair(word, v),
        // Single register, unprivileged, LSE atomics, LDAPR, LDRAA/LDRAB, PRFM/PRFUM
        0b11 => decode_single_or_atomic(word, v),
        _ => unreachable!(),
    }
}

/// Decode Load/store exclusive, Load/store ordered, CAS, and CASP (`bits[29:24] == 001000`).
///
/// ARM ARM C4.1.66: Load/store exclusive.
fn decode_exclusive_or_ordered(word: u32) -> Insn {
    // bit[24] must be 0
    if ((word >> 24) & 1) != 0 {
        return Insn::Undefined;
    }
    let size = (word >> 30) & 0b11;
    let o2 = ((word >> 23) & 1) != 0;
    let l = ((word >> 22) & 1) != 0;
    let o1 = ((word >> 21) & 1) != 0;
    let rs = ((word >> 16) & 0x1F) as u8;
    let o0 = ((word >> 15) & 1) != 0;
    let rt2 = ((word >> 10) & 0x1F) as u8;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;

    match (o2, o1) {
        // Single exclusive: STXR/STLXR/LDXR/LDAXR (B/H/W/X)
        (false, false) => {
            let sz = 1u8 << size;
            let mut op = MemOp::blank(MemKind::Exclusive { pair: false }, rt, Some(rn), AddrMode::Base);
            op.access_size = sz;
            op.elem_size = sz;
            op.elem_count = 1;
            op.dst_64 = size == 0b11;
            if l {
                op.is_load = true;
                op.acquire = o0;
            } else {
                op.is_store = true;
                op.release = o0;
                op.rs = Some(rs);
            }
            Insn::Mem(op)
        }
        // Pair exclusive (size=10/11) or CASP (size=00/01)
        (false, true) => {
            if size < 0b10 {
                // CASP / CASPA / CASPL / CASPAL (ARMv8.1-LSE)
                if rt2 != 31 || (rs & 1) != 0 || (rt & 1) != 0 {
                    return Insn::Undefined;
                }
                let elem_sz = if size == 0b01 { 8 } else { 4 };
                let mut op = MemOp::blank(MemKind::Atomic(AtomicOp::Casp), rt, Some(rn), AddrMode::Base);
                op.rt2 = Some(rt + 1);
                op.rs = Some(rs);
                op.elem_size = elem_sz;
                op.elem_count = 2;
                op.access_size = elem_sz * 2;
                op.dst_64 = size == 0b01;
                op.is_load = true;
                op.is_store = true;
                op.acquire = l;
                op.release = o0;
                Insn::Mem(op)
            } else {
                // LDXP/LDAXP/STXP/STLXP
                let elem_sz = if size == 0b11 { 8 } else { 4 };
                let mut op = MemOp::blank(MemKind::Exclusive { pair: true }, rt, Some(rn), AddrMode::Base);
                op.rt2 = Some(rt2);
                op.elem_size = elem_sz;
                op.elem_count = 2;
                op.access_size = elem_sz * 2;
                op.dst_64 = size == 0b11;
                if l {
                    op.is_load = true;
                    op.acquire = o0;
                } else {
                    op.is_store = true;
                    op.release = o0;
                    op.rs = Some(rs);
                }
                Insn::Mem(op)
            }
        }
        // Ordered: STLR/LDAR (o0=1) and STLLR/LDLAR (o0=0, LOR)
        (true, false) => {
            let sz = 1u8 << size;
            let mut op = MemOp::blank(MemKind::Ordered { rcpc: false }, rt, Some(rn), AddrMode::Base);
            op.access_size = sz;
            op.elem_size = sz;
            op.elem_count = 1;
            op.dst_64 = size == 0b11;
            if l {
                op.is_load = true;
                op.acquire = true;
            } else {
                op.is_store = true;
                op.release = true;
            }
            Insn::Mem(op)
        }
        // CAS / CASA / CASL / CASAL (ARMv8.1-LSE)
        (true, true) => {
            if rt2 != 31 {
                return Insn::Undefined;
            }
            let sz = 1u8 << size;
            let mut op = MemOp::blank(MemKind::Atomic(AtomicOp::Cas), rt, Some(rn), AddrMode::Base);
            op.rs = Some(rs);
            op.access_size = sz;
            op.elem_size = sz;
            op.elem_count = 1;
            op.dst_64 = size == 0b11;
            op.is_load = true;
            op.is_store = true;
            op.acquire = l;
            op.release = o0;
            Insn::Mem(op)
        }
    }
}

/// Decode Advanced SIMD load/store multiple and single structures (`0 | Q | 00110 | ...`).
///
/// ARM ARM C4.1.66: Advanced SIMD load/store multiple/single structures.
fn decode_simd_struct(word: u32) -> Insn {
    if (word >> 31) != 0 {
        return Insn::Undefined;
    }
    let q = ((word >> 30) & 1) != 0;
    let is_single = ((word >> 24) & 1) != 0;
    let post_index = ((word >> 23) & 1) != 0;
    let is_load = ((word >> 22) & 1) != 0;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;

    if !is_single {
        // Multiple structures: bit[21] must be 0; when !post_index, Rm[20:16] must be 00000
        if ((word >> 21) & 1) != 0 {
            return Insn::Undefined;
        }
        let rm = ((word >> 16) & 0x1F) as u8;
        if !post_index && rm != 0 {
            return Insn::Undefined;
        }
        let opcode = (word >> 12) & 0xF;
        let size = (word >> 10) & 0b11;

        let (structure_elements, reg_count) = match opcode {
            0b0000 => (4u8, 4u8), // LD4/ST4
            0b0010 => (1, 4),     // LD1/ST1 (4 regs)
            0b0100 => (3, 3),     // LD3/ST3
            0b0110 => (1, 3),     // LD1/ST1 (3 regs)
            0b0111 => (1, 1),     // LD1/ST1 (1 reg)
            0b1000 => (2, 2),     // LD2/ST2
            0b1010 => (1, 2),     // LD1/ST1 (2 regs)
            _ => return Insn::Undefined,
        };
        // size == 11 (64-bit) with Q == 0 is only valid for LD1/ST1 (structure_elements == 1).
        if size == 0b11 && !q && structure_elements != 1 {
            return Insn::Undefined;
        }

        let elem_size = 1u8 << size;
        let vec_bytes = if q { 16u8 } else { 8u8 };
        let total_bytes = reg_count * vec_bytes;
        let elem_count = total_bytes / elem_size;

        let (addr, rm_opt, writeback) = if !post_index {
            (AddrMode::Base, None, false)
        } else if rm == 31 {
            (AddrMode::PostIndex(total_bytes as i32), None, true)
        } else {
            (AddrMode::PostIndexReg(rm), Some(rm), true)
        };

        let info = SimdStructInfo {
            structure_elements,
            reg_count,
            elem_size,
            q,
            lane: None,
            replicate: false,
        };
        let mut op = MemOp::blank(MemKind::SimdStruct(info), rt, Some(rn), addr);
        op.rm = rm_opt;
        op.access_size = total_bytes;
        op.elem_size = elem_size;
        op.elem_count = elem_count;
        op.fp = true;
        op.is_load = is_load;
        op.is_store = !is_load;
        op.writeback = writeback;
        Insn::Mem(op)
    } else {
        // Single structure / replicate: R = bit[21], Rm = bits[20:16]
        let r_bit = ((word >> 21) & 1) as u8;
        let rm = ((word >> 16) & 0x1F) as u8;
        if !post_index && rm != 0 {
            return Insn::Undefined;
        }
        let opc_hi = (word >> 14) & 0b11;
        let opc_lo = ((word >> 13) & 1) as u8;
        let s_bit = ((word >> 12) & 1) as u8;
        let size = ((word >> 10) & 0b11) as u8;
        let q_bit = u8::from(q);

        // Per ARM ARM C7.2: selem = ((opcode<0> : R) + 1) => 1(00), 2(01), 3(10), 4(11).
        let selem = ((opc_lo << 1) | r_bit) + 1;

        let (elem_size, lane, replicate) = match opc_hi {
            // 8-bit element
            0b00 => (1u8, Some((q_bit << 3) | (s_bit << 2) | size), false),
            // 16-bit element (size[0] must be 0)
            0b01 => {
                if (size & 1) != 0 {
                    return Insn::Undefined;
                }
                (2u8, Some((q_bit << 2) | (s_bit << 1) | (size >> 1)), false)
            }
            // 32-bit (size=00) or 64-bit (size=01, S=0)
            0b10 => match (size, s_bit) {
                (0b00, _) => (4u8, Some((q_bit << 1) | s_bit), false),
                (0b01, 0) => (8u8, Some(q_bit), false),
                _ => return Insn::Undefined,
            },
            // Replicate: LD1R..LD4R (load only, S must be 0)
            0b11 => {
                if !is_load || s_bit != 0 {
                    return Insn::Undefined;
                }
                (1u8 << size, None, true)
            }
            _ => unreachable!(),
        };

        let total_bytes = selem * elem_size;
        let (addr, rm_opt, writeback) = if !post_index {
            (AddrMode::Base, None, false)
        } else if rm == 31 {
            (AddrMode::PostIndex(total_bytes as i32), None, true)
        } else {
            (AddrMode::PostIndexReg(rm), Some(rm), true)
        };

        let info = SimdStructInfo {
            structure_elements: selem,
            reg_count: selem,
            elem_size,
            q,
            lane,
            replicate,
        };
        let mut op = MemOp::blank(MemKind::SimdStruct(info), rt, Some(rn), addr);
        op.rm = rm_opt;
        op.access_size = total_bytes;
        op.elem_size = elem_size;
        op.elem_count = selem;
        op.fp = true;
        op.is_load = is_load;
        op.is_store = !is_load;
        op.writeback = writeback;
        Insn::Mem(op)
    }
}

/// Decode Load register (literal) (`opc | 011 | V | 00 | imm19 | Rt`).
///
/// ARM ARM C4.1.66: Load register (literal).
fn decode_literal(word: u32, v: bool) -> Insn {
    let opc = (word >> 30) & 0b11;
    let imm19 = sign_extend((word >> 5) & 0x7FFFF, 19) << 2;
    let rt = (word & 0x1F) as u8;
    let addr = AddrMode::Literal(imm19 as i32);

    if !v {
        match opc {
            0b00 => {
                let mut op = MemOp::blank(MemKind::Single, rt, None, addr);
                op.access_size = 4;
                op.elem_size = 4;
                op.elem_count = 1;
                op.is_load = true;
                Insn::Mem(op)
            }
            0b01 => {
                let mut op = MemOp::blank(MemKind::Single, rt, None, addr);
                op.access_size = 8;
                op.elem_size = 8;
                op.elem_count = 1;
                op.dst_64 = true;
                op.is_load = true;
                Insn::Mem(op)
            }
            0b10 => {
                let mut op = MemOp::blank(MemKind::Single, rt, None, addr);
                op.access_size = 4;
                op.elem_size = 4;
                op.elem_count = 1;
                op.dst_64 = true;
                op.signed = true;
                op.is_load = true;
                Insn::Mem(op)
            }
            0b11 => {
                let mut op = MemOp::blank(MemKind::Prefetch { prfop: rt }, rt, None, addr);
                op.prefetch = true;
                Insn::Mem(op)
            }
            _ => unreachable!(),
        }
    } else {
        let sz = match opc {
            0b00 => 4u8,
            0b01 => 8,
            0b10 => 16,
            _ => return Insn::Undefined,
        };
        let mut op = MemOp::blank(MemKind::Single, rt, None, addr);
        op.access_size = sz;
        op.elem_size = sz;
        op.elem_count = 1;
        op.fp = true;
        op.is_load = true;
        Insn::Mem(op)
    }
}

/// Decode `LDAPUR` / `STLUR` (ARMv8.4-RCPC2, `size | 011001 | opc | 0 | imm9 | 00 | Rn | Rt`).
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate, RCpc).
fn decode_ldapur_stlur(word: u32) -> Insn {
    if ((word >> 21) & 1) != 0 || ((word >> 10) & 0b11) != 0 {
        return Insn::Undefined;
    }
    let size = (word >> 30) & 0b11;
    let opc = (word >> 22) & 0b11;
    let imm9 = sign_extend((word >> 12) & 0x1FF, 9) as i32;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;

    let (is_load, signed, dst_64) = match (size, opc) {
        (0b00 | 0b01, 0b00) => (false, false, false),
        (0b00 | 0b01, 0b01) => (true, false, false),
        (0b00 | 0b01, 0b10) => (true, true, true),
        (0b00 | 0b01, 0b11) => (true, true, false),
        (0b10, 0b00) => (false, false, false),
        (0b10, 0b01) => (true, false, false),
        (0b10, 0b10) => (true, true, true),
        (0b11, 0b00) => (false, false, true),
        (0b11, 0b01) => (true, false, true),
        _ => return Insn::Undefined,
    };

    let sz = 1u8 << size;
    let mut op = MemOp::blank(
        MemKind::Ordered { rcpc: true },
        rt,
        Some(rn),
        AddrMode::ImmOffset(imm9),
    );
    op.access_size = sz;
    op.elem_size = sz;
    op.elem_count = 1;
    op.dst_64 = dst_64;
    op.signed = signed;
    op.is_load = is_load;
    op.is_store = !is_load;
    op.acquire = is_load;
    op.release = !is_load;
    Insn::Mem(op)
}

/// Decode Load/store register pair (`LDP`, `STP`, `LDPSW`, `LDNP`, `STNP`).
///
/// ARM ARM C4.1.66: Load/store register pair / no-allocate pair.
fn decode_pair(word: u32, v: bool) -> Insn {
    let opc = (word >> 30) & 0b11;
    let mode = (word >> 23) & 0b11;
    let is_load = ((word >> 22) & 1) != 0;
    let imm7 = sign_extend((word >> 15) & 0x7F, 7) as i32;
    let rt2 = ((word >> 10) & 0x1F) as u8;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;

    let (elem_size, scale, signed, dst_64) = if !v {
        match opc {
            0b00 => (4u8, 2u32, false, false),
            0b01 => {
                // LDPSW only (no non-temporal form, no store form without MTE STGP)
                if !is_load || mode == 0b00 {
                    return Insn::Undefined;
                }
                (4, 2, true, true)
            }
            0b10 => (8, 3, false, true),
            _ => return Insn::Undefined,
        }
    } else {
        match opc {
            0b00 => (4u8, 2u32, false, false),
            0b01 => (8, 3, false, false),
            0b10 => (16, 4, false, false),
            _ => return Insn::Undefined,
        }
    };

    let offset = imm7 << scale;
    let (non_temporal, addr, writeback) = match mode {
        0b00 => (true, AddrMode::ImmOffset(offset), false),
        0b01 => (false, AddrMode::PostIndex(offset), true),
        0b10 => (false, AddrMode::ImmOffset(offset), false),
        0b11 => (false, AddrMode::PreIndex(offset), true),
        _ => unreachable!(),
    };

    let mut op = MemOp::blank(MemKind::Pair { non_temporal }, rt, Some(rn), addr);
    op.rt2 = Some(rt2);
    op.elem_size = elem_size;
    op.elem_count = 2;
    op.access_size = elem_size * 2;
    op.fp = v;
    op.dst_64 = dst_64;
    op.signed = signed;
    op.is_load = is_load;
    op.is_store = !is_load;
    op.writeback = writeback;
    Insn::Mem(op)
}

/// Decoded `(elem_size, scale_shift, is_load, signed, dst_64, is_prefetch)` for single-register forms.
fn decode_single_spec(
    size: u32,
    v: bool,
    opc: u32,
    allow_prefetch: bool,
) -> Option<(u8, u8, bool, bool, bool, bool)> {
    if !v {
        match (size, opc) {
            (0b00, 0b00) => Some((1, 0, false, false, false, false)),
            (0b00, 0b01) => Some((1, 0, true, false, false, false)),
            (0b00, 0b10) => Some((1, 0, true, true, true, false)),
            (0b00, 0b11) => Some((1, 0, true, true, false, false)),
            (0b01, 0b00) => Some((2, 1, false, false, false, false)),
            (0b01, 0b01) => Some((2, 1, true, false, false, false)),
            (0b01, 0b10) => Some((2, 1, true, true, true, false)),
            (0b01, 0b11) => Some((2, 1, true, true, false, false)),
            (0b10, 0b00) => Some((4, 2, false, false, false, false)),
            (0b10, 0b01) => Some((4, 2, true, false, false, false)),
            (0b10, 0b10) => Some((4, 2, true, true, true, false)),
            (0b11, 0b00) => Some((8, 3, false, false, true, false)),
            (0b11, 0b01) => Some((8, 3, true, false, true, false)),
            (0b11, 0b10) if allow_prefetch => Some((0, 3, false, false, false, true)),
            _ => None,
        }
    } else {
        match (size, opc) {
            (0b00, 0b00) => Some((1, 0, false, false, false, false)),
            (0b00, 0b01) => Some((1, 0, true, false, false, false)),
            (0b00, 0b10) => Some((16, 4, false, false, false, false)),
            (0b00, 0b11) => Some((16, 4, true, false, false, false)),
            (0b01, 0b00) => Some((2, 1, false, false, false, false)),
            (0b01, 0b01) => Some((2, 1, true, false, false, false)),
            (0b10, 0b00) => Some((4, 2, false, false, false, false)),
            (0b10, 0b01) => Some((4, 2, true, false, false, false)),
            (0b11, 0b00) => Some((8, 3, false, false, false, false)),
            (0b11, 0b01) => Some((8, 3, true, false, false, false)),
            _ => None,
        }
    }
}

fn build_single(
    word: u32,
    v: bool,
    allow_prefetch: bool,
    unprivileged: bool,
    addr: AddrMode,
    rm: Option<u8>,
    writeback: bool,
) -> Insn {
    let size = (word >> 30) & 0b11;
    let opc = (word >> 22) & 0b11;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;

    let Some((elem_size, _, is_load, signed, dst_64, is_prefetch)) =
        decode_single_spec(size, v, opc, allow_prefetch)
    else {
        return Insn::Undefined;
    };

    if is_prefetch {
        let mut op = MemOp::blank(MemKind::Prefetch { prfop: rt }, rt, Some(rn), addr);
        op.rm = rm;
        op.prefetch = true;
        return Insn::Mem(op);
    }

    let mut op = MemOp::blank(MemKind::Single, rt, Some(rn), addr);
    op.rm = rm;
    op.access_size = elem_size;
    op.elem_size = elem_size;
    op.elem_count = 1;
    op.fp = v;
    op.dst_64 = dst_64;
    op.signed = signed;
    op.is_load = is_load;
    op.is_store = !is_load;
    op.unprivileged = unprivileged;
    op.writeback = writeback;
    Insn::Mem(op)
}

/// Decode single-register load/store, unprivileged, register-offset, LSE atomics,
/// `LDAPR`, `LDRAA`/`LDRAB`, and `PRFM`/`PRFUM` (`bits[29:28] == 11`).
///
/// ARM ARM C4.1.66: Load/store register & Atomic memory operations.
fn decode_single_or_atomic(word: u32, v: bool) -> Insn {
    let size = (word >> 30) & 0b11;
    let is_uimm = ((word >> 24) & 1) != 0;

    if is_uimm {
        // Unsigned scaled immediate (imm12)
        let opc = (word >> 22) & 0b11;
        let Some((_, scale, _, _, _, _)) = decode_single_spec(size, v, opc, true) else {
            return Insn::Undefined;
        };
        let imm12 = ((word >> 10) & 0xFFF) as i32;
        let offset = imm12 << scale;
        return build_single(word, v, true, false, AddrMode::ImmOffset(offset), None, false);
    }

    let bit21 = ((word >> 21) & 1) != 0;
    let op4 = (word >> 10) & 0b11;

    if !bit21 {
        let imm9 = sign_extend((word >> 12) & 0x1FF, 9) as i32;
        match op4 {
            // Unscaled immediate (LDUR / STUR / PRFUM)
            0b00 => build_single(word, v, true, false, AddrMode::ImmOffset(imm9), None, false),
            // Post-indexed immediate
            0b01 => build_single(word, v, false, false, AddrMode::PostIndex(imm9), None, true),
            // Unprivileged (LDTR / STTR family; V=0 only)
            0b10 => {
                if v {
                    return Insn::Undefined;
                }
                build_single(word, false, false, true, AddrMode::ImmOffset(imm9), None, false)
            }
            // Pre-indexed immediate
            0b11 => build_single(word, v, false, false, AddrMode::PreIndex(imm9), None, true),
            _ => unreachable!(),
        }
    } else {
        match op4 {
            // Atomic memory operations (LSE) and LDAPR (V=0 only)
            0b00 => {
                if v {
                    return Insn::Undefined;
                }
                decode_atomic_or_ldapr(word)
            }
            // Register offset (LDR / STR / PRFM)
            0b10 => {
                let rm = ((word >> 16) & 0x1F) as u8;
                let option = ((word >> 13) & 0b111) as u8;
                let scaled = ((word >> 12) & 1) != 0;
                let Some(extend) = MemExtend::from_bits(option) else {
                    return Insn::Undefined;
                };
                let opc = (word >> 22) & 0b11;
                let Some((_, scale, _, _, _, _)) = decode_single_spec(size, v, opc, true) else {
                    return Insn::Undefined;
                };
                let shift = if scaled { scale } else { 0 };
                let addr = AddrMode::RegOffset {
                    rm,
                    extend,
                    shift,
                    scaled,
                };
                build_single(word, v, true, false, addr, Some(rm), false)
            }
            // Load register (PAC): LDRAA / LDRAB (size=11, V=0, op4=01 or 11)
            0b01 | 0b11 => {
                if v || size != 0b11 {
                    return Insn::Undefined;
                }
                let key_b = ((word >> 23) & 1) != 0;
                let s = (word >> 22) & 1;
                let imm9 = (word >> 12) & 0x1FF;
                let writeback = ((word >> 11) & 1) != 0;
                let rn = ((word >> 5) & 0x1F) as u8;
                let rt = (word & 0x1F) as u8;
                let offset = (sign_extend((s << 9) | imm9, 10) << 3) as i32;
                let addr = if writeback {
                    AddrMode::PreIndex(offset)
                } else {
                    AddrMode::ImmOffset(offset)
                };
                let mut op = MemOp::blank(MemKind::PacLoad { key_b }, rt, Some(rn), addr);
                op.access_size = 8;
                op.elem_size = 8;
                op.elem_count = 1;
                op.dst_64 = true;
                op.is_load = true;
                op.writeback = writeback;
                Insn::Mem(op)
            }
            _ => unreachable!(),
        }
    }
}

/// Decode LSE atomics (`LDADD`..`LDUMIN`, `SWP`) and `LDAPR` (`size | 111000 | A | R | 1 | Rs | o3 | opc | 00 | Rn | Rt`).
///
/// ARM ARM C4.1.66: Atomic memory operations.
fn decode_atomic_or_ldapr(word: u32) -> Insn {
    let size = (word >> 30) & 0b11;
    let a = ((word >> 23) & 1) != 0;
    let r = ((word >> 22) & 1) != 0;
    let rs = ((word >> 16) & 0x1F) as u8;
    let o3 = ((word >> 15) & 1) != 0;
    let opc = (word >> 12) & 0b111;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;
    let sz = 1u8 << size;

    if o3 && opc == 0b100 {
        // LDAPR / LDAPRH / LDAPRB: A=1, R=0, Rs=11111
        if !a || r || rs != 31 {
            return Insn::Undefined;
        }
        let mut op = MemOp::blank(MemKind::Ordered { rcpc: true }, rt, Some(rn), AddrMode::Base);
        op.access_size = sz;
        op.elem_size = sz;
        op.elem_count = 1;
        op.dst_64 = size == 0b11;
        op.is_load = true;
        op.acquire = true;
        return Insn::Mem(op);
    }

    let atomic_op = if !o3 {
        match opc {
            0b000 => AtomicOp::Add,
            0b001 => AtomicOp::Clr,
            0b010 => AtomicOp::Eor,
            0b011 => AtomicOp::Set,
            0b100 => AtomicOp::Smax,
            0b101 => AtomicOp::Smin,
            0b110 => AtomicOp::Umax,
            0b111 => AtomicOp::Umin,
            _ => unreachable!(),
        }
    } else if opc == 0b000 {
        AtomicOp::Swp
    } else {
        return Insn::Undefined;
    };

    let mut op = MemOp::blank(MemKind::Atomic(atomic_op), rt, Some(rn), AddrMode::Base);
    op.rs = Some(rs);
    op.access_size = sz;
    op.elem_size = sz;
    op.elem_count = 1;
    op.dst_64 = size == 0b11;
    op.is_load = true;
    op.is_store = true;
    op.acquire = a;
    op.release = r;
    Insn::Mem(op)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dec::decode;

    #[test]
    fn decode_special_mem_classes() {
        // LDTR X0, [X1, #8] = 0xF8408820
        match decode(0xF840_8820) {
            Insn::Mem(m) => {
                assert!(m.unprivileged);
                assert!(m.is_load && !m.is_store);
                assert_eq!(m.access_size, 8);
                assert_eq!(m.addr, AddrMode::ImmOffset(8));
            }
            other => panic!("unexpected {other:?}"),
        }
        // LDADDAL X1, X2, [X3] = 0xF8E10062
        match decode(0xF8E1_0062) {
            Insn::Mem(m) => {
                assert_eq!(m.kind, MemKind::Atomic(AtomicOp::Add));
                assert!(m.is_load && m.is_store && m.acquire && m.release);
                assert_eq!(m.rs, Some(1));
                assert_eq!(m.rt, 2);
                assert_eq!(m.rn, Some(3));
            }
            other => panic!("unexpected {other:?}"),
        }
        // LDAPR X0, [X1] = 0xF8BFC020
        match decode(0xF8BF_C020) {
            Insn::Mem(m) => {
                assert_eq!(m.kind, MemKind::Ordered { rcpc: true });
                assert!(m.is_load && !m.is_store && m.acquire && !m.release);
                assert_eq!(m.access_size, 8);
            }
            other => panic!("unexpected {other:?}"),
        }
        // PRFM PLDL1KEEP, [X0, #8] = 0xF9800400
        match decode(0xF980_0400) {
            Insn::Mem(m) => {
                assert!(m.prefetch);
                assert_eq!(m.kind, MemKind::Prefetch { prfop: 0 });
                assert_eq!(m.addr, AddrMode::ImmOffset(8));
            }
            other => panic!("unexpected {other:?}"),
        }
        // Unallocated: CASP with odd Rs
        assert_eq!(decode(0x4821_7C20), Insn::Undefined);
        // Unallocated: SIMD unprivileged (V=1, op4=10, bit21=0)
        assert_eq!(decode(0xFC40_0820), Insn::Undefined);
        // Unallocated: SIMD LD2 with size=11, Q=0
        assert_eq!(decode(0x0C40_8C00), Insn::Undefined);
    }
}

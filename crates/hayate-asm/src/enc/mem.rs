//! Load and store encoders (GPR, SIMD/FP, pair, literal, exclusive, acquire/release).
//!
//! ARM ARM encoding classes covered (C4.1.66 Loads and Stores):
//! - Load/store register (unsigned immediate): `LDR`/`STR` (`B`/`H`/`W`/`X`/`S`/`D`/`Q`),
//!   `LDRB`/`STRB`, `LDRH`/`STRH`, `LDRSB`, `LDRSH`, `LDRSW`
//! - Load/store register (unscaled immediate): `LDUR`/`STUR` and sub-word/signed forms
//! - Load/store register (immediate pre-indexed and post-indexed)
//! - Load/store register (register offset): `UXTW`/`LSL`/`SXTW`/`SXTX` with optional scale
//! - Load/store register pair (offset, pre-indexed, post-indexed, non-temporal):
//!   `LDP`/`STP` (`W`/`X`/`S`/`D`/`Q`), `LDPSW`, `LDNP`/`STNP`
//! - Load register (literal): `LDR` (`W`/`X`/`S`/`D`/`Q`), `LDRSW`
//! - Load/store exclusive & ordered: `LDXR`/`LDAXR`/`STXR`/`STLXR` (and `B`/`H`),
//!   `LDAR`/`STLR` (and `B`/`H`)

use crate::error::EncodeError;
use crate::reg::Reg;
use crate::types::MemExtend;

/// Internal descriptor for single-register load/store encodings.
#[derive(Copy, Clone)]
struct SingleSpec {
    size: u32,
    v: u32,
    opc: u32,
    scale: u8,
    rt: u32,
}

fn spec_ldr_str(rt: Reg, is_load: bool) -> Result<SingleSpec, EncodeError> {
    let opc_bit = u32::from(is_load);
    match rt {
        Reg::W(n) if n <= 30 => Ok(SingleSpec { size: 0b10, v: 0, opc: opc_bit, scale: 2, rt: n as u32 }),
        Reg::Wzr => Ok(SingleSpec { size: 0b10, v: 0, opc: opc_bit, scale: 2, rt: 31 }),
        Reg::X(n) if n <= 30 => Ok(SingleSpec { size: 0b11, v: 0, opc: opc_bit, scale: 3, rt: n as u32 }),
        Reg::Xzr => Ok(SingleSpec { size: 0b11, v: 0, opc: opc_bit, scale: 3, rt: 31 }),
        Reg::B(n) if n <= 31 => Ok(SingleSpec { size: 0b00, v: 1, opc: opc_bit, scale: 0, rt: n as u32 }),
        Reg::H(n) if n <= 31 => Ok(SingleSpec { size: 0b01, v: 1, opc: opc_bit, scale: 1, rt: n as u32 }),
        Reg::S(n) if n <= 31 => Ok(SingleSpec { size: 0b10, v: 1, opc: opc_bit, scale: 2, rt: n as u32 }),
        Reg::D(n) if n <= 31 => Ok(SingleSpec { size: 0b11, v: 1, opc: opc_bit, scale: 3, rt: n as u32 }),
        Reg::Q(n) if n <= 31 => Ok(SingleSpec { size: 0b00, v: 1, opc: 0b10 | opc_bit, scale: 4, rt: n as u32 }),
        Reg::W(_) | Reg::X(_) | Reg::B(_) | Reg::H(_) | Reg::S(_) | Reg::D(_) | Reg::Q(_) => {
            Err(EncodeError::InvalidRegister)
        }
        Reg::Sp | Reg::Wsp => Err(EncodeError::RegisterClass),
    }
}

fn spec_subword(rt: Reg, size: u32, scale: u8, is_load: bool) -> Result<SingleSpec, EncodeError> {
    let rt_code = rt.encode_w_zr()?;
    Ok(SingleSpec {
        size,
        v: 0,
        opc: u32::from(is_load),
        scale,
        rt: rt_code,
    })
}

fn spec_signed_subword(rt: Reg, size: u32, scale: u8) -> Result<SingleSpec, EncodeError> {
    let (is_64, rt_code) = rt.encode_gp_zr()?;
    let opc = if is_64 { 0b10 } else { 0b11 };
    Ok(SingleSpec {
        size,
        v: 0,
        opc,
        scale,
        rt: rt_code,
    })
}

fn spec_ldrsw(rt: Reg) -> Result<SingleSpec, EncodeError> {
    let rt_code = rt.encode_x_zr()?;
    Ok(SingleSpec {
        size: 0b10,
        v: 0,
        opc: 0b10,
        scale: 2,
        rt: rt_code,
    })
}

fn encode_uimm(spec: SingleSpec, rn: Reg, offset: u32) -> Result<u32, EncodeError> {
    let rn_code = rn.encode_x_sp()?;
    let align_mask = (1u32 << spec.scale) - 1;
    if (offset & align_mask) != 0 {
        return Err(EncodeError::MisalignedImmediate);
    }
    let imm12 = offset >> spec.scale;
    if imm12 > 0xFFF {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    Ok((spec.size << 30)
        | (0b111 << 27)
        | (spec.v << 26)
        | (0b01 << 24)
        | (spec.opc << 22)
        | (imm12 << 10)
        | (rn_code << 5)
        | spec.rt)
}

fn encode_imm9(spec: SingleSpec, rn: Reg, offset: i16, mode_bits: u32) -> Result<u32, EncodeError> {
    let rn_code = rn.encode_x_sp()?;
    if !(-256..=255).contains(&offset) {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let imm9 = (offset as u32) & 0x1FF;
    Ok((spec.size << 30)
        | (0b111 << 27)
        | (spec.v << 26)
        | (spec.opc << 22)
        | (imm9 << 12)
        | (mode_bits << 10)
        | (rn_code << 5)
        | spec.rt)
}

fn encode_reg_offset(
    spec: SingleSpec,
    rn: Reg,
    rm: Reg,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    let rn_code = rn.encode_x_sp()?;
    let rm_code = rm.encode_gp_zr_width(extend.is_64())?;
    let s = u32::from(scaled);
    Ok((spec.size << 30)
        | (0b111 << 27)
        | (spec.v << 26)
        | (spec.opc << 22)
        | (1 << 21)
        | (rm_code << 16)
        | (extend.bits() << 13)
        | (s << 12)
        | (0b10 << 10)
        | (rn_code << 5)
        | spec.rt)
}

// ============================================================================
// Single-register LDR / STR (W, X, B, H, S, D, Q)
// ============================================================================

/// `LDR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>{, #<pimm>}]` (unsigned scaled immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn ldr_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_ldr_str(rt.into(), true)?, rn.into(), offset)
}

/// `STR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>{, #<pimm>}]` (unsigned scaled immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn str_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_ldr_str(rt.into(), false)?, rn.into(), offset)
}

/// `LDUR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>{, #<simm9>}]` (unscaled signed 9-bit immediate).
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn ldur(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldr_str(rt.into(), true)?, rn.into(), offset, 0b00)
}

/// `STUR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>{, #<simm9>}]` (unscaled signed 9-bit immediate).
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn stur(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldr_str(rt.into(), false)?, rn.into(), offset, 0b00)
}

/// `LDR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn ldr_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldr_str(rt.into(), true)?, rn.into(), offset, 0b11)
}

/// `STR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn str_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldr_str(rt.into(), false)?, rn.into(), offset, 0b11)
}

/// `LDR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn ldr_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldr_str(rt.into(), true)?, rn.into(), offset, 0b01)
}

/// `STR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn str_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldr_str(rt.into(), false)?, rn.into(), offset, 0b01)
}

/// `LDR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>, <Rm>{, <extend> {#<amount>}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn ldr_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_ldr_str(rt.into(), true)?, rn.into(), rm.into(), extend, scaled)
}

/// `STR <Wt|Xt|Bt|Ht|St|Dt|Qt>, [<Xn|SP>, <Rm>{, <extend> {#<amount>}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn str_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_ldr_str(rt.into(), false)?, rn.into(), rm.into(), extend, scaled)
}

// ============================================================================
// Sub-word and signed GPR loads/stores: LDRB/STRB, LDRH/STRH, LDRSB/LDRSH/LDRSW
// ============================================================================

/// `LDRB <Wt>, [<Xn|SP>{, #<pimm>}]` (unsigned immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn ldrb_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_subword(rt.into(), 0b00, 0, true)?, rn.into(), offset)
}

/// `LDURB <Wt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn ldurb(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b00, 0, true)?, rn.into(), offset, 0b00)
}

/// `LDRB <Wt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn ldrb_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b00, 0, true)?, rn.into(), offset, 0b11)
}

/// `LDRB <Wt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn ldrb_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b00, 0, true)?, rn.into(), offset, 0b01)
}

/// `LDRB <Wt>, [<Xn|SP>, <Rm>{, <extend> {#0}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn ldrb_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_subword(rt.into(), 0b00, 0, true)?, rn.into(), rm.into(), extend, scaled)
}

/// `STRB <Wt>, [<Xn|SP>{, #<pimm>}]` (unsigned immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn strb_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_subword(rt.into(), 0b00, 0, false)?, rn.into(), offset)
}

/// `STURB <Wt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn sturb(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b00, 0, false)?, rn.into(), offset, 0b00)
}

/// `STRB <Wt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn strb_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b00, 0, false)?, rn.into(), offset, 0b11)
}

/// `STRB <Wt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn strb_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b00, 0, false)?, rn.into(), offset, 0b01)
}

/// `STRB <Wt>, [<Xn|SP>, <Rm>{, <extend> {#0}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn strb_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_subword(rt.into(), 0b00, 0, false)?, rn.into(), rm.into(), extend, scaled)
}

/// `LDRH <Wt>, [<Xn|SP>{, #<pimm>}]` (unsigned scaled immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn ldrh_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_subword(rt.into(), 0b01, 1, true)?, rn.into(), offset)
}

/// `LDURH <Wt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn ldurh(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b01, 1, true)?, rn.into(), offset, 0b00)
}

/// `LDRH <Wt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn ldrh_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b01, 1, true)?, rn.into(), offset, 0b11)
}

/// `LDRH <Wt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn ldrh_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b01, 1, true)?, rn.into(), offset, 0b01)
}

/// `LDRH <Wt>, [<Xn|SP>, <Rm>{, <extend> {#1}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn ldrh_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_subword(rt.into(), 0b01, 1, true)?, rn.into(), rm.into(), extend, scaled)
}

/// `STRH <Wt>, [<Xn|SP>{, #<pimm>}]` (unsigned scaled immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn strh_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_subword(rt.into(), 0b01, 1, false)?, rn.into(), offset)
}

/// `STURH <Wt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn sturh(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b01, 1, false)?, rn.into(), offset, 0b00)
}

/// `STRH <Wt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn strh_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b01, 1, false)?, rn.into(), offset, 0b11)
}

/// `STRH <Wt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn strh_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_subword(rt.into(), 0b01, 1, false)?, rn.into(), offset, 0b01)
}

/// `STRH <Wt>, [<Xn|SP>, <Rm>{, <extend> {#1}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn strh_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_subword(rt.into(), 0b01, 1, false)?, rn.into(), rm.into(), extend, scaled)
}

/// `LDRSB <Xt|Wt>, [<Xn|SP>{, #<pimm>}]` (unsigned immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn ldrsb_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_signed_subword(rt.into(), 0b00, 0)?, rn.into(), offset)
}

/// `LDURSB <Xt|Wt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn ldursb(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_signed_subword(rt.into(), 0b00, 0)?, rn.into(), offset, 0b00)
}

/// `LDRSB <Xt|Wt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn ldrsb_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_signed_subword(rt.into(), 0b00, 0)?, rn.into(), offset, 0b11)
}

/// `LDRSB <Xt|Wt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn ldrsb_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_signed_subword(rt.into(), 0b00, 0)?, rn.into(), offset, 0b01)
}

/// `LDRSB <Xt|Wt>, [<Xn|SP>, <Rm>{, <extend> {#0}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn ldrsb_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_signed_subword(rt.into(), 0b00, 0)?, rn.into(), rm.into(), extend, scaled)
}

/// `LDRSH <Xt|Wt>, [<Xn|SP>{, #<pimm>}]` (unsigned scaled immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn ldrsh_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_signed_subword(rt.into(), 0b01, 1)?, rn.into(), offset)
}

/// `LDURSH <Xt|Wt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn ldursh(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_signed_subword(rt.into(), 0b01, 1)?, rn.into(), offset, 0b00)
}

/// `LDRSH <Xt|Wt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn ldrsh_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_signed_subword(rt.into(), 0b01, 1)?, rn.into(), offset, 0b11)
}

/// `LDRSH <Xt|Wt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn ldrsh_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_signed_subword(rt.into(), 0b01, 1)?, rn.into(), offset, 0b01)
}

/// `LDRSH <Xt|Wt>, [<Xn|SP>, <Rm>{, <extend> {#1}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn ldrsh_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_signed_subword(rt.into(), 0b01, 1)?, rn.into(), rm.into(), extend, scaled)
}

/// `LDRSW <Xt>, [<Xn|SP>{, #<pimm>}]` (unsigned scaled immediate).
///
/// ARM ARM C4.1.66: Load/store register (unsigned immediate).
pub fn ldrsw_uimm(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: u32) -> Result<u32, EncodeError> {
    encode_uimm(spec_ldrsw(rt.into())?, rn.into(), offset)
}

/// `LDURSW <Xt>, [<Xn|SP>{, #<simm9>}]`.
///
/// ARM ARM C4.1.66: Load/store register (unscaled immediate).
pub fn ldursw(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldrsw(rt.into())?, rn.into(), offset, 0b00)
}

/// `LDRSW <Xt>, [<Xn|SP>, #<simm9>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate pre-indexed).
pub fn ldrsw_pre(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldrsw(rt.into())?, rn.into(), offset, 0b11)
}

/// `LDRSW <Xt>, [<Xn|SP>], #<simm9>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register (immediate post-indexed).
pub fn ldrsw_post(rt: impl Into<Reg>, rn: impl Into<Reg>, offset: i16) -> Result<u32, EncodeError> {
    encode_imm9(spec_ldrsw(rt.into())?, rn.into(), offset, 0b01)
}

/// `LDRSW <Xt>, [<Xn|SP>, <Rm>{, <extend> {#2}}]` (register offset).
///
/// ARM ARM C4.1.66: Load/store register (register offset).
pub fn ldrsw_reg(
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: MemExtend,
    scaled: bool,
) -> Result<u32, EncodeError> {
    encode_reg_offset(spec_ldrsw(rt.into())?, rn.into(), rm.into(), extend, scaled)
}

// ============================================================================
// Load/store register pair: LDP / STP / LDPSW / LDNP / STNP (ARM ARM C4.1.66)
// ============================================================================

fn encode_pair(
    rt: Reg,
    rt2: Reg,
    rn: Reg,
    offset: i16,
    mode: u32,
    is_load: bool,
    signed_word: bool,
) -> Result<u32, EncodeError> {
    let rn_code = rn.encode_x_sp()?;
    let (opc, v, scale, rt_code, rt2_code) = if signed_word {
        if !is_load || mode == 0b00 {
            return Err(EncodeError::RegisterClass);
        }
        (0b01u32, 0u32, 2u8, rt.encode_x_zr()?, rt2.encode_x_zr()?)
    } else {
        match (rt, rt2) {
            (Reg::W(_) | Reg::Wzr, Reg::W(_) | Reg::Wzr) => {
                (0b00, 0, 2, rt.encode_w_zr()?, rt2.encode_w_zr()?)
            }
            (Reg::X(_) | Reg::Xzr, Reg::X(_) | Reg::Xzr) => {
                (0b10, 0, 3, rt.encode_x_zr()?, rt2.encode_x_zr()?)
            }
            (Reg::S(a), Reg::S(b)) => {
                if a > 31 || b > 31 {
                    return Err(EncodeError::InvalidRegister);
                }
                (0b00, 1, 2, a as u32, b as u32)
            }
            (Reg::D(a), Reg::D(b)) => {
                if a > 31 || b > 31 {
                    return Err(EncodeError::InvalidRegister);
                }
                (0b01, 1, 3, a as u32, b as u32)
            }
            (Reg::Q(a), Reg::Q(b)) => {
                if a > 31 || b > 31 {
                    return Err(EncodeError::InvalidRegister);
                }
                (0b10, 1, 4, a as u32, b as u32)
            }
            (Reg::W(n), _) | (_, Reg::W(n)) | (Reg::X(n), _) | (_, Reg::X(n)) if n > 30 => {
                return Err(EncodeError::InvalidRegister);
            }
            _ => return Err(EncodeError::RegisterClass),
        }
    };

    let align_mask = (1i16 << scale) - 1;
    if (offset & align_mask) != 0 {
        return Err(EncodeError::MisalignedImmediate);
    }
    let scaled = offset >> scale;
    if !(-64..=63).contains(&scaled) {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let imm7 = (scaled as u32) & 0x7F;
    let l = u32::from(is_load);
    Ok((opc << 30)
        | (0b101 << 27)
        | (v << 26)
        | (mode << 23)
        | (l << 22)
        | (imm7 << 15)
        | (rt2_code << 10)
        | (rn_code << 5)
        | rt_code)
}

/// `LDP <Rt>, <Rt2>, [<Xn|SP>{, #<imm>}]` (signed offset; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store register pair (offset).
pub fn ldp(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b10, true, false)
}

/// `STP <Rt>, <Rt2>, [<Xn|SP>{, #<imm>}]` (signed offset; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store register pair (offset).
pub fn stp(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b10, false, false)
}

/// `LDP <Rt>, <Rt2>, [<Xn|SP>, #<imm>]!` (pre-indexed; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store register pair (pre-indexed).
pub fn ldp_pre(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b11, true, false)
}

/// `STP <Rt>, <Rt2>, [<Xn|SP>, #<imm>]!` (pre-indexed; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store register pair (pre-indexed).
pub fn stp_pre(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b11, false, false)
}

/// `LDP <Rt>, <Rt2>, [<Xn|SP>], #<imm>` (post-indexed; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store register pair (post-indexed).
pub fn ldp_post(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b01, true, false)
}

/// `STP <Rt>, <Rt2>, [<Xn|SP>], #<imm>` (post-indexed; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store register pair (post-indexed).
pub fn stp_post(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b01, false, false)
}

/// `LDPSW <Xt>, <Xt2>, [<Xn|SP>{, #<imm>}]` (signed offset).
///
/// ARM ARM C4.1.66: Load/store register pair (offset).
pub fn ldpsw(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b10, true, true)
}

/// `LDPSW <Xt>, <Xt2>, [<Xn|SP>, #<imm>]!` (pre-indexed).
///
/// ARM ARM C4.1.66: Load/store register pair (pre-indexed).
pub fn ldpsw_pre(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b11, true, true)
}

/// `LDPSW <Xt>, <Xt2>, [<Xn|SP>], #<imm>` (post-indexed).
///
/// ARM ARM C4.1.66: Load/store register pair (post-indexed).
pub fn ldpsw_post(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b01, true, true)
}

/// `LDNP <Rt>, <Rt2>, [<Xn|SP>{, #<imm>}]` (non-temporal; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store no-allocate pair (offset).
pub fn ldnp(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b00, true, false)
}

/// `STNP <Rt>, <Rt2>, [<Xn|SP>{, #<imm>}]` (non-temporal; supports `W`, `X`, `S`, `D`, `Q`).
///
/// ARM ARM C4.1.66: Load/store no-allocate pair (offset).
pub fn stnp(
    rt: impl Into<Reg>,
    rt2: impl Into<Reg>,
    rn: impl Into<Reg>,
    offset: i16,
) -> Result<u32, EncodeError> {
    encode_pair(rt.into(), rt2.into(), rn.into(), offset, 0b00, false, false)
}

// ============================================================================
// Load register (literal) (ARM ARM C4.1.66)
// ============================================================================

fn encode_lit_raw(opc: u32, v: u32, rt: u32, offset: i64) -> Result<u32, EncodeError> {
    if (offset & 3) != 0 {
        return Err(EncodeError::MisalignedImmediate);
    }
    let words = offset >> 2;
    if !(-(1 << 18)..(1 << 18)).contains(&words) {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let imm19 = (words as u32) & 0x7FFFF;
    Ok((opc << 30) | (0b011 << 27) | (v << 26) | (imm19 << 5) | rt)
}

/// `LDR <Wt|Xt|St|Dt|Qt>, <label>` (PC-relative literal load; signed 4-byte-aligned byte offset `±1 MiB`).
///
/// ARM ARM C4.1.66: Load register (literal).
pub fn ldr_lit(rt: impl Into<Reg>, offset: i64) -> Result<u32, EncodeError> {
    let (opc, v, rt_code) = match rt.into() {
        Reg::W(n) if n <= 30 => (0b00, 0, n as u32),
        Reg::Wzr => (0b00, 0, 31),
        Reg::X(n) if n <= 30 => (0b01, 0, n as u32),
        Reg::Xzr => (0b01, 0, 31),
        Reg::S(n) if n <= 31 => (0b00, 1, n as u32),
        Reg::D(n) if n <= 31 => (0b01, 1, n as u32),
        Reg::Q(n) if n <= 31 => (0b10, 1, n as u32),
        Reg::W(_) | Reg::X(_) | Reg::S(_) | Reg::D(_) | Reg::Q(_) => {
            return Err(EncodeError::InvalidRegister);
        }
        _ => return Err(EncodeError::RegisterClass),
    };
    encode_lit_raw(opc, v, rt_code, offset)
}

/// `LDRSW <Xt>, <label>` (PC-relative signed word literal load).
///
/// ARM ARM C4.1.66: Load register (literal).
pub fn ldrsw_lit(rt: impl Into<Reg>, offset: i64) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_x_zr()?;
    encode_lit_raw(0b10, 0, rt_code, offset)
}

// ============================================================================
// Exclusive & Acquire/Release: LDXR/LDAXR/STXR/STLXR, LDAR/STLR (ARM ARM C4.1.66)
// ============================================================================

fn encode_excl_load(size: u32, rt: u32, rn: Reg, o2: u32, o0: u32) -> Result<u32, EncodeError> {
    let rn_code = rn.encode_x_sp()?;
    Ok((size << 30)
        | (0b001000 << 24)
        | (o2 << 23)
        | (1 << 22)
        | (31 << 16)
        | (o0 << 15)
        | (31 << 10)
        | (rn_code << 5)
        | rt)
}

fn encode_excl_store(
    size: u32,
    rs: u32,
    rt: u32,
    rn: Reg,
    o2: u32,
    o0: u32,
) -> Result<u32, EncodeError> {
    let rn_code = rn.encode_x_sp()?;
    Ok((size << 30)
        | (0b001000 << 24)
        | (o2 << 23)
        | (rs << 16)
        | (o0 << 15)
        | (31 << 10)
        | (rn_code << 5)
        | rt)
}

/// `LDXR <Wt|Xt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn ldxr(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let (is_64, rt_code) = rt.into().encode_gp_zr()?;
    encode_excl_load(if is_64 { 0b11 } else { 0b10 }, rt_code, rn.into(), 0, 0)
}

/// `LDXRB <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn ldxrb(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_load(0b00, rt_code, rn.into(), 0, 0)
}

/// `LDXRH <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn ldxrh(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_load(0b01, rt_code, rn.into(), 0, 0)
}

/// `LDAXR <Wt|Xt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn ldaxr(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let (is_64, rt_code) = rt.into().encode_gp_zr()?;
    encode_excl_load(if is_64 { 0b11 } else { 0b10 }, rt_code, rn.into(), 0, 1)
}

/// `LDAXRB <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn ldaxrb(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_load(0b00, rt_code, rn.into(), 0, 1)
}

/// `LDAXRH <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn ldaxrh(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_load(0b01, rt_code, rn.into(), 0, 1)
}

/// `STXR <Ws>, <Wt|Xt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn stxr(
    rs: impl Into<Reg>,
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rs_code = rs.into().encode_w_zr()?;
    let (is_64, rt_code) = rt.into().encode_gp_zr()?;
    encode_excl_store(if is_64 { 0b11 } else { 0b10 }, rs_code, rt_code, rn.into(), 0, 0)
}

/// `STXRB <Ws>, <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn stxrb(
    rs: impl Into<Reg>,
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rs_code = rs.into().encode_w_zr()?;
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_store(0b00, rs_code, rt_code, rn.into(), 0, 0)
}

/// `STXRH <Ws>, <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn stxrh(
    rs: impl Into<Reg>,
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rs_code = rs.into().encode_w_zr()?;
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_store(0b01, rs_code, rt_code, rn.into(), 0, 0)
}

/// `STLXR <Ws>, <Wt|Xt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn stlxr(
    rs: impl Into<Reg>,
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rs_code = rs.into().encode_w_zr()?;
    let (is_64, rt_code) = rt.into().encode_gp_zr()?;
    encode_excl_store(if is_64 { 0b11 } else { 0b10 }, rs_code, rt_code, rn.into(), 0, 1)
}

/// `STLXRB <Ws>, <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn stlxrb(
    rs: impl Into<Reg>,
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rs_code = rs.into().encode_w_zr()?;
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_store(0b00, rs_code, rt_code, rn.into(), 0, 1)
}

/// `STLXRH <Ws>, <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store exclusive.
pub fn stlxrh(
    rs: impl Into<Reg>,
    rt: impl Into<Reg>,
    rn: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rs_code = rs.into().encode_w_zr()?;
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_store(0b01, rs_code, rt_code, rn.into(), 0, 1)
}

/// `LDAR <Wt|Xt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store ordered.
pub fn ldar(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let (is_64, rt_code) = rt.into().encode_gp_zr()?;
    encode_excl_load(if is_64 { 0b11 } else { 0b10 }, rt_code, rn.into(), 1, 1)
}

/// `LDARB <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store ordered.
pub fn ldarb(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_load(0b00, rt_code, rn.into(), 1, 1)
}

/// `LDARH <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store ordered.
pub fn ldarh(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_load(0b01, rt_code, rn.into(), 1, 1)
}

/// `STLR <Wt|Xt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store ordered.
pub fn stlr(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let (is_64, rt_code) = rt.into().encode_gp_zr()?;
    encode_excl_store(if is_64 { 0b11 } else { 0b10 }, 31, rt_code, rn.into(), 1, 1)
}

/// `STLRB <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store ordered.
pub fn stlrb(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_store(0b00, 31, rt_code, rn.into(), 1, 1)
}

/// `STLRH <Wt>, [<Xn|SP>]`.
///
/// ARM ARM C4.1.66: Load/store ordered.
pub fn stlrh(rt: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_w_zr()?;
    encode_excl_store(0b01, 31, rt_code, rn.into(), 1, 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::{B, D, H, Q, S, SP, W, X, XZR};

    #[test]
    fn mem_validation_errors() {
        // Alignment & range for unsigned immediate
        assert_eq!(ldr_uimm(X(0), SP, 4), Err(EncodeError::MisalignedImmediate));
        assert_eq!(ldr_uimm(X(0), SP, 0x1000 * 8), Err(EncodeError::ImmediateOutOfRange));
        assert!(ldr_uimm(X(0), SP, 0xFFF * 8).is_ok());
        assert_eq!(ldr_uimm(Q(0), SP, 8), Err(EncodeError::MisalignedImmediate));
        assert!(ldr_uimm(Q(0), SP, 0xFFF * 16).is_ok());
        assert_eq!(ldr_uimm(X(0), XZR, 0), Err(EncodeError::RegisterClass));
        assert_eq!(ldr_uimm(SP, X(0), 0), Err(EncodeError::RegisterClass));

        // Unscaled / pre / post imm9 range
        assert_eq!(ldur(X(0), SP, -257), Err(EncodeError::ImmediateOutOfRange));
        assert_eq!(ldur(X(0), SP, 256), Err(EncodeError::ImmediateOutOfRange));
        assert!(ldur(B(3), SP, -256).is_ok());
        assert!(stur(H(4), SP, 255).is_ok());

        // Register offset extend/width checks
        assert_eq!(ldr_reg(X(0), X(1), X(2), MemExtend::Uxtw, true), Err(EncodeError::RegisterClass));
        assert!(ldr_reg(X(0), X(1), W(2), MemExtend::Uxtw, true).is_ok());
        assert_eq!(ldr_reg(D(0), X(1), W(2), MemExtend::Lsl, false), Err(EncodeError::RegisterClass));
        assert!(ldr_reg(S(0), X(1), X(2), MemExtend::Lsl, true).is_ok());

        // Pair alignment, range, and class checks
        assert_eq!(ldp(X(0), W(1), SP, 0), Err(EncodeError::RegisterClass));
        assert_eq!(ldp(B(0), B(1), SP, 0), Err(EncodeError::RegisterClass));
        assert_eq!(ldp(X(0), X(1), SP, 4), Err(EncodeError::MisalignedImmediate));
        assert_eq!(ldp(X(0), X(1), SP, -520), Err(EncodeError::ImmediateOutOfRange));
        assert!(ldp(Q(0), Q(1), SP, -1024).is_ok());
        assert!(stp(Q(0), Q(1), SP, 1008).is_ok());
        assert_eq!(stp(Q(0), Q(1), SP, 1024), Err(EncodeError::ImmediateOutOfRange));

        // Literal alignment & range
        assert_eq!(ldr_lit(X(0), 2), Err(EncodeError::MisalignedImmediate));
        assert_eq!(ldr_lit(X(0), 1 << 20), Err(EncodeError::ImmediateOutOfRange));
        assert!(ldr_lit(X(0), -(1 << 20)).is_ok());
        assert_eq!(ldr_lit(B(0), 0), Err(EncodeError::RegisterClass));

        // Exclusive status reg must be W
        assert_eq!(stxr(X(0), X(1), SP), Err(EncodeError::RegisterClass));
        assert!(stxr(W(0), X(1), SP).is_ok());
    }
}

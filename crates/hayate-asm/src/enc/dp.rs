//! Data processing (immediate and register) and system register move encoders.
//!
//! ARM ARM encoding classes covered:
//! - Data Processing — Immediate (C4.1.64):
//!   - PC-rel. addressing: `ADR`, `ADRP`
//!   - Add/subtract (immediate): `ADD`, `ADDS`, `SUB`, `SUBS`
//!   - Logical (immediate): `AND`, `ORR`, `EOR`, `ANDS`
//!   - Move wide (immediate): `MOVN`, `MOVZ`, `MOVK`, plus [`mov_imm64`]
//!   - Bitfield: `SBFM`, `UBFM` and aliases `UBFX`, `SBFX`, `LSL`, `LSR`, `ASR`
//! - Data Processing — Register (C4.1.67):
//!   - Add/subtract (shifted register): `ADD`, `ADDS`, `SUB`, `SUBS`
//!   - Add/subtract (extended register): `ADD`, `ADDS`, `SUB`, `SUBS`
//!   - Logical (shifted register): `AND`, `BIC`, `ORR`, `ORN`, `EOR`, `EON`, `ANDS`, `BICS`
//!   - Data-processing (2 source): `UDIV`, `SDIV`, `LSLV`, `LSRV`, `ASRV`, `RORV`
//!   - Data-processing (3 source): `MADD`, `MSUB`, `SMULH`, `UMULH`
//!   - Conditional select: `CSEL`, `CSINC`, `CSINV`, `CSNEG`
//!   - Conditional compare (register & immediate): `CCMN`, `CCMP`
//!   - Data-processing (1 source): `RBIT`, `REV16`, `REV32`, `REV`, `CLZ`, `CLS`
//! - System register move (C4.1.65):
//!   - `MRS`, `MSR`, plus [`mrs_nzcv`] and [`msr_nzcv`]

use alloc::vec;
use alloc::vec::Vec;

use crate::error::EncodeError;
use crate::reg::{Reg, XZR};
use crate::types::{Cond, Extend, Shift, SysReg};

// ============================================================================
// Bitmask immediate encoder & decoder (ARM ARM C4.1.64 Logical (immediate))
// ============================================================================

/// Encode an AArch64 logical bitmask immediate into `(N, immr, imms)`.
///
/// Returns `None` if `val` is not representable (including `0`, all-ones, or
/// values exceeding 32 bits when `is_64 == false`).
pub fn encode_bitmask_imm(val: u64, is_64: bool) -> Option<(u8, u8, u8)> {
    let mut size: u32 = if is_64 { 64 } else { 32 };
    let mut pattern: u64 = if is_64 {
        if val == 0 || val == u64::MAX {
            return None;
        }
        val
    } else {
        if val > u32::MAX as u64 {
            return None;
        }
        let v32 = val as u32;
        if v32 == 0 || v32 == u32::MAX {
            return None;
        }
        v32 as u64
    };

    // Reduce to the smallest repeating power-of-2 element size (down to 2 bits).
    while size > 2 {
        let half = size / 2;
        let half_mask = (1u64 << half) - 1;
        if (pattern & half_mask) == ((pattern >> half) & half_mask) {
            size = half;
            pattern &= half_mask;
        } else {
            break;
        }
    }

    let mask = if size == 64 {
        u64::MAX
    } else {
        (1u64 << size) - 1
    };
    let ones = pattern.count_ones();
    // pattern cannot be all-0 or all-1 since original value was neither.
    debug_assert!(ones >= 1 && ones < size);

    // Verify pattern is a single contiguous run of `ones` 1-bits modulo rotation by `size`.
    let immr: u32 = if (pattern & 1) == 0 {
        let tz = pattern.trailing_zeros();
        if (pattern >> tz) != ((1u64 << ones) - 1) {
            return None;
        }
        // Rotating `(1<<ones)-1` left by `tz` equals rotating right by `(size - tz) % size`.
        (size - tz) % size
    } else {
        let inv = (!pattern) & mask;
        let tz_inv = inv.trailing_zeros();
        let zeros = size - ones;
        if (inv >> tz_inv) != ((1u64 << zeros) - 1) {
            return None;
        }
        // Start of the 1-run is `(tz_inv + zeros) % size`; right-rotation = `ones - tz_inv`.
        ones - tz_inv
    };

    let (n, imms) = if size == 64 {
        (1u8, (ones - 1) as u8)
    } else {
        let size_prefix = (!(size * 2 - 1)) & 0x3F;
        (0u8, (size_prefix | (ones - 1)) as u8)
    };

    Some((n, immr as u8, imms))
}

/// Decode `(N, immr, imms)` per ARM ARM `DecodeBitMasks` (immediate logical form).
///
/// Returns `None` for reserved encodings (such as `N == 1` in 32-bit mode,
/// `N == 0 && imms == 0b11111x`, or all-ones within an element).
pub fn decode_bitmask_imm(n: u8, immr: u8, imms: u8, is_64: bool) -> Option<u64> {
    if n > 1 || immr > 63 || imms > 63 {
        return None;
    }
    if !is_64 && n != 0 {
        return None;
    }
    let combined = ((n as u32) << 6) | ((!imms as u32) & 0x3F);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    if len < 1 {
        return None;
    }
    let esize = 1u32 << len;
    let levels = esize - 1;
    let s = (imms as u32) & levels;
    let r = (immr as u32) & levels;
    // For logical immediates (`immediate == true`), all-ones elements are reserved.
    if s == levels {
        return None;
    }
    let ones = s + 1;
    let elem_mask = if esize == 64 {
        u64::MAX
    } else {
        (1u64 << esize) - 1
    };
    let welem = (1u64 << ones) - 1;
    // Rotate `welem` right by `r` within `esize` bits.
    let rotated = if r == 0 {
        welem
    } else {
        ((welem >> r) | (welem << (esize - r))) & elem_mask
    };
    // Replicate across 64 (or 32) bits.
    let target_bits = if is_64 { 64 } else { 32 };
    let mut out = 0u64;
    let mut pos = 0;
    while pos < target_bits {
        out |= rotated << pos;
        pos += esize;
    }
    Some(out)
}

// ============================================================================
// Data Processing — Immediate (ARM ARM C4.1.64)
// ============================================================================

fn encode_add_sub_imm(
    op: u32,
    s: u32,
    rd: Reg,
    rn: Reg,
    imm12: u16,
    shift12: bool,
) -> Result<u32, EncodeError> {
    if imm12 > 0xFFF {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let (is_64, rn_code) = rn.encode_gp_sp()?;
    let rd_code = if s == 0 {
        rd.encode_gp_sp_width(is_64)?
    } else {
        rd.encode_gp_zr_width(is_64)?
    };
    let sf = u32::from(is_64);
    let sh = u32::from(shift12);
    Ok((sf << 31)
        | (op << 30)
        | (s << 29)
        | (0b100010 << 23)
        | (sh << 22)
        | ((imm12 as u32) << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `ADD <Xd|SP>, <Xn|SP>, #<imm>{, LSL #12}` (and 32-bit `W`/`WSP`).
///
/// ARM ARM C4.1.64: Add/subtract (immediate).
pub fn add_imm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    imm12: u16,
    shift12: bool,
) -> Result<u32, EncodeError> {
    encode_add_sub_imm(0, 0, rd.into(), rn.into(), imm12, shift12)
}

/// `ADDS <Xd|XZR>, <Xn|SP>, #<imm>{, LSL #12}` (and 32-bit `W`/`WZR`/`WSP`).
///
/// ARM ARM C4.1.64: Add/subtract (immediate).
pub fn adds_imm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    imm12: u16,
    shift12: bool,
) -> Result<u32, EncodeError> {
    encode_add_sub_imm(0, 1, rd.into(), rn.into(), imm12, shift12)
}

/// `SUB <Xd|SP>, <Xn|SP>, #<imm>{, LSL #12}` (and 32-bit `W`/`WSP`).
///
/// ARM ARM C4.1.64: Add/subtract (immediate).
pub fn sub_imm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    imm12: u16,
    shift12: bool,
) -> Result<u32, EncodeError> {
    encode_add_sub_imm(1, 0, rd.into(), rn.into(), imm12, shift12)
}

/// `SUBS <Xd|XZR>, <Xn|SP>, #<imm>{, LSL #12}` (and 32-bit `W`/`WZR`/`WSP`).
///
/// ARM ARM C4.1.64: Add/subtract (immediate).
pub fn subs_imm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    imm12: u16,
    shift12: bool,
) -> Result<u32, EncodeError> {
    encode_add_sub_imm(1, 1, rd.into(), rn.into(), imm12, shift12)
}

fn encode_move_wide(opc: u32, rd: Reg, imm16: u16, shift: u8) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let hw = match shift {
        0 => 0u32,
        16 => 1,
        32 if is_64 => 2,
        48 if is_64 => 3,
        _ => return Err(EncodeError::InvalidShift),
    };
    let sf = u32::from(is_64);
    Ok((sf << 31) | (opc << 29) | (0b100101 << 23) | (hw << 21) | ((imm16 as u32) << 5) | rd_code)
}

/// `MOVN <Xd|Wd>, #<imm16>{, LSL #<shift>}` (`shift` in `{0, 16, 32, 48}` for 64-bit, `{0, 16}` for 32-bit).
///
/// ARM ARM C4.1.64: Move wide (immediate).
pub fn movn(rd: impl Into<Reg>, imm16: u16, shift: u8) -> Result<u32, EncodeError> {
    encode_move_wide(0b00, rd.into(), imm16, shift)
}

/// `MOVZ <Xd|Wd>, #<imm16>{, LSL #<shift>}` (`shift` in `{0, 16, 32, 48}` for 64-bit, `{0, 16}` for 32-bit).
///
/// ARM ARM C4.1.64: Move wide (immediate).
pub fn movz(rd: impl Into<Reg>, imm16: u16, shift: u8) -> Result<u32, EncodeError> {
    encode_move_wide(0b10, rd.into(), imm16, shift)
}

/// `MOVK <Xd|Wd>, #<imm16>{, LSL #<shift>}` (`shift` in `{0, 16, 32, 48}` for 64-bit, `{0, 16}` for 32-bit).
///
/// ARM ARM C4.1.64: Move wide (immediate).
pub fn movk(rd: impl Into<Reg>, imm16: u16, shift: u8) -> Result<u32, EncodeError> {
    encode_move_wide(0b11, rd.into(), imm16, shift)
}

/// Materialize an arbitrary 64-bit constant into `rd` (`X(0..=30)` or `XZR`) using
/// the shortest sequence of `MOVZ`/`MOVN`/`MOVK`, or a single `ORR rd, XZR, #imm`
/// bitmask immediate when it fits in one instruction.
///
/// ARM ARM C4.1.64: Move wide (immediate) / Logical (immediate).
pub fn mov_imm64(rd: impl Into<Reg>, imm: u64) -> Result<Vec<u32>, EncodeError> {
    let rd = rd.into();
    // Validate rd is 64-bit X|XZR (reject SP, W, SIMD, X(31)).
    let _ = rd.encode_x_zr()?;

    let chunks = [
        (imm & 0xFFFF) as u16,
        ((imm >> 16) & 0xFFFF) as u16,
        ((imm >> 32) & 0xFFFF) as u16,
        ((imm >> 48) & 0xFFFF) as u16,
    ];
    let zero_chunks = chunks.iter().filter(|&&c| c == 0).count();
    let ones_chunks = chunks.iter().filter(|&&c| c == 0xFFFF).count();

    // 1 instruction: single MOVZ
    if zero_chunks == 4 {
        return Ok(vec![movz(rd, 0, 0)?]);
    }
    if zero_chunks == 3 {
        let (idx, &val) = chunks.iter().enumerate().find(|&(_, &c)| c != 0).unwrap();
        return Ok(vec![movz(rd, val, (idx as u8) * 16)?]);
    }
    // 1 instruction: single MOVN
    if ones_chunks == 4 {
        return Ok(vec![movn(rd, 0, 0)?]);
    }
    if ones_chunks == 3 {
        let (idx, &val) = chunks
            .iter()
            .enumerate()
            .find(|&(_, &c)| c != 0xFFFF)
            .unwrap();
        return Ok(vec![movn(rd, !val, (idx as u8) * 16)?]);
    }
    // 1 instruction: single ORR (bitmask immediate)
    if let Ok(insn) = orr_imm(rd, XZR, imm) {
        return Ok(vec![insn]);
    }

    // 2..=4 instructions: pick MOVN+MOVK when strictly more 0xFFFF chunks than 0x0000 chunks.
    let mut out = Vec::with_capacity(4);
    if ones_chunks > zero_chunks {
        let mut first = true;
        for (idx, &c) in chunks.iter().enumerate() {
            if c != 0xFFFF {
                let shift = (idx as u8) * 16;
                if first {
                    out.push(movn(rd, !c, shift)?);
                    first = false;
                } else {
                    out.push(movk(rd, c, shift)?);
                }
            }
        }
    } else {
        let mut first = true;
        for (idx, &c) in chunks.iter().enumerate() {
            if c != 0 {
                let shift = (idx as u8) * 16;
                if first {
                    out.push(movz(rd, c, shift)?);
                    first = false;
                } else {
                    out.push(movk(rd, c, shift)?);
                }
            }
        }
    }
    Ok(out)
}

fn encode_logical_imm(opc: u32, rd: Reg, rn: Reg, imm: u64) -> Result<u32, EncodeError> {
    let (is_64, rn_code) = rn.encode_gp_zr()?;
    let rd_code = if opc == 0b11 {
        // ANDS writes Xd|XZR / Wd|WZR
        rd.encode_gp_zr_width(is_64)?
    } else {
        // AND/ORR/EOR write Xd|SP / Wd|WSP
        rd.encode_gp_sp_width(is_64)?
    };
    let (n, immr, imms) =
        encode_bitmask_imm(imm, is_64).ok_or(EncodeError::InvalidBitmaskImmediate)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (opc << 29)
        | (0b100100 << 23)
        | ((n as u32) << 22)
        | ((immr as u32) << 16)
        | ((imms as u32) << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `AND <Xd|SP>, <Xn|XZR>, #<imm>` (and 32-bit `W`/`WSP`/`WZR`).
///
/// ARM ARM C4.1.64: Logical (immediate).
pub fn and_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, imm: u64) -> Result<u32, EncodeError> {
    encode_logical_imm(0b00, rd.into(), rn.into(), imm)
}

/// `ORR <Xd|SP>, <Xn|XZR>, #<imm>` (and 32-bit `W`/`WSP`/`WZR`).
///
/// ARM ARM C4.1.64: Logical (immediate).
pub fn orr_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, imm: u64) -> Result<u32, EncodeError> {
    encode_logical_imm(0b01, rd.into(), rn.into(), imm)
}

/// `EOR <Xd|SP>, <Xn|XZR>, #<imm>` (and 32-bit `W`/`WSP`/`WZR`).
///
/// ARM ARM C4.1.64: Logical (immediate).
pub fn eor_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, imm: u64) -> Result<u32, EncodeError> {
    encode_logical_imm(0b10, rd.into(), rn.into(), imm)
}

/// `ANDS <Xd|XZR>, <Xn|XZR>, #<imm>` (and 32-bit `W`/`WZR`).
///
/// ARM ARM C4.1.64: Logical (immediate).
pub fn ands_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, imm: u64) -> Result<u32, EncodeError> {
    encode_logical_imm(0b11, rd.into(), rn.into(), imm)
}

fn encode_bitfield(opc: u32, rd: Reg, rn: Reg, immr: u8, imms: u8) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let rn_code = rn.encode_gp_zr_width(is_64)?;
    let max = if is_64 { 63 } else { 31 };
    if immr > max || imms > max {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let sf = u32::from(is_64);
    let n = sf;
    Ok((sf << 31)
        | (opc << 29)
        | (0b100110 << 23)
        | (n << 22)
        | ((immr as u32) << 16)
        | ((imms as u32) << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `SBFM <Xd|Wd>, <Xn|Wn>, #<immr>, #<imms>`.
///
/// ARM ARM C4.1.64: Bitfield.
pub fn sbfm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    immr: u8,
    imms: u8,
) -> Result<u32, EncodeError> {
    encode_bitfield(0b00, rd.into(), rn.into(), immr, imms)
}

/// `BFM <Xd|Wd>, <Xn|Wn>, #<immr>, #<imms>`.
///
/// ARM ARM C4.1.64: Bitfield.
pub fn bfm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    immr: u8,
    imms: u8,
) -> Result<u32, EncodeError> {
    encode_bitfield(0b01, rd.into(), rn.into(), immr, imms)
}

/// `UBFM <Xd|Wd>, <Xn|Wn>, #<immr>, #<imms>`.
///
/// ARM ARM C4.1.64: Bitfield.
pub fn ubfm(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    immr: u8,
    imms: u8,
) -> Result<u32, EncodeError> {
    encode_bitfield(0b10, rd.into(), rn.into(), immr, imms)
}

/// `UBFX <Xd|Wd>, <Xn|Wn>, #<lsb>, #<width>` (alias of `UBFM`).
///
/// ARM ARM C4.1.64: Bitfield.
pub fn ubfx(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    lsb: u8,
    width: u8,
) -> Result<u32, EncodeError> {
    let rd = rd.into();
    let (is_64, _) = rd.encode_gp_zr()?;
    let reg_bits = if is_64 { 64u16 } else { 32u16 };
    if width == 0 || (lsb as u16) + (width as u16) > reg_bits {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    ubfm(rd, rn, lsb, lsb + width - 1)
}

/// `SBFX <Xd|Wd>, <Xn|Wn>, #<lsb>, #<width>` (alias of `SBFM`).
///
/// ARM ARM C4.1.64: Bitfield.
pub fn sbfx(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    lsb: u8,
    width: u8,
) -> Result<u32, EncodeError> {
    let rd = rd.into();
    let (is_64, _) = rd.encode_gp_zr()?;
    let reg_bits = if is_64 { 64u16 } else { 32u16 };
    if width == 0 || (lsb as u16) + (width as u16) > reg_bits {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    sbfm(rd, rn, lsb, lsb + width - 1)
}

/// `LSL <Xd|Wd>, <Xn|Wn>, #<shift>` (alias of `UBFM`).
///
/// ARM ARM C4.1.64: Bitfield.
pub fn lsl_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, shift: u8) -> Result<u32, EncodeError> {
    let rd = rd.into();
    let (is_64, _) = rd.encode_gp_zr()?;
    let reg_bits = if is_64 { 64u8 } else { 32u8 };
    if shift >= reg_bits {
        return Err(EncodeError::InvalidShift);
    }
    let immr = (reg_bits - shift) % reg_bits;
    let imms = reg_bits - 1 - shift;
    ubfm(rd, rn, immr, imms)
}

/// `LSR <Xd|Wd>, <Xn|Wn>, #<shift>` (alias of `UBFM`).
///
/// ARM ARM C4.1.64: Bitfield.
pub fn lsr_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, shift: u8) -> Result<u32, EncodeError> {
    let rd = rd.into();
    let (is_64, _) = rd.encode_gp_zr()?;
    let reg_bits = if is_64 { 64u8 } else { 32u8 };
    if shift >= reg_bits {
        return Err(EncodeError::InvalidShift);
    }
    ubfm(rd, rn, shift, reg_bits - 1)
}

/// `ASR <Xd|Wd>, <Xn|Wn>, #<shift>` (alias of `SBFM`).
///
/// ARM ARM C4.1.64: Bitfield.
pub fn asr_imm(rd: impl Into<Reg>, rn: impl Into<Reg>, shift: u8) -> Result<u32, EncodeError> {
    let rd = rd.into();
    let (is_64, _) = rd.encode_gp_zr()?;
    let reg_bits = if is_64 { 64u8 } else { 32u8 };
    if shift >= reg_bits {
        return Err(EncodeError::InvalidShift);
    }
    sbfm(rd, rn, shift, reg_bits - 1)
}

/// `ADR <Xd>, <label>` where `offset` is a signed 21-bit byte distance (`-1_048_576..=1_048_575`).
///
/// ARM ARM C4.1.64: PC-rel. addressing.
pub fn adr(rd: impl Into<Reg>, offset: i64) -> Result<u32, EncodeError> {
    let rd_code = rd.into().encode_x_zr()?;
    if !(-(1 << 20)..(1 << 20)).contains(&offset) {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let imm21 = (offset as u32) & 0x1F_FFFF;
    let immlo = imm21 & 0x3;
    let immhi = (imm21 >> 2) & 0x7FFFF;
    Ok((immlo << 29) | (0b10000 << 24) | (immhi << 5) | rd_code)
}

/// `ADRP <Xd>, <label>` where `offset` is a 4096-byte-aligned signed byte distance
/// (`-(1 << 32)..=(1 << 32) - 4096`).
///
/// ARM ARM C4.1.64: PC-rel. addressing.
pub fn adrp(rd: impl Into<Reg>, offset: i64) -> Result<u32, EncodeError> {
    let rd_code = rd.into().encode_x_zr()?;
    if (offset & 0xFFF) != 0 {
        return Err(EncodeError::MisalignedImmediate);
    }
    let pages = offset >> 12;
    if !(-(1 << 20)..(1 << 20)).contains(&pages) {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let imm21 = (pages as u32) & 0x1F_FFFF;
    let immlo = imm21 & 0x3;
    let immhi = (imm21 >> 2) & 0x7FFFF;
    Ok((1 << 31) | (immlo << 29) | (0b10000 << 24) | (immhi << 5) | rd_code)
}

// ============================================================================
// Data Processing — Register (ARM ARM C4.1.67)
// ============================================================================

fn encode_add_sub_shifted(
    op: u32,
    s: u32,
    rd: Reg,
    rn: Reg,
    rm: Reg,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    if shift == Shift::Ror {
        return Err(EncodeError::InvalidShift);
    }
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let rn_code = rn.encode_gp_zr_width(is_64)?;
    let rm_code = rm.encode_gp_zr_width(is_64)?;
    let max_shift = if is_64 { 63 } else { 31 };
    if amount > max_shift {
        return Err(EncodeError::InvalidShift);
    }
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (op << 30)
        | (s << 29)
        | (0b01011 << 24)
        | (shift.bits() << 22)
        | (rm_code << 16)
        | ((amount as u32) << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `ADD <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}` (`LSL`/`LSR`/`ASR` only).
///
/// ARM ARM C4.1.67: Add/subtract (shifted register).
pub fn add_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_shifted(0, 0, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `ADDS <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}` (`LSL`/`LSR`/`ASR` only).
///
/// ARM ARM C4.1.67: Add/subtract (shifted register).
pub fn adds_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_shifted(0, 1, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `SUB <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}` (`LSL`/`LSR`/`ASR` only).
///
/// ARM ARM C4.1.67: Add/subtract (shifted register).
pub fn sub_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_shifted(1, 0, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `SUBS <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}` (`LSL`/`LSR`/`ASR` only).
///
/// ARM ARM C4.1.67: Add/subtract (shifted register).
pub fn subs_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_shifted(1, 1, rd.into(), rn.into(), rm.into(), shift, amount)
}

fn encode_add_sub_ext(
    op: u32,
    s: u32,
    rd: Reg,
    rn: Reg,
    rm: Reg,
    extend: Extend,
    amount: u8,
) -> Result<u32, EncodeError> {
    if amount > 4 {
        return Err(EncodeError::InvalidShift);
    }
    let (is_64, rn_code) = rn.encode_gp_sp()?;
    let rd_code = if s == 0 {
        rd.encode_gp_sp_width(is_64)?
    } else {
        rd.encode_gp_zr_width(is_64)?
    };
    let rm_is_64 = is_64 && extend.uses_x_rm_when_64();
    let rm_code = rm.encode_gp_zr_width(rm_is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (op << 30)
        | (s << 29)
        | (0b01011001 << 21)
        | (rm_code << 16)
        | (extend.bits() << 13)
        | ((amount as u32) << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `ADD <Xd|SP>, <Xn|SP>, <R><m>{, <extend> {#<amount>}}` (`amount` in `0..=4`).
///
/// ARM ARM C4.1.67: Add/subtract (extended register).
pub fn add_ext(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: Extend,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_ext(0, 0, rd.into(), rn.into(), rm.into(), extend, amount)
}

/// `ADDS <Xd|XZR>, <Xn|SP>, <R><m>{, <extend> {#<amount>}}` (`amount` in `0..=4`).
///
/// ARM ARM C4.1.67: Add/subtract (extended register).
pub fn adds_ext(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: Extend,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_ext(0, 1, rd.into(), rn.into(), rm.into(), extend, amount)
}

/// `SUB <Xd|SP>, <Xn|SP>, <R><m>{, <extend> {#<amount>}}` (`amount` in `0..=4`).
///
/// ARM ARM C4.1.67: Add/subtract (extended register).
pub fn sub_ext(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: Extend,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_ext(1, 0, rd.into(), rn.into(), rm.into(), extend, amount)
}

/// `SUBS <Xd|XZR>, <Xn|SP>, <R><m>{, <extend> {#<amount>}}` (`amount` in `0..=4`).
///
/// ARM ARM C4.1.67: Add/subtract (extended register).
pub fn subs_ext(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    extend: Extend,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_add_sub_ext(1, 1, rd.into(), rn.into(), rm.into(), extend, amount)
}

fn encode_logical_shifted(
    opc: u32,
    n: u32,
    rd: Reg,
    rn: Reg,
    rm: Reg,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let rn_code = rn.encode_gp_zr_width(is_64)?;
    let rm_code = rm.encode_gp_zr_width(is_64)?;
    let max_shift = if is_64 { 63 } else { 31 };
    if amount > max_shift {
        return Err(EncodeError::InvalidShift);
    }
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (opc << 29)
        | (0b01010 << 24)
        | (shift.bits() << 22)
        | (n << 21)
        | (rm_code << 16)
        | ((amount as u32) << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `AND <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn and_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b00, 0, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `BIC <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn bic_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b00, 1, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `ORR <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn orr_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b01, 0, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `ORN <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn orn_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b01, 1, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `EOR <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn eor_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b10, 0, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `EON <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn eon_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b10, 1, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `ANDS <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn ands_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b11, 0, rd.into(), rn.into(), rm.into(), shift, amount)
}

/// `BICS <Xd|Wd>, <Xn|Wn>, <Xm|Wm>{, <shift> #<amount>}`.
///
/// ARM ARM C4.1.67: Logical (shifted register).
pub fn bics_shifted(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    shift: Shift,
    amount: u8,
) -> Result<u32, EncodeError> {
    encode_logical_shifted(0b11, 1, rd.into(), rn.into(), rm.into(), shift, amount)
}

fn encode_dp_2src(opcode: u32, rd: Reg, rn: Reg, rm: Reg) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let rn_code = rn.encode_gp_zr_width(is_64)?;
    let rm_code = rm.encode_gp_zr_width(is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (0b0011010110 << 21)
        | (rm_code << 16)
        | (opcode << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `UDIV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>`.
///
/// ARM ARM C4.1.67: Data-processing (2 source).
pub fn udiv(rd: impl Into<Reg>, rn: impl Into<Reg>, rm: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_2src(0b000010, rd.into(), rn.into(), rm.into())
}

/// `SDIV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>`.
///
/// ARM ARM C4.1.67: Data-processing (2 source).
pub fn sdiv(rd: impl Into<Reg>, rn: impl Into<Reg>, rm: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_2src(0b000011, rd.into(), rn.into(), rm.into())
}

/// `LSLV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>`.
///
/// ARM ARM C4.1.67: Data-processing (2 source).
pub fn lslv(rd: impl Into<Reg>, rn: impl Into<Reg>, rm: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_2src(0b001000, rd.into(), rn.into(), rm.into())
}

/// `LSRV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>`.
///
/// ARM ARM C4.1.67: Data-processing (2 source).
pub fn lsrv(rd: impl Into<Reg>, rn: impl Into<Reg>, rm: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_2src(0b001001, rd.into(), rn.into(), rm.into())
}

/// `ASRV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>`.
///
/// ARM ARM C4.1.67: Data-processing (2 source).
pub fn asrv(rd: impl Into<Reg>, rn: impl Into<Reg>, rm: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_2src(0b001010, rd.into(), rn.into(), rm.into())
}

/// `RORV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>`.
///
/// ARM ARM C4.1.67: Data-processing (2 source).
pub fn rorv(rd: impl Into<Reg>, rn: impl Into<Reg>, rm: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_2src(0b001011, rd.into(), rn.into(), rm.into())
}

/// `MADD <Xd|Wd>, <Xn|Wn>, <Xm|Wm>, <Xa|Wa>`.
///
/// ARM ARM C4.1.67: Data-processing (3 source).
pub fn madd(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    ra: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.into().encode_gp_zr()?;
    let rn_code = rn.into().encode_gp_zr_width(is_64)?;
    let rm_code = rm.into().encode_gp_zr_width(is_64)?;
    let ra_code = ra.into().encode_gp_zr_width(is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (0b0011011000 << 21)
        | (rm_code << 16)
        | (ra_code << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `MSUB <Xd|Wd>, <Xn|Wn>, <Xm|Wm>, <Xa|Wa>`.
///
/// ARM ARM C4.1.67: Data-processing (3 source).
pub fn msub(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    ra: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.into().encode_gp_zr()?;
    let rn_code = rn.into().encode_gp_zr_width(is_64)?;
    let rm_code = rm.into().encode_gp_zr_width(is_64)?;
    let ra_code = ra.into().encode_gp_zr_width(is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (0b0011011000 << 21)
        | (rm_code << 16)
        | (1 << 15)
        | (ra_code << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `SMULH <Xd>, <Xn>, <Xm>` (64-bit only).
///
/// ARM ARM C4.1.67: Data-processing (3 source).
pub fn smulh(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rd_code = rd.into().encode_x_zr()?;
    let rn_code = rn.into().encode_x_zr()?;
    let rm_code = rm.into().encode_x_zr()?;
    Ok((1 << 31) | (0b0011011010 << 21) | (rm_code << 16) | (31 << 10) | (rn_code << 5) | rd_code)
}

/// `UMULH <Xd>, <Xn>, <Xm>` (64-bit only).
///
/// ARM ARM C4.1.67: Data-processing (3 source).
pub fn umulh(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
) -> Result<u32, EncodeError> {
    let rd_code = rd.into().encode_x_zr()?;
    let rn_code = rn.into().encode_x_zr()?;
    let rm_code = rm.into().encode_x_zr()?;
    Ok((1 << 31) | (0b0011011110 << 21) | (rm_code << 16) | (31 << 10) | (rn_code << 5) | rd_code)
}

fn encode_csel(
    op: u32,
    op2: u32,
    rd: Reg,
    rn: Reg,
    rm: Reg,
    cond: Cond,
) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let rn_code = rn.encode_gp_zr_width(is_64)?;
    let rm_code = rm.encode_gp_zr_width(is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (op << 30)
        | (0b011010100 << 21)
        | (rm_code << 16)
        | (cond.bits() << 12)
        | (op2 << 10)
        | (rn_code << 5)
        | rd_code)
}

/// `CSEL <Xd|Wd>, <Xn|Wn>, <Xm|Wm>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional select.
pub fn csel(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    cond: Cond,
) -> Result<u32, EncodeError> {
    encode_csel(0, 0b00, rd.into(), rn.into(), rm.into(), cond)
}

/// `CSINC <Xd|Wd>, <Xn|Wn>, <Xm|Wm>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional select.
pub fn csinc(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    cond: Cond,
) -> Result<u32, EncodeError> {
    encode_csel(0, 0b01, rd.into(), rn.into(), rm.into(), cond)
}

/// `CSINV <Xd|Wd>, <Xn|Wn>, <Xm|Wm>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional select.
pub fn csinv(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    cond: Cond,
) -> Result<u32, EncodeError> {
    encode_csel(1, 0b00, rd.into(), rn.into(), rm.into(), cond)
}

/// `CSNEG <Xd|Wd>, <Xn|Wn>, <Xm|Wm>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional select.
pub fn csneg(
    rd: impl Into<Reg>,
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    cond: Cond,
) -> Result<u32, EncodeError> {
    encode_csel(1, 0b01, rd.into(), rn.into(), rm.into(), cond)
}

fn encode_ccmp_reg(op: u32, rn: Reg, rm: Reg, nzcv: u8, cond: Cond) -> Result<u32, EncodeError> {
    if nzcv > 15 {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let (is_64, rn_code) = rn.encode_gp_zr()?;
    let rm_code = rm.encode_gp_zr_width(is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (op << 30)
        | (0b111010010 << 21)
        | (rm_code << 16)
        | (cond.bits() << 12)
        | (rn_code << 5)
        | (nzcv as u32))
}

fn encode_ccmp_imm(op: u32, rn: Reg, imm5: u8, nzcv: u8, cond: Cond) -> Result<u32, EncodeError> {
    if imm5 > 31 || nzcv > 15 {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let (is_64, rn_code) = rn.encode_gp_zr()?;
    let sf = u32::from(is_64);
    Ok((sf << 31)
        | (op << 30)
        | (0b111010010 << 21)
        | ((imm5 as u32) << 16)
        | (cond.bits() << 12)
        | (1 << 11)
        | (rn_code << 5)
        | (nzcv as u32))
}

/// `CCMN <Xn|Wn>, <Xm|Wm>, #<nzcv>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional compare (register).
pub fn ccmn_reg(
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    nzcv: u8,
    cond: Cond,
) -> Result<u32, EncodeError> {
    encode_ccmp_reg(0, rn.into(), rm.into(), nzcv, cond)
}

/// `CCMP <Xn|Wn>, <Xm|Wm>, #<nzcv>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional compare (register).
pub fn ccmp_reg(
    rn: impl Into<Reg>,
    rm: impl Into<Reg>,
    nzcv: u8,
    cond: Cond,
) -> Result<u32, EncodeError> {
    encode_ccmp_reg(1, rn.into(), rm.into(), nzcv, cond)
}

/// `CCMN <Xn|Wn>, #<imm5>, #<nzcv>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional compare (immediate).
pub fn ccmn_imm(rn: impl Into<Reg>, imm5: u8, nzcv: u8, cond: Cond) -> Result<u32, EncodeError> {
    encode_ccmp_imm(0, rn.into(), imm5, nzcv, cond)
}

/// `CCMP <Xn|Wn>, #<imm5>, #<nzcv>, <cond>`.
///
/// ARM ARM C4.1.67: Conditional compare (immediate).
pub fn ccmp_imm(rn: impl Into<Reg>, imm5: u8, nzcv: u8, cond: Cond) -> Result<u32, EncodeError> {
    encode_ccmp_imm(1, rn.into(), imm5, nzcv, cond)
}

fn encode_dp_1src(opcode: u32, rd: Reg, rn: Reg) -> Result<u32, EncodeError> {
    let (is_64, rd_code) = rd.encode_gp_zr()?;
    let rn_code = rn.encode_gp_zr_width(is_64)?;
    let sf = u32::from(is_64);
    Ok((sf << 31) | (0b101101011000000 << 16) | (opcode << 10) | (rn_code << 5) | rd_code)
}

/// `RBIT <Xd|Wd>, <Xn|Wn>`.
///
/// ARM ARM C4.1.67: Data-processing (1 source).
pub fn rbit(rd: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_1src(0b000000, rd.into(), rn.into())
}

/// `REV16 <Xd|Wd>, <Xn|Wn>`.
///
/// ARM ARM C4.1.67: Data-processing (1 source).
pub fn rev16(rd: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_1src(0b000001, rd.into(), rn.into())
}

/// `REV32 <Xd>, <Xn>` (64-bit only).
///
/// ARM ARM C4.1.67: Data-processing (1 source).
pub fn rev32(rd: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rd_code = rd.into().encode_x_zr()?;
    let rn_code = rn.into().encode_x_zr()?;
    Ok((1 << 31) | (0b101101011000000 << 16) | (0b000010 << 10) | (rn_code << 5) | rd_code)
}

/// `REV <Xd|Wd>, <Xn|Wn>` (`opcode = 0b000011` for 64-bit, `0b000010` for 32-bit).
///
/// ARM ARM C4.1.67: Data-processing (1 source).
pub fn rev(rd: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rd = rd.into();
    let (is_64, _) = rd.encode_gp_zr()?;
    let opcode = if is_64 { 0b000011 } else { 0b000010 };
    encode_dp_1src(opcode, rd, rn.into())
}

/// `CLZ <Xd|Wd>, <Xn|Wn>`.
///
/// ARM ARM C4.1.67: Data-processing (1 source).
pub fn clz(rd: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_1src(0b000100, rd.into(), rn.into())
}

/// `CLS <Xd|Wd>, <Xn|Wn>`.
///
/// ARM ARM C4.1.67: Data-processing (1 source).
pub fn cls(rd: impl Into<Reg>, rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    encode_dp_1src(0b000101, rd.into(), rn.into())
}

// ============================================================================
// System register move: MRS / MSR (ARM ARM C4.1.65)
// ============================================================================

/// `MRS <Xt>, <systemreg>`.
///
/// ARM ARM C4.1.65: System register move.
pub fn mrs(rt: impl Into<Reg>, sysreg: SysReg) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_x_zr()?;
    let sr_field = sysreg.encode_field()?;
    Ok(0xD530_0000 | sr_field | rt_code)
}

/// `MSR <systemreg>, <Xt>`.
///
/// ARM ARM C4.1.65: System register move.
pub fn msr(sysreg: SysReg, rt: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rt_code = rt.into().encode_x_zr()?;
    let sr_field = sysreg.encode_field()?;
    Ok(0xD510_0000 | sr_field | rt_code)
}

/// `MRS <Xt>, NZCV`.
///
/// ARM ARM C4.1.65: System register move.
pub fn mrs_nzcv(rt: impl Into<Reg>) -> Result<u32, EncodeError> {
    mrs(rt, SysReg::NZCV)
}

/// `MSR NZCV, <Xt>`.
///
/// ARM ARM C4.1.65: System register move.
pub fn msr_nzcv(rt: impl Into<Reg>) -> Result<u32, EncodeError> {
    msr(SysReg::NZCV, rt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::{SP, W, WSP, X, XZR};

    #[test]
    fn bitmask_imm_exhaustive_bijection() {
        // Exhaustively verify every valid (N, immr, imms) for 64-bit and 32-bit
        // round-trips through decode -> encode -> decode.
        let mut count_64 = 0usize;
        for n in 0..=1u8 {
            for immr in 0..=63u8 {
                for imms in 0..=63u8 {
                    if let Some(val) = decode_bitmask_imm(n, immr, imms, true) {
                        count_64 += 1;
                        let (en, eimmr, eimms) =
                            encode_bitmask_imm(val, true).expect("decoded value must re-encode");
                        assert_eq!(
                            decode_bitmask_imm(en, eimmr, eimms, true),
                            Some(val),
                            "mismatch for val={val:#018x}"
                        );
                    }
                }
            }
        }
        // Known count of distinct 64-bit logical immediates: 5334
        // (each valid encoding maps uniquely except immr modulo esize).
        assert!(count_64 > 5000);

        let mut count_32 = 0usize;
        for immr in 0..=31u8 {
            for imms in 0..=63u8 {
                if let Some(val) = decode_bitmask_imm(0, immr, imms, false) {
                    count_32 += 1;
                    let (en, eimmr, eimms) =
                        encode_bitmask_imm(val, false).expect("32-bit value must re-encode");
                    assert_eq!(en, 0);
                    assert_eq!(decode_bitmask_imm(en, eimmr, eimms, false), Some(val));
                }
            }
        }
        assert!(count_32 > 1000);

        // Non-encodable values must be rejected.
        for bad in [
            0u64,
            u64::MAX,
            0b101,
            0x1234_5678,
            0x0102_0304_0506_0708,
            0x8000_0000_0000_0002,
        ] {
            assert_eq!(encode_bitmask_imm(bad, true), None, "should reject {bad:#x}");
        }
        assert_eq!(encode_bitmask_imm(0, false), None);
        assert_eq!(encode_bitmask_imm(u32::MAX as u64, false), None);
        assert_eq!(encode_bitmask_imm(1u64 << 32, false), None);
        assert_eq!(encode_bitmask_imm(0b101, false), None);
    }

    #[test]
    fn mov_imm64_emits_shortest_and_evaluates_exact() {
        fn eval_mov_seq(seq: &[u32]) -> u64 {
            let mut acc = 0u64;
            for &w in seq {
                if (w & 0x7F80_0000) == 0x5280_0000 {
                    // MOVZ
                    let hw = ((w >> 21) & 3) * 16;
                    let imm = ((w >> 5) & 0xFFFF) as u64;
                    acc = imm << hw;
                } else if (w & 0x7F80_0000) == 0x1280_0000 {
                    // MOVN
                    let hw = ((w >> 21) & 3) * 16;
                    let imm = ((w >> 5) & 0xFFFF) as u64;
                    acc = !(imm << hw);
                } else if (w & 0x7F80_0000) == 0x7280_0000 {
                    // MOVK
                    let hw = ((w >> 21) & 3) * 16;
                    let imm = ((w >> 5) & 0xFFFF) as u64;
                    acc = (acc & !(0xFFFFu64 << hw)) | (imm << hw);
                } else if (w & 0xFF80_03E0) == 0xB200_03E0 {
                    // ORR Xd, XZR, #imm
                    let n = ((w >> 22) & 1) as u8;
                    let immr = ((w >> 16) & 0x3F) as u8;
                    let imms = ((w >> 10) & 0x3F) as u8;
                    acc = decode_bitmask_imm(n, immr, imms, true).unwrap();
                } else {
                    panic!("unexpected instruction in mov_imm64: {w:#010x}");
                }
            }
            acc
        }

        let cases: &[(u64, usize)] = &[
            (0, 1),
            (1, 1),
            (0xFFFF, 1),
            (0x1234_0000_0000_0000, 1),
            (u64::MAX, 1),
            (!0x1234u64, 1),
            (0xFFFF_FFFF_0000_FFFF, 1),
            (0x5555_5555_5555_5555, 1), // bitmask ORR
            (0x00FF_00FF_00FF_00FF, 1), // bitmask ORR
            (0x0000_FFFF_FFFF_0000, 1), // bitmask ORR
            (0x1234_5678, 2),
            (0xFFFF_FFFF_1234_5678, 2),
            (0x0001_0002_0003_0000, 3),
            (0xFFFF_1234_5678_9ABC, 3),
            (0x0123_4567_89AB_CDEF, 4),
        ];

        for &(val, expected_len) in cases {
            let seq = mov_imm64(X(5), val).unwrap();
            assert_eq!(seq.len(), expected_len, "len mismatch for {val:#018x}");
            assert_eq!(eval_mov_seq(&seq), val, "eval mismatch for {val:#018x}");
        }

        assert_eq!(mov_imm64(SP, 1), Err(EncodeError::RegisterClass));
        assert_eq!(mov_imm64(X(31), 1), Err(EncodeError::InvalidRegister));
        assert_eq!(mov_imm64(W(0), 1), Err(EncodeError::RegisterClass));
    }

    #[test]
    fn dp_error_checks() {
        assert_eq!(add_imm(X(0), SP, 0x1000, false), Err(EncodeError::ImmediateOutOfRange));
        assert_eq!(add_imm(X(0), XZR, 1, false), Err(EncodeError::RegisterClass));
        assert_eq!(adds_imm(SP, X(0), 1, false), Err(EncodeError::RegisterClass));
        assert!(adds_imm(XZR, SP, 1, false).is_ok());
        assert!(add_imm(W(0), WSP, 16, false).is_ok());
        assert_eq!(add_imm(W(0), SP, 16, false), Err(EncodeError::RegisterClass));

        assert_eq!(movz(W(0), 1, 32), Err(EncodeError::InvalidShift));
        assert_eq!(movz(X(0), 1, 8), Err(EncodeError::InvalidShift));

        assert_eq!(add_shifted(X(0), X(1), X(2), Shift::Ror, 0), Err(EncodeError::InvalidShift));
        assert_eq!(add_shifted(W(0), W(1), W(2), Shift::Lsl, 32), Err(EncodeError::InvalidShift));
        assert_eq!(add_ext(X(0), SP, X(1), Extend::Uxtw, 0), Err(EncodeError::RegisterClass));
        assert!(add_ext(X(0), SP, W(1), Extend::Uxtw, 4).is_ok());
        assert_eq!(add_ext(X(0), SP, W(1), Extend::Uxtw, 5), Err(EncodeError::InvalidShift));

        assert_eq!(adr(X(0), 1 << 20), Err(EncodeError::ImmediateOutOfRange));
        assert_eq!(adrp(X(0), 4), Err(EncodeError::MisalignedImmediate));
        assert!(adrp(X(0), 4096).is_ok());

        assert_eq!(smulh(W(0), W(1), W(2)), Err(EncodeError::RegisterClass));
        assert_eq!(mrs(X(0), SysReg::new(1, 0, 0, 0, 0)), Err(EncodeError::InvalidSysReg));
        assert_eq!(mrs_nzcv(X(0)).unwrap(), 0xD53B_4200);
        assert_eq!(msr_nzcv(X(0)).unwrap(), 0xD51B_4200);
    }
}

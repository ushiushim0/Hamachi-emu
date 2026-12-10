//! Branch instruction encoders and PC-relative branch patcher.
//!
//! ARM ARM encoding classes covered (C4.1.65 Branches, Exception Generating and System):
//! - Unconditional branch (immediate): `B`, `BL`
//! - Conditional branch (immediate): `B.cond`
//! - Compare and branch (immediate): `CBZ`, `CBNZ`
//! - Test and branch (immediate): `TBZ`, `TBNZ`
//! - Unconditional branch (register): `BR`, `BLR`, `RET`
//! - Utility: [`patch_branch`] to rewrite the signed byte offset of any PC-relative branch.

use crate::error::EncodeError;
use crate::reg::{Reg, LR};
use crate::types::Cond;

#[inline]
fn encode_branch_imm(offset: i64, bits: u32) -> Result<u32, EncodeError> {
    if (offset & 3) != 0 {
        return Err(EncodeError::MisalignedImmediate);
    }
    let words = offset >> 2;
    let min = -(1i64 << (bits - 1));
    let max = (1i64 << (bits - 1)) - 1;
    if words < min || words > max {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let mask = (1u32 << bits) - 1;
    Ok((words as u32) & mask)
}

/// `B <label>` (signed 4-byte-aligned byte offset in `±128 MiB`).
///
/// ARM ARM C4.1.65: Unconditional branch (immediate).
pub fn b(offset: i64) -> Result<u32, EncodeError> {
    let imm26 = encode_branch_imm(offset, 26)?;
    Ok(0x1400_0000 | imm26)
}

/// `BL <label>` (signed 4-byte-aligned byte offset in `±128 MiB`).
///
/// ARM ARM C4.1.65: Unconditional branch (immediate).
pub fn bl(offset: i64) -> Result<u32, EncodeError> {
    let imm26 = encode_branch_imm(offset, 26)?;
    Ok(0x9400_0000 | imm26)
}

/// `B.<cond> <label>` (signed 4-byte-aligned byte offset in `±1 MiB`).
///
/// ARM ARM C4.1.65: Conditional branch (immediate).
pub fn b_cond(cond: Cond, offset: i64) -> Result<u32, EncodeError> {
    let imm19 = encode_branch_imm(offset, 19)?;
    Ok(0x5400_0000 | (imm19 << 5) | cond.bits())
}

fn encode_cbz(nonzero: bool, rt: Reg, offset: i64) -> Result<u32, EncodeError> {
    let (is_64, rt_code) = rt.encode_gp_zr()?;
    let imm19 = encode_branch_imm(offset, 19)?;
    let sf = u32::from(is_64);
    let op = u32::from(nonzero);
    Ok((sf << 31) | (0b011010 << 25) | (op << 24) | (imm19 << 5) | rt_code)
}

/// `CBZ <Xt|Wt>, <label>` (signed 4-byte-aligned byte offset in `±1 MiB`).
///
/// ARM ARM C4.1.65: Compare and branch (immediate).
pub fn cbz(rt: impl Into<Reg>, offset: i64) -> Result<u32, EncodeError> {
    encode_cbz(false, rt.into(), offset)
}

/// `CBNZ <Xt|Wt>, <label>` (signed 4-byte-aligned byte offset in `±1 MiB`).
///
/// ARM ARM C4.1.65: Compare and branch (immediate).
pub fn cbnz(rt: impl Into<Reg>, offset: i64) -> Result<u32, EncodeError> {
    encode_cbz(true, rt.into(), offset)
}

fn encode_tbz(nonzero: bool, rt: Reg, bit: u8, offset: i64) -> Result<u32, EncodeError> {
    let (is_64, rt_code) = rt.encode_gp_zr()?;
    let max_bit = if is_64 { 63 } else { 31 };
    if bit > max_bit {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    let imm14 = encode_branch_imm(offset, 14)?;
    let b5 = ((bit >> 5) & 1) as u32;
    let b40 = (bit & 0x1F) as u32;
    let op = u32::from(nonzero);
    Ok((b5 << 31) | (0b011011 << 25) | (op << 24) | (b40 << 19) | (imm14 << 5) | rt_code)
}

/// `TBZ <Xt|Wt>, #<bit>, <label>` (signed 4-byte-aligned byte offset in `±32 KiB`).
///
/// ARM ARM C4.1.65: Test and branch (immediate).
pub fn tbz(rt: impl Into<Reg>, bit: u8, offset: i64) -> Result<u32, EncodeError> {
    encode_tbz(false, rt.into(), bit, offset)
}

/// `TBNZ <Xt|Wt>, #<bit>, <label>` (signed 4-byte-aligned byte offset in `±32 KiB`).
///
/// ARM ARM C4.1.65: Test and branch (immediate).
pub fn tbnz(rt: impl Into<Reg>, bit: u8, offset: i64) -> Result<u32, EncodeError> {
    encode_tbz(true, rt.into(), bit, offset)
}

/// `BR <Xn>`.
///
/// ARM ARM C4.1.65: Unconditional branch (register).
pub fn br(rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rn_code = rn.into().encode_x_zr()?;
    Ok(0xD61F_0000 | (rn_code << 5))
}

/// `BLR <Xn>`.
///
/// ARM ARM C4.1.65: Unconditional branch (register).
pub fn blr(rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rn_code = rn.into().encode_x_zr()?;
    Ok(0xD63F_0000 | (rn_code << 5))
}

/// `RET <Xn>`.
///
/// ARM ARM C4.1.65: Unconditional branch (register).
pub fn ret(rn: impl Into<Reg>) -> Result<u32, EncodeError> {
    let rn_code = rn.into().encode_x_zr()?;
    Ok(0xD65F_0000 | (rn_code << 5))
}

/// `RET` (defaults to `X30`/`LR`).
///
/// ARM ARM C4.1.65: Unconditional branch (register).
pub fn ret_lr() -> u32 {
    0xD65F_0000 | ((LR.0 as u32) << 5)
}

/// Rewrite the PC-relative signed byte offset of an encoded `B`, `BL`, `B.cond`,
/// `CBZ`, `CBNZ`, `TBZ`, or `TBNZ` instruction while preserving all other fields.
///
/// Returns `Err(EncodeError::NotAPcRelBranch)` if `word` is not one of those
/// encodings, or `Err(EncodeError::MisalignedImmediate | ImmediateOutOfRange)`
/// if `new_offset` does not fit.
pub fn patch_branch(word: u32, new_offset: i64) -> Result<u32, EncodeError> {
    if (word & 0x7C00_0000) == 0x1400_0000 {
        // B / BL: imm26 at [25:0]
        let imm26 = encode_branch_imm(new_offset, 26)?;
        Ok((word & !0x03FF_FFFF) | imm26)
    } else if (word & 0xFF00_0010) == 0x5400_0000 {
        // B.cond: imm19 at [23:5]
        let imm19 = encode_branch_imm(new_offset, 19)?;
        Ok((word & !(0x7FFFF << 5)) | (imm19 << 5))
    } else if (word & 0x7E00_0000) == 0x3400_0000 {
        // CBZ / CBNZ: imm19 at [23:5]
        let imm19 = encode_branch_imm(new_offset, 19)?;
        Ok((word & !(0x7FFFF << 5)) | (imm19 << 5))
    } else if (word & 0x7E00_0000) == 0x3600_0000 {
        // TBZ / TBNZ: imm14 at [18:5]
        let imm14 = encode_branch_imm(new_offset, 14)?;
        Ok((word & !(0x3FFF << 5)) | (imm14 << 5))
    } else {
        Err(EncodeError::NotAPcRelBranch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::{SP, W, X};

    #[test]
    fn branch_bounds_and_patching() {
        assert_eq!(b(2), Err(EncodeError::MisalignedImmediate));
        assert_eq!(b(1 << 27), Err(EncodeError::ImmediateOutOfRange));
        assert!(b(-(1 << 27)).is_ok());
        assert!(b((1 << 27) - 4).is_ok());

        assert_eq!(b_cond(Cond::Eq, 1 << 20), Err(EncodeError::ImmediateOutOfRange));
        assert!(b_cond(Cond::Ne, -(1 << 20)).is_ok());

        assert_eq!(tbz(W(0), 32, 0), Err(EncodeError::ImmediateOutOfRange));
        assert!(tbz(X(0), 63, -32768).is_ok());
        assert_eq!(tbz(X(0), 0, 32768), Err(EncodeError::ImmediateOutOfRange));

        assert_eq!(br(SP), Err(EncodeError::RegisterClass));
        assert_eq!(ret_lr(), 0xD65F_03C0);

        // patch_branch across all 4 PC-relative forms
        assert_eq!(patch_branch(b(0).unwrap(), -128).unwrap(), b(-128).unwrap());
        assert_eq!(patch_branch(bl(0).unwrap(), 4096).unwrap(), bl(4096).unwrap());
        assert_eq!(
            patch_branch(b_cond(Cond::Gt, 0).unwrap(), -64).unwrap(),
            b_cond(Cond::Gt, -64).unwrap()
        );
        assert_eq!(
            patch_branch(cbnz(X(7), 0).unwrap(), 1024).unwrap(),
            cbnz(X(7), 1024).unwrap()
        );
        assert_eq!(
            patch_branch(tbnz(X(3), 42, 0).unwrap(), -512).unwrap(),
            tbnz(X(3), 42, -512).unwrap()
        );
        // Non-branch rejected
        assert_eq!(patch_branch(0xD503_201F, 4), Err(EncodeError::NotAPcRelBranch));
        // Out of range for TBZ rejected
        assert_eq!(
            patch_branch(tbz(X(0), 0, 0).unwrap(), 65536),
            Err(EncodeError::ImmediateOutOfRange)
        );
    }
}

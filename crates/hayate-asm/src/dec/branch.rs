//! Branch decoder (ARM ARM C4.1.65).
//!
//! Covers:
//! - Unconditional branch (immediate): `B`, `BL`
//! - Conditional branch (immediate): `B.cond`
//! - Compare and branch (immediate): `CBZ`, `CBNZ`
//! - Test and branch (immediate): `TBZ`, `TBNZ`
//! - Unconditional branch (register): `BR`, `BLR`, `RET`,
//!   `BRAA`/`BRAB`/`BRAAZ`/`BRABZ`, `BLRAA`/`BLRAB`/`BLRAAZ`/`BLRABZ`, `RETAA`/`RETAB`
//! - Dispatches `ERET`/`ERETAA`/`ERETAB` (which share `1101011` with register branches)
//!   to [`Insn::Sys`].

use crate::dec::sys::{EretPac, SysOp};
use crate::dec::{sign_extend, Insn};
use crate::types::Cond;

/// Pointer authentication mode for indirect branches and returns.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PacAuth {
    /// Unauthenticated (`BR`, `BLR`, `RET`).
    None,
    /// Authenticated with Key A and zero modifier (`BRAAZ`, `BLRAAZ`) or `SP` (`RETAA`).
    KeyAZ,
    /// Authenticated with Key B and zero modifier (`BRABZ`, `BLRABZ`) or `SP` (`RETAB`).
    KeyBZ,
    /// Authenticated with Key A and register modifier `Rm` (`0..=31`, `31 = SP`; `BRAA`, `BLRAA`).
    KeyA(u8),
    /// Authenticated with Key B and register modifier `Rm` (`0..=31`, `31 = SP`; `BRAB`, `BLRAB`).
    KeyB(u8),
}

/// Decoded AArch64 branch instruction.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BranchOp {
    /// `B <label>` (`offset` in signed bytes).
    B { offset: i64 },
    /// `BL <label>` (`offset` in signed bytes).
    Bl { offset: i64 },
    /// `B.<cond> <label>` (`offset` in signed bytes).
    BCond { cond: Cond, offset: i64 },
    /// `CBZ` / `CBNZ <Xt|Wt>, <label>` (`offset` in signed bytes).
    Cbz {
        rt: u8,
        is_64: bool,
        nonzero: bool,
        offset: i64,
    },
    /// `TBZ` / `TBNZ <Xt|Wt>, #<bit>, <label>` (`offset` in signed bytes).
    Tbz {
        rt: u8,
        bit: u8,
        nonzero: bool,
        offset: i64,
    },
    /// `BR` / `BRAA` / `BRAB` / `BRAAZ` / `BRABZ`.
    Br { rn: u8, pac: PacAuth },
    /// `BLR` / `BLRAA` / `BLRAB` / `BLRAAZ` / `BLRABZ`.
    Blr { rn: u8, pac: PacAuth },
    /// `RET` / `RETAA` / `RETAB` (for `RETAA`/`RETAB`, `rn = 30`).
    Ret { rn: u8, pac: PacAuth },
}

/// Decode PC-relative branch encodings (`bits[31:26]` in `000101`, `100101`, `010101`, `001101`, `101101`).
///
/// ARM ARM C4.1.65: Unconditional/Conditional/Compare/Test branch (immediate).
pub(crate) fn decode_pc_rel(word: u32) -> Insn {
    let bits31_26 = word >> 26;
    match bits31_26 {
        0b000101 => {
            let offset = sign_extend(word & 0x03FF_FFFF, 26) << 2;
            Insn::Branch(BranchOp::B { offset })
        }
        0b100101 => {
            let offset = sign_extend(word & 0x03FF_FFFF, 26) << 2;
            Insn::Branch(BranchOp::Bl { offset })
        }
        0b010101 => {
            // Conditional branch (immediate): bits[25:24] == 00, bit[4] == 0
            if ((word >> 24) & 0b11) != 0 || ((word >> 4) & 1) != 0 {
                return Insn::Undefined;
            }
            let offset = sign_extend((word >> 5) & 0x7FFFF, 19) << 2;
            let cond = Cond::from_bits((word & 0xF) as u8);
            Insn::Branch(BranchOp::BCond { cond, offset })
        }
        0b001101 | 0b101101 => {
            let is_tbz = ((word >> 25) & 1) != 0;
            let nonzero = ((word >> 24) & 1) != 0;
            let rt = (word & 0x1F) as u8;
            if !is_tbz {
                let is_64 = (word >> 31) != 0;
                let offset = sign_extend((word >> 5) & 0x7FFFF, 19) << 2;
                Insn::Branch(BranchOp::Cbz {
                    rt,
                    is_64,
                    nonzero,
                    offset,
                })
            } else {
                let b5 = ((word >> 31) & 1) as u8;
                let b40 = ((word >> 19) & 0x1F) as u8;
                let bit = (b5 << 5) | b40;
                let offset = sign_extend((word >> 5) & 0x3FFF, 14) << 2;
                Insn::Branch(BranchOp::Tbz {
                    rt,
                    bit,
                    nonzero,
                    offset,
                })
            }
        }
        _ => Insn::Undefined,
    }
}

/// Decode Unconditional branch (register), PAC branches, and `ERET`/`ERETAA`/`ERETAB`.
///
/// Entry condition: `bits[31:25] == 0b1101011`.
/// ARM ARM C4.1.65: Unconditional branch (register).
pub(crate) fn decode_reg_or_eret(word: u32) -> Insn {
    // Fixed bit 25 is guaranteed 1 since bits[25:24] is 10 or 11.
    let opc = (word >> 21) & 0xF; // bits[24:21]: Z:op_hi:op_lo
    let op2 = (word >> 16) & 0x1F;
    let op3 = (word >> 10) & 0x3F;
    let rn = ((word >> 5) & 0x1F) as u8;
    let op4 = (word & 0x1F) as u8;

    if op2 != 0b11111 {
        return Insn::Undefined;
    }

    match opc {
        // BR / BRAAZ / BRABZ
        0b0000 => match (op3, op4) {
            (0b000000, 0b00000) => Insn::Branch(BranchOp::Br {
                rn,
                pac: PacAuth::None,
            }),
            (0b000010, 0b11111) => Insn::Branch(BranchOp::Br {
                rn,
                pac: PacAuth::KeyAZ,
            }),
            (0b000011, 0b11111) => Insn::Branch(BranchOp::Br {
                rn,
                pac: PacAuth::KeyBZ,
            }),
            _ => Insn::Undefined,
        },
        // BLR / BLRAAZ / BLRABZ
        0b0001 => match (op3, op4) {
            (0b000000, 0b00000) => Insn::Branch(BranchOp::Blr {
                rn,
                pac: PacAuth::None,
            }),
            (0b000010, 0b11111) => Insn::Branch(BranchOp::Blr {
                rn,
                pac: PacAuth::KeyAZ,
            }),
            (0b000011, 0b11111) => Insn::Branch(BranchOp::Blr {
                rn,
                pac: PacAuth::KeyBZ,
            }),
            _ => Insn::Undefined,
        },
        // RET / RETAA / RETAB
        0b0010 => match (op3, rn, op4) {
            (0b000000, _, 0b00000) => Insn::Branch(BranchOp::Ret {
                rn,
                pac: PacAuth::None,
            }),
            (0b000010, 31, 0b11111) => Insn::Branch(BranchOp::Ret {
                rn: 30,
                pac: PacAuth::KeyAZ,
            }),
            (0b000011, 31, 0b11111) => Insn::Branch(BranchOp::Ret {
                rn: 30,
                pac: PacAuth::KeyBZ,
            }),
            _ => Insn::Undefined,
        },
        // ERET / ERETAA / ERETAB
        0b0100 => match (op3, rn, op4) {
            (0b000000, 31, 0b00000) => Insn::Sys(SysOp::Eret { pac: EretPac::None }),
            (0b000010, 31, 0b11111) => Insn::Sys(SysOp::Eret { pac: EretPac::KeyA }),
            (0b000011, 31, 0b11111) => Insn::Sys(SysOp::Eret { pac: EretPac::KeyB }),
            _ => Insn::Undefined,
        },
        // BRAA / BRAB (Z = 1, op4 = Rm|SP)
        0b1000 => match op3 {
            0b000010 => Insn::Branch(BranchOp::Br {
                rn,
                pac: PacAuth::KeyA(op4),
            }),
            0b000011 => Insn::Branch(BranchOp::Br {
                rn,
                pac: PacAuth::KeyB(op4),
            }),
            _ => Insn::Undefined,
        },
        // BLRAA / BLRAB (Z = 1, op4 = Rm|SP)
        0b1001 => match op3 {
            0b000010 => Insn::Branch(BranchOp::Blr {
                rn,
                pac: PacAuth::KeyA(op4),
            }),
            0b000011 => Insn::Branch(BranchOp::Blr {
                rn,
                pac: PacAuth::KeyB(op4),
            }),
            _ => Insn::Undefined,
        },
        _ => Insn::Undefined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dec::decode;

    #[test]
    fn decode_pac_branches_and_unallocated() {
        // RETAA = 0xD65F0BFF, RETAB = 0xD65F0FFF
        assert_eq!(
            decode(0xD65F_0BFF),
            Insn::Branch(BranchOp::Ret {
                rn: 30,
                pac: PacAuth::KeyAZ
            })
        );
        assert_eq!(
            decode(0xD65F_0FFF),
            Insn::Branch(BranchOp::Ret {
                rn: 30,
                pac: PacAuth::KeyBZ
            })
        );
        // BRAAZ X8 = 0xD61F091F, BRAB X8, SP = 0xD71F0D1F
        assert_eq!(
            decode(0xD61F_091F),
            Insn::Branch(BranchOp::Br {
                rn: 8,
                pac: PacAuth::KeyAZ
            })
        );
        assert_eq!(
            decode(0xD71F_0D1F),
            Insn::Branch(BranchOp::Br {
                rn: 8,
                pac: PacAuth::KeyB(31)
            })
        );
        // BLRAA X1, X2 = 0xD73F0822
        assert_eq!(
            decode(0xD73F_0822),
            Insn::Branch(BranchOp::Blr {
                rn: 1,
                pac: PacAuth::KeyA(2)
            })
        );
        // Unallocated B.cond with o0=1
        assert_eq!(decode(0x5400_0010), Insn::Undefined);
        // Unallocated BR with op2 != 31
        assert_eq!(decode(0xD600_0000), Insn::Undefined);
        // Unallocated RETAA with rn != 31
        assert_eq!(decode(0xD65F_081F), Insn::Undefined);
    }
}

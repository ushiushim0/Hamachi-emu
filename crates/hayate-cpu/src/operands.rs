//! Which register fields of a copied (data-processing or SIMD&FP) instruction name general-purpose
//! registers, so the translator can rewrite those naming guest x16/x17/x18/x27/x28 (docs/CPU.md).
//! Follows the A64 encoding index; ported from Henge's core/operands.c.

pub const RD: u32 = 1 << 0;
pub const RN: u32 = 1 << 1;
pub const RM: u32 = 1 << 2;
pub const RA: u32 = 1 << 3;
/// Register 31 in this field is SP rather than the zero register.
pub const RD_SP: u32 = 1 << 4;
pub const RN_SP: u32 = 1 << 5;

/// The four fields: Rd 4:0, Rn 9:5, Rm 20:16, Ra 14:10.
pub const FIELDS: [(u32, u32); 4] = [(RD, 0), (RN, 5), (RM, 16), (RA, 10)];

pub fn field(insn: u32, shift: u32) -> u8 {
    ((insn >> shift) & 0x1f) as u8
}

pub fn set_field(insn: u32, shift: u32, reg: u8) -> u32 {
    (insn & !(0x1f << shift)) | (((reg & 0x1f) as u32) << shift)
}

fn dp_immediate(insn: u32) -> u32 {
    match (insn >> 23) & 7 {
        2 => {
            // add/sub (immediate): Rn is SP, Rd is SP unless flags are set
            let s = (insn >> 29) & 1;
            RD | RN | RN_SP | if s == 1 { 0 } else { RD_SP }
        }
        4 => {
            // logical (immediate): Rd is SP unless ANDS
            let opc = (insn >> 29) & 3;
            RD | RN | if opc == 3 { 0 } else { RD_SP }
        }
        5 => RD,            // move wide
        6 => RD | RN,       // bitfield
        7 => RD | RN | RM,  // extract
        _ => 0,             // PC-relative addressing is the translator's own case
    }
}

fn dp_register(insn: u32) -> u32 {
    let op1 = (insn >> 28) & 1;
    let op2 = (insn >> 21) & 0xf;
    if op1 == 0 {
        if op2 & 0x9 == 0x9 {
            // add/sub (extended register)
            let s = (insn >> 29) & 1;
            return RD | RN | RM | RN_SP | if s == 1 { 0 } else { RD_SP };
        }
        return RD | RN | RM; // logical / add-sub (shifted register)
    }
    if op2 == 0x2 {
        // conditional compare: Rm is an immediate when bit 11 is set
        return RN | if (insn >> 11) & 1 == 1 { 0 } else { RM };
    }
    if op2 == 0x6 && (insn >> 30) & 1 == 1 {
        return RD | RN; // data processing (1 source)
    }
    if op2 & 0x8 != 0 {
        return RD | RN | RM | RA; // data processing (3 source)
    }
    if op2 == 0 && (insn >> 10) & 0x3f != 0 {
        return RN; // RMIF, SETF8, SETF16
    }
    RD | RN | RM // add/sub with carry, conditional select, 2 source
}

fn simd_fp(insn: u32) -> u32 {
    // Conversion between floating-point and integer.
    if insn & 0x5f20_fc00 == 0x1e20_0000 {
        let opcode = (insn >> 16) & 7;
        return if matches!(opcode, 2 | 3 | 7) { RN } else { RD };
    }
    // Conversion between floating-point and fixed-point.
    if insn & 0x5f20_0000 == 0x1e00_0000 {
        let opcode = (insn >> 16) & 7;
        return if matches!(opcode, 2 | 3) { RN } else { RD };
    }
    // Advanced SIMD copy: DUP (general), INS (general), SMOV, UMOV.
    if insn & 0x9fe0_8400 == 0x0e00_0400 {
        let imm4 = (insn >> 11) & 0xf;
        let op = (insn >> 29) & 1;
        if op == 0 && (imm4 == 1 || imm4 == 3) {
            return RN;
        }
        if op == 0 && (imm4 == 5 || imm4 == 7) {
            return RD;
        }
    }
    0
}

/// The general-purpose register fields of an instruction the translator copies.
pub fn gpr_fields(insn: u32) -> u32 {
    let op0 = (insn >> 25) & 0xf;
    if op0 & 0xe == 0x8 {
        dp_immediate(insn)
    } else if op0 & 0x7 == 0x5 {
        dp_register(insn)
    } else if op0 & 0x7 == 0x7 {
        simd_fp(insn)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_encodings() {
        // add x0, x1, #16  (91004020)
        assert_eq!(gpr_fields(0x9100_4020), RD | RN | RN_SP | RD_SP);
        // adds x0, x1, #16  (b1004020): Rd is XZR-capable
        assert_eq!(gpr_fields(0xb100_4020), RD | RN | RN_SP);
        // madd x0, x1, x2, x3 (9b020c20)
        assert_eq!(gpr_fields(0x9b02_0c20), RD | RN | RM | RA);
        // movz x5, #1 (d2800025)
        assert_eq!(gpr_fields(0xd280_0025), RD);
        // ccmp x1, #3, #0, eq (fa430820): Rm is an immediate
        assert_eq!(gpr_fields(0xfa43_0820), RN);
        // fmov d0, x1 (9e670020): reads Rn
        assert_eq!(gpr_fields(0x9e67_0020), RN);
        // umov w0, v1.s[1] (0e0c3c20): writes Rd
        assert_eq!(gpr_fields(0x0e0c_3c20), RD);
        // b #0 (14000000): not a copied group
        assert_eq!(gpr_fields(0x1400_0000), 0);
    }

    #[test]
    fn fields_round_trip() {
        let i = 0x9b02_0c20;
        assert_eq!(field(i, 0), 0);
        assert_eq!(field(i, 5), 1);
        assert_eq!(field(i, 16), 2);
        assert_eq!(field(i, 10), 3);
        let j = set_field(i, 16, 17);
        assert_eq!(field(j, 16), 17);
        assert_eq!(set_field(j, 16, 2), i);
    }
}

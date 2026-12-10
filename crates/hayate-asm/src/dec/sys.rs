//! System and exception-generation decoder (ARM ARM C4.1.65).
//!
//! Covers:
//! - Exception generation: `SVC`, `HVC`, `SMC`, `BRK`, `HLT`
//! - System register move: `MRS`, `MSR` (register)
//! - PSTATE: `MSR` (immediate: `SPSel`, `DAIFSet`, `DAIFClr`, `UAO`, `PAN`, `SSBS`, `DIT`, `TCO`)
//! - System instructions: `SYS`, `SYSL` (`DC`, `IC`, `AT`, `TLBI`, etc.)
//! - Hints: `HINT #imm7` (identifying `NOP`, `YIELD`, `WFE`, `WFI`, `SEV`, `SEVL`,
//!   PAC hints `PACIASP`/`AUTIASP`/etc., `BTI`, `CSDB`, `ESB`, etc.)
//! - Barriers: `CLREX`, `DMB`, `DSB`, `ISB`, `SB`
//! - Exception return: `ERET`, `ERETAA`, `ERETAB` (dispatched from `dec::branch`)

use crate::dec::Insn;
use crate::types::{BarrierOp, BtiTarget, SysReg};

/// PSTATE field targeted by `MSR <pstatefield>, #imm4`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PStateField {
    SpSel,
    DaifSet,
    DaifClr,
    Uao,
    Pan,
    Ssbs,
    Dit,
    Tco,
}

/// Architectural hint classification for `HINT #imm7`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HintKind {
    Nop,
    Yield,
    Wfe,
    Wfi,
    Sev,
    Sevl,
    Dgh,
    Xpaclri,
    Pacia1716,
    Pacib1716,
    Autia1716,
    Autib1716,
    Esb,
    PsbCsync,
    TsbCsync,
    Csdb,
    Paciaz,
    Paciasp,
    Pacibz,
    Pacibsp,
    Autiaz,
    Autiasp,
    Autibz,
    Autibsp,
    Bti(BtiTarget),
    Other,
}

impl HintKind {
    /// Classify a 7-bit hint immediate (`CRm:op2`).
    pub const fn from_imm7(imm7: u8) -> Self {
        match imm7 {
            0 => Self::Nop,
            1 => Self::Yield,
            2 => Self::Wfe,
            3 => Self::Wfi,
            4 => Self::Sev,
            5 => Self::Sevl,
            6 => Self::Dgh,
            7 => Self::Xpaclri,
            8 => Self::Pacia1716,
            10 => Self::Pacib1716,
            12 => Self::Autia1716,
            14 => Self::Autib1716,
            16 => Self::Esb,
            17 => Self::PsbCsync,
            18 => Self::TsbCsync,
            20 => Self::Csdb,
            24 => Self::Paciaz,
            25 => Self::Paciasp,
            26 => Self::Pacibz,
            27 => Self::Pacibsp,
            28 => Self::Autiaz,
            29 => Self::Autiasp,
            30 => Self::Autibz,
            31 => Self::Autibsp,
            32 => Self::Bti(BtiTarget::None),
            34 => Self::Bti(BtiTarget::C),
            36 => Self::Bti(BtiTarget::J),
            38 => Self::Bti(BtiTarget::Jc),
            _ => Self::Other,
        }
    }
}

/// Barrier instruction kind.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BarrierKind {
    Dmb,
    Dsb,
    Isb,
    Sb,
}

/// Exception-generating instruction kind.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExceptionKind {
    Svc,
    Hvc,
    Smc,
    Brk,
    Hlt,
}

/// Pointer authentication mode for `ERET`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EretPac {
    None,
    KeyA,
    KeyB,
}

/// Decoded system or exception-generating instruction.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SysOp {
    /// `MRS Xt, <sysreg>`.
    Mrs { rt: u8, sysreg: SysReg },
    /// `MSR <sysreg>, Xt`.
    MsrReg { rt: u8, sysreg: SysReg },
    /// `MSR <pstatefield>, #imm4`.
    MsrImm { field: PStateField, imm4: u8 },
    /// `SYS #op1, Cn, Cm, #op2{, Xt}` (includes `DC`, `IC`, `AT`, `TLBI`).
    Sys {
        op1: u8,
        crn: u8,
        crm: u8,
        op2: u8,
        rt: u8,
    },
    /// `SYSL Xt, #op1, Cn, Cm, #op2`.
    Sysl {
        op1: u8,
        crn: u8,
        crm: u8,
        op2: u8,
        rt: u8,
    },
    /// `HINT #imm7`.
    Hint { imm7: u8, kind: HintKind },
    /// `CLREX {#crm}`.
    Clrex { crm: u8 },
    /// `DMB` / `DSB` / `ISB` / `SB`.
    Barrier { kind: BarrierKind, op: BarrierOp },
    /// `SVC` / `HVC` / `SMC` / `BRK` / `HLT #imm16`.
    Exception { kind: ExceptionKind, imm16: u16 },
    /// `ERET` / `ERETAA` / `ERETAB`.
    Eret { pac: EretPac },
}

/// Decode Exception generation (`bits[31:24] == 0b11010100`).
///
/// ARM ARM C4.1.65: Exception generation.
pub(crate) fn decode_exception(word: u32) -> Insn {
    let op2 = (word >> 2) & 0b111;
    if op2 != 0 {
        return Insn::Undefined;
    }
    let opc = (word >> 21) & 0b111;
    let ll = word & 0b11;
    let imm16 = ((word >> 5) & 0xFFFF) as u16;
    let kind = match (opc, ll) {
        (0b000, 0b01) => ExceptionKind::Svc,
        (0b000, 0b10) => ExceptionKind::Hvc,
        (0b000, 0b11) => ExceptionKind::Smc,
        (0b001, 0b00) => ExceptionKind::Brk,
        (0b010, 0b00) => ExceptionKind::Hlt,
        _ => return Insn::Undefined,
    };
    Insn::Sys(SysOp::Exception { kind, imm16 })
}

/// Decode System instructions (`bits[31:24] == 0b11010101`).
///
/// ARM ARM C4.1.65: System instructions, Hints, Barriers, PSTATE, System register move.
pub(crate) fn decode_system(word: u32) -> Insn {
    // bits[23:22] must be 00 for all allocated system instructions.
    if ((word >> 22) & 0b11) != 0 {
        return Insn::Undefined;
    }

    let l = ((word >> 21) & 1) != 0;
    let op0 = ((word >> 19) & 0b11) as u8;
    let op1 = ((word >> 16) & 0b111) as u8;
    let crn = ((word >> 12) & 0xF) as u8;
    let crm = ((word >> 8) & 0xF) as u8;
    let op2 = ((word >> 5) & 0b111) as u8;
    let rt = (word & 0x1F) as u8;

    match (l, op0) {
        // System register move: MSR / MRS (op0 = 2 or 3)
        (false, 2 | 3) => Insn::Sys(SysOp::MsrReg {
            rt,
            sysreg: SysReg::from_word(word),
        }),
        (true, 2 | 3) => Insn::Sys(SysOp::Mrs {
            rt,
            sysreg: SysReg::from_word(word),
        }),
        // SYS / SYSL (op0 = 1)
        (false, 1) => Insn::Sys(SysOp::Sys {
            op1,
            crn,
            crm,
            op2,
            rt,
        }),
        (true, 1) => Insn::Sys(SysOp::Sysl {
            op1,
            crn,
            crm,
            op2,
            rt,
        }),
        // L=0, op0=0: PSTATE (MSR imm), Hints, Barriers, FlagM
        (false, 0) => {
            if rt != 31 {
                return Insn::Undefined;
            }
            match (op1, crn) {
                // Hints: op1=011, CRn=0010, Rt=11111
                (0b011, 0b0010) => {
                    let imm7 = (crm << 3) | op2;
                    Insn::Sys(SysOp::Hint {
                        imm7,
                        kind: HintKind::from_imm7(imm7),
                    })
                }
                // Barriers: op1=011, CRn=0011, Rt=11111
                (0b011, 0b0011) => match op2 {
                    0b010 => Insn::Sys(SysOp::Clrex { crm }),
                    0b100 => Insn::Sys(SysOp::Barrier {
                        kind: BarrierKind::Dsb,
                        op: BarrierOp::from_raw(crm),
                    }),
                    0b101 => Insn::Sys(SysOp::Barrier {
                        kind: BarrierKind::Dmb,
                        op: BarrierOp::from_raw(crm),
                    }),
                    0b110 => Insn::Sys(SysOp::Barrier {
                        kind: BarrierKind::Isb,
                        op: BarrierOp::from_raw(crm),
                    }),
                    0b111 if crm == 0 => Insn::Sys(SysOp::Barrier {
                        kind: BarrierKind::Sb,
                        op: BarrierOp::from_raw(0),
                    }),
                    _ => Insn::Undefined,
                },
                // PSTATE / FlagM: CRn=0100, Rt=11111
                (_, 0b0100) => {
                    // FEAT_FlagM / FEAT_FlagM2: CFINV, XAFLAG, AXFLAG touch NZCV only.
                    if op1 == 0b000 && crm == 0 && matches!(op2, 0b000 | 0b001 | 0b010) {
                        return Insn::Plain;
                    }
                    let field = match (op1, op2) {
                        (0b000, 0b011) => PStateField::Uao,
                        (0b000, 0b100) => PStateField::Pan,
                        (0b000, 0b101) => PStateField::SpSel,
                        (0b011, 0b001) => PStateField::Ssbs,
                        (0b011, 0b010) => PStateField::Dit,
                        (0b011, 0b100) => PStateField::Tco,
                        (0b011, 0b110) => PStateField::DaifSet,
                        (0b011, 0b111) => PStateField::DaifClr,
                        _ => return Insn::Undefined,
                    };
                    Insn::Sys(SysOp::MsrImm { field, imm4: crm })
                }
                _ => Insn::Undefined,
            }
        }
        // L=1, op0=0: unallocated
        (true, 0) => Insn::Undefined,
        _ => Insn::Undefined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dec::decode;

    #[test]
    fn decode_sys_variants() {
        // PACIASP = 0xD503233F (imm7 = 25), AUTIASP = 0xD50323BF (imm7 = 29)
        assert_eq!(
            decode(0xD503_233F),
            Insn::Sys(SysOp::Hint {
                imm7: 25,
                kind: HintKind::Paciasp
            })
        );
        assert_eq!(
            decode(0xD503_23BF),
            Insn::Sys(SysOp::Hint {
                imm7: 29,
                kind: HintKind::Autiasp
            })
        );
        // SB = 0xD50330FF
        assert_eq!(
            decode(0xD503_30FF),
            Insn::Sys(SysOp::Barrier {
                kind: BarrierKind::Sb,
                op: BarrierOp(0)
            })
        );
        // CLREX = 0xD5033F5F (crm = 15)
        assert_eq!(decode(0xD503_3F5F), Insn::Sys(SysOp::Clrex { crm: 15 }));
        // MSR DAIFSet, #0xF = 0xD5034FDF
        assert_eq!(
            decode(0xD503_4FDF),
            Insn::Sys(SysOp::MsrImm {
                field: PStateField::DaifSet,
                imm4: 0xF
            })
        );
        // ERET / ERETAA / ERETAB
        assert_eq!(decode(0xD69F_03E0), Insn::Sys(SysOp::Eret { pac: EretPac::None }));
        assert_eq!(decode(0xD69F_0BFF), Insn::Sys(SysOp::Eret { pac: EretPac::KeyA }));
        assert_eq!(decode(0xD69F_0FFF), Insn::Sys(SysOp::Eret { pac: EretPac::KeyB }));
        // CFINV is Plain
        assert_eq!(decode(0xD500_401F), Insn::Plain);
        // Unallocated system encodings
        assert_eq!(decode(0xD540_0000), Insn::Undefined);
        assert_eq!(decode(0xD520_0000), Insn::Undefined);
        assert_eq!(decode(0xD503_31FF), Insn::Undefined); // SB with crm != 0
        assert_eq!(decode(0xD400_0000), Insn::Undefined); // LL=00, opc=000
    }
}

//! Shared architectural enums and descriptors used by both encoder and decoder.

use crate::error::EncodeError;

/// AArch64 condition codes (`cond[3:0]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Cond {
    /// Equal (`Z == 1`).
    Eq = 0b0000,
    /// Not equal (`Z == 0`).
    Ne = 0b0001,
    /// Carry set / unsigned higher or same (`C == 1`).
    Cs = 0b0010,
    /// Carry clear / unsigned lower (`C == 0`).
    Cc = 0b0011,
    /// Minus / negative (`N == 1`).
    Mi = 0b0100,
    /// Plus / positive or zero (`N == 0`).
    Pl = 0b0101,
    /// Overflow (`V == 1`).
    Vs = 0b0110,
    /// No overflow (`V == 0`).
    Vc = 0b0111,
    /// Unsigned higher (`C == 1 && Z == 0`).
    Hi = 0b1000,
    /// Unsigned lower or same (`C == 0 || Z == 1`).
    Ls = 0b1001,
    /// Signed greater than or equal (`N == V`).
    Ge = 0b1010,
    /// Signed less than (`N != V`).
    Lt = 0b1011,
    /// Signed greater than (`Z == 0 && N == V`).
    Gt = 0b1100,
    /// Signed less than or equal (`Z == 1 || N != V`).
    Le = 0b1101,
    /// Always.
    Al = 0b1110,
    /// Always (unconditional alias, encoded as `1111`).
    Nv = 0b1111,
}

impl Cond {
    /// Unsigned higher or same (alias of [`Cond::Cs`]).
    pub const HS: Self = Self::Cs;
    /// Unsigned lower (alias of [`Cond::Cc`]).
    pub const LO: Self = Self::Cc;

    /// Decode from a 4-bit condition field (`0..=15`).
    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0xF {
            0b0000 => Self::Eq,
            0b0001 => Self::Ne,
            0b0010 => Self::Cs,
            0b0011 => Self::Cc,
            0b0100 => Self::Mi,
            0b0101 => Self::Pl,
            0b0110 => Self::Vs,
            0b0111 => Self::Vc,
            0b1000 => Self::Hi,
            0b1001 => Self::Ls,
            0b1010 => Self::Ge,
            0b1011 => Self::Lt,
            0b1100 => Self::Gt,
            0b1101 => Self::Le,
            0b1110 => Self::Al,
            _ => Self::Nv,
        }
    }

    /// Raw 4-bit encoding.
    #[inline]
    pub const fn bits(self) -> u32 {
        self as u32
    }

    /// Invert the condition (flips bit 0; keeps `Al`/`Nv` as-is).
    #[inline]
    pub const fn invert(self) -> Self {
        let b = self as u8;
        if b >= 0b1110 {
            self
        } else {
            Self::from_bits(b ^ 1)
        }
    }
}

/// Shift type for shifted-register data processing (`shift[23:22]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Shift {
    Lsl = 0b00,
    Lsr = 0b01,
    Asr = 0b10,
    Ror = 0b11,
}

impl Shift {
    #[inline]
    pub const fn bits(self) -> u32 {
        self as u32
    }
}

/// Extend type for extended-register add/subtract (`option[15:13]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Extend {
    Uxtb = 0b000,
    Uxth = 0b001,
    Uxtw = 0b010,
    Uxtx = 0b011,
    Sxtb = 0b100,
    Sxth = 0b101,
    Sxtw = 0b110,
    Sxtx = 0b111,
}

impl Extend {
    #[inline]
    pub const fn bits(self) -> u32 {
        self as u32
    }

    /// True if `Rm` is 64-bit (`Xm|XZR`) in a 64-bit extended add/sub instruction.
    #[inline]
    pub const fn uses_x_rm_when_64(self) -> bool {
        matches!(self, Self::Uxtx | Self::Sxtx)
    }
}

/// Index register extend option for register-offset loads/stores (`option[15:13]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MemExtend {
    /// Unsigned extend 32-bit `Wm` (`option = 010`).
    Uxtw = 0b010,
    /// Unextended / left-shifted 64-bit `Xm` (`option = 011`).
    Lsl = 0b011,
    /// Signed extend 32-bit `Wm` (`option = 110`).
    Sxtw = 0b110,
    /// Signed/unextended 64-bit `Xm` (`option = 111`).
    Sxtx = 0b111,
}

impl MemExtend {
    #[inline]
    pub const fn bits(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        match bits & 0x7 {
            0b010 => Some(Self::Uxtw),
            0b011 => Some(Self::Lsl),
            0b110 => Some(Self::Sxtw),
            0b111 => Some(Self::Sxtx),
            _ => None,
        }
    }

    /// True if the index register `Rm` is 64-bit (`Xm|XZR`); false if 32-bit (`Wm|WZR`).
    #[inline]
    pub const fn is_64(self) -> bool {
        matches!(self, Self::Lsl | Self::Sxtx)
    }
}

/// System register identifier (`op0:op1:CRn:CRm:op2`), used by `MRS` and `MSR`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SysReg {
    pub op0: u8,
    pub op1: u8,
    pub crn: u8,
    pub crm: u8,
    pub op2: u8,
}

impl SysReg {
    /// `NZCV` (`S3_3_C4_C2_0`): Condition Flags.
    pub const NZCV: Self = Self::new(3, 3, 4, 2, 0);
    /// `DAIF` (`S3_3_C4_C2_1`): Interrupt Mask Bits.
    pub const DAIF: Self = Self::new(3, 3, 4, 2, 1);
    /// `FPCR` (`S3_3_C4_C4_0`): Floating-point Control Register.
    pub const FPCR: Self = Self::new(3, 3, 4, 4, 0);
    /// `FPSR` (`S3_3_C4_C4_1`): Floating-point Status Register.
    pub const FPSR: Self = Self::new(3, 3, 4, 4, 1);
    /// `TPIDR_EL0` (`S3_3_C13_C0_2`): EL0 Read/Write Thread ID Register.
    pub const TPIDR_EL0: Self = Self::new(3, 3, 13, 0, 2);
    /// `TPIDRRO_EL0` (`S3_3_C13_C0_3`): EL0 Read-Only Thread ID Register.
    pub const TPIDRRO_EL0: Self = Self::new(3, 3, 13, 0, 3);
    /// `CNTFRQ_EL0` (`S3_3_C14_C0_0`): Counter-timer Frequency Register.
    pub const CNTFRQ_EL0: Self = Self::new(3, 3, 14, 0, 0);
    /// `CNTVCT_EL0` (`S3_3_C14_C0_2`): Counter-timer Virtual Count Register.
    pub const CNTVCT_EL0: Self = Self::new(3, 3, 14, 0, 2);
    /// `SPSR_EL1` (`S3_0_C4_C0_0`): Saved Program Status Register (EL1).
    pub const SPSR_EL1: Self = Self::new(3, 0, 4, 0, 0);
    /// `ELR_EL1` (`S3_0_C4_C0_1`): Exception Link Register (EL1).
    pub const ELR_EL1: Self = Self::new(3, 0, 4, 0, 1);
    /// `SP_EL0` (`S3_0_C4_C1_0`): Stack Pointer (EL0).
    pub const SP_EL0: Self = Self::new(3, 0, 4, 1, 0);

    /// Construct a system register descriptor.
    #[inline]
    pub const fn new(op0: u8, op1: u8, crn: u8, crm: u8, op2: u8) -> Self {
        Self {
            op0,
            op1,
            crn,
            crm,
            op2,
        }
    }

    /// Encode into bits `[19:5]` of `MRS`/`MSR`, validating field ranges.
    /// `op0` must be `2` or `3` (`1:o0` at bits `[20:19]`).
    #[inline]
    pub(crate) fn encode_field(self) -> Result<u32, EncodeError> {
        if !(self.op0 == 2 || self.op0 == 3)
            || self.op1 > 7
            || self.crn > 15
            || self.crm > 15
            || self.op2 > 7
        {
            return Err(EncodeError::InvalidSysReg);
        }
        let o0 = (self.op0 - 2) as u32;
        Ok((o0 << 19)
            | ((self.op1 as u32) << 16)
            | ((self.crn as u32) << 12)
            | ((self.crm as u32) << 8)
            | ((self.op2 as u32) << 5))
    }

    /// Decode from bits `[19:5]` of `MRS`/`MSR`.
    #[inline]
    pub(crate) const fn from_word(word: u32) -> Self {
        Self {
            op0: 2 + (((word >> 19) & 1) as u8),
            op1: ((word >> 16) & 7) as u8,
            crn: ((word >> 12) & 15) as u8,
            crm: ((word >> 8) & 15) as u8,
            op2: ((word >> 5) & 7) as u8,
        }
    }
}

/// Memory barrier option (`CRm[11:8]`) for `DMB`, `DSB`, and `ISB`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BarrierOp(pub u8);

impl BarrierOp {
    pub const OSHLD: Self = Self(0b0001);
    pub const OSHST: Self = Self(0b0010);
    pub const OSH: Self = Self(0b0011);
    pub const NSHLD: Self = Self(0b0101);
    pub const NSHST: Self = Self(0b0110);
    pub const NSH: Self = Self(0b0111);
    pub const ISHLD: Self = Self(0b1001);
    pub const ISHST: Self = Self(0b1010);
    pub const ISH: Self = Self(0b1011);
    pub const LD: Self = Self(0b1101);
    pub const ST: Self = Self(0b1110);
    pub const SY: Self = Self(0b1111);

    /// Construct from a raw 4-bit `CRm` value.
    #[inline]
    pub const fn from_raw(crm: u8) -> Self {
        Self(crm & 0xF)
    }

    /// Validate that the option fits in 4 bits (`0..=15`).
    #[inline]
    pub(crate) fn encode(self) -> Result<u32, EncodeError> {
        if self.0 > 15 {
            return Err(EncodeError::ImmediateOutOfRange);
        }
        Ok(self.0 as u32)
    }
}

/// Branch Target Identification (`BTI`) landing-pad target.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BtiTarget {
    /// `BTI` (no target; `imm7 = 32`).
    None,
    /// `BTI c` (indirect call target; `imm7 = 34`).
    C,
    /// `BTI j` (indirect jump target; `imm7 = 36`).
    J,
    /// `BTI jc` (indirect call or jump target; `imm7 = 38`).
    Jc,
}

impl BtiTarget {
    #[inline]
    pub const fn hint_imm7(self) -> u8 {
        match self {
            Self::None => 32,
            Self::C => 34,
            Self::J => 36,
            Self::Jc => 38,
        }
    }
}

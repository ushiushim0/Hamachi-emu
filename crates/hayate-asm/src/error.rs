//! Error types for AArch64 encoding.

use core::fmt;

/// Errors returned when an instruction cannot be encoded.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// Register index is out of range (e.g. `X(31)`, `W(31)`, or `Q(32)`).
    InvalidRegister,
    /// Register class or width is incompatible with the instruction or other operands
    /// (e.g. passing `SP` where `XZR` is expected, `XZR` as base, or mixing `X` and `W`).
    RegisterClass,
    /// Immediate operand is outside the representable range for the encoding.
    ImmediateOutOfRange,
    /// Immediate or offset does not satisfy the encoding's required alignment.
    MisalignedImmediate,
    /// Immediate cannot be represented as an AArch64 bitmask immediate (`N:immr:imms`).
    InvalidBitmaskImmediate,
    /// Shift type or shift amount is invalid for the instruction.
    InvalidShift,
    /// Extend option is invalid for the instruction.
    InvalidExtend,
    /// System register encoding fields (`op0:op1:CRn:CRm:op2`) are out of range.
    InvalidSysReg,
    /// Instruction word passed to `patch_branch` is not a PC-relative branch.
    NotAPcRelBranch,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidRegister => "register index out of range",
            Self::RegisterClass => "incompatible register class or width",
            Self::ImmediateOutOfRange => "immediate operand out of range",
            Self::MisalignedImmediate => "immediate operand not properly aligned",
            Self::InvalidBitmaskImmediate => "value is not a valid AArch64 bitmask immediate",
            Self::InvalidShift => "invalid shift type or shift amount",
            Self::InvalidExtend => "invalid register extend option",
            Self::InvalidSysReg => "invalid system register encoding",
            Self::NotAPcRelBranch => "instruction word is not a PC-relative branch",
        };
        f.write_str(msg)
    }
}

impl core::error::Error for EncodeError {}

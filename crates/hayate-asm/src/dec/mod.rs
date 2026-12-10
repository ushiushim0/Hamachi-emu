//! Translator-oriented AArch64 decoder.
//!
//! [`decode`] classifies any 32-bit A64 instruction word into:
//! - [`Insn::Mem`]: every A64 load, store, exclusive, ordered, LSE atomic,
//!   PAC load, SIMD structure load/store, and prefetch encoding.
//! - [`Insn::Branch`]: every direct, conditional, compare/test, indirect, and
//!   pointer-authenticated branch encoding.
//! - [`Insn::Sys`]: `MRS`, `MSR` (register and PSTATE immediate), `SYS`/`SYSL`,
//!   `HINT` (including PAC hints and `BTI`), `CLREX`, barriers (`DMB`/`DSB`/`ISB`/`SB`),
//!   exceptions (`SVC`/`HVC`/`SMC`/`BRK`/`HLT`), and `ERET`/`ERETAA`/`ERETAB`.
//! - [`Insn::Plain`]: all other instructions (data processing, FP/SIMD ALU, flag
//!   instructions) that a translator copies unchanged.
//! - [`Insn::Undefined`]: unallocated encodings within the load/store, branch,
//!   and system/exception spaces.

pub mod branch;
pub mod mem;
pub mod sys;

pub use branch::{BranchOp, PacAuth};
pub use mem::{AddrMode, AtomicOp, MemKind, MemOp, SimdStructInfo};
pub use sys::{BarrierKind, EretPac, ExceptionKind, HintKind, PStateField, SysOp};

/// Top-level decoded instruction classification.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Insn {
    /// Load, store, exclusive, ordered, atomic, SIMD structure, or prefetch.
    Mem(MemOp),
    /// Direct or indirect branch (including PAC-authenticated branches).
    Branch(BranchOp),
    /// System register access, system instruction, hint, barrier, exception, or `ERET`.
    Sys(SysOp),
    /// Non-memory, non-branch, non-system instruction (translator copies unchanged).
    Plain,
    /// Unallocated encoding within the load/store, branch, or system/exception classes.
    Undefined,
}

/// Sign-extend an `n`-bit unsigned value (1 <= `n` <= 32) to `i64`.
#[inline]
pub(crate) const fn sign_extend(val: u32, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val as i64) << shift) >> shift
}

/// Decode a 32-bit AArch64 instruction word.
///
/// Top-level dispatch follows ARM ARM C4.1 (A64 instruction set encoding) on
/// `op0 = bits[28:25]`:
/// - `101x` (`bits[28:26] == 0b101`): Branches, Exception Generating and System.
/// - `x1x0` (`bit[27] == 1 && bit[25] == 0`): Loads and Stores.
/// - All other `op0` values: [`Insn::Plain`].
pub fn decode(word: u32) -> Insn {
    let op0 = (word >> 25) & 0xF;
    if (op0 & 0b1110) == 0b1010 {
        // ARM ARM C4.1.65: Branches, Exception Generating and System instructions.
        decode_branch_or_sys(word)
    } else if (op0 & 0b0101) == 0b0100 {
        // ARM ARM C4.1.66: Loads and Stores.
        mem::decode_mem(word)
    } else {
        Insn::Plain
    }
}

fn decode_branch_or_sys(word: u32) -> Insn {
    let bits31_26 = word >> 26;
    match bits31_26 {
        // B / BL, B.cond, CBZ/CBNZ, TBZ/TBNZ
        0b000101 | 0b100101 | 0b010101 | 0b001101 | 0b101101 => branch::decode_pc_rel(word),
        // Exception generation, System, Unconditional branch (register)
        0b110101 => {
            let bits25_24 = (word >> 24) & 0b11;
            match bits25_24 {
                0b00 => sys::decode_exception(word),
                0b01 => sys::decode_system(word),
                0b10 | 0b11 => branch::decode_reg_or_eret(word),
                _ => unreachable!(),
            }
        }
        // op0 = 011_101x or 111_101x: unallocated in C4.1.65
        _ => Insn::Undefined,
    }
}

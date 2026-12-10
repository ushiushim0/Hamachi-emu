//! AArch64 (ARMv8.6-A + LSE + PAC + BTI) encoder and translator-oriented decoder.
//!
//! Designed for Hayate's arm64-to-arm64 dynamic binary translator:
//! - [`enc`] emits validated 32-bit A64 instruction words with typed registers.
//! - [`dec`] decodes every load/store, branch, and system/exception instruction that
//!   a translator must inspect or rewrite, classifying all remaining instructions as
//!   [`dec::Insn::Plain`] (copied verbatim) and unallocated encodings within the
//!   decoded classes as [`dec::Insn::Undefined`].

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod dec;
pub mod enc;
pub mod error;
pub mod reg;
pub mod types;

pub use dec::{decode, BranchOp, Insn, MemOp, SysOp};
pub use error::EncodeError;
pub use reg::{Reg, Sp, Wsp, Wzr, Xzr, B, D, FP, H, LR, Q, S, SP, W, WSP, WZR, X, XZR};
pub use types::{BarrierOp, BtiTarget, Cond, Extend, MemExtend, Shift, SysReg};

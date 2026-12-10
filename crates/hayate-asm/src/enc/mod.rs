//! AArch64 instruction encoder.
//!
//! Every encoding function validates all operands (register indices, register
//! classes, immediate ranges, alignments, shift/extend options) and returns
//! `Result<u32, EncodeError>`.

pub mod branch;
pub mod dp;
pub mod mem;
pub mod sys;

pub use branch::*;
pub use dp::*;
pub use mem::*;
pub use sys::*;

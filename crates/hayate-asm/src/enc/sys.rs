//! System, barrier, hint, BTI, and exception-generation encoders.
//!
//! ARM ARM encoding classes covered (C4.1.65 Branches, Exception Generating and System):
//! - Hints: `HINT #n`, `NOP`, `BTI` (`None`/`C`/`J`/`Jc`)
//! - Barriers: `DMB`, `DSB`, `ISB`
//! - Exception generation: `SVC`, `HVC`, `SMC`, `BRK`, `HLT`

use crate::error::EncodeError;
use crate::types::{BarrierOp, BtiTarget};

/// `HINT #<imm7>` (`imm7` in `0..=127`).
///
/// ARM ARM C4.1.65: Hints.
pub fn hint(imm7: u8) -> Result<u32, EncodeError> {
    if imm7 > 127 {
        return Err(EncodeError::ImmediateOutOfRange);
    }
    Ok(0xD503_201F | ((imm7 as u32) << 5))
}

/// `NOP` (alias of `HINT #0`).
///
/// ARM ARM C4.1.65: Hints.
#[inline]
pub const fn nop() -> u32 {
    0xD503_201F
}

/// `BTI {<targets>}` (`None`, `C`, `J`, `Jc`; alias of `HINT`).
///
/// ARM ARM C4.1.65: Hints.
#[inline]
pub const fn bti(target: BtiTarget) -> u32 {
    0xD503_201F | ((target.hint_imm7() as u32) << 5)
}

/// `DSB <option>`.
///
/// ARM ARM C4.1.65: Barriers.
pub fn dsb(op: BarrierOp) -> Result<u32, EncodeError> {
    let crm = op.encode()?;
    Ok(0xD503_309F | (crm << 8))
}

/// `DMB <option>`.
///
/// ARM ARM C4.1.65: Barriers.
pub fn dmb(op: BarrierOp) -> Result<u32, EncodeError> {
    let crm = op.encode()?;
    Ok(0xD503_30BF | (crm << 8))
}

/// `ISB {<option>}` (typically [`BarrierOp::SY`]).
///
/// ARM ARM C4.1.65: Barriers.
pub fn isb(op: BarrierOp) -> Result<u32, EncodeError> {
    let crm = op.encode()?;
    Ok(0xD503_30DF | (crm << 8))
}

/// `SVC #<imm16>`.
///
/// ARM ARM C4.1.65: Exception generation.
#[inline]
pub const fn svc(imm16: u16) -> u32 {
    0xD400_0001 | ((imm16 as u32) << 5)
}

/// `HVC #<imm16>`.
///
/// ARM ARM C4.1.65: Exception generation.
#[inline]
pub const fn hvc(imm16: u16) -> u32 {
    0xD400_0002 | ((imm16 as u32) << 5)
}

/// `SMC #<imm16>`.
///
/// ARM ARM C4.1.65: Exception generation.
#[inline]
pub const fn smc(imm16: u16) -> u32 {
    0xD400_0003 | ((imm16 as u32) << 5)
}

/// `BRK #<imm16>`.
///
/// ARM ARM C4.1.65: Exception generation.
#[inline]
pub const fn brk(imm16: u16) -> u32 {
    0xD420_0000 | ((imm16 as u32) << 5)
}

/// `HLT #<imm16>`.
///
/// ARM ARM C4.1.65: Exception generation.
#[inline]
pub const fn hlt(imm16: u16) -> u32 {
    0xD440_0000 | ((imm16 as u32) << 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_basic_words() {
        assert_eq!(nop(), 0xD503_201F);
        assert_eq!(hint(0).unwrap(), nop());
        assert_eq!(hint(128), Err(EncodeError::ImmediateOutOfRange));
        assert_eq!(bti(BtiTarget::C), 0xD503_245F);
        assert_eq!(bti(BtiTarget::J), 0xD503_249F);
        assert_eq!(bti(BtiTarget::Jc), 0xD503_24DF);
        assert_eq!(dmb(BarrierOp::ISH).unwrap(), 0xD503_3BBF);
        assert_eq!(dsb(BarrierOp::SY).unwrap(), 0xD503_3F9F);
        assert_eq!(isb(BarrierOp::SY).unwrap(), 0xD503_3FDF);
        assert_eq!(dmb(BarrierOp(16)), Err(EncodeError::ImmediateOutOfRange));
        assert_eq!(svc(0x80), 0xD400_1001);
        assert_eq!(brk(0xF000), 0xD43E_0000);
    }
}

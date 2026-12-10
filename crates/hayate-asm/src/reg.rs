//! Typed AArch64 registers.
//!
//! General-purpose registers [`X`] and [`W`] accept indices `0..=30`; index `31`
//! is rejected everywhere so that stack-pointer (`SP`/`WSP`) and zero-register
//! (`XZR`/`WZR`) encodings cannot be confused. SIMD/FP registers [`Q`], [`D`],
//! [`S`], [`H`], and [`B`] accept indices `0..=31`.

use crate::error::EncodeError;

/// 64-bit general-purpose register `X0..=X30` (`31` is invalid; use [`SP`] or [`XZR`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct X(pub u8);

/// 32-bit general-purpose register `W0..=W30` (`31` is invalid; use [`WSP`] or [`WZR`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct W(pub u8);

/// 128-bit SIMD/FP register `Q0..=Q31`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Q(pub u8);

/// 64-bit SIMD/FP register `D0..=D31`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct D(pub u8);

/// 32-bit SIMD/FP register `S0..=S31`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct S(pub u8);

/// 16-bit SIMD/FP register `H0..=H31`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct H(pub u8);

/// 8-bit SIMD/FP register `B0..=B31`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct B(pub u8);

/// Distinct type for the 64-bit stack pointer [`SP`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Sp;

/// Distinct type for the 32-bit stack pointer [`WSP`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Wsp;

/// Distinct type for the 64-bit zero register [`XZR`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Xzr;

/// Distinct type for the 32-bit zero register [`WZR`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Wzr;

/// 64-bit stack pointer (`SP`, encoded as 31 where `Xn|SP` is valid).
pub const SP: Sp = Sp;

/// 32-bit stack pointer (`WSP`, encoded as 31 where `Wn|WSP` is valid).
pub const WSP: Wsp = Wsp;

/// 64-bit zero register (`XZR`, encoded as 31 where `Xn|XZR` is valid).
pub const XZR: Xzr = Xzr;

/// 32-bit zero register (`WZR`, encoded as 31 where `Wn|WZR` is valid).
pub const WZR: Wzr = Wzr;

/// Link register (`X30`).
pub const LR: X = X(30);

/// Frame pointer (`X29`).
pub const FP: X = X(29);

/// Unified register operand enum accepted by encoder functions via `impl Into<Reg>`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reg {
    X(u8),
    W(u8),
    Sp,
    Wsp,
    Xzr,
    Wzr,
    Q(u8),
    D(u8),
    S(u8),
    H(u8),
    B(u8),
}

impl From<X> for Reg {
    #[inline]
    fn from(r: X) -> Self {
        Self::X(r.0)
    }
}

impl From<W> for Reg {
    #[inline]
    fn from(r: W) -> Self {
        Self::W(r.0)
    }
}

impl From<Sp> for Reg {
    #[inline]
    fn from(_: Sp) -> Self {
        Self::Sp
    }
}

impl From<Wsp> for Reg {
    #[inline]
    fn from(_: Wsp) -> Self {
        Self::Wsp
    }
}

impl From<Xzr> for Reg {
    #[inline]
    fn from(_: Xzr) -> Self {
        Self::Xzr
    }
}

impl From<Wzr> for Reg {
    #[inline]
    fn from(_: Wzr) -> Self {
        Self::Wzr
    }
}

impl From<Q> for Reg {
    #[inline]
    fn from(r: Q) -> Self {
        Self::Q(r.0)
    }
}

impl From<D> for Reg {
    #[inline]
    fn from(r: D) -> Self {
        Self::D(r.0)
    }
}

impl From<S> for Reg {
    #[inline]
    fn from(r: S) -> Self {
        Self::S(r.0)
    }
}

impl From<H> for Reg {
    #[inline]
    fn from(r: H) -> Self {
        Self::H(r.0)
    }
}

impl From<B> for Reg {
    #[inline]
    fn from(r: B) -> Self {
        Self::B(r.0)
    }
}

impl Reg {
    /// Validate as a 64-bit `Xn|XZR` register (rejects `SP` and `X(31)`).
    #[inline]
    pub(crate) fn encode_x_zr(self) -> Result<u32, EncodeError> {
        match self {
            Reg::X(n) if n <= 30 => Ok(n as u32),
            Reg::X(_) => Err(EncodeError::InvalidRegister),
            Reg::Xzr => Ok(31),
            _ => Err(EncodeError::RegisterClass),
        }
    }

    /// Validate as a 32-bit `Wn|WZR` register (rejects `WSP`, `SP`, and `W(31)`).
    #[inline]
    pub(crate) fn encode_w_zr(self) -> Result<u32, EncodeError> {
        match self {
            Reg::W(n) if n <= 30 => Ok(n as u32),
            Reg::W(_) => Err(EncodeError::InvalidRegister),
            Reg::Wzr => Ok(31),
            _ => Err(EncodeError::RegisterClass),
        }
    }

    /// Validate as a 64-bit `Xn|SP` register (rejects `XZR` and `X(31)`).
    #[inline]
    pub(crate) fn encode_x_sp(self) -> Result<u32, EncodeError> {
        match self {
            Reg::X(n) if n <= 30 => Ok(n as u32),
            Reg::X(_) => Err(EncodeError::InvalidRegister),
            Reg::Sp => Ok(31),
            _ => Err(EncodeError::RegisterClass),
        }
    }

    /// Validate as a GPR allowing zero register (`Xn|XZR` or `Wn|WZR`).
    /// Returns `(is_64, reg_code)`.
    #[inline]
    pub(crate) fn encode_gp_zr(self) -> Result<(bool, u32), EncodeError> {
        match self {
            Reg::X(n) if n <= 30 => Ok((true, n as u32)),
            Reg::X(_) => Err(EncodeError::InvalidRegister),
            Reg::Xzr => Ok((true, 31)),
            Reg::W(n) if n <= 30 => Ok((false, n as u32)),
            Reg::W(_) => Err(EncodeError::InvalidRegister),
            Reg::Wzr => Ok((false, 31)),
            _ => Err(EncodeError::RegisterClass),
        }
    }

    /// Validate as a GPR allowing stack pointer (`Xn|SP` or `Wn|WSP`).
    /// Returns `(is_64, reg_code)`.
    #[inline]
    pub(crate) fn encode_gp_sp(self) -> Result<(bool, u32), EncodeError> {
        match self {
            Reg::X(n) if n <= 30 => Ok((true, n as u32)),
            Reg::X(_) => Err(EncodeError::InvalidRegister),
            Reg::Sp => Ok((true, 31)),
            Reg::W(n) if n <= 30 => Ok((false, n as u32)),
            Reg::W(_) => Err(EncodeError::InvalidRegister),
            Reg::Wsp => Ok((false, 31)),
            _ => Err(EncodeError::RegisterClass),
        }
    }

    /// Validate as a GPR allowing zero register with an expected width.
    #[inline]
    pub(crate) fn encode_gp_zr_width(self, is_64: bool) -> Result<u32, EncodeError> {
        let (r_64, code) = self.encode_gp_zr()?;
        if r_64 != is_64 {
            return Err(EncodeError::RegisterClass);
        }
        Ok(code)
    }

    /// Validate as a GPR allowing stack pointer with an expected width.
    #[inline]
    pub(crate) fn encode_gp_sp_width(self, is_64: bool) -> Result<u32, EncodeError> {
        let (r_64, code) = self.encode_gp_sp()?;
        if r_64 != is_64 {
            return Err(EncodeError::RegisterClass);
        }
        Ok(code)
    }

    /// Validate as a SIMD/FP register (`B`/`H`/`S`/`D`/`Q` with `0..=31`).
    /// Returns `(byte_size, reg_code)`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn encode_fp(self) -> Result<(u8, u32), EncodeError> {
        let (size, n) = match self {
            Reg::B(n) => (1, n),
            Reg::H(n) => (2, n),
            Reg::S(n) => (4, n),
            Reg::D(n) => (8, n),
            Reg::Q(n) => (16, n),
            _ => return Err(EncodeError::RegisterClass),
        };
        if n > 31 {
            return Err(EncodeError::InvalidRegister);
        }
        Ok((size, n as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reg_validation_rejects_31_and_mismatches() {
        assert_eq!(Reg::from(X(0)).encode_x_zr(), Ok(0));
        assert_eq!(Reg::from(X(30)).encode_x_zr(), Ok(30));
        assert_eq!(Reg::from(X(31)).encode_x_zr(), Err(EncodeError::InvalidRegister));
        assert_eq!(Reg::from(XZR).encode_x_zr(), Ok(31));
        assert_eq!(Reg::from(SP).encode_x_zr(), Err(EncodeError::RegisterClass));

        assert_eq!(Reg::from(SP).encode_x_sp(), Ok(31));
        assert_eq!(Reg::from(XZR).encode_x_sp(), Err(EncodeError::RegisterClass));
        assert_eq!(Reg::from(X(31)).encode_x_sp(), Err(EncodeError::InvalidRegister));

        assert_eq!(Reg::from(W(30)).encode_w_zr(), Ok(30));
        assert_eq!(Reg::from(W(31)).encode_w_zr(), Err(EncodeError::InvalidRegister));
        assert_eq!(Reg::from(WZR).encode_w_zr(), Ok(31));
        assert_eq!(Reg::from(WSP).encode_w_zr(), Err(EncodeError::RegisterClass));

        assert_eq!(Reg::from(Q(31)).encode_fp(), Ok((16, 31)));
        assert_eq!(Reg::from(Q(32)).encode_fp(), Err(EncodeError::InvalidRegister));
        assert_eq!(Reg::from(B(0)).encode_fp(), Ok((1, 0)));
    }
}

//! SYS instructions: TLBI, IC, DC and AT (Henge's `hv_sysreg_sys` and `hv_tlbi_apply`). They come
//! back as a description the dispatcher executes; only AT is carried out here (the walk is the
//! caller's, through [`AtWalker`]), because its result is a register.

use super::regs::*;
use super::{SysRegs, Trap};
use crate::state::Cpu;

/// What the dispatcher does for a SYS instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysEffect {
    /// Nothing to do (cache maintenance the caches being coherent makes a no-op, and SYS encodings
    /// Henge accepts and ignores).
    None,
    Tlbi(Tlbi),
    Ic(IcOp),
    /// `DC ZVA`: zero `size` bytes at `va` (already aligned down), as a store at the current EL; the
    /// dispatcher takes the abort a store would.
    DcZva { va: u64, size: u64 },
    /// The other DC operations. `operand` is the VA (by-VA forms) or the set/way/level word.
    /// Guest memory is coherent here, so the dispatcher may ignore them.
    Dc { op: DcOp, operand: u64 },
    /// An address translation was done: PAR_EL1 is already written (`par` is its new value).
    At { par: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IcOp {
    /// IC IALLU / IALLUIS: every translation of guest code is suspect.
    Iallu { broadcast: bool },
    /// IC IVAU: the translations of the page holding `va`.
    Ivau { va: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DcOp {
    Ivac,
    Isw,
    Cvac,
    Csw,
    Cvau,
    Cvap,
    Civac,
    Cisw,
}

/// A decoded TLBI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tlbi {
    pub scope: TlbiScope,
    /// An Inner/Outer Shareable form (CRm 1, 2, 3, 5): it reaches every vCPU, and the issuer waits
    /// until they have done it. The non-shareable forms (CRm 6, 7) are this vCPU's own.
    pub broadcast: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlbiScope {
    /// VMALLE1*: the whole TLB. Also what Henge does for every form it does not decode (EL2/stage 2
    /// operations, CRn 9, reserved range granules).
    All,
    /// ASIDE1*: the non-global (user) entries of `asid`.
    Asid { asid: u16 },
    /// VAE1*, VAAE1*, VALE1*, VAALE1*: the page holding `va` (aligned down to the granule). `asid`
    /// is `None` for the all-ASIDs forms (VAAE1*, VAALE1*); `last_level` for the L forms (leaf
    /// entries only).
    Va { va: u64, asid: Option<u16>, last_level: bool, granule_log2: u32 },
    /// RVAE1*, RVAAE1*, RVALE1*, RVAALE1*: `pages` granules from `va`; `len` is the span in bytes.
    Range { va: u64, pages: u64, len: u64, granule_log2: u32, asid: Option<u16>, last_level: bool },
}

impl TlbiScope {
    /// Whether the VA names the kernel half (bit 55: TTBR1).
    pub fn is_kernel(va: u64) -> bool {
        (va >> 55) & 1 != 0
    }
}

/// Translation granule of the half `va` falls in, from TCR_EL1.TG0/TG1 (Henge's `granule_bits`).
fn granule_of(sys: &SysRegs, va: u64) -> u32 {
    let tcr = sys.tcr_el1;
    if TlbiScope::is_kernel(va) {
        match (tcr >> 30) & 3 {
            1 => 14,
            3 => 16,
            _ => 12,
        }
    } else {
        match (tcr >> 14) & 3 {
            2 => 14,
            1 => 16,
            _ => 12,
        }
    }
}

impl Tlbi {
    /// Decode `TLBI` (`SYS #op1, C<crn>, C<crm>, #op2, Xt`) with operand `xt`.
    ///
    /// VA forms: `Xt[43:0]` is VA[55:12], sign-extended from bit 55, `Xt[63:48]` the ASID. Range forms:
    /// `Xt`: ASID `[63:48]`, TG `[47:46]` (1: 4 KB, 2: 16 KB, 3: 64 KB), SCALE `[45:44]`, NUM `[43:39]`,
    /// BaseADDR `[36:0]` in granule units (sign-extended), covering `(NUM + 1) << (5 * SCALE + 1)`
    /// granules. The ASID is 8 bits unless TCR_EL1.AS.
    pub fn decode(sys: &SysRegs, op1: u32, crn: u32, crm: u32, op2: u32, xt: u64) -> Tlbi {
        let broadcast = matches!(crm, 1 | 2 | 3 | 5);
        let asid_of = |xt: u64| mask_asid(sys.tcr_el1, (xt >> 48) as u16);
        let base = crn == 8 && op1 == 0;
        let odd = op2 & 1 != 0;
        let scope = if base && matches!(crm, 1 | 3 | 7) && odd {
            let va = ((((xt & 0xfff_ffff_ffff) << 20) as i64) >> 8) as u64;
            let granule_log2 = granule_of(sys, va);
            TlbiScope::Va {
                va: va & !((1u64 << granule_log2) - 1),
                asid: if matches!(op2, 3 | 7) { None } else { Some(asid_of(xt)) },
                last_level: op2 >= 5,
                granule_log2,
            }
        } else if base && matches!(crm, 1 | 3 | 7) && op2 == 2 {
            TlbiScope::Asid { asid: asid_of(xt) }
        } else if base && matches!(crm, 2 | 5 | 6) && odd {
            let granule_log2 = match (xt >> 46) & 3 {
                1 => 12,
                2 => 14,
                3 => 16,
                _ => 0,
            };
            if granule_log2 == 0 {
                TlbiScope::All // reserved granule: everything
            } else {
                let pages = (((xt >> 39) & 31) + 1) << (5 * ((xt >> 44) & 3) + 1);
                let va = ((((xt & 0x1f_ffff_ffff) << 27) as i64) >> (27 - granule_log2)) as u64;
                TlbiScope::Range {
                    va,
                    pages,
                    len: pages << granule_log2,
                    granule_log2,
                    asid: if matches!(op2, 3 | 7) { None } else { Some(asid_of(xt)) },
                    last_level: op2 >= 5,
                }
            }
        } else {
            TlbiScope::All
        };
        Tlbi { scope, broadcast }
    }
}

/// What kind of access an AT asks the walk about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtAccess {
    Read,
    Write,
}

/// One AT's walk request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtRequest {
    pub va: u64,
    pub access: AtAccess,
    /// The EL whose permissions apply: 1 for S1E1R/W, 0 for S1E0R/W.
    pub el: u8,
    /// PSTATE.PAN applies (S1E1R/W with PAN set; never for the EL0 forms).
    pub pan: bool,
}

/// A stage 1 walk's result, as Henge's `HvWalk`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtWalk {
    /// 0: success; else the fault status code.
    pub fsc: u32,
    /// The fault was reading a table.
    pub s1ptw: bool,
    /// Physical address of the byte at the VA (for a success).
    pub pa: u64,
    /// MAIR attribute byte of the mapping.
    pub attr: u8,
}

/// The walk behind AT, supplied by the caller (a closure or a type).
pub trait AtWalker {
    fn walk(&mut self, req: AtRequest) -> AtWalk;
}

impl<F: FnMut(AtRequest) -> AtWalk> AtWalker for F {
    fn walk(&mut self, req: AtRequest) -> AtWalk {
        self(req)
    }
}

/// PAR_EL1 after a walk. A fault: F, FST (the fault status), bit 9 for a walk fault, RES1 bit 11
/// (as Henge fills them). A success: PA `[47:12]`, ATTR `[63:56]`, SH `[8:7]` = inner shareable.
pub fn par_of(w: &AtWalk) -> u64 {
    if w.fsc != 0 {
        1 | ((w.fsc as u64 & 0x3f) << 1) | ((w.s1ptw as u64) << 9) | (1 << 11)
    } else {
        (w.pa & 0x0000_ffff_ffff_f000) | ((w.attr as u64) << 56) | (3 << 7)
    }
}

/// Execute-side decode of `SYS #op1, C<crn>, C<crm>, #op2, Xt` (DC, IC, TLBI, AT).
///
/// EL0 may only issue DC ZVA (SCTLR_EL1.DZE) and the cleans/IC IVAU (SCTLR_EL1.UCI: not enforced by
/// Henge); everything else, including every TLBI and AT, is UNDEFINED there, as is any `CRn` but
/// 7, 8, 9. At EL1, a CRn 7 encoding not named here is accepted and ignored, as in Henge.
///
/// `walker` serves AT (S1E1R/W, S1E0R/W): PAR_EL1 is written and returned as `SysEffect::At`.
pub fn sys_op(
    cpu: &Cpu,
    sys: &mut SysRegs,
    op1: u32,
    crn: u32,
    crm: u32,
    op2: u32,
    xt: u64,
    walker: &mut dyn AtWalker,
) -> Result<SysEffect, Trap> {
    let (op1, crn, crm, op2) = (op1 & 7, crn & 15, crm & 15, op2 & 7);
    let el0 = cpu.el == 0;
    let uci = sys.sctlr_el1 & SCTLR_UCI != 0;
    match crn {
        7 => match (op1, crm, op2) {
            (3, 4, 1) => {
                if el0 && sys.sctlr_el1 & SCTLR_DZE == 0 {
                    return Err(Trap::Undefined);
                }
                Ok(SysEffect::DcZva { va: xt & !(DC_ZVA_BYTES - 1), size: DC_ZVA_BYTES })
            }
            (3, 5, 1) => {
                if el0 && !uci {
                    return Err(Trap::Undefined);
                }
                Ok(SysEffect::Ic(IcOp::Ivau { va: xt }))
            }
            (3, 10, 1) | (3, 11, 1) | (3, 12, 1) | (3, 14, 1) => {
                if el0 && !uci {
                    return Err(Trap::Undefined);
                }
                let op = match crm {
                    10 => DcOp::Cvac,
                    11 => DcOp::Cvau,
                    12 => DcOp::Cvap,
                    _ => DcOp::Civac,
                };
                Ok(SysEffect::Dc { op, operand: xt })
            }
            _ if el0 => Err(Trap::Undefined),
            (0, 1, 0) | (0, 5, 0) => Ok(SysEffect::Ic(IcOp::Iallu { broadcast: crm == 1 })),
            (0, 6, 1) => Ok(SysEffect::Dc { op: DcOp::Ivac, operand: xt }),
            (0, 6, 2) => Ok(SysEffect::Dc { op: DcOp::Isw, operand: xt }),
            (0, 10, 2) => Ok(SysEffect::Dc { op: DcOp::Csw, operand: xt }),
            (0, 14, 2) => Ok(SysEffect::Dc { op: DcOp::Cisw, operand: xt }),
            (0, 8, 0..=3) => {
                let eff_el = if op2 >= 2 { 0 } else { 1 };
                let req = AtRequest {
                    va: xt,
                    access: if op2 & 1 != 0 { AtAccess::Write } else { AtAccess::Read },
                    el: eff_el,
                    pan: eff_el == 1 && sys.pan(),
                };
                let par = par_of(&walker.walk(req));
                sys.par_el1 = par;
                Ok(SysEffect::At { par })
            }
            // Other cache maintenance: caches are coherent here.
            _ => Ok(SysEffect::None),
        },
        8 | 9 => {
            if el0 {
                return Err(Trap::Undefined);
            }
            Ok(SysEffect::Tlbi(Tlbi::decode(sys, op1, crn, crm, op2, xt)))
        }
        _ => Err(Trap::Undefined),
    }
}

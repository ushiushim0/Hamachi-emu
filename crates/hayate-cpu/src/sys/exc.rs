//! Exceptions to EL1, ERET and interrupt delivery: Henge's `exception.c` (`hv_take_exception`,
//! `hv_raise_*`, `hv_eret`, `hv_exception_insn`, `hv_check_interrupts`).
//!
//! Only EL0 and EL1 exist for the guest: the hypervisor plays EL2 (PSCI over HVC) and there is no
//! EL3, so every exception targets EL1.

use super::regs::*;
use super::{SysRegs, Trap};
use crate::state::{Abort, Cpu};

/// Exception classes (ESR_ELx.EC).
pub mod ec {
    pub const UNKNOWN: u32 = 0x00;
    pub const WFX: u32 = 0x01;
    pub const FP_ACCESS: u32 = 0x07;
    pub const ILLEGAL: u32 = 0x0e;
    pub const SVC64: u32 = 0x15;
    pub const HVC64: u32 = 0x16;
    pub const SMC64: u32 = 0x17;
    pub const SYSREG: u32 = 0x18;
    pub const IABT_LOWER: u32 = 0x20;
    pub const IABT_SAME: u32 = 0x21;
    pub const PC_ALIGN: u32 = 0x22;
    pub const DABT_LOWER: u32 = 0x24;
    pub const DABT_SAME: u32 = 0x25;
    pub const SP_ALIGN: u32 = 0x26;
    pub const BRK: u32 = 0x3c;
}

/// IL (bit 25): every exception here is from a 32-bit instruction.
pub const ESR_IL: u32 = 1 << 25;

/// Fault status codes (ESR ISS DFSC/IFSC).
pub mod fsc {
    pub const fn address_size(level: u32) -> u32 {
        level
    }
    pub const fn translation(level: u32) -> u32 {
        0x04 + level
    }
    pub const fn access_flag(level: u32) -> u32 {
        0x08 + level
    }
    pub const fn permission(level: u32) -> u32 {
        0x0c + level
    }
    pub const EXTERNAL: u32 = 0x10;
    /// Synchronous external abort on a translation table walk (at `level`).
    pub const fn external_walk(level: u32) -> u32 {
        0x14 + level
    }
    pub const ALIGNMENT: u32 = 0x21;
}

/// `EC << 26 | IL | iss` (ISS is 25 bits).
pub const fn esr(ec: u32, iss: u32) -> u32 {
    (ec << 26) | ESR_IL | (iss & 0x1ff_ffff)
}

pub const fn esr_svc(imm16: u16) -> u32 {
    esr(ec::SVC64, imm16 as u32)
}
pub const fn esr_hvc(imm16: u16) -> u32 {
    esr(ec::HVC64, imm16 as u32)
}
pub const fn esr_smc(imm16: u16) -> u32 {
    esr(ec::SMC64, imm16 as u32)
}
pub const fn esr_brk(imm16: u16) -> u32 {
    esr(ec::BRK, imm16 as u32)
}
/// Undefined instruction: EC 0 with IL set and an empty ISS.
pub const fn esr_undefined() -> u32 {
    esr(ec::UNKNOWN, 0)
}
/// A trapped MSR/MRS/SYS (EC 0x18). ISS: Op0 `[21:20]`, Op2 `[19:17]`, Op1 `[16:14]`, CRn `[13:10]`,
/// Rt `[9:5]`, CRm `[4:1]`, direction `[0]` (1 for MRS, a read). Henge never raises this one (every
/// refused access is UNDEFINED); it is here for the day a trap to EL1 is wanted.
pub const fn esr_sysreg(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32, rt: u32, read: bool) -> u32 {
    let iss = ((op0 & 3) << 20) | ((op2 & 7) << 17) | ((op1 & 7) << 14) | ((crn & 15) << 10) | ((rt & 31) << 5) | ((crm & 15) << 1) | read as u32;
    esr(ec::SYSREG, iss)
}
/// [`esr_sysreg`] for a packed encoding.
pub const fn esr_sysreg_enc(enc: u32, rt: u32, read: bool) -> u32 {
    let (op0, op1, crn, crm, op2) = super::reg::fields(enc);
    esr_sysreg(op0, op1, crn, crm, op2, rt, read)
}
/// Instruction abort: from the same EL if the vCPU is at EL1, else from a lower one. ISS: IFSC
/// `[5:0]` and S1PTW `[7]`.
pub const fn esr_iabt(el: u8, fsc: u32, s1ptw: bool) -> u32 {
    esr(if el != 0 { ec::IABT_SAME } else { ec::IABT_LOWER }, (fsc & 0x3f) | ((s1ptw as u32) << 7))
}
/// Data abort. ISS: DFSC `[5:0]`, WnR `[6]`, S1PTW `[7]`. ISV (and with it SAS/SSE/SRT/SF/AR) is
/// left clear, as Henge does: the emulation, not the syndrome, describes the access. Pass `isv` to
/// give an instruction syndrome.
pub const fn esr_dabt(el: u8, fsc: u32, wnr: bool, s1ptw: bool, isv: Option<Isv>) -> u32 {
    let mut iss = (fsc & 0x3f) | ((wnr as u32) << 6) | ((s1ptw as u32) << 7);
    if let Some(i) = isv {
        iss |= (1 << 24) | ((i.sas as u32 & 3) << 22) | ((i.sse as u32) << 21) | ((i.srt as u32 & 31) << 16) | ((i.sf as u32) << 15) | ((i.ar as u32) << 14);
    }
    esr(if el != 0 { ec::DABT_SAME } else { ec::DABT_LOWER }, iss)
}

/// A data abort's instruction syndrome (ISV set). Henge never fills these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Isv {
    /// Access size: log2 of the bytes.
    pub sas: u8,
    /// Sign-extend a load.
    pub sse: bool,
    /// The transfer register.
    pub srt: u8,
    /// 64-bit register width.
    pub sf: bool,
    /// Acquire/release.
    pub ar: bool,
}

/// PC alignment fault (FAR holds the bad PC).
pub const fn esr_pc_align() -> u32 {
    esr(ec::PC_ALIGN, 0)
}
/// SP alignment fault (FAR is not written).
pub const fn esr_sp_align() -> u32 {
    esr(ec::SP_ALIGN, 0)
}
/// FP/SIMD access trapped by CPACR_EL1.FPEN: ISS CV (bit 24) set, COND `0xe` (always).
pub const fn esr_fp_trap() -> u32 {
    esr(ec::FP_ACCESS, (1 << 24) | (0xe << 20))
}
/// WFI/WFE trapped (EC 0x01): CV set, COND `0xe`, TI = 1 for WFE.
pub const fn esr_wfx(wfe: bool) -> u32 {
    esr(ec::WFX, (1 << 24) | (0xe << 20) | wfe as u32)
}

/// An exception to deliver to EL1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    /// A synchronous exception: ESR, FAR if the class sets it, and the preferred return address
    /// (ELR). Build with [`Exception::sync`] or the named constructors.
    Sync { esr: u32, far: Option<u64>, elr: u64 },
    /// IRQ, FIQ: ELR is the PC of the instruction not yet executed (`Cpu.pc`); ESR is untouched.
    Irq,
    Fiq,
    /// SError: ELR is `Cpu.pc`; ESR is written.
    SError { esr: u32 },
}

impl Exception {
    /// Vector offset of the exception type within a vector group (sync, IRQ, FIQ, SError).
    pub fn vector_slot(&self) -> u64 {
        match self {
            Exception::Sync { .. } => 0,
            Exception::Irq => 1,
            Exception::Fiq => 2,
            Exception::SError { .. } => 3,
        }
    }

    /// A synchronous exception of any class. FAR is recorded only for the classes that set it in
    /// Henge: PC alignment and instruction/data aborts (`far` is ignored for the others).
    pub fn sync(esr: u32, far: u64, elr: u64) -> Self {
        let sets_far = matches!(esr >> 26, ec::PC_ALIGN | ec::IABT_LOWER | ec::IABT_SAME | ec::DABT_LOWER | ec::DABT_SAME);
        Exception::Sync { esr, far: sets_far.then_some(far), elr }
    }

    /// SVC at `pc`: ELR is the next instruction.
    pub fn svc(imm16: u16, pc: u64) -> Self {
        Exception::Sync { esr: esr_svc(imm16), far: None, elr: pc.wrapping_add(4) }
    }
    /// HVC at `pc` (ELR is the next instruction). Henge never delivers one: from EL1 it is the
    /// hypervisor's call (see [`Exception::decode_insn`]), from EL0 it is UNDEFINED.
    pub fn hvc(imm16: u16, pc: u64) -> Self {
        Exception::Sync { esr: esr_hvc(imm16), far: None, elr: pc.wrapping_add(4) }
    }
    /// SMC at `pc` (ELR is the instruction itself: a trapped SMC returns to retry it).
    pub fn smc(imm16: u16, pc: u64) -> Self {
        Exception::Sync { esr: esr_smc(imm16), far: None, elr: pc }
    }
    /// BRK at `pc` (ELR is the BRK).
    pub fn brk(imm16: u16, pc: u64) -> Self {
        Exception::Sync { esr: esr_brk(imm16), far: None, elr: pc }
    }
    pub fn undefined(pc: u64) -> Self {
        Exception::Sync { esr: esr_undefined(), far: None, elr: pc }
    }
    /// A trapped system instruction (see [`esr_sysreg`]).
    pub fn sysreg_trap(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32, rt: u32, read: bool, pc: u64) -> Self {
        Exception::Sync { esr: esr_sysreg(op0, op1, crn, crm, op2, rt, read), far: None, elr: pc }
    }
    /// An instruction fetch abort at VA `va` (`pc` is where the fetch was, normally the same).
    pub fn iabt(el: u8, va: u64, fsc: u32, s1ptw: bool, pc: u64) -> Self {
        Exception::Sync { esr: esr_iabt(el, fsc, s1ptw), far: Some(va), elr: pc }
    }
    /// A data abort on VA `va` by the instruction at `pc`.
    pub fn dabt(el: u8, va: u64, fsc: u32, wnr: bool, s1ptw: bool, pc: u64) -> Self {
        Exception::Sync { esr: esr_dabt(el, fsc, wnr, s1ptw, None), far: Some(va), elr: pc }
    }
    /// The abort the fault handler left in `Cpu.abort` (`Exit::Abort`), at `pc` (`Cpu.pc`). Its ISS
    /// is the handler's (`fault::data_abort_iss`: FSC and WnR); the class follows the EL.
    pub fn from_abort(el: u8, abort: &Abort, pc: u64) -> Self {
        let class = match (abort.instruction != 0, el != 0) {
            (true, true) => ec::IABT_SAME,
            (true, false) => ec::IABT_LOWER,
            (false, true) => ec::DABT_SAME,
            (false, false) => ec::DABT_LOWER,
        };
        Exception::Sync { esr: esr(class, abort.iss), far: Some(abort.far), elr: pc }
    }
    /// PC alignment fault: `target` is the misaligned PC (it goes to FAR); ELR is the faulting
    /// instruction.
    pub fn pc_align(target: u64, pc: u64) -> Self {
        Exception::Sync { esr: esr_pc_align(), far: Some(target), elr: pc }
    }
    pub fn sp_align(pc: u64) -> Self {
        Exception::Sync { esr: esr_sp_align(), far: None, elr: pc }
    }
    /// FP/SIMD access while CPACR_EL1.FPEN traps it (see [`fp_trapped`]).
    pub fn fp_trap(pc: u64) -> Self {
        Exception::Sync { esr: esr_fp_trap(), far: None, elr: pc }
    }
    pub fn wfx(wfe: bool, pc: u64) -> Self {
        Exception::Sync { esr: esr_wfx(wfe), far: None, elr: pc }
    }

    /// What an exception-generating instruction word does (Henge's `hv_exception_insn`): SVC takes an
    /// exception, BRK takes one, HVC at EL1 is the hypervisor's (PSCI, vmapple's PAC calls: the
    /// dispatcher answers it and carries on at `pc + 4`), anything else (SMC with no EL3, HLT, DCPS,
    /// HVC at EL0) is UNDEFINED.
    pub fn decode_insn(el: u8, insn: u32, pc: u64) -> ExcInsn {
        let imm16 = ((insn >> 5) & 0xffff) as u16;
        let opc = (insn >> 21) & 7;
        let op2 = (insn >> 2) & 7;
        let ll = insn & 3;
        match (opc, op2, ll) {
            (0, 0, 1) => ExcInsn::Take(Exception::svc(imm16, pc)),
            (0, 0, 2) if el == 1 => ExcInsn::Hvc(imm16),
            (1, 0, 0) => ExcInsn::Take(Exception::brk(imm16, pc)),
            _ => ExcInsn::Take(Exception::undefined(pc)),
        }
    }
}

/// The result of decoding an exception-generating instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExcInsn {
    Take(Exception),
    /// HVC at EL1: a hypercall for the dispatcher, with its immediate.
    Hvc(u16),
}

/// Whether CPACR_EL1.FPEN traps FP/SIMD at `el`: 0 and 2 trap everywhere, 1 traps EL0 only.
pub fn fp_trapped(sys: &SysRegs, el: u8) -> bool {
    let fpen = sys.fpen();
    fpen == 0 || fpen == 2 || (fpen == 1 && el == 0)
}

/// Take an exception to EL1 (Henge's `hv_take_exception`) and return the new PC (`Cpu.pc` is set to it):
/// `VBAR_EL1 + base + slot * 0x80`, where base is 0x400 from EL0 (lower EL, AArch64), 0x200 from EL1
/// with SPx, 0x000 from EL1 with SP0.
///
/// SPSR_EL1 gets the current PSTATE, ELR_EL1 the return address, ESR_EL1 the syndrome (sync and SError
/// only), FAR_EL1 the address if the exception carries one. Then: EL1h (the current SP is banked and
/// SP_EL1 loaded), DAIF all masked, PAN set if SCTLR_EL1.SPAN is clear, SSBS from SCTLR_EL1.DSSBS.
/// UAO, DIT and TCO are left as they were, as in Henge.
///
/// The exclusive monitor is not in `Cpu`: the dispatcher clears it (Henge does here).
pub fn take(cpu: &mut Cpu, sys: &mut SysRegs, kind: Exception) -> u64 {
    let base = if cpu.el == 0 {
        0x400
    } else if sys.spsel != 0 {
        0x200
    } else {
        0
    };
    let (elr, esr, far) = match kind {
        Exception::Sync { esr, far, elr } => (elr, Some(esr), far),
        Exception::SError { esr } => (cpu.pc, Some(esr), None),
        Exception::Irq | Exception::Fiq => (cpu.pc, None, None),
    };
    sys.spsr_el1 = sys.pstate(cpu);
    sys.elr_el1 = elr;
    if let Some(esr) = esr {
        sys.esr_el1 = esr as u64;
    }
    if let Some(far) = far {
        sys.far_el1 = far;
    }
    sys.sp_switch(cpu, 1, 1);
    sys.daif = DAIF_MASK;
    let mut extra = sys.pstate_extra;
    if sys.sctlr_el1 & SCTLR_SPAN == 0 {
        extra |= PSTATE_PAN;
    }
    extra &= !PSTATE_SSBS;
    if sys.sctlr_el1 & SCTLR_DSSBS != 0 {
        extra |= PSTATE_SSBS;
    }
    sys.pstate_extra = extra;
    cpu.pc = (sys.vbar_el1 & !0x7ff) + base + kind.vector_slot() * 0x80;
    cpu.pc
}

/// ERET (Henge's `hv_eret`): PC from ELR_EL1, PSTATE from SPSR_EL1 (EL, SP selection, banks swapped).
/// Returns whether the saved PSTATE was illegal (AArch32, EL2/EL3): as Henge does, that is not
/// an exception; the vCPU stays at EL1 with the SP bank `M[0]` selects. ERET at EL0 is UNDEFINED.
/// The exclusive monitor is the dispatcher's to clear.
pub fn eret(cpu: &mut Cpu, sys: &mut SysRegs) -> Result<bool, Trap> {
    if cpu.el == 0 {
        return Err(Trap::Undefined);
    }
    cpu.pc = sys.elr_el1;
    let spsr = sys.spsr_el1;
    Ok(sys.set_pstate(cpu, spsr))
}

/// The interrupt to take now given the lines and PSTATE.DAIF (Henge's `hv_check_interrupts`): FIQ if F
/// is clear, else IRQ if I is clear. (SError is not raised by anything here.)
pub fn interrupt_pending(sys: &SysRegs, irq_line: bool, fiq_line: bool) -> Option<Exception> {
    if fiq_line && sys.daif & PSTATE_F == 0 {
        Some(Exception::Fiq)
    } else if irq_line && sys.daif & PSTATE_I == 0 {
        Some(Exception::Irq)
    } else {
        None
    }
}

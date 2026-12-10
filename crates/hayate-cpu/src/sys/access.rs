//! MRS, MSR (register and immediate), WFI and WFE: Henge's `hv_sysreg_mrs/msr` and the PSTATE field
//! writes, with the EL0 gating of `el0_allowed`.

use super::reg::*;
use super::regs::*;
use super::{Effect, Regime, SysDevices, SysRegs, Trap, Wait};
use crate::state::Cpu;

/// EL0 may touch only a few registers, some gated by SCTLR_EL1 / CNTKCTL_EL1 (Henge's `el0_allowed`).
fn el0_allowed(sys: &SysRegs, reg: u32, write: bool) -> bool {
    let k = sys.cntkctl_el1;
    let sctlr = sys.sctlr_el1;
    match reg {
        NZCV | FPCR | FPSR | TPIDR_EL0 | DIT | SSBS | TCO => true,
        DAIF => sctlr & SCTLR_UMA != 0,
        TPIDRRO_EL0 => !write,
        CTR_EL0 => !write && sctlr & SCTLR_UCT != 0,
        DCZID_EL0 => !write,
        CNTFRQ_EL0 => !write && k & 3 != 0,
        CNTPCT_EL0 | CNTPCTSS_EL0 => !write && k & 1 != 0,
        CNTVCT_EL0 | CNTVCTSS_EL0 => !write && (k >> 1) & 1 != 0,
        CNTV_TVAL_EL0 | CNTV_CTL_EL0 | CNTV_CVAL_EL0 => (k >> 8) & 1 != 0,
        CNTP_TVAL_EL0 | CNTP_CTL_EL0 | CNTP_CVAL_EL0 => (k >> 9) & 1 != 0,
        _ => false,
    }
}

/// `MRS Xt, <reg>`: the value, or the trap. `reg` is the packed encoding ([`enc`], or
/// [`enc_of_insn`] of the instruction word). Registers are read from `sys` and `cpu`, device ones
/// through `dev`. An unknown register is UNDEFINED, as are the ones EL0 may not read.
pub fn mrs(cpu: &Cpu, sys: &SysRegs, dev: &mut dyn SysDevices, reg: u32) -> Result<u64, Trap> {
    if cpu.el == 0 && !el0_allowed(sys, reg, false) {
        return Err(Trap::Undefined);
    }
    if is_pauth_key(reg) {
        return Ok(0);
    }
    let idx = sys.index as usize;
    let v = match reg {
        NZCV => cpu.nzcv & NZCV_MASK,
        DAIF => sys.daif,
        CURRENT_EL => (cpu.el as u64) << 2,
        SPSEL => sys.spsel as u64,
        PAN => sys.pstate_extra & PSTATE_PAN,
        UAO => sys.pstate_extra & PSTATE_UAO,
        DIT => sys.pstate_extra & PSTATE_DIT,
        SSBS => sys.pstate_extra & PSTATE_SSBS,
        TCO => sys.pstate_extra & PSTATE_TCO,
        FPCR => cpu.fpcr,
        FPSR => cpu.fpsr,
        SP_EL0 => {
            if sys.spsel != 0 {
                sys.sp_el0
            } else {
                cpu.sp
            }
        }
        SPSR_EL1 => sys.spsr_el1,
        ELR_EL1 => sys.elr_el1,
        SCTLR_EL1 => sys.sctlr_el1,
        ACTLR_EL1 => sys.actlr_el1,
        CPACR_EL1 => sys.cpacr_el1,
        TTBR0_EL1 => sys.ttbr0_el1,
        TTBR1_EL1 => sys.ttbr1_el1,
        TCR_EL1 => sys.tcr_el1,
        AFSR0_EL1 => sys.afsr0_el1,
        AFSR1_EL1 => sys.afsr1_el1,
        ESR_EL1 => sys.esr_el1,
        FAR_EL1 => sys.far_el1,
        PAR_EL1 => sys.par_el1,
        MAIR_EL1 => sys.mair_el1,
        AMAIR_EL1 => sys.amair_el1,
        VBAR_EL1 => sys.vbar_el1,
        // Interrupts pending at the CPU, masked or not.
        ISR_EL1 => {
            (if dev.irq_line(idx) { 1 << 7 } else { 0 }) | (if dev.fiq_line(idx) { 1 << 6 } else { 0 })
        }
        CONTEXTIDR_EL1 => sys.contextidr_el1,
        TPIDR_EL1 => cpu.tpidr_el1,
        TPIDR_EL0 => cpu.tpidr_el0,
        TPIDRRO_EL0 => cpu.tpidrro_el0,
        CNTKCTL_EL1 => sys.cntkctl_el1,
        MDSCR_EL1 => sys.mdscr_el1,
        OSLSR_EL1 => OSLSR,
        CSSELR_EL1 => sys.csselr_el1,

        // Identification.
        MIDR_EL1 => MIDR,
        MPIDR_EL1 => sys.mpidr,
        REVIDR_EL1 => 0,
        ID_AA64PFR0_EL1 => ID_AA64PFR0,
        ID_AA64DFR0_EL1 => ID_AA64DFR0,
        ID_AA64ISAR0_EL1 => ID_AA64ISAR0,
        ID_AA64ISAR1_EL1 => ID_AA64ISAR1,
        ID_AA64MMFR0_EL1 => ID_AA64MMFR0,
        ID_AA64MMFR1_EL1 => ID_AA64MMFR1,
        CTR_EL0 => CTR_VALUE,
        DCZID_EL0 => DCZID,
        CLIDR_EL1 => CLIDR,
        AIDR_EL1 => 0,
        // CCSIDR for CSSELR's level: L1 (level 0), else the L2 geometry.
        CCSIDR_EL1 => {
            if sys.csselr_el1 >> 1 == 0 {
                (127 << 13) | (7 << 3) | 2
            } else {
                (2047 << 13) | (15 << 3) | 2
            }
        }

        r if is_timer(r) => return dev.timer_read(idx, r).ok_or(Trap::Undefined),
        r if is_icc(r) => return dev.icc_read(idx, r).ok_or(Trap::Undefined),
        // The rest of the ID space, debug and PMU registers read as zero.
        r if is_id_space(r) || is_debug_or_pmu(r) => 0,
        // Apple implementation-defined registers (the vmapple kernel reads error-status registers
        // there when it reports a machine error): zero means no error recorded.
        r if is_impdef(r) => 0,
        _ => return Err(Trap::Undefined),
    };
    Ok(v)
}

fn set_extra(sys: &mut SysRegs, bit: u64, v: u64) -> bool {
    let old = sys.pstate_extra;
    sys.pstate_extra = (old & !bit) | (v & bit);
    old != sys.pstate_extra
}

/// DAIF lowered: did a bit that gates an asynchronous exception go from masked to unmasked?
fn daif_effect(old: u64, new: u64) -> Effect {
    if old & !new & DAIF_ASYNC != 0 {
        Effect::InterruptMask
    } else {
        Effect::None
    }
}

/// `MSR <reg>, Xt`. Writes the register and says what the dispatcher must do about it. Values are
/// stored as written except where Henge masks: NZCV, DAIF, FPCR (`0x07ff9f00`), FPSR (`0xf800009f`),
/// VBAR (low 11 bits clear), CSSELR (low 4 bits), and the single-bit PSTATE registers.
pub fn msr(cpu: &mut Cpu, sys: &mut SysRegs, dev: &mut dyn SysDevices, reg: u32, v: u64) -> Result<Effect, Trap> {
    if cpu.el == 0 && !el0_allowed(sys, reg, true) {
        return Err(Trap::Undefined);
    }
    let idx = sys.index as usize;
    match reg {
        NZCV => cpu.nzcv = v & NZCV_MASK,
        DAIF => {
            let old = sys.daif;
            sys.daif = v & DAIF_MASK;
            return Ok(daif_effect(old, sys.daif));
        }
        SPSEL => {
            let el = cpu.el;
            sys.sp_switch(cpu, el, (v & 1) as u8);
        }
        PAN => {
            return Ok(if set_extra(sys, PSTATE_PAN, v) { Effect::Pan } else { Effect::None });
        }
        UAO => {
            set_extra(sys, PSTATE_UAO, v);
        }
        DIT => {
            set_extra(sys, PSTATE_DIT, v);
        }
        SSBS => {
            set_extra(sys, PSTATE_SSBS, v);
        }
        TCO => {
            set_extra(sys, PSTATE_TCO, v);
        }
        FPCR => {
            cpu.fpcr = v & 0x07ff_9f00;
            return Ok(Effect::Fp);
        }
        FPSR => {
            cpu.fpsr = v & 0xf800_009f;
            return Ok(Effect::Fp);
        }
        SP_EL0 => {
            // SP_EL0 is not accessible as a register while it is the SP.
            if sys.spsel == 0 {
                return Err(Trap::Undefined);
            }
            sys.sp_el0 = v;
        }
        SPSR_EL1 => sys.spsr_el1 = v,
        ELR_EL1 => sys.elr_el1 = v,
        SCTLR_EL1 => {
            // xnu flips the PAC enables (EnIA/IB/DA/DB) on every process switch: those are not regime.
            let changed = sys.sctlr_el1 ^ v;
            sys.sctlr_el1 = v;
            if changed & SCTLR_REGIME != 0 {
                return Ok(Effect::TranslationRegime(Regime::SCTLR));
            }
        }
        ACTLR_EL1 => sys.actlr_el1 = v,
        CPACR_EL1 => {
            let changed = sys.cpacr_el1 ^ v;
            sys.cpacr_el1 = v;
            if changed & (3 << 20) != 0 {
                return Ok(Effect::Cpacr);
            }
        }
        TTBR0_EL1 => {
            // A process switch. Bit 0 (CnP) is not part of the address; bits 63:48 are the ASID unless
            // TCR.A1 moves it to TTBR1 (then they are ignored here).
            let old = sys.ttbr0_el1;
            sys.ttbr0_el1 = v;
            if (old ^ v) & 0x0000_ffff_ffff_fffe != 0 {
                return Ok(Effect::TranslationRegime(Regime::TTBR0));
            }
            if sys.tcr_el1 & TCR_A1 == 0 {
                let (o, n) = (mask_asid(sys.tcr_el1, (old >> 48) as u16), mask_asid(sys.tcr_el1, (v >> 48) as u16));
                if o != n {
                    return Ok(Effect::Asid { old: o, new: n });
                }
            }
        }
        TTBR1_EL1 => {
            // Rewritten unchanged on context switches; its ASID field only counts with TCR.A1.
            let care = if sys.tcr_el1 & TCR_A1 != 0 { !0u64 } else { 0x0000_ffff_ffff_ffff };
            let changed = (sys.ttbr1_el1 ^ v) & care;
            sys.ttbr1_el1 = v;
            if changed != 0 {
                return Ok(Effect::TranslationRegime(Regime::TTBR1));
            }
        }
        TCR_EL1 => {
            let changed = sys.tcr_el1 != v;
            sys.tcr_el1 = v;
            if changed {
                return Ok(Effect::TranslationRegime(Regime::TCR));
            }
        }
        AFSR0_EL1 => sys.afsr0_el1 = v,
        AFSR1_EL1 => sys.afsr1_el1 = v,
        ESR_EL1 => sys.esr_el1 = v,
        FAR_EL1 => sys.far_el1 = v,
        PAR_EL1 => sys.par_el1 = v,
        MAIR_EL1 => {
            let changed = sys.mair_el1 != v;
            sys.mair_el1 = v;
            if changed {
                return Ok(Effect::TranslationRegime(Regime::MAIR));
            }
        }
        AMAIR_EL1 => sys.amair_el1 = v,
        VBAR_EL1 => {
            let old = sys.vbar_el1;
            sys.vbar_el1 = v & !0x7ff;
            if old != sys.vbar_el1 {
                return Ok(Effect::Vbar);
            }
        }
        CONTEXTIDR_EL1 => sys.contextidr_el1 = v,
        TPIDR_EL1 => cpu.tpidr_el1 = v,
        TPIDR_EL0 => cpu.tpidr_el0 = v,
        TPIDRRO_EL0 => cpu.tpidrro_el0 = v,
        CNTKCTL_EL1 => {
            let changed = sys.cntkctl_el1 != v;
            sys.cntkctl_el1 = v;
            if changed {
                return Ok(Effect::Cntkctl);
            }
        }
        MDSCR_EL1 => sys.mdscr_el1 = v,
        CSSELR_EL1 => sys.csselr_el1 = v & 0xf,
        // Timers follow their registers at once, as in hardware: a masked timer must drop its line
        // before the handler's EOI.
        r if is_timer_writable(r) => {
            return if dev.timer_write(idx, r, v) { Ok(Effect::Timer) } else { Err(Trap::Undefined) };
        }
        // PAuth keys: dropped, since signing is a no-op.
        r if is_pauth_key(r) => {}
        r if is_icc(r) => {
            return if dev.icc_write(idx, r, v) { Ok(Effect::Interrupt) } else { Err(Trap::Undefined) };
        }
        // Debug and PMU registers, and Apple's implementation-defined ones: ignored.
        r if is_debug_or_pmu(r) || is_impdef(r) => {}
        _ => return Err(Trap::Undefined),
    }
    Ok(Effect::None)
}

/// MSR (immediate) to a PSTATE field: `op1`, `op2` and `CRm` (the immediate) of the instruction.
/// SPSel, PAN, UAO, SSBS, DIT, TCO, DAIFSet and DAIFClr; at EL0 only DAIFSet/Clr (with SCTLR.UMA),
/// DIT, SSBS and TCO.
pub fn msr_imm(cpu: &mut Cpu, sys: &mut SysRegs, op1: u32, op2: u32, crm: u32) -> Result<Effect, Trap> {
    const SPSEL_F: u32 = 0o05;
    const PAN_F: u32 = 0o04;
    const UAO_F: u32 = 0o03;
    const SSBS_F: u32 = 0o31;
    const DIT_F: u32 = 0o32;
    const TCO_F: u32 = 0o34;
    const DAIFSET_F: u32 = 0o36;
    const DAIFCLR_F: u32 = 0o37;
    let field = (op1 & 7) << 3 | (op2 & 7);
    let imm = (crm & 0xf) as u64;
    if cpu.el == 0 {
        match field {
            DAIFSET_F | DAIFCLR_F if sys.sctlr_el1 & SCTLR_UMA == 0 => return Err(Trap::Undefined),
            DAIFSET_F | DAIFCLR_F | SSBS_F | DIT_F | TCO_F => {}
            _ => return Err(Trap::Undefined),
        }
    }
    match field {
        SPSEL_F => {
            let el = cpu.el;
            sys.sp_switch(cpu, el, (imm & 1) as u8);
            Ok(Effect::None)
        }
        DAIFSET_F => {
            sys.daif |= (imm << 6) & DAIF_MASK;
            Ok(Effect::None)
        }
        DAIFCLR_F => {
            let old = sys.daif;
            sys.daif &= !((imm << 6) & DAIF_MASK);
            Ok(daif_effect(old, sys.daif))
        }
        PAN_F => Ok(if set_extra(sys, PSTATE_PAN, imm << 22) { Effect::Pan } else { Effect::None }),
        UAO_F => {
            set_extra(sys, PSTATE_UAO, imm << 23);
            Ok(Effect::None)
        }
        DIT_F => {
            set_extra(sys, PSTATE_DIT, imm << 24);
            Ok(Effect::None)
        }
        SSBS_F => {
            set_extra(sys, PSTATE_SSBS, imm << 12);
            Ok(Effect::None)
        }
        TCO_F => {
            set_extra(sys, PSTATE_TCO, imm << 25);
            Ok(Effect::None)
        }
        _ => Err(Trap::Undefined),
    }
}

/// WFI: `Effect::Wait(Wait::Wfi)`. At EL0 with SCTLR_EL1.nTWI clear it traps (EC 0x01), which Henge
/// does not do.
pub fn wfi(cpu: &Cpu, sys: &SysRegs) -> Result<Effect, Trap> {
    if cpu.el == 0 && sys.sctlr_el1 & SCTLR_NTWI == 0 {
        return Err(Trap::Wfx { wfe: false });
    }
    Ok(Effect::Wait(Wait::Wfi))
}

/// WFE: `Effect::Wait(Wait::Wfe)`; at EL0 with SCTLR_EL1.nTWE clear it traps (EC 0x01).
pub fn wfe(cpu: &Cpu, sys: &SysRegs) -> Result<Effect, Trap> {
    if cpu.el == 0 && sys.sctlr_el1 & SCTLR_NTWE == 0 {
        return Err(Trap::Wfx { wfe: true });
    }
    Ok(Effect::Wait(Wait::Wfe))
}

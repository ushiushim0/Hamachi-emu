use super::exc::{
    ec, esr, esr_brk, esr_dabt, esr_fp_trap, esr_hvc, esr_iabt, esr_pc_align, esr_smc, esr_sp_align,
    esr_svc, esr_sysreg, esr_sysreg_enc, esr_undefined, esr_wfx, fsc, Isv, ESR_IL,
};
use super::op::{par_of, AtAccess, AtRequest, AtWalk, DcOp, IcOp, SysEffect, Tlbi, TlbiScope};
use super::reg::*;
use super::regs::*;
use super::*;
use crate::state::{Abort, Cpu};
use std::collections::HashMap;

fn reset_cpu(index: u32) -> (Cpu, SysRegs) {
    let mut cpu = Cpu::default();
    let mut sys = SysRegs::new(index);
    sys.reset(&mut cpu);
    (cpu, sys)
}

#[derive(Default)]
struct MockDevices {
    icc: HashMap<(usize, u32), u64>,
    timer: HashMap<(usize, u32), u64>,
    irq: bool,
    fiq: bool,
    last_icc_write: Option<(usize, u32, u64)>,
    last_timer_write: Option<(usize, u32, u64)>,
}

impl SysDevices for MockDevices {
    fn icc_read(&mut self, cpu: usize, reg: u32) -> Option<u64> {
        self.icc.get(&(cpu, reg)).copied()
    }
    fn icc_write(&mut self, cpu: usize, reg: u32, value: u64) -> bool {
        self.last_icc_write = Some((cpu, reg, value));
        self.icc.insert((cpu, reg), value);
        true
    }
    fn timer_read(&mut self, cpu: usize, reg: u32) -> Option<u64> {
        self.timer.get(&(cpu, reg)).copied()
    }
    fn timer_write(&mut self, cpu: usize, reg: u32, value: u64) -> bool {
        self.last_timer_write = Some((cpu, reg, value));
        self.timer.insert((cpu, reg), value);
        true
    }
    fn irq_line(&mut self, _cpu: usize) -> bool {
        self.irq
    }
    fn fiq_line(&mut self, _cpu: usize) -> bool {
        self.fiq
    }
}

fn no_walk(_: AtRequest) -> AtWalk {
    panic!("walker should not be called")
}

// ---- Reset values and identification registers ----

#[test]
fn reset_values_match_henge() {
    let mut cpu = Cpu::default();
    cpu.x = [0xaa; 31];
    cpu.sp = 0x1234;
    cpu.pc = 0x5678;
    cpu.nzcv = NZCV_MASK;
    cpu.fpcr = 0x100;
    cpu.fpsr = 0x200;
    cpu.tpidr_el0 = 0x300;
    cpu.tpidrro_el0 = 0x400;
    cpu.v = [0x55; 32];
    cpu.el = 0;
    // Translator-owned fields that reset must leave intact.
    cpu.seg_table = 0xdead_beef;
    cpu.exit_routine = 0xcafe_babe;
    cpu.host_sp = 0xfeed_face;

    let mut sys = SysRegs::new(3);
    sys.vbar_el1 = 0x1000_0000;
    sys.tcr_el1 = 0x1234;
    sys.sp_el0 = 0x9999;
    sys.daif = 0;

    sys.reset(&mut cpu);

    assert_eq!(sys.index, 3);
    assert_eq!(sys.mpidr, 0x8000_0003);
    assert_eq!(sys.el, 1);
    assert_eq!(cpu.el, 1);
    assert_eq!(sys.spsel, 1);
    assert_eq!(sys.daif, DAIF_MASK);
    assert_eq!(sys.pstate_extra, 0);
    assert_eq!(sys.sctlr_el1, SCTLR_RESET);
    assert_eq!(sys.sctlr_el1, 0x30d0_0800);
    assert_eq!(sys.vbar_el1, 0);
    assert_eq!(sys.tcr_el1, 0);
    assert_eq!(sys.sp_el0, 0);
    assert_eq!(sys.sp_el1, 0);
    assert_eq!(cpu.x, [0; 31]);
    assert_eq!(cpu.sp, 0);
    assert_eq!(cpu.pc, 0);
    assert_eq!(cpu.nzcv, 0);
    assert_eq!(cpu.fpcr, 0);
    assert_eq!(cpu.fpsr, 0);
    assert_eq!(cpu.tpidr_el0, 0);
    assert_eq!(cpu.tpidrro_el0, 0);
    assert_eq!(cpu.v, [0; 32]);
    // Non-architectural fields survive reset.
    assert_eq!(cpu.seg_table, 0xdead_beef);
    assert_eq!(cpu.exit_routine, 0xcafe_babe);
    assert_eq!(cpu.host_sp, 0xfeed_face);

    // Custom MPIDR survives reset too (as in Henge's PSCI CPU_ON).
    sys.mpidr = 0x8000_0103;
    sys.reset(&mut cpu);
    assert_eq!(sys.mpidr, 0x8000_0103);
}

#[test]
fn id_and_fixed_registers_match_henge() {
    let (mut cpu, mut sys) = reset_cpu(2);
    let mut dev = NoDevices;

    let expected = [
        (MIDR_EL1, MIDR),
        (MPIDR_EL1, 0x8000_0002),
        (REVIDR_EL1, 0),
        (ID_AA64PFR0_EL1, ID_AA64PFR0),
        (ID_AA64DFR0_EL1, ID_AA64DFR0),
        (ID_AA64ISAR0_EL1, ID_AA64ISAR0),
        (ID_AA64ISAR1_EL1, ID_AA64ISAR1),
        (ID_AA64MMFR0_EL1, ID_AA64MMFR0),
        (ID_AA64MMFR1_EL1, ID_AA64MMFR1),
        (CTR_EL0, CTR_VALUE),
        (DCZID_EL0, DCZID),
        (CLIDR_EL1, CLIDR),
        (AIDR_EL1, 0),
        (OSLSR_EL1, OSLSR),
        (CURRENT_EL, 1 << 2),
    ];
    for (r, want) in expected {
        assert_eq!(mrs(&cpu, &sys, &mut dev, r), Ok(want), "reg {r:#x}");
    }

    // CCSIDR reflects CSSELR_EL1 level: level 0 (L1) vs level >= 1 (L2).
    assert_eq!(mrs(&cpu, &sys, &mut dev, CCSIDR_EL1), Ok((127 << 13) | (7 << 3) | 2));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CSSELR_EL1, 0x2), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CCSIDR_EL1), Ok((2047 << 13) | (15 << 3) | 2));
    // CSSELR masks to low 4 bits.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CSSELR_EL1, 0xff), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CSSELR_EL1), Ok(0xf));

    // Unmodelled ID space, debug/PMU, Apple impdef, and PAuth key registers read 0.
    let zero_reads = [
        enc(3, 0, 0, 7, 2),  // ID_AA64MMFR2_EL1 (in ID space)
        enc(2, 0, 0, 0, 4),  // DBGBVR0_EL1 (debug)
        enc(3, 3, 9, 13, 0), // PMCCNTR_EL0 (PMU)
        enc(3, 6, 15, 0, 0), // Apple impdef
        enc(3, 0, 2, 1, 0),  // APIAKeyLo_EL1 (PAuth key)
    ];
    for r in zero_reads {
        assert_eq!(mrs(&cpu, &sys, &mut dev, r), Ok(0), "zero-read reg {r:#x}");
    }

    // Writes to read-only ID registers trap; writes to debug/PMU/impdef/PAuth keys are ignored.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, MIDR_EL1, 1), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, MPIDR_EL1, 1), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, ID_AA64PFR0_EL1, 1), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CURRENT_EL, 0), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, enc(2, 0, 1, 0, 4), 1), Ok(Effect::None)); // OSLAR_EL1
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, enc(3, 3, 9, 12, 0), 1), Ok(Effect::None)); // PMCR_EL0
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, enc(3, 6, 15, 0, 0), 1), Ok(Effect::None)); // impdef
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, enc(3, 0, 2, 1, 0), 1), Ok(Effect::None)); // PAuth key
}

// ---- MRS/MSR round trips, masking, effects, and devices ----

#[test]
fn mrs_msr_round_trips_and_masks() {
    let (mut cpu, mut sys) = reset_cpu(0);
    let mut dev = NoDevices;

    let rw_regs = [
        (ACTLR_EL1, 0x1122_3344_5566_7788),
        (AFSR0_EL1, 0x1020_3040_5060_7080),
        (AFSR1_EL1, 0x8070_6050_4030_2010),
        (ESR_EL1, 0x9600_0004),
        (FAR_EL1, 0xffff_ff80_0000_1234),
        (ELR_EL1, 0xffff_fff0_0700_4000),
        (SPSR_EL1, 0x6000_03c5),
        (PAR_EL1, 0x0000_0000_8000_1180),
        (AMAIR_EL1, 0xdead_beef_cafe_0001),
        (CONTEXTIDR_EL1, 0x0000_1234),
        (TPIDR_EL1, 0xffff_ff80_1000_0000),
        (TPIDR_EL0, 0x0000_0001_0000_2000),
        (TPIDRRO_EL0, 0x0000_0001_0000_3000),
        (MDSCR_EL1, 0x0000_8001),
    ];
    for (r, val) in rw_regs {
        assert_eq!(msr(&mut cpu, &mut sys, &mut dev, r, val), Ok(Effect::None), "msr {r:#x}");
        assert_eq!(mrs(&cpu, &sys, &mut dev, r), Ok(val), "mrs {r:#x}");
    }

    // NZCV masks to bits 31..28.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, NZCV, u64::MAX), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, NZCV), Ok(NZCV_MASK));

    // FPCR / FPSR mask as Henge does and return Effect::Fp.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, FPCR, u64::MAX), Ok(Effect::Fp));
    assert_eq!(mrs(&cpu, &sys, &mut dev, FPCR), Ok(0x07ff_9f00));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, FPSR, u64::MAX), Ok(Effect::Fp));
    assert_eq!(mrs(&cpu, &sys, &mut dev, FPSR), Ok(0xf800_009f));

    // VBAR clears low 11 bits and returns Effect::Vbar only when changed.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, VBAR_EL1, 0xffff_fff0_0000_1fff), Ok(Effect::Vbar));
    assert_eq!(mrs(&cpu, &sys, &mut dev, VBAR_EL1), Ok(0xffff_fff0_0000_1800));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, VBAR_EL1, 0xffff_fff0_0000_1805), Ok(Effect::None));

    // PSTATE single-bit registers.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, PAN, PSTATE_PAN), Ok(Effect::Pan));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, PAN, PSTATE_PAN), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, PAN), Ok(PSTATE_PAN));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, UAO, u64::MAX), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, UAO), Ok(PSTATE_UAO));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, DIT, u64::MAX), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, DIT), Ok(PSTATE_DIT));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, SSBS, u64::MAX), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, SSBS), Ok(PSTATE_SSBS));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TCO, u64::MAX), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, TCO), Ok(PSTATE_TCO));

    // SP_EL0 accessible for R/W when SPSel == 1; when SPSel == 0, read returns Cpu.sp and write traps.
    cpu.sp = 0x1111_0000;
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, SP_EL0, 0x2222_0000), Ok(Effect::None));
    assert_eq!(mrs(&cpu, &sys, &mut dev, SP_EL0), Ok(0x2222_0000));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, SPSEL, 0), Ok(Effect::None));
    assert_eq!(cpu.sp, 0x2222_0000);
    assert_eq!(sys.sp_el1, 0x1111_0000);
    assert_eq!(mrs(&cpu, &sys, &mut dev, SP_EL0), Ok(0x2222_0000));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, SP_EL0, 0x3333_0000), Err(Trap::Undefined));

    // enc_of_insn extracts bits 20..5.
    let mrs_sctlr_x0 = 0xd538_1000u32; // mrs x0, sctlr_el1
    assert_eq!(enc_of_insn(mrs_sctlr_x0), SCTLR_EL1);
    assert_eq!(fields(SCTLR_EL1), (3, 0, 1, 0, 0));
}

#[test]
fn translation_regime_and_asid_effects() {
    let (mut cpu, mut sys) = reset_cpu(0);
    let mut dev = NoDevices;

    // SCTLR_EL1: PAC bits do not trigger a regime flush; M/WXN/E0E/EE do.
    let sctlr = sys.sctlr_el1;
    let pac_en = (1 << 31) | (1 << 30) | (1 << 27) | (1 << 13);
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, SCTLR_EL1, sctlr | pac_en), Ok(Effect::None));
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, SCTLR_EL1, sctlr | pac_en | SCTLR_M),
        Ok(Effect::TranslationRegime(Regime::SCTLR))
    );
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, SCTLR_EL1, sctlr | pac_en | SCTLR_M | SCTLR_WXN),
        Ok(Effect::TranslationRegime(Regime::SCTLR))
    );

    // TCR_EL1 and MAIR_EL1 emit TranslationRegime only when modified.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TCR_EL1, TCR_AS), Ok(Effect::TranslationRegime(Regime::TCR)));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TCR_EL1, TCR_AS), Ok(Effect::None));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, MAIR_EL1, 0x00ff), Ok(Effect::TranslationRegime(Regime::MAIR)));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, MAIR_EL1, 0x00ff), Ok(Effect::None));

    // TTBR0_EL1: base change -> TranslationRegime; ASID-only -> Asid; CnP-only -> None.
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR0_EL1, (1u64 << 48) | 0x4000_0000),
        Ok(Effect::TranslationRegime(Regime::TTBR0))
    );
    assert_eq!(sys.asid(), 1);
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR0_EL1, (0x0102u64 << 48) | 0x4000_0000),
        Ok(Effect::Asid { old: 1, new: 0x0102 })
    );
    assert_eq!(sys.asid(), 0x0102);
    // Flipping only CnP (bit 0) is not a base or ASID change.
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR0_EL1, (0x0102u64 << 48) | 0x4000_0001),
        Ok(Effect::None)
    );

    // With TCR.AS cleared (8-bit ASIDs), upper ASID byte changes are masked out.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TCR_EL1, 0), Ok(Effect::TranslationRegime(Regime::TCR)));
    assert_eq!(sys.asid(), 0x02);
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR0_EL1, (0x9902u64 << 48) | 0x4000_0001),
        Ok(Effect::None)
    );
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR0_EL1, (0x9905u64 << 48) | 0x4000_0001),
        Ok(Effect::Asid { old: 0x02, new: 0x05 })
    );

    // TTBR1_EL1: ASID change ignored when TCR.A1 == 0, triggers flush when TCR.A1 == 1.
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR1_EL1, 0x8000_0000),
        Ok(Effect::TranslationRegime(Regime::TTBR1))
    );
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TTBR1_EL1, (7u64 << 48) | 0x8000_0000), Ok(Effect::None));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TCR_EL1, TCR_A1), Ok(Effect::TranslationRegime(Regime::TCR)));
    assert_eq!(sys.asid(), 7);
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR1_EL1, (8u64 << 48) | 0x8000_0000),
        Ok(Effect::TranslationRegime(Regime::TTBR1))
    );
    // And TTBR0 ASID-only change is ignored while TCR.A1 == 1.
    assert_eq!(
        msr(&mut cpu, &mut sys, &mut dev, TTBR0_EL1, (0x0010u64 << 48) | 0x4000_0001),
        Ok(Effect::None)
    );

    // CPACR_EL1 FPEN and CNTKCTL_EL1 effects.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CPACR_EL1, 1), Ok(Effect::None));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CPACR_EL1, 3 << 20), Ok(Effect::Cpacr));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTKCTL_EL1, 3), Ok(Effect::Cntkctl));
    assert_eq!(sys.el0_cnt(), 3);
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTKCTL_EL1, 3), Ok(Effect::None));
}

#[test]
fn device_registers_and_isr_forward_through_sys_devices() {
    let (mut cpu, mut sys) = reset_cpu(1);
    let mut dev = MockDevices::default();
    let icc_iar1 = enc(3, 0, 12, 12, 0);
    dev.icc.insert((1, icc_iar1), 33);
    dev.timer.insert((1, CNTFRQ_EL0), 24_000_000);
    dev.timer.insert((1, CNTPCT_EL0), 123_456);

    assert_eq!(mrs(&cpu, &sys, &mut dev, icc_iar1), Ok(33));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, ICC_PMR_EL1, 0xff), Ok(Effect::Interrupt));
    assert_eq!(dev.last_icc_write, Some((1, ICC_PMR_EL1, 0xff)));

    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTFRQ_EL0), Ok(24_000_000));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTPCT_EL0), Ok(123_456));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTV_CTL_EL0, 1), Ok(Effect::Timer));
    assert_eq!(dev.last_timer_write, Some((1, CNTV_CTL_EL0, 1)));
    // Read-only timer registers trap on write even at EL1.
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTFRQ_EL0, 1), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTPCT_EL0, 1), Err(Trap::Undefined));

    // ISR_EL1 reflects irq_line (bit 7) and fiq_line (bit 6), regardless of DAIF.
    assert_eq!(mrs(&cpu, &sys, &mut dev, ISR_EL1), Ok(0));
    dev.irq = true;
    assert_eq!(mrs(&cpu, &sys, &mut dev, ISR_EL1), Ok(1 << 7));
    dev.fiq = true;
    assert_eq!(mrs(&cpu, &sys, &mut dev, ISR_EL1), Ok((1 << 7) | (1 << 6)));

    // NoDevices refuses ICC and timer registers.
    let mut none = NoDevices;
    assert_eq!(mrs(&cpu, &sys, &mut none, ICC_PMR_EL1), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut none, ICC_PMR_EL1, 0), Err(Trap::Undefined));
    assert_eq!(mrs(&cpu, &sys, &mut none, CNTFRQ_EL0), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut none, CNTV_CTL_EL0, 1), Err(Trap::Undefined));
}

#[test]
fn el0_access_traps_and_gating() {
    let (mut cpu, mut sys) = reset_cpu(0);
    let mut dev = MockDevices::default();
    dev.timer.insert((0, CNTFRQ_EL0), 24_000_000);
    dev.timer.insert((0, CNTPCT_EL0), 100);
    dev.timer.insert((0, CNTPCTSS_EL0), 100);
    dev.timer.insert((0, CNTVCT_EL0), 200);
    dev.timer.insert((0, CNTVCTSS_EL0), 200);
    dev.timer.insert((0, CNTV_CTL_EL0), 0);
    dev.timer.insert((0, CNTP_CTL_EL0), 0);
    dev.icc.insert((0, ICC_PMR_EL1), 0xff);

    // Move to EL0.
    sys.sp_switch(&mut cpu, 0, 0);

    // Always-allowed EL0 R/W registers.
    for (r, v) in [
        (NZCV, 0xa000_0000),
        (FPCR, 0x0040_0000),
        (FPSR, 0x0800_0001),
        (TPIDR_EL0, 0x1234_5678),
        (DIT, PSTATE_DIT),
        (SSBS, PSTATE_SSBS),
        (TCO, PSTATE_TCO),
    ] {
        assert!(msr(&mut cpu, &mut sys, &mut dev, r, v).is_ok(), "EL0 msr {r:#x}");
        assert_eq!(mrs(&cpu, &sys, &mut dev, r), Ok(v), "EL0 mrs {r:#x}");
    }

    // Read-only at EL0: TPIDRRO_EL0 and DCZID_EL0.
    cpu.tpidrro_el0 = 0xfeed;
    assert_eq!(mrs(&cpu, &sys, &mut dev, TPIDRRO_EL0), Ok(0xfeed));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, TPIDRRO_EL0, 0), Err(Trap::Undefined));
    assert_eq!(mrs(&cpu, &sys, &mut dev, DCZID_EL0), Ok(DCZID));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, DCZID_EL0, 0), Err(Trap::Undefined));

    // Privileged registers trap at EL0.
    for r in [
        SCTLR_EL1, VBAR_EL1, TTBR0_EL1, CURRENT_EL, SPSEL, SP_EL0, PAN, UAO, MIDR_EL1, ICC_PMR_EL1,
        enc(3, 0, 2, 1, 0),  // PAuth key
        enc(3, 6, 15, 0, 0), // Apple impdef
    ] {
        assert_eq!(mrs(&cpu, &sys, &mut dev, r), Err(Trap::Undefined), "EL0 read {r:#x}");
        assert_eq!(msr(&mut cpu, &mut sys, &mut dev, r, 0), Err(Trap::Undefined), "EL0 write {r:#x}");
    }

    // DAIF gated by SCTLR_EL1.UMA.
    assert_eq!(mrs(&cpu, &sys, &mut dev, DAIF), Err(Trap::Undefined));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, DAIF, 0), Err(Trap::Undefined));
    sys.sctlr_el1 |= SCTLR_UMA;
    assert_eq!(mrs(&cpu, &sys, &mut dev, DAIF), Ok(DAIF_MASK));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, DAIF, 0), Ok(Effect::InterruptMask));

    // CTR_EL0 gated by SCTLR_EL1.UCT (read-only).
    assert_eq!(mrs(&cpu, &sys, &mut dev, CTR_EL0), Err(Trap::Undefined));
    sys.sctlr_el1 |= SCTLR_UCT;
    assert_eq!(mrs(&cpu, &sys, &mut dev, CTR_EL0), Ok(CTR_VALUE));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CTR_EL0, 0), Err(Trap::Undefined));

    // Timer registers gated by CNTKCTL_EL1.
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTFRQ_EL0), Err(Trap::Undefined));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTPCT_EL0), Err(Trap::Undefined));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTVCT_EL0), Err(Trap::Undefined));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTV_CTL_EL0), Err(Trap::Undefined));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTP_CTL_EL0), Err(Trap::Undefined));

    sys.cntkctl_el1 = 1 << 0; // EL0PCTEN
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTFRQ_EL0), Ok(24_000_000));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTPCT_EL0), Ok(100));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTPCTSS_EL0), Ok(100));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTVCT_EL0), Err(Trap::Undefined));

    sys.cntkctl_el1 = 1 << 1; // EL0VCTEN
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTFRQ_EL0), Ok(24_000_000));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTVCT_EL0), Ok(200));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTVCTSS_EL0), Ok(200));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTPCT_EL0), Err(Trap::Undefined));

    sys.cntkctl_el1 = 1 << 8; // EL0VTEN
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTV_CTL_EL0), Ok(0));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTV_CTL_EL0, 1), Ok(Effect::Timer));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTP_CTL_EL0), Err(Trap::Undefined));

    sys.cntkctl_el1 = 1 << 9; // EL0PTEN
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTP_CTL_EL0), Ok(0));
    assert_eq!(msr(&mut cpu, &mut sys, &mut dev, CNTP_CTL_EL0, 1), Ok(Effect::Timer));
    assert_eq!(mrs(&cpu, &sys, &mut dev, CNTV_CTL_EL0), Err(Trap::Undefined));
}

#[test]
fn msr_imm_and_wfx_semantics() {
    let (mut cpu, mut sys) = reset_cpu(0);

    // DAIFClr / DAIFSet (op1=3, op2=7 / op2=6).
    // Clearing only D (bit 3 = imm 8) does not unmask async interrupts.
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 7, 0b1000), Ok(Effect::None));
    assert_eq!(sys.daif, PSTATE_A | PSTATE_I | PSTATE_F);
    // Clearing I (bit 1 = imm 2) returns Effect::InterruptMask.
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 7, 0b0010), Ok(Effect::InterruptMask));
    assert_eq!(sys.daif, PSTATE_A | PSTATE_F);
    // Clearing I again (already clear) returns Effect::None.
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 7, 0b0010), Ok(Effect::None));
    // DAIFSet raises I back.
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 6, 0b0010), Ok(Effect::None));
    assert_eq!(sys.daif, PSTATE_A | PSTATE_I | PSTATE_F);

    // PAN (op1=0, op2=4), UAO (0, 3), SSBS (3, 1), DIT (3, 2), TCO (3, 4), SPSel (0, 5).
    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 4, 1), Ok(Effect::Pan));
    assert!(sys.pan());
    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 4, 1), Ok(Effect::None));
    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 3, 1), Ok(Effect::None));
    assert!(sys.uao());
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 1, 1), Ok(Effect::None));
    assert!(sys.ssbs());
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 2, 1), Ok(Effect::None));
    assert!(sys.dit());
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 4, 1), Ok(Effect::None));
    assert!(sys.tco());
    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 5, 0), Ok(Effect::None));
    assert_eq!(sys.spsel, 0);
    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 0, 0), Err(Trap::Undefined));

    // WFI/WFE at EL1 always yield Wait.
    assert_eq!(wfi(&cpu, &sys), Ok(Effect::Wait(Wait::Wfi)));
    assert_eq!(wfe(&cpu, &sys), Ok(Effect::Wait(Wait::Wfe)));

    // At EL0: nTWI / nTWE gate WFI / WFE; UMA gates DAIFSet/Clr; SPSel/PAN/UAO trap.
    sys.sp_switch(&mut cpu, 0, 0);
    assert_eq!(wfi(&cpu, &sys), Err(Trap::Wfx { wfe: false }));
    assert_eq!(wfe(&cpu, &sys), Err(Trap::Wfx { wfe: true }));
    assert_eq!(Trap::Wfx { wfe: true }.exception(0x1000), Exception::wfx(true, 0x1000));
    sys.sctlr_el1 |= SCTLR_NTWI | SCTLR_NTWE;
    assert_eq!(wfi(&cpu, &sys), Ok(Effect::Wait(Wait::Wfi)));
    assert_eq!(wfe(&cpu, &sys), Ok(Effect::Wait(Wait::Wfe)));

    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 5, 1), Err(Trap::Undefined));
    assert_eq!(msr_imm(&mut cpu, &mut sys, 0, 4, 0), Err(Trap::Undefined));
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 7, 2), Err(Trap::Undefined));
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 4, 0), Ok(Effect::None));
    assert!(!sys.tco());
    sys.sctlr_el1 |= SCTLR_UMA;
    assert_eq!(msr_imm(&mut cpu, &mut sys, 3, 7, 2), Ok(Effect::InterruptMask));
}

// ---- Exceptions and ERET ----

#[test]
fn exception_entry_from_el0_svc_and_eret_back() {
    let (mut cpu, mut sys) = reset_cpu(0);
    let vbar = 0xffff_fff0_0700_0000u64;
    sys.vbar_el1 = vbar;
    // Clear SPAN so exception entry sets PAN; set DSSBS so entry sets SSBS.
    sys.sctlr_el1 = (sys.sctlr_el1 & !SCTLR_SPAN) | SCTLR_DSSBS;
    // Set kernel SP_EL1 while in EL1h, then switch to EL0 with user SP.
    cpu.sp = 0xffff_ff80_0001_0000;
    sys.sp_el0 = 0x0000_0001_6fd0_0000;
    sys.sp_switch(&mut cpu, 0, 0);
    assert_eq!(cpu.sp, 0x0000_0001_6fd0_0000);
    assert_eq!(sys.sp_el1, 0xffff_ff80_0001_0000);

    cpu.pc = 0x0000_0001_0000_4000;
    cpu.nzcv = 0x6000_0000; // Z=1, C=1
    sys.daif = 0; // unmasked in EL0
    sys.pstate_extra = PSTATE_DIT; // DIT=1, PAN=0, SSBS=0
    sys.far_el1 = 0xdead_beef; // must remain untouched by SVC

    let expected_spsr = 0x6000_0000 | PSTATE_DIT; // EL0t: M[3:0] == 0
    let svc_exc = Exception::svc(0x80, cpu.pc);
    let new_pc = take(&mut cpu, &mut sys, svc_exc);

    // Lower EL (AArch64) synchronous vector: VBAR + 0x400 + 0x000.
    assert_eq!(new_pc, vbar + 0x400);
    assert_eq!(cpu.pc, vbar + 0x400);
    assert_eq!(sys.elr_el1, 0x0000_0001_0000_4004);
    assert_eq!(sys.spsr_el1, expected_spsr);
    assert_eq!(sys.esr_el1, ((ec::SVC64 as u64) << 26) | (ESR_IL as u64) | 0x80);
    assert_eq!(sys.far_el1, 0xdead_beef);
    // Entered EL1h with SP_EL1 loaded, user SP banked, DAIF masked, PAN=1, SSBS=1, DIT preserved.
    assert_eq!(cpu.el, 1);
    assert_eq!(sys.el, 1);
    assert_eq!(sys.spsel, 1);
    assert_eq!(cpu.sp, 0xffff_ff80_0001_0000);
    assert_eq!(sys.sp_el0, 0x0000_0001_6fd0_0000);
    assert_eq!(sys.daif, DAIF_MASK);
    assert!(sys.pan());
    assert!(sys.ssbs());
    assert!(sys.dit());

    // Kernel adjusts its own stack while handling SVC, then ERETs back to EL0.
    cpu.sp -= 0x100;
    let illegal = eret(&mut cpu, &mut sys).expect("ERET from EL1 succeeds");
    assert!(!illegal);
    assert_eq!(cpu.pc, 0x0000_0001_0000_4004);
    assert_eq!(cpu.el, 0);
    assert_eq!(sys.el, 0);
    assert_eq!(sys.spsel, 0);
    assert_eq!(cpu.sp, 0x0000_0001_6fd0_0000);
    assert_eq!(sys.sp_el1, 0xffff_ff80_0001_0000 - 0x100);
    assert_eq!(cpu.nzcv, 0x6000_0000);
    assert_eq!(sys.daif, 0);
    assert!(!sys.pan());
    assert!(!sys.ssbs());
    assert!(sys.dit());

    // ERET at EL0 is UNDEFINED.
    assert_eq!(eret(&mut cpu, &mut sys), Err(Trap::Undefined));
}

#[test]
fn exception_entry_from_el1_data_abort_and_irq() {
    let (mut cpu, mut sys) = reset_cpu(0);
    let vbar = 0xffff_fff0_0800_0000u64;
    sys.vbar_el1 = vbar;
    // SPAN=1 (at reset): PAN stays clear on exception entry.
    assert_ne!(sys.sctlr_el1 & SCTLR_SPAN, 0);
    cpu.sp = 0xffff_ff80_0002_0000;
    cpu.pc = 0xffff_fff0_0800_1234;
    cpu.nzcv = 0x8000_0000;
    sys.daif = PSTATE_D; // only D masked

    // Data abort from EL1h (translation fault level 3, write, not s1ptw).
    let fault_va = 0xffff_ff80_dead_0008u64;
    let dabt = Exception::dabt(cpu.el, fault_va, fsc::translation(3), true, false, cpu.pc);
    let vec_pc = take(&mut cpu, &mut sys, dabt);

    // Current EL with SPx, sync: VBAR + 0x200 + 0x000.
    assert_eq!(vec_pc, vbar + 0x200);
    assert_eq!(sys.elr_el1, 0xffff_fff0_0800_1234);
    assert_eq!(sys.far_el1, fault_va);
    assert_eq!(
        sys.esr_el1,
        ((ec::DABT_SAME as u64) << 26) | (ESR_IL as u64) | (1 << 6) | 0x07
    );
    assert_eq!(sys.spsr_el1, 0x8000_0000 | PSTATE_D | 0x5); // EL1h
    assert_eq!(sys.daif, DAIF_MASK);
    assert!(!sys.pan(), "SPAN=1 must leave PAN clear");
    assert_eq!(cpu.sp, 0xffff_ff80_0002_0000);

    // IRQ from EL1h: VBAR + 0x200 + 0x080; ESR and FAR untouched.
    let saved_esr = sys.esr_el1;
    let saved_far = sys.far_el1;
    cpu.pc = 0xffff_fff0_0800_5550;
    sys.daif = 0;
    let irq_pc = take(&mut cpu, &mut sys, Exception::Irq);
    assert_eq!(irq_pc, vbar + 0x280);
    assert_eq!(sys.elr_el1, 0xffff_fff0_0800_5550);
    assert_eq!(sys.esr_el1, saved_esr);
    assert_eq!(sys.far_el1, saved_far);
    assert_eq!(sys.spsr_el1, 0x8000_0000 | 0x5);
    assert_eq!(sys.daif, DAIF_MASK);

    // IRQ from EL1t (SPSel == 0): VBAR + 0x000 + 0x080, swaps SP_EL0 -> SP_EL1.
    sys.sp_el0 = 0xaaaa_0000;
    sys.sp_switch(&mut cpu, 1, 0);
    assert_eq!(cpu.sp, 0xaaaa_0000);
    cpu.pc = 0xffff_fff0_0800_6660;
    sys.daif = 0;
    let el1t_irq = take(&mut cpu, &mut sys, Exception::Irq);
    assert_eq!(el1t_irq, vbar + 0x080);
    assert_eq!(sys.spsr_el1 & 0x1f, 0x4); // EL1t
    assert_eq!(sys.spsel, 1);
    assert_eq!(cpu.sp, 0xffff_ff80_0002_0000);
    assert_eq!(sys.sp_el0, 0xaaaa_0000);

    // FIQ and SError from EL1h: VBAR + 0x300 and VBAR + 0x380.
    assert_eq!(take(&mut cpu, &mut sys, Exception::Fiq), vbar + 0x300);
    let serror_esr = esr(0x2f, 0x10);
    assert_eq!(take(&mut cpu, &mut sys, Exception::SError { esr: serror_esr }), vbar + 0x380);
    assert_eq!(sys.esr_el1, serror_esr as u64);
}

#[test]
fn eret_illegal_return_stays_at_el1() {
    let (mut cpu, mut sys) = reset_cpu(0);
    sys.sp_el0 = 0x1000;
    sys.sp_el1 = 0x2000;
    cpu.sp = 0x2000;
    sys.elr_el1 = 0x4000;

    // EL2h (M = 0b01001): illegal, kept at EL1h.
    sys.spsr_el1 = 0x9;
    assert_eq!(eret(&mut cpu, &mut sys), Ok(true));
    assert_eq!(cpu.el, 1);
    assert_eq!(sys.spsel, 1);
    assert_eq!(cpu.sp, 0x2000);
    assert_eq!(cpu.pc, 0x4000);

    // AArch32 (M[4] = 1, M[0] = 0): illegal, kept at EL1t.
    sys.spsr_el1 = 0x10;
    assert_eq!(eret(&mut cpu, &mut sys), Ok(true));
    assert_eq!(cpu.el, 1);
    assert_eq!(sys.spsel, 0);
    assert_eq!(cpu.sp, 0x1000);
}

#[test]
fn esr_builders_decode_insn_and_fp_trap() {
    assert_eq!(esr_svc(0x1234), (ec::SVC64 << 26) | ESR_IL | 0x1234);
    assert_eq!(esr_hvc(0x0001), (ec::HVC64 << 26) | ESR_IL | 0x0001);
    assert_eq!(esr_smc(0x0002), (ec::SMC64 << 26) | ESR_IL | 0x0002);
    assert_eq!(esr_brk(0x00ff), (ec::BRK << 26) | ESR_IL | 0x00ff);
    assert_eq!(esr_undefined(), ESR_IL);
    assert_eq!(esr_pc_align(), (ec::PC_ALIGN << 26) | ESR_IL);
    assert_eq!(esr_sp_align(), (ec::SP_ALIGN << 26) | ESR_IL);
    assert_eq!(esr_fp_trap(), (ec::FP_ACCESS << 26) | ESR_IL | (1 << 24) | (0xe << 20));
    assert_eq!(esr_wfx(false), (ec::WFX << 26) | ESR_IL | (1 << 24) | (0xe << 20));
    assert_eq!(esr_wfx(true), (ec::WFX << 26) | ESR_IL | (1 << 24) | (0xe << 20) | 1);

    // EC 0x18 sysreg trap ISS fields.
    let sr = esr_sysreg(3, 1, 2, 4, 5, 7, true);
    assert_eq!(sr >> 26, ec::SYSREG);
    assert_eq!((sr >> 20) & 3, 3);  // Op0
    assert_eq!((sr >> 17) & 7, 5);  // Op2
    assert_eq!((sr >> 14) & 7, 1);  // Op1
    assert_eq!((sr >> 10) & 15, 2); // CRn
    assert_eq!((sr >> 5) & 31, 7);  // Rt
    assert_eq!((sr >> 1) & 15, 4);  // CRm
    assert_eq!(sr & 1, 1);          // Direction = read
    assert_eq!(esr_sysreg_enc(enc(3, 1, 2, 4, 5), 7, true), sr);

    // Instruction abort & Data abort with ISV.
    assert_eq!(
        esr_iabt(0, fsc::external_walk(2), true),
        (ec::IABT_LOWER << 26) | ESR_IL | (1 << 7) | 0x16
    );
    let isv = Isv { sas: 3, sse: false, srt: 5, sf: true, ar: true };
    let dabt = esr_dabt(0, fsc::permission(3), true, false, Some(isv));
    assert_eq!(dabt >> 26, ec::DABT_LOWER);
    assert_eq!((dabt >> 24) & 1, 1);  // ISV
    assert_eq!((dabt >> 22) & 3, 3);  // SAS
    assert_eq!((dabt >> 21) & 1, 0);  // SSE
    assert_eq!((dabt >> 16) & 31, 5); // SRT
    assert_eq!((dabt >> 15) & 1, 1);  // SF
    assert_eq!((dabt >> 14) & 1, 1);  // AR
    assert_eq!((dabt >> 6) & 1, 1);   // WnR
    assert_eq!(dabt & 0x3f, fsc::permission(3));

    // Exception::from_abort maps Abort to IABT/DABT at the current EL.
    let abort = Abort { far: 0x1234, iss: fsc::access_flag(2) | (1 << 6), instruction: 0 };
    assert_eq!(
        Exception::from_abort(0, &abort, 0x800),
        Exception::Sync { esr: esr(ec::DABT_LOWER, abort.iss), far: Some(0x1234), elr: 0x800 }
    );
    let iabort = Abort { far: 0x9000, iss: fsc::translation(1), instruction: 1 };
    assert_eq!(
        Exception::from_abort(1, &iabort, 0x9000),
        Exception::Sync { esr: esr(ec::IABT_SAME, iabort.iss), far: Some(0x9000), elr: 0x9000 }
    );

    // decode_insn: SVC, HVC (EL1 vs EL0), BRK, SMC, unallocated op2.
    let svc_80 = 0xd400_0001 | (0x80 << 5);
    let hvc_0 = 0xd400_0002;
    let smc_0 = 0xd400_0003;
    let brk_1 = 0xd420_0000 | (1 << 5);
    let bad_op2 = svc_80 | (1 << 2);
    assert_eq!(Exception::decode_insn(0, svc_80, 0x100), ExcInsn::Take(Exception::svc(0x80, 0x100)));
    assert_eq!(Exception::decode_insn(1, hvc_0, 0x100), ExcInsn::Hvc(0));
    assert_eq!(Exception::decode_insn(0, hvc_0, 0x100), ExcInsn::Take(Exception::undefined(0x100)));
    assert_eq!(Exception::decode_insn(1, smc_0, 0x100), ExcInsn::Take(Exception::undefined(0x100)));
    assert_eq!(Exception::decode_insn(1, brk_1, 0x100), ExcInsn::Take(Exception::brk(1, 0x100)));
    assert_eq!(Exception::decode_insn(1, bad_op2, 0x100), ExcInsn::Take(Exception::undefined(0x100)));

    // CPACR_EL1.FPEN trapping rules.
    let (_, mut sys) = reset_cpu(0);
    for (fpen, el0_trap, el1_trap) in [(0, true, true), (1, true, false), (2, true, true), (3, false, false)] {
        sys.cpacr_el1 = (fpen as u64) << 20;
        assert_eq!(fp_trapped(&sys, 0), el0_trap, "FPEN={fpen} EL0");
        assert_eq!(fp_trapped(&sys, 1), el1_trap, "FPEN={fpen} EL1");
    }
}

// ---- DAIF masking of interrupts ----

#[test]
fn daif_masks_irq_and_fiq() {
    let (_, mut sys) = reset_cpu(0);

    // At reset DAIF is all masked: neither IRQ nor FIQ is delivered.
    assert_eq!(interrupt_pending(&sys, true, true), None);

    // Unmask IRQ only.
    sys.daif = DAIF_MASK & !PSTATE_I;
    assert_eq!(interrupt_pending(&sys, false, true), None);
    assert_eq!(interrupt_pending(&sys, true, false), Some(Exception::Irq));
    assert_eq!(interrupt_pending(&sys, true, true), Some(Exception::Irq));

    // Unmask FIQ only.
    sys.daif = DAIF_MASK & !PSTATE_F;
    assert_eq!(interrupt_pending(&sys, true, false), None);
    assert_eq!(interrupt_pending(&sys, false, true), Some(Exception::Fiq));
    assert_eq!(interrupt_pending(&sys, true, true), Some(Exception::Fiq));

    // Both unmasked: FIQ has priority over IRQ.
    sys.daif = 0;
    assert_eq!(interrupt_pending(&sys, true, true), Some(Exception::Fiq));
    assert_eq!(interrupt_pending(&sys, true, false), Some(Exception::Irq));
    assert_eq!(interrupt_pending(&sys, false, false), None);
}

// ---- TLBI operand decoding and SYS instructions ----

#[test]
fn tlbi_operand_decoding() {
    let (mut cpu, mut sys) = reset_cpu(0);
    // TG0 = 16 KB (0b10 << 14), TG1 = 16 KB (0b01 << 30), AS = 16-bit (TCR_AS).
    sys.tcr_el1 = (2 << 14) | (1 << 30) | TCR_AS;

    // VMALLE1 (local) and VMALLE1IS / VMALLE1OS (broadcast).
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 7, 0, 0),
        Tlbi { scope: TlbiScope::All, broadcast: false }
    );
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 3, 0, 0),
        Tlbi { scope: TlbiScope::All, broadcast: true }
    );
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 1, 0, 0),
        Tlbi { scope: TlbiScope::All, broadcast: true }
    );

    // ASIDE1IS with 16-bit vs 8-bit ASID.
    let xt_asid = 0x1234u64 << 48;
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 3, 2, xt_asid),
        Tlbi { scope: TlbiScope::Asid { asid: 0x1234 }, broadcast: true }
    );
    sys.tcr_el1 &= !TCR_AS;
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 7, 2, xt_asid),
        Tlbi { scope: TlbiScope::Asid { asid: 0x34 }, broadcast: false }
    );
    sys.tcr_el1 |= TCR_AS;

    // VAE1IS for a user VA (aligned down to 16 KB granule) and VAALE1 for a kernel VA (sign-extended).
    let user_va = 0x0000_0001_2345_6000u64; // not 16 KB aligned (0x6000 -> 0x4000)
    let xt_user = (0x0042u64 << 48) | ((user_va >> 12) & 0xfff_ffff_ffff);
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 3, 1, xt_user),
        Tlbi {
            scope: TlbiScope::Va {
                va: 0x0000_0001_2345_4000,
                asid: Some(0x0042),
                last_level: false,
                granule_log2: 14,
            },
            broadcast: true,
        }
    );

    let kern_va = 0xffff_fff0_0700_8000u64;
    let xt_kern = (0x0099u64 << 48) | ((kern_va >> 12) & 0xfff_ffff_ffff);
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 7, 7, xt_kern),
        Tlbi {
            scope: TlbiScope::Va {
                va: kern_va,
                asid: None,
                last_level: true,
                granule_log2: 14,
            },
            broadcast: false,
        }
    );
    assert!(TlbiScope::is_kernel(kern_va));
    assert!(!TlbiScope::is_kernel(user_va));

    // TG0 = 4 KB (0) and TG1 = 64 KB (3).
    sys.tcr_el1 = (3 << 30) | TCR_AS;
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 7, 1, (user_va >> 12) & 0xfff_ffff_ffff),
        Tlbi {
            scope: TlbiScope::Va {
                va: 0x0000_0001_2345_6000,
                asid: Some(0),
                last_level: false,
                granule_log2: 12,
            },
            broadcast: false,
        }
    );
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 7, 3, (kern_va >> 12) & 0xfff_ffff_ffff),
        Tlbi {
            scope: TlbiScope::Va {
                va: 0xffff_fff0_0700_0000,
                asid: None,
                last_level: false,
                granule_log2: 16,
            },
            broadcast: false,
        }
    );

    // Range TLBI (RVAE1IS: crm=2, op2=1): TG=2 (16 KB), SCALE=1 (shift 6), NUM=3 -> 4 << 6 = 256 pages.
    let base_va = 0x0000_0002_0000_0000u64;
    let xt_range = (0x0055u64 << 48) | (2u64 << 46) | (1u64 << 44) | (3u64 << 39) | ((base_va >> 14) & 0x1f_ffff_ffff);
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 2, 1, xt_range),
        Tlbi {
            scope: TlbiScope::Range {
                va: base_va,
                pages: 256,
                len: 256 << 14,
                granule_log2: 14,
                asid: Some(0x0055),
                last_level: false,
            },
            broadcast: true,
        }
    );

    // Kernel range TLBI (RVALE1OS: crm=5, op2=5) with 4 KB granule (TG=1), sign-extending BaseADDR.
    let kbase = 0xffff_fffe_0000_0000u64; // fits in signed 37-bit granule index (bits 48..12)
    let xt_krange = (0x0077u64 << 48) | (1u64 << 46) | (0u64 << 44) | (0u64 << 39) | ((kbase >> 12) & 0x1f_ffff_ffff);
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 5, 5, xt_krange),
        Tlbi {
            scope: TlbiScope::Range {
                va: kbase,
                pages: 2,
                len: 2 << 12,
                granule_log2: 12,
                asid: Some(0x0077),
                last_level: true,
            },
            broadcast: true,
        }
    );

    // Reserved range granule (TG=0) falls back to TlbiScope::All.
    let xt_bad_tg = (1u64 << 44) | (3u64 << 39);
    assert_eq!(
        Tlbi::decode(&sys, 0, 8, 6, 1, xt_bad_tg),
        Tlbi { scope: TlbiScope::All, broadcast: false }
    );

    // TLBI through sys_op traps at EL0.
    sys.sp_switch(&mut cpu, 0, 0);
    assert_eq!(sys_op(&cpu, &mut sys, 0, 8, 7, 0, 0, &mut no_walk), Err(Trap::Undefined));
}

#[test]
fn sys_op_ic_dc_and_at() {
    let (mut cpu, mut sys) = reset_cpu(0);

    // IC IALLUIS / IALLU / IVAU at EL1.
    assert_eq!(
        sys_op(&cpu, &mut sys, 0, 7, 1, 0, 0, &mut no_walk),
        Ok(SysEffect::Ic(IcOp::Iallu { broadcast: true }))
    );
    assert_eq!(
        sys_op(&cpu, &mut sys, 0, 7, 5, 0, 0, &mut no_walk),
        Ok(SysEffect::Ic(IcOp::Iallu { broadcast: false }))
    );
    assert_eq!(
        sys_op(&cpu, &mut sys, 3, 7, 5, 1, 0x1234, &mut no_walk),
        Ok(SysEffect::Ic(IcOp::Ivau { va: 0x1234 }))
    );

    // DC ZVA aligns VA down to 64 bytes; other DC ops report their DcOp.
    assert_eq!(
        sys_op(&cpu, &mut sys, 3, 7, 4, 1, 0x103f, &mut no_walk),
        Ok(SysEffect::DcZva { va: 0x1000, size: 64 })
    );
    assert_eq!(
        sys_op(&cpu, &mut sys, 3, 7, 10, 1, 0x2000, &mut no_walk),
        Ok(SysEffect::Dc { op: DcOp::Cvac, operand: 0x2000 })
    );
    assert_eq!(
        sys_op(&cpu, &mut sys, 0, 7, 14, 2, 0x40, &mut no_walk),
        Ok(SysEffect::Dc { op: DcOp::Cisw, operand: 0x40 })
    );

    // AT S1E1W (with PAN=1) -> success updates PAR_EL1; AT S1E0R (PAN=false even while PAN=1) -> fault.
    sys.pstate_extra |= PSTATE_PAN;
    let mut seen = Vec::new();
    let mut walker = |req: AtRequest| {
        seen.push(req);
        if req.el == 1 {
            AtWalk { fsc: 0, s1ptw: false, pa: 0x0000_0000_8000_4abc, attr: 0xff }
        } else {
            AtWalk { fsc: fsc::translation(3), s1ptw: true, pa: 0, attr: 0 }
        }
    };

    let ok_par = 0x0000_0000_8000_4000 | (0xffu64 << 56) | (3 << 7);
    assert_eq!(
        sys_op(&cpu, &mut sys, 0, 7, 8, 1, 0xffff_ff80_0000_4abc, &mut walker),
        Ok(SysEffect::At { par: ok_par })
    );
    assert_eq!(sys.par_el1, ok_par);

    let fault_par = par_of(&AtWalk { fsc: fsc::translation(3), s1ptw: true, pa: 0, attr: 0 });
    assert_eq!(fault_par, 1 | (0x07 << 1) | (1 << 9) | (1 << 11));
    assert_eq!(
        sys_op(&cpu, &mut sys, 0, 7, 8, 2, 0x0000_0001_0000_0000, &mut walker),
        Ok(SysEffect::At { par: fault_par })
    );
    assert_eq!(sys.par_el1, fault_par);
    assert_eq!(
        seen,
        vec![
            AtRequest { va: 0xffff_ff80_0000_4abc, access: AtAccess::Write, el: 1, pan: true },
            AtRequest { va: 0x0000_0001_0000_0000, access: AtAccess::Read, el: 0, pan: false },
        ]
    );

    // EL0 gating of DC ZVA (SCTLR.DZE) and DC cleans / IC IVAU (SCTLR.UCI); AT traps at EL0.
    sys.sp_switch(&mut cpu, 0, 0);
    assert_eq!(sys_op(&cpu, &mut sys, 3, 7, 4, 1, 0x1000, &mut no_walk), Err(Trap::Undefined));
    assert_eq!(sys_op(&cpu, &mut sys, 3, 7, 5, 1, 0x1000, &mut no_walk), Err(Trap::Undefined));
    assert_eq!(sys_op(&cpu, &mut sys, 3, 7, 10, 1, 0x1000, &mut no_walk), Err(Trap::Undefined));
    assert_eq!(sys_op(&cpu, &mut sys, 0, 7, 8, 0, 0x1000, &mut no_walk), Err(Trap::Undefined));

    sys.sctlr_el1 |= SCTLR_DZE | SCTLR_UCI;
    assert_eq!(
        sys_op(&cpu, &mut sys, 3, 7, 4, 1, 0x1040, &mut no_walk),
        Ok(SysEffect::DcZva { va: 0x1040, size: 64 })
    );
    assert_eq!(
        sys_op(&cpu, &mut sys, 3, 7, 5, 1, 0x1040, &mut no_walk),
        Ok(SysEffect::Ic(IcOp::Ivau { va: 0x1040 }))
    );
    assert_eq!(
        sys_op(&cpu, &mut sys, 3, 7, 14, 1, 0x1040, &mut no_walk),
        Ok(SysEffect::Dc { op: DcOp::Civac, operand: 0x1040 })
    );
    // EL1-only cache ops still trap at EL0.
    assert_eq!(sys_op(&cpu, &mut sys, 0, 7, 5, 0, 0, &mut no_walk), Err(Trap::Undefined));
    assert_eq!(sys_op(&cpu, &mut sys, 0, 7, 6, 1, 0x1000, &mut no_walk), Err(Trap::Undefined));
}

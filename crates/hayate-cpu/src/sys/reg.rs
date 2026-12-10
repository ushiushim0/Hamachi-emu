//! System register encodings, packed the way Henge packs them (`R()` in core/sysreg.c, and
//! `hayate_board::sysreg`): `op0 << 14 | op1 << 11 | CRn << 7 | CRm << 3 | op2`, which is bits
//! 20..5 of an MRS/MSR instruction word. `op0` is the full 2 or 3 (bits 20:19), not `o0`.

/// Pack `op0:op1:CRn:CRm:op2`.
pub const fn enc(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
    (op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2
}

/// The encoding an MRS/MSR (register) instruction word names.
pub const fn enc_of_insn(insn: u32) -> u32 {
    (insn >> 5) & 0xffff
}

/// `(op0, op1, CRn, CRm, op2)` of an encoding.
pub const fn fields(e: u32) -> (u32, u32, u32, u32, u32) {
    (e >> 14, (e >> 11) & 7, (e >> 7) & 15, (e >> 3) & 15, e & 7)
}

// PSTATE access registers.
pub const NZCV: u32 = enc(3, 3, 4, 2, 0);
pub const DAIF: u32 = enc(3, 3, 4, 2, 1);
pub const CURRENT_EL: u32 = enc(3, 0, 4, 2, 2);
pub const SPSEL: u32 = enc(3, 0, 4, 2, 0);
pub const PAN: u32 = enc(3, 0, 4, 2, 3);
pub const UAO: u32 = enc(3, 0, 4, 2, 4);
pub const DIT: u32 = enc(3, 3, 4, 2, 5);
pub const SSBS: u32 = enc(3, 3, 4, 2, 6);
/// Not in Henge (it keeps the PSTATE bit but gives the register no encoding).
pub const TCO: u32 = enc(3, 3, 4, 2, 7);
pub const FPCR: u32 = enc(3, 3, 4, 4, 0);
pub const FPSR: u32 = enc(3, 3, 4, 4, 1);
pub const SP_EL0: u32 = enc(3, 0, 4, 1, 0);
pub const SPSR_EL1: u32 = enc(3, 0, 4, 0, 0);
pub const ELR_EL1: u32 = enc(3, 0, 4, 0, 1);

// Control and translation.
pub const SCTLR_EL1: u32 = enc(3, 0, 1, 0, 0);
pub const ACTLR_EL1: u32 = enc(3, 0, 1, 0, 1);
pub const CPACR_EL1: u32 = enc(3, 0, 1, 0, 2);
pub const TTBR0_EL1: u32 = enc(3, 0, 2, 0, 0);
pub const TTBR1_EL1: u32 = enc(3, 0, 2, 0, 1);
pub const TCR_EL1: u32 = enc(3, 0, 2, 0, 2);
pub const AFSR0_EL1: u32 = enc(3, 0, 5, 1, 0);
pub const AFSR1_EL1: u32 = enc(3, 0, 5, 1, 1);
pub const ESR_EL1: u32 = enc(3, 0, 5, 2, 0);
pub const FAR_EL1: u32 = enc(3, 0, 6, 0, 0);
pub const PAR_EL1: u32 = enc(3, 0, 7, 4, 0);
pub const MAIR_EL1: u32 = enc(3, 0, 10, 2, 0);
pub const AMAIR_EL1: u32 = enc(3, 0, 10, 3, 0);
pub const VBAR_EL1: u32 = enc(3, 0, 12, 0, 0);
pub const ISR_EL1: u32 = enc(3, 0, 12, 1, 0);
pub const CONTEXTIDR_EL1: u32 = enc(3, 0, 13, 0, 1);
pub const TPIDR_EL1: u32 = enc(3, 0, 13, 0, 4);
pub const TPIDR_EL0: u32 = enc(3, 3, 13, 0, 2);
pub const TPIDRRO_EL0: u32 = enc(3, 3, 13, 0, 3);
pub const CNTKCTL_EL1: u32 = enc(3, 0, 14, 1, 0);
pub const MDSCR_EL1: u32 = enc(2, 0, 0, 2, 2);
pub const OSLSR_EL1: u32 = enc(2, 0, 1, 1, 4);
pub const CSSELR_EL1: u32 = enc(3, 2, 0, 0, 0);

// Identification.
pub const MIDR_EL1: u32 = enc(3, 0, 0, 0, 0);
pub const MPIDR_EL1: u32 = enc(3, 0, 0, 0, 5);
pub const REVIDR_EL1: u32 = enc(3, 0, 0, 0, 6);
pub const ID_AA64PFR0_EL1: u32 = enc(3, 0, 0, 4, 0);
pub const ID_AA64DFR0_EL1: u32 = enc(3, 0, 0, 5, 0);
pub const ID_AA64ISAR0_EL1: u32 = enc(3, 0, 0, 6, 0);
pub const ID_AA64ISAR1_EL1: u32 = enc(3, 0, 0, 6, 1);
pub const ID_AA64MMFR0_EL1: u32 = enc(3, 0, 0, 7, 0);
pub const ID_AA64MMFR1_EL1: u32 = enc(3, 0, 0, 7, 1);
pub const CTR_EL0: u32 = enc(3, 3, 0, 0, 1);
pub const DCZID_EL0: u32 = enc(3, 3, 0, 0, 7);
pub const CLIDR_EL1: u32 = enc(3, 1, 0, 0, 1);
pub const AIDR_EL1: u32 = enc(3, 1, 0, 0, 7);
pub const CCSIDR_EL1: u32 = enc(3, 1, 0, 0, 0);

// Generic timer (served by `SysDevices::timer_*`).
pub const CNTFRQ_EL0: u32 = enc(3, 3, 14, 0, 0);
pub const CNTPCT_EL0: u32 = enc(3, 3, 14, 0, 1);
pub const CNTVCT_EL0: u32 = enc(3, 3, 14, 0, 2);
pub const CNTPCTSS_EL0: u32 = enc(3, 3, 14, 0, 5);
pub const CNTVCTSS_EL0: u32 = enc(3, 3, 14, 0, 6);
pub const CNTP_TVAL_EL0: u32 = enc(3, 3, 14, 2, 0);
pub const CNTP_CTL_EL0: u32 = enc(3, 3, 14, 2, 1);
pub const CNTP_CVAL_EL0: u32 = enc(3, 3, 14, 2, 2);
pub const CNTV_TVAL_EL0: u32 = enc(3, 3, 14, 3, 0);
pub const CNTV_CTL_EL0: u32 = enc(3, 3, 14, 3, 1);
pub const CNTV_CVAL_EL0: u32 = enc(3, 3, 14, 3, 2);

/// GIC CPU interface priority mask (the rest of the ICC_* space is `CRn 12, CRm 8..15`).
pub const ICC_PMR_EL1: u32 = enc(3, 0, 4, 6, 0);

/// Registers the generic timer serves on read (`timer_read`).
pub const fn is_timer(e: u32) -> bool {
    matches!(
        e,
        CNTFRQ_EL0
            | CNTPCT_EL0
            | CNTVCT_EL0
            | CNTPCTSS_EL0
            | CNTVCTSS_EL0
            | CNTP_TVAL_EL0
            | CNTP_CTL_EL0
            | CNTP_CVAL_EL0
            | CNTV_TVAL_EL0
            | CNTV_CTL_EL0
            | CNTV_CVAL_EL0
    )
}

/// Registers the generic timer accepts on write: the timers' own, not the counters or CNTFRQ.
pub const fn is_timer_writable(e: u32) -> bool {
    matches!(e, CNTP_TVAL_EL0 | CNTP_CTL_EL0 | CNTP_CVAL_EL0 | CNTV_TVAL_EL0 | CNTV_CTL_EL0 | CNTV_CVAL_EL0)
}

/// The GIC CPU interface (`ICC_PMR_EL1` and `S3_0_C12_C8..C15_*`), as Henge and
/// `hayate_board::gic::is_icc_sysreg` select it.
pub const fn is_icc(e: u32) -> bool {
    e == ICC_PMR_EL1 || (e >> 14 == 3 && (e >> 11) & 7 == 0 && (e >> 7) & 15 == 12 && (e >> 3) & 15 >= 8)
}

/// PAuth key registers (`S3_0_C2_C1..C3_*`): reads give 0, writes are dropped (signing is a no-op).
pub const fn is_pauth_key(e: u32) -> bool {
    e >> 14 == 3 && (e >> 11) & 7 == 0 && (e >> 7) & 15 == 2 && (e >> 3) & 15 >= 1 && (e >> 3) & 15 <= 3
}

/// The ID space past MIDR/MPIDR/REVIDR (`S3_0_C0_C1..C15_*`): reads as zero when not modelled.
pub const fn is_id_space(e: u32) -> bool {
    e >> 14 == 3 && (e >> 11) & 7 == 0 && (e >> 7) & 15 == 0 && (e >> 3) & 15 >= 1
}

/// Debug registers (`op0 == 2`) and the PMU (`CRn == 9`): read as zero, writes ignored.
pub const fn is_debug_or_pmu(e: u32) -> bool {
    e >> 14 == 2 || ((e >> 7) & 15 == 9 && e >> 14 == 3)
}

/// Apple implementation-defined registers (`op0 3, CRn 15`): read as zero, writes ignored.
pub const fn is_impdef(e: u32) -> bool {
    e >> 14 == 3 && (e >> 7) & 15 == 15
}

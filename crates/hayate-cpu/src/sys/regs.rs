//! `SysRegs`: the EL0/EL1 system registers and the PSTATE bits `Cpu` does not hold.

use crate::state::Cpu;

// ID register values, as Henge reports them (core/sysreg.c): only features the translator handles.
/// EL0/EL1 AArch64, FP+AdvSIMD with FP16, GICv3 sysregs, CSV2, CSV3.
pub const ID_AA64PFR0: u64 = 0x1100_0000_0111_0011;
/// AES+PMULL, SHA1, SHA2/512, CRC32, LSE, RDM, SHA3, DotProd, FHM, FlagM.
pub const ID_AA64ISAR0: u64 = 0x0011_1001_1021_2120;
/// DPB, PAuth (no-op), JSCVT, FCMA, LRCPC2, PACGA, FRINTTS, SB.
pub const ID_AA64ISAR1: u64 = 0x0000_0011_1021_1011;
/// 48-bit PA, 16-bit ASID, 4K/16K/64K granules.
pub const ID_AA64MMFR0: u64 = 0x0000_0000_0010_0025;
/// HPDS, LOR, PAN.
pub const ID_AA64MMFR1: u64 = 0x0000_0000_0011_1000;
/// Armv8 debug, no PMU.
pub const ID_AA64DFR0: u64 = 0x6;
/// Apple; a configuration constant in Henge too.
pub const MIDR: u64 = 0x611f_0220;
/// 64-byte lines, PIPT I-cache, IDC.
pub const CTR_VALUE: u64 = 0x9444_c004;
/// L1 split, L2 unified.
pub const CLIDR: u64 = 0x0a20_0023;
/// DC ZVA block: 2^4 words = 64 bytes.
pub const DCZID: u64 = 4;
/// OS lock implemented, unlocked.
pub const OSLSR: u64 = 0x8;
/// Bytes DC ZVA zeroes (from `DCZID`).
pub const DC_ZVA_BYTES: u64 = 64;

/// SCTLR_EL1 value at reset: MMU and caches off, RES1 bits (and EIS, TSCXT, EOS, SPAN) set.
pub const SCTLR_RESET: u64 = 0x30d0_0800;

// PSTATE bits, in SPSR layout.
pub const NZCV_MASK: u64 = 0xf000_0000;
pub const PSTATE_D: u64 = 1 << 9;
pub const PSTATE_A: u64 = 1 << 8;
pub const PSTATE_I: u64 = 1 << 7;
pub const PSTATE_F: u64 = 1 << 6;
pub const DAIF_MASK: u64 = 0xf << 6;
/// The bits of DAIF that gate something taken by `interrupt_pending` or an SError.
pub const DAIF_ASYNC: u64 = PSTATE_A | PSTATE_I | PSTATE_F;
pub const PSTATE_SSBS: u64 = 1 << 12;
pub const PSTATE_PAN: u64 = 1 << 22;
pub const PSTATE_UAO: u64 = 1 << 23;
pub const PSTATE_DIT: u64 = 1 << 24;
pub const PSTATE_TCO: u64 = 1 << 25;
/// The PSTATE bits beyond NZCV, DAIF and the mode that `SysRegs::pstate_extra` holds.
pub const EXTRA_MASK: u64 = PSTATE_PAN | PSTATE_UAO | PSTATE_SSBS | PSTATE_DIT | PSTATE_TCO;

// SCTLR_EL1 bits the system level looks at.
pub const SCTLR_M: u64 = 1 << 0;
pub const SCTLR_UMA: u64 = 1 << 9;
pub const SCTLR_DZE: u64 = 1 << 14;
pub const SCTLR_UCT: u64 = 1 << 15;
pub const SCTLR_NTWI: u64 = 1 << 16;
pub const SCTLR_NTWE: u64 = 1 << 18;
pub const SCTLR_WXN: u64 = 1 << 19;
pub const SCTLR_SPAN: u64 = 1 << 23;
pub const SCTLR_E0E: u64 = 1 << 24;
pub const SCTLR_EE: u64 = 1 << 25;
pub const SCTLR_UCI: u64 = 1 << 26;
pub const SCTLR_DSSBS: u64 = 1 << 44;
/// What a translation depends on in SCTLR_EL1: a change flushes (Henge: M, WXN, E0E, EE).
pub const SCTLR_REGIME: u64 = SCTLR_M | SCTLR_WXN | SCTLR_E0E | SCTLR_EE;

/// TCR_EL1.A1 (the ASID is TTBR1's) and TCR_EL1.AS (16-bit ASIDs).
pub const TCR_A1: u64 = 1 << 22;
pub const TCR_AS: u64 = 1 << 36;

/// Everything of the EL0/EL1 system level that is not in `Cpu`: owned next to it by the dispatcher.
///
/// `repr(C)` so a later in-cache fast path for SVC/ERET can address `elr_el1`, `spsr_el1`, `esr_el1`,
/// `daif`, ... by offset; nothing pins the offsets yet.
///
/// The current SP is `Cpu.sp`; `sp_el0` and `sp_el1` are the banks (the bank of the SP in use is
/// stale until the next switch, as in Henge). `el` mirrors `Cpu.el`: every function here that
/// changes the EL changes both, and every function reads `Cpu.el`, so code that moves `Cpu.el` itself
/// calls [`SysRegs::sync`].
#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SysRegs {
    /// Which vCPU (the index the GIC and the timers know it by).
    pub index: u32,
    /// Current EL, mirroring `Cpu.el`.
    pub el: u8,
    /// PSTATE.SP (always 0 at EL0).
    pub spsel: u8,
    pub mpidr: u64,
    /// PSTATE.DAIF in SPSR layout (bits 9..6).
    pub daif: u64,
    /// PAN (22), UAO (23), SSBS (12), DIT (24), TCO (25), in SPSR layout.
    pub pstate_extra: u64,
    pub sp_el0: u64,
    pub sp_el1: u64,
    pub sctlr_el1: u64,
    pub actlr_el1: u64,
    pub cpacr_el1: u64,
    pub ttbr0_el1: u64,
    pub ttbr1_el1: u64,
    pub tcr_el1: u64,
    pub mair_el1: u64,
    pub amair_el1: u64,
    pub vbar_el1: u64,
    pub esr_el1: u64,
    pub far_el1: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
    pub par_el1: u64,
    pub afsr0_el1: u64,
    pub afsr1_el1: u64,
    pub contextidr_el1: u64,
    pub cntkctl_el1: u64,
    pub mdscr_el1: u64,
    pub csselr_el1: u64,
}

impl Default for SysRegs {
    fn default() -> Self {
        SysRegs::new(0)
    }
}

impl SysRegs {
    /// A vCPU at reset. `index` names it to the devices; MPIDR is vmapple's (`0x8000_0000 | index`).
    pub fn new(index: u32) -> Self {
        SysRegs {
            index,
            el: 1,
            spsel: 1,
            mpidr: 0x8000_0000 | index as u64,
            daif: DAIF_MASK,
            pstate_extra: 0,
            sp_el0: 0,
            sp_el1: 0,
            sctlr_el1: SCTLR_RESET,
            actlr_el1: 0,
            cpacr_el1: 0,
            ttbr0_el1: 0,
            ttbr1_el1: 0,
            tcr_el1: 0,
            mair_el1: 0,
            amair_el1: 0,
            vbar_el1: 0,
            esr_el1: 0,
            far_el1: 0,
            elr_el1: 0,
            spsr_el1: 0,
            par_el1: 0,
            afsr0_el1: 0,
            afsr1_el1: 0,
            contextidr_el1: 0,
            cntkctl_el1: 0,
            mdscr_el1: 0,
            csselr_el1: 0,
        }
    }

    /// Reset the vCPU as Henge's `hv_cpu_reset_index` does: EL1h, DAIF masked, MMU and caches off
    /// (SCTLR at its reset value), every other register zero. The architectural half of `Cpu`
    /// (x0..x30, SP, PC, NZCV, FP/SIMD, TPIDR_EL0/TPIDRRO_EL0) is zeroed too; the translator's own
    /// fields (segment table, lookup table, exit routine, host SP) are not touched. `index` and
    /// `mpidr` survive (Henge's PSCI `CPU_ON` puts the MPIDR back after a reset too).
    pub fn reset(&mut self, cpu: &mut Cpu) {
        let (index, mpidr) = (self.index, self.mpidr);
        *self = SysRegs::new(index);
        self.mpidr = mpidr;
        cpu.x = [0; 31];
        cpu.sp = 0;
        cpu.pc = 0;
        cpu.nzcv = 0;
        cpu.fpcr = 0;
        cpu.fpsr = 0;
        cpu.tpidr_el0 = 0;
        cpu.tpidr_el1 = 0;
        cpu.tpidrro_el0 = 0;
        cpu.v = [0; 32];
        cpu.el = 1;
    }

    /// Make `el` follow `Cpu.el` after something else moved it.
    pub fn sync(&mut self, cpu: &Cpu) {
        self.el = cpu.el;
        if cpu.el == 0 {
            self.spsel = 0;
        }
    }

    pub fn pan(&self) -> bool {
        self.pstate_extra & PSTATE_PAN != 0
    }
    pub fn uao(&self) -> bool {
        self.pstate_extra & PSTATE_UAO != 0
    }
    pub fn ssbs(&self) -> bool {
        self.pstate_extra & PSTATE_SSBS != 0
    }
    pub fn dit(&self) -> bool {
        self.pstate_extra & PSTATE_DIT != 0
    }
    pub fn tco(&self) -> bool {
        self.pstate_extra & PSTATE_TCO != 0
    }

    /// CPACR_EL1.FPEN.
    pub fn fpen(&self) -> u8 {
        ((self.cpacr_el1 >> 20) & 3) as u8
    }

    /// CNTKCTL_EL1 bits 1..0 (EL0VCTEN, EL0PCTEN): Henge's `el0_cnt`, for inline counter reads.
    pub fn el0_cnt(&self) -> u32 {
        (self.cntkctl_el1 & 3) as u32
    }

    /// The ASID of the user half: TTBR0's field, or TTBR1's with TCR.A1; 8 bits unless TCR.AS.
    pub fn asid(&self) -> u16 {
        let from = if self.tcr_el1 & TCR_A1 != 0 { self.ttbr1_el1 } else { self.ttbr0_el1 };
        mask_asid(self.tcr_el1, (from >> 48) as u16)
    }

    /// PSTATE as SPSR holds it (Henge's `hv_pstate_get`): NZCV, DAIF, PAN/UAO/SSBS/DIT/TCO, `M[3:0]`
    /// (EL and SP selection). PSTATE.IL and PSTATE.SS are not modelled.
    pub fn pstate(&self, cpu: &Cpu) -> u64 {
        (cpu.nzcv & NZCV_MASK)
            | (self.daif & DAIF_MASK)
            | (self.pstate_extra & EXTRA_MASK)
            | ((cpu.el as u64) << 2)
            | if cpu.el != 0 { self.spsel as u64 & 1 } else { 0 }
    }

    /// Install a saved PSTATE (Henge's `hv_pstate_set`). An illegal one (AArch32, EL2, EL3) leaves the
    /// vCPU at EL1 with the SP selected by `M[0]`, as Henge does, and returns true.
    pub fn set_pstate(&mut self, cpu: &mut Cpu, spsr: u64) -> bool {
        let m = (spsr & 0x1f) as u32;
        let mut el = ((m >> 2) & 3) as u8;
        let illegal = (m & 0x10) != 0 || el > 1;
        if illegal {
            el = 1;
        }
        cpu.nzcv = spsr & NZCV_MASK;
        self.daif = spsr & DAIF_MASK;
        self.pstate_extra = spsr & EXTRA_MASK;
        self.sp_switch(cpu, el, (m & 1) as u8);
        illegal
    }

    /// Bank the current SP and select SP_EL0 or SP_ELx for `(el, spsel)` (Henge's `hv_sp_switch`).
    pub fn sp_switch(&mut self, cpu: &mut Cpu, el: u8, spsel: u8) {
        if cpu.el == 0 || self.spsel == 0 {
            self.sp_el0 = cpu.sp;
        } else {
            self.sp_el1 = cpu.sp;
        }
        cpu.el = el;
        self.el = el;
        self.spsel = if el != 0 { spsel & 1 } else { 0 };
        cpu.sp = if self.spsel != 0 { self.sp_el1 } else { self.sp_el0 };
    }
}

/// An ASID field value as the regime sees it: 16 bits with TCR.AS, else 8.
pub fn mask_asid(tcr: u64, asid: u16) -> u16 {
    if tcr & TCR_AS != 0 {
        asid
    } else {
        asid & 0xff
    }
}

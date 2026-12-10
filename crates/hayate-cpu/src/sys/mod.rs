//! The vCPU's system level for EL0/EL1: system registers, PSTATE beyond NZCV, SYS instructions,
//! exceptions and ERET. Pure Rust, no translated code: the dispatcher calls in when translated code
//! leaves for an MRS/MSR/SYS/ERET/WFI/exception, and executes what comes back. Ported by behaviour from
//! Henge's `core/sysreg.c`, `exception.c` and the system parts of `dispatch.c`; README.md says what
//! is modelled, what each [`Effect`] asks of the dispatcher, and what Henge does that is not here.

pub mod access;
pub mod exc;
pub mod op;
pub mod reg;
pub mod regs;

#[cfg(test)]
mod tests;

pub use access::{msr, msr_imm, mrs, wfe, wfi};
pub use exc::{eret, fp_trapped, interrupt_pending, take, Exception, ExcInsn};
pub use op::{sys_op, AtAccess, AtRequest, AtWalk, AtWalker, DcOp, IcOp, SysEffect, Tlbi, TlbiScope};
pub use regs::SysRegs;

/// Registers that belong to devices, which the caller implements (the GIC CPU interface and the
/// generic timer live in `hayate-board`: just call through). `cpu` is the vCPU's index
/// (`SysRegs::index`); `reg` is a packed encoding (see [`reg::enc`]).
pub trait SysDevices {
    /// A read of an `ICC_*_EL1` register (`reg::is_icc`). `None`: no such register (UNDEFINED).
    fn icc_read(&mut self, cpu: usize, reg: u32) -> Option<u64>;
    /// A write of an `ICC_*_EL1` register. `false`: no such register (UNDEFINED).
    fn icc_write(&mut self, cpu: usize, reg: u32, value: u64) -> bool;
    /// A read of a generic timer register (`reg::is_timer`: CNTFRQ, CNTPCT, CNTVCT, the `SS` forms, and
    /// CNTP/CNTV TVAL/CTL/CVAL). `None`: UNDEFINED.
    fn timer_read(&mut self, cpu: usize, reg: u32) -> Option<u64>;
    /// A write of CNTP/CNTV TVAL/CTL/CVAL (`reg::is_timer_writable`). `false`: UNDEFINED.
    fn timer_write(&mut self, cpu: usize, reg: u32, value: u64) -> bool;
    /// Whether the IRQ line to this vCPU is asserted (for `ISR_EL1`).
    fn irq_line(&mut self, _cpu: usize) -> bool {
        false
    }
    /// Whether the FIQ line to this vCPU is asserted (for `ISR_EL1`).
    fn fiq_line(&mut self, _cpu: usize) -> bool {
        false
    }
}

/// A device-less `SysDevices`: no GIC, no timer (every such register is UNDEFINED).
pub struct NoDevices;

impl SysDevices for NoDevices {
    fn icc_read(&mut self, _: usize, _: u32) -> Option<u64> {
        None
    }
    fn icc_write(&mut self, _: usize, _: u32, _: u64) -> bool {
        false
    }
    fn timer_read(&mut self, _: usize, _: u32) -> Option<u64> {
        None
    }
    fn timer_write(&mut self, _: usize, _: u32, _: u64) -> bool {
        false
    }
}

/// Why an instruction cannot complete: the exception it raises is `Trap::exception(pc)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    /// UNDEFINED: a sync exception with EC 0 (what Henge raises for every refused access).
    Undefined,
    /// WFI/WFE at EL0 with SCTLR_EL1.nTWI/nTWE clear: EC 0x01. (Henge never traps these.)
    Wfx { wfe: bool },
}

impl Trap {
    /// The exception to `take` for this trap at the instruction at `pc`.
    pub fn exception(self, pc: u64) -> Exception {
        match self {
            Trap::Undefined => Exception::undefined(pc),
            Trap::Wfx { wfe } => Exception::wfx(wfe, pc),
        }
    }
}

/// Which parts of the translation regime an MSR changed (a bit set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Regime(pub u8);

impl Regime {
    /// TTBR0's base address (not only its ASID).
    pub const TTBR0: Regime = Regime(1);
    pub const TTBR1: Regime = Regime(2);
    pub const TCR: Regime = Regime(4);
    pub const MAIR: Regime = Regime(8);
    /// SCTLR_EL1.M, WXN, E0E or EE.
    pub const SCTLR: Regime = Regime(16);

    pub fn contains(self, other: Regime) -> bool {
        self.0 & other.0 == other.0
    }
}

/// What WFI/WFE asks of the dispatcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Sleep until an interrupt is pending (masked or not) or the next timer event; may return early.
    Wfi,
    /// Wait for an event (the exclusive monitor's word changing, an interrupt, a TLBI, SEV); may
    /// return early.
    Wfe,
}

/// What a completed MSR (or WFI/WFE) changed that the dispatcher must act on. The register is
/// already written; PC is not advanced (the dispatcher does that).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    /// The translation regime changed in a way that needs an address-space switch or a flush
    /// (TTBR0 base, TTBR1, TCR, MAIR, SCTLR.M/WXN/E0E/EE); `Regime` says which.
    TranslationRegime(Regime),
    /// Only TTBR0's ASID changed (same base, TCR.A1 clear): a switch between address spaces the
    /// dispatcher may keep apart by ASID.
    Asid { old: u16, new: u16 },
    /// VBAR_EL1 changed (translated exception entries that cache the vector must refresh).
    Vbar,
    /// DAIF was lowered (A, I or F went from masked to unmasked): check pending interrupts.
    InterruptMask,
    /// A GIC CPU-interface register was written: a line may have changed; check pending interrupts.
    Interrupt,
    /// FPCR or FPSR was written (`Cpu.fpcr`/`fpsr`): reload them if the host's are live.
    Fp,
    /// PSTATE.PAN changed (EL1 accesses to EL0 memory are now checked differently).
    Pan,
    /// CPACR_EL1.FPEN changed (translations that bake in the FP/SIMD trap must be re-keyed).
    Cpacr,
    /// CNTKCTL_EL1 changed (`SysRegs::el0_cnt` for inline counter reads).
    Cntkctl,
    /// A timer register was written: re-evaluate timer deadlines and lines now (Henge's `tick`).
    Timer,
    /// WFI/WFE.
    Wait(Wait),
}

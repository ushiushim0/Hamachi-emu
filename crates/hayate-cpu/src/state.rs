//! The vCPU's state as translated code sees it (docs/CPU.md). `repr(C)`: the translator addresses
//! these fields by the offsets below, and a test pins each one.

use std::mem::offset_of;

/// Guest registers that live in `Cpu` rather than a host register while translated code runs.
pub const IN_STATE: [u8; 5] = [16, 17, 18, 27, 28];

/// Whether guest register `r` (0..=30) lives in the host register of the same number.
pub const fn in_host(r: u8) -> bool {
    !matches!(r, 16 | 17 | 18 | 27 | 28)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Abort {
    /// FAR: the faulting VA.
    pub far: u64,
    /// ESR's ISS for the abort (the exception class is the dispatcher's, by EL).
    pub iss: u32,
    /// Instruction (1) or data (0) abort.
    pub instruction: u32,
}

#[repr(C)]
pub struct Cpu {
    /// Guest x0..x30. Those `in_host` are written back here at every exit from translated code.
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub nzcv: u64,
    /// The current address space's segment table (host x27 while translated code runs).
    pub seg_table: u64,
    /// Non-zero: leave translated code at the next check (interrupts, stop, TLB maintenance).
    pub exit_request: u32,
    /// Why translated code left (an `Exit`).
    pub exit_reason: u32,
    pub spill: [u64; 4],
    /// Where translated code goes to leave: the exit routine.
    pub exit_routine: u64,
    pub host_sp: u64,
    /// A guest abort the fault handler found, for the dispatcher to deliver.
    pub abort: Abort,
    /// Exit::Lookup from a direct-branch stub: the stub's address, which the dispatcher patches
    /// into a branch to the target's translation (0: an indirect branch missed).
    pub link: u64,
    /// Exit::Exception / Exit::System: the guest instruction word.
    pub insn: u32,
    pub _pad: u32,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    /// System mode: the guest's TPIDR_EL1 (MRS/MSR at EL1 are loads and stores of it).
    pub tpidr_el1: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub v: [u128; 32],
    /// System mode: the vCPU's `SysRegs` (set by the VM before each entry into translated code;
    /// EL1 traces load and store ESR/FAR/ELR/SPSR/DAIF/SPSel through it). 0 outside system mode.
    pub sysregs: u64,
    /// System mode with `Translator::inline_counter`: the guest's virtual counter from the host's,
    /// `((CNTVCT - cnt_base) * cnt_mul >> 16) - cnt_off` (hayate_board::timer::Counter, the clock
    /// the timer device uses too).
    pub cnt_base: u64,
    pub cnt_mul: u64,
    pub cnt_off: u64,
    /// The second-level indirect-branch table (`L2Entry`s, `1 << L2_BITS` of them), which the
    /// first level's miss exit probes before leaving translated code.
    pub l2: u64,
    /// The translation contexts (TTBR0 half, TTBR1 half) lookups use now: an `L2Entry` is good
    /// only for its own context.
    pub ctx: [u64; 2],
    /// System mode at EL1: the segment tables of the current regime's spaces with PSTATE.PAN clear
    /// and set (0: not prepared), which MSR PAN, #imm switches x27 between.
    pub seg_pan: [u64; 2],
    /// System mode at EL1: the last 4 KB VA page (`va >> 12`) invalidated by `IC IVAU` since any
    /// translation or regime change (`u64::MAX`: none). Consecutive `IC IVAU`s in the same 4 KB
    /// page (64 cache lines per page) skip exiting to the dispatcher.
    pub last_ic_page: u64,
    /// Current EL (0 or 1).
    pub el: u8,
    /// The indirect-branch table: host addresses (trace indirect entries, or the miss exit) indexed
    /// by bits `[2, 2 + LUT_BITS)` of the guest VA, one half per EL (EL1's traces index the upper
    /// half), so an exception entry or return keeps both. Inside `Cpu` so translated code reaches
    /// it from x28 without loading a pointer.
    pub lut: [u64; 2 << LUT_BITS],
}

impl Default for Cpu {
    fn default() -> Self {
        // All-zero is a valid state: EL0, PC 0, no table.
        unsafe { std::mem::zeroed() }
    }
}

pub const OFF_X: usize = offset_of!(Cpu, x);
pub const OFF_SP: usize = offset_of!(Cpu, sp);
pub const OFF_PC: usize = offset_of!(Cpu, pc);
pub const OFF_NZCV: usize = offset_of!(Cpu, nzcv);
pub const OFF_SEG_TABLE: usize = offset_of!(Cpu, seg_table);
pub const OFF_EXIT_REQUEST: usize = offset_of!(Cpu, exit_request);
pub const OFF_EXIT_REASON: usize = offset_of!(Cpu, exit_reason);
pub const OFF_SPILL: usize = offset_of!(Cpu, spill);
pub const OFF_EXIT_ROUTINE: usize = offset_of!(Cpu, exit_routine);
pub const OFF_HOST_SP: usize = offset_of!(Cpu, host_sp);
pub const OFF_V: usize = offset_of!(Cpu, v);
pub const OFF_LINK: usize = offset_of!(Cpu, link);
pub const OFF_INSN: usize = offset_of!(Cpu, insn);
pub const OFF_LUT: usize = offset_of!(Cpu, lut);
pub const OFF_TPIDR_EL0: usize = offset_of!(Cpu, tpidr_el0);
pub const OFF_TPIDRRO_EL0: usize = offset_of!(Cpu, tpidrro_el0);
pub const OFF_TPIDR_EL1: usize = offset_of!(Cpu, tpidr_el1);
pub const OFF_FPCR: usize = offset_of!(Cpu, fpcr);
pub const OFF_FPSR: usize = offset_of!(Cpu, fpsr);
pub const OFF_SYSREGS: usize = offset_of!(Cpu, sysregs);
pub const OFF_CNT_BASE: usize = offset_of!(Cpu, cnt_base);
pub const OFF_CNT_MUL: usize = offset_of!(Cpu, cnt_mul);
pub const OFF_CNT_OFF: usize = offset_of!(Cpu, cnt_off);
pub const OFF_L2: usize = offset_of!(Cpu, l2);
pub const OFF_CTX: usize = offset_of!(Cpu, ctx);
pub const OFF_SEG_PAN: usize = offset_of!(Cpu, seg_pan);
pub const OFF_LAST_IC_PAGE: usize = offset_of!(Cpu, last_ic_page);
pub const OFF_EL: usize = offset_of!(Cpu, el);

/// log2 of the indirect-branch table's entries.
pub const LUT_BITS: u32 = 13;

/// log2 of the second-level table's entries (indexed by `((va ^ (va >> L2_BITS)) >> 2)`).
pub const L2_BITS: u32 = 17;

/// A second-level table entry: the trace for `va` in context `ctx` enters at `host` (its indirect
/// entry, which checks the VA again). [`L2Entry::EMPTY`]'s context is no context's.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct L2Entry {
    pub va: u64,
    pub ctx: u64,
    pub host: u64,
    pub _pad: u64,
}

impl L2Entry {
    pub const EMPTY: L2Entry = L2Entry { va: 0, ctx: u64::MAX, host: 0, _pad: 0 };
}

/// Why translated code returned to the dispatcher.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// No translation at `Cpu.pc` yet (or an indirect branch missed the lookup).
    Lookup = 0,
    /// `exit_request` was set.
    Requested = 1,
    /// An SVC/HVC/BRK/undefined instruction; the dispatcher raises the exception.
    Exception = 2,
    /// The fault handler found a guest abort (`Cpu.abort`).
    Abort = 3,
    /// A system instruction the dispatcher emulates (MSR/MRS of a trapped register, TLBI, ...).
    System = 4,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fields_translated_code_addresses_stay_put() {
        assert_eq!(OFF_X, 0);
        assert_eq!(OFF_SP, 31 * 8);
        assert_eq!(OFF_PC, 32 * 8);
        assert_eq!(OFF_NZCV, 33 * 8);
        assert_eq!(OFF_SEG_TABLE, 34 * 8);
        // Offsets a 12-bit scaled immediate reaches (str/ldr x, [x28, #off]).
        assert!(OFF_HOST_SP < 4096 * 8);
        assert_eq!(OFF_V % 16, 0, "SIMD registers are 16-byte aligned for ldp/stp q");
        assert!(OFF_LUT % 8 == 0 && OFF_LUT / 8 < 4096, "ldr x16, [x16, #OFF_LUT] reaches the table");
    }

    #[test]
    fn the_in_state_registers_are_exactly_those_not_in_host() {
        for r in 0..31u8 {
            assert_eq!(in_host(r), !IN_STATE.contains(&r), "x{r}");
        }
    }
}

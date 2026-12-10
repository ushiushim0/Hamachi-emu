//! Entering and leaving translated code (docs/CPU.md, "Host registers while translated code runs").
//!
//! `hayate_enter(cpu, code)` saves the host's callee-saved registers on the host stack, records the
//! host SP in `Cpu.host_sp`, loads the guest's registers into their host homes (x28 = `Cpu`,
//! x27 = the segment table, SP = guest SP, NZCV, v0-v31, FPCR/FPSR) and branches to `code`.
//! Translated code leaves through `hayate_exit` (whose address the dispatcher puts in
//! `Cpu.exit_routine`) with `Cpu.pc` and `Cpu.exit_reason` set: it stores the guest registers the
//! host held back into `Cpu`, restores the host's state and returns the exit reason from
//! `hayate_enter`.
//!
//! Offsets below are pinned by `state.rs`'s test and by `offsets_match` here.

use crate::state::{Cpu, OFF_EXIT_REASON, OFF_FPCR, OFF_FPSR, OFF_HOST_SP, OFF_NZCV, OFF_SEG_TABLE, OFF_SP, OFF_V};

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl hayate_enter",
    "hayate_enter:",
    // Host callee-saved state: x19-x30 and d8-d15 (Linux AAPCS64), 12*8 + 8*8 = 160 bytes, then FPCR/FPSR.
    "stp x29, x30, [sp, #-176]!",
    "stp x19, x20, [sp, #16]",
    "stp x21, x22, [sp, #32]",
    "stp x23, x24, [sp, #48]",
    "stp x25, x26, [sp, #64]",
    "stp x27, x28, [sp, #80]",
    "stp d8, d9, [sp, #96]",
    "stp d10, d11, [sp, #112]",
    "stp d12, d13, [sp, #128]",
    "stp d14, d15, [sp, #144]",
    // The host's FP control and status, then the guest's.
    // Written only when they differ: MSR FPCR/FPSR serialize the core. FPCR is usually the same
    // on both sides (round to nearest, no traps). FPSR holds cumulative flags the host never reads:
    // the exit leaves the guest's in place, so here it differs only if host code raised a flag.
    "mrs x16, fpcr",
    "mrs x17, fpsr",
    "stp x16, x17, [sp, #160]",
    "mov x28, x0",
    "ldr x9, [x28, #{fpcr}]",
    "cmp x9, x16",
    "b.eq 1f",
    "msr fpcr, x9",
    "1:",
    "ldr x9, [x28, #{fpsr}]",
    "cmp x9, x17",
    "b.eq 2f",
    "msr fpsr, x9",
    "2:",
    "mov x16, x1",
    "mov x17, sp",
    "str x17, [x28, #{host_sp}]",
    // Guest SIMD/FP state.
    "add x17, x28, #{v}",
    "ldp q0, q1, [x17, #0]",
    "ldp q2, q3, [x17, #32]",
    "ldp q4, q5, [x17, #64]",
    "ldp q6, q7, [x17, #96]",
    "ldp q8, q9, [x17, #128]",
    "ldp q10, q11, [x17, #160]",
    "ldp q12, q13, [x17, #192]",
    "ldp q14, q15, [x17, #224]",
    "ldp q16, q17, [x17, #256]",
    "ldp q18, q19, [x17, #288]",
    "ldp q20, q21, [x17, #320]",
    "ldp q22, q23, [x17, #352]",
    "ldp q24, q25, [x17, #384]",
    "ldp q26, q27, [x17, #416]",
    "ldp q28, q29, [x17, #448]",
    "ldp q30, q31, [x17, #480]",
    // Flags and SP.
    "ldr x17, [x28, #{nzcv}]",
    "msr nzcv, x17",
    "ldr x17, [x28, #{sp}]",
    "mov sp, x17",
    "ldr x27, [x28, #{seg_table}]",
    // Guest registers that live in host registers.
    "ldp x0, x1, [x28, #0]",
    "ldp x2, x3, [x28, #16]",
    "ldp x4, x5, [x28, #32]",
    "ldp x6, x7, [x28, #48]",
    "ldp x8, x9, [x28, #64]",
    "ldp x10, x11, [x28, #80]",
    "ldp x12, x13, [x28, #96]",
    "ldp x14, x15, [x28, #112]",
    "ldp x19, x20, [x28, #152]",
    "ldp x21, x22, [x28, #168]",
    "ldp x23, x24, [x28, #184]",
    "ldr x25, [x28, #200]",
    "ldr x26, [x28, #208]",
    "ldp x29, x30, [x28, #232]",
    "br x16",
    "",
    ".p2align 4",
    ".globl hayate_exit",
    "hayate_exit:",
    "stp x0, x1, [x28, #0]",
    "stp x2, x3, [x28, #16]",
    "stp x4, x5, [x28, #32]",
    "stp x6, x7, [x28, #48]",
    "stp x8, x9, [x28, #64]",
    "stp x10, x11, [x28, #80]",
    "stp x12, x13, [x28, #96]",
    "stp x14, x15, [x28, #112]",
    "stp x19, x20, [x28, #152]",
    "stp x21, x22, [x28, #168]",
    "stp x23, x24, [x28, #184]",
    "str x25, [x28, #200]",
    "str x26, [x28, #208]",
    "stp x29, x30, [x28, #232]",
    "mov x17, sp",
    "str x17, [x28, #{sp}]",
    "mrs x17, nzcv",
    "str x17, [x28, #{nzcv}]",
    "add x17, x28, #{v}",
    "stp q0, q1, [x17, #0]",
    "stp q2, q3, [x17, #32]",
    "stp q4, q5, [x17, #64]",
    "stp q6, q7, [x17, #96]",
    "stp q8, q9, [x17, #128]",
    "stp q10, q11, [x17, #160]",
    "stp q12, q13, [x17, #192]",
    "stp q14, q15, [x17, #224]",
    "stp q16, q17, [x17, #256]",
    "stp q18, q19, [x17, #288]",
    "stp q20, q21, [x17, #320]",
    "stp q22, q23, [x17, #352]",
    "stp q24, q25, [x17, #384]",
    "stp q26, q27, [x17, #416]",
    "stp q28, q29, [x17, #448]",
    "stp q30, q31, [x17, #480]",
    "mrs x9, fpcr",
    "str x9, [x28, #{fpcr}]",
    "mrs x10, fpsr",
    "str x10, [x28, #{fpsr}]",
    "ldr x17, [x28, #{host_sp}]",
    "mov sp, x17",
    "ldp x16, x17, [sp, #160]",
    "cmp x9, x16",
    "b.eq 3f",
    "msr fpcr, x16",
    "3:",
    "ldr w0, [x28, #{exit_reason}]",
    "ldp x19, x20, [sp, #16]",
    "ldp x21, x22, [sp, #32]",
    "ldp x23, x24, [sp, #48]",
    "ldp x25, x26, [sp, #64]",
    "ldp x27, x28, [sp, #80]",
    "ldp d8, d9, [sp, #96]",
    "ldp d10, d11, [sp, #112]",
    "ldp d12, d13, [sp, #128]",
    "ldp d14, d15, [sp, #144]",
    "ldp x29, x30, [sp], #176",
    "ret",
    host_sp = const OFF_HOST_SP,
    v = const OFF_V,
    nzcv = const OFF_NZCV,
    sp = const OFF_SP,
    seg_table = const OFF_SEG_TABLE,
    exit_reason = const OFF_EXIT_REASON,
    fpcr = const OFF_FPCR,
    fpsr = const OFF_FPSR,
);

#[cfg(target_arch = "aarch64")]
extern "C" {
    fn hayate_enter(cpu: *mut Cpu, code: usize) -> u32;
    fn hayate_exit();
}

/// Run translated code at `code` until it leaves; returns the `Exit` reason as a number.
///
/// # Safety
/// `code` must be translated code that follows docs/CPU.md, and `cpu` must stay valid while it runs.
#[cfg(target_arch = "aarch64")]
pub unsafe fn enter(cpu: &mut Cpu, code: usize) -> u32 {
    cpu.exit_routine = hayate_exit as *const () as u64;
    hayate_enter(cpu, code)
}

#[cfg(test)]
mod tests {
    use crate::state::*;

    #[test]
    fn offsets_match() {
        // The x-register offsets hard-coded above: x[i] at 8*i.
        assert_eq!(OFF_X, 0);
        assert_eq!(std::mem::offset_of!(Cpu, x) + 29 * 8, 232);
        assert_eq!(std::mem::offset_of!(Cpu, x) + 19 * 8, 152);
        assert!(OFF_V + 512 <= std::mem::size_of::<Cpu>());
    }
}

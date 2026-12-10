// start.S: entry point, 2 KB exception vector table, ERET/EL0 helpers,
// EL0 test routines, atomic/exclusive & memory addressing helpers for el1test.

.arch armv8-a+lse

// =========================================================================
// Entry point (_start) — linked at 0x7008_0000
// =========================================================================
.section .text.boot, "ax"
.globl _start
.type _start, %function
_start:
    // Initialize EL1h stack (16 KB aligned, 64 KB stack).
    adrp x0, _stack_top
    add  x0, x0, :lo12:_stack_top
    mov  sp, x0

    // Zero .bss with a post-indexed pointer walk.
    adrp x0, __bss_start
    add  x0, x0, :lo12:__bss_start
    adrp x1, __bss_end
    add  x1, x1, :lo12:__bss_end
1:
    cmp  x0, x1
    b.hs 2f
    str  xzr, [x0], #8
    b    1b
2:
    // Enable FP/SIMD in CPACR_EL1 (FPEN = 0b11) defensively.
    mov  x0, #(3 << 20)
    msr  cpacr_el1, x0
    isb

    mov  x29, #0
    mov  x30, #0
    bl   kmain

    // If kmain returns, request PSCI SYSTEM_OFF and sleep on WFI.
    movz x0, #0x0008
    movk x0, #0x8400, lsl #16
    hvc  #0
3:
    wfi
    b    3b
.size _start, . - _start

// =========================================================================
// Exception vector table (2 KB aligned, 16 x 128-byte slots)
//
// struct trap_frame (0x120 = 288 bytes, 16-byte aligned):
//   0x000..0x0f0 : x[0]..x[30]
//   0x0f8        : sp_el0
//   0x100        : elr_el1
//   0x108        : spsr_el1
//   0x110        : esr_el1
//   0x118        : far_el1
// =========================================================================
.section .text, "ax"

.macro vec_entry id, handler
    .balign 0x80
    sub  sp, sp, #0x120
    stp  x0, x1, [sp, #0x00]
    mov  x0, #\id
    adrp x1, \handler
    add  x1, x1, :lo12:\handler
    b    exc_common_save
.endm

.balign 2048
.globl vectors
vectors:
    // Group 0 (+0x000): Current EL with SP_EL0
    vec_entry  0, c_handle_sync
    vec_entry  1, c_handle_irq
    vec_entry  2, c_handle_fiq
    vec_entry  3, c_handle_serror

    // Group 1 (+0x200): Current EL with SP_ELx
    vec_entry  4, c_handle_sync
    vec_entry  5, c_handle_irq
    vec_entry  6, c_handle_fiq
    vec_entry  7, c_handle_serror

    // Group 2 (+0x400): Lower EL using AArch64
    vec_entry  8, c_handle_sync
    vec_entry  9, c_handle_irq
    vec_entry 10, c_handle_fiq
    vec_entry 11, c_handle_serror

    // Group 3 (+0x600): Lower EL using AArch32
    vec_entry 12, c_handle_sync
    vec_entry 13, c_handle_irq
    vec_entry 14, c_handle_fiq
    vec_entry 15, c_handle_serror
    .balign 0x80

exc_common_save:
    // x0 = vec_id, x1 = handler; original x0, x1 already saved at [sp, #0x00].
    stp  x2,  x3,  [sp, #0x10]
    stp  x4,  x5,  [sp, #0x20]
    stp  x6,  x7,  [sp, #0x30]
    stp  x8,  x9,  [sp, #0x40]
    stp  x10, x11, [sp, #0x50]
    stp  x12, x13, [sp, #0x60]
    stp  x14, x15, [sp, #0x70]
    stp  x16, x17, [sp, #0x80]
    stp  x18, x19, [sp, #0x90]
    stp  x20, x21, [sp, #0xa0]
    stp  x22, x23, [sp, #0xb0]
    stp  x24, x25, [sp, #0xc0]
    stp  x26, x27, [sp, #0xd0]
    stp  x28, x29, [sp, #0xe0]
    mrs  x10, sp_el0
    stp  x30, x10, [sp, #0xf0]
    mrs  x11, elr_el1
    mrs  x12, spsr_el1
    stp  x11, x12, [sp, #0x100]
    mrs  x13, esr_el1
    mrs  x14, far_el1
    stp  x13, x14, [sp, #0x110]

    // Call C handler(struct trap_frame *tf, u64 vec_id).
    mov  x19, x1
    mov  x1,  x0
    mov  x0,  sp
    mov  x29, #0
    blr  x19

    // Restore potentially modified ELR, SPSR, SP_EL0, and GPRs, then ERET.
    ldp  x11, x12, [sp, #0x100]
    msr  elr_el1,  x11
    msr  spsr_el1, x12
    ldp  x30, x10, [sp, #0xf0]
    msr  sp_el0,   x10
    ldp  x28, x29, [sp, #0xe0]
    ldp  x26, x27, [sp, #0xd0]
    ldp  x24, x25, [sp, #0xc0]
    ldp  x22, x23, [sp, #0xb0]
    ldp  x20, x21, [sp, #0xa0]
    ldp  x18, x19, [sp, #0x90]
    ldp  x16, x17, [sp, #0x80]
    ldp  x14, x15, [sp, #0x70]
    ldp  x12, x13, [sp, #0x60]
    ldp  x10, x11, [sp, #0x50]
    ldp  x8,  x9,  [sp, #0x40]
    ldp  x6,  x7,  [sp, #0x30]
    ldp  x4,  x5,  [sp, #0x20]
    ldp  x2,  x3,  [sp, #0x10]
    ldp  x0,  x1,  [sp, #0x00]
    add  sp, sp, #0x120
    eret

// =========================================================================
// ERET to EL0 & longjmp-style return to EL1
//
// struct kernel_ctx (112 bytes):
//   0x00: x19, x20   0x10: x21, x22   0x20: x23, x24
//   0x30: x25, x26   0x40: x27, x28   0x50: x29, x30
//   0x60: sp, daif
// =========================================================================

// u64 enter_el0(struct kernel_ctx *ctx, u64 entry, u64 user_sp, u64 spsr, u64 arg0, u64 arg1)
.globl enter_el0
.type enter_el0, %function
enter_el0:
    stp  x19, x20, [x0, #0x00]
    stp  x21, x22, [x0, #0x10]
    stp  x23, x24, [x0, #0x20]
    stp  x25, x26, [x0, #0x30]
    stp  x27, x28, [x0, #0x40]
    stp  x29, x30, [x0, #0x50]
    mov  x9,  sp
    mrs  x10, daif
    stp  x9,  x10, [x0, #0x60]

    msr  elr_el1,  x1
    msr  sp_el0,   x2
    msr  spsr_el1, x3

    mov  x0,  x4
    mov  x1,  x5
    mov  x2,  #0
    mov  x3,  #0
    mov  x4,  #0
    mov  x5,  #0
    mov  x6,  #0
    mov  x7,  #0
    mov  x8,  #0
    mov  x9,  #0
    mov  x10, #0
    mov  x11, #0
    mov  x12, #0
    mov  x13, #0
    mov  x14, #0
    mov  x15, #0
    mov  x16, #0
    mov  x17, #0
    mov  x18, #0
    mov  x19, #0
    mov  x20, #0
    mov  x21, #0
    mov  x22, #0
    mov  x23, #0
    mov  x24, #0
    mov  x25, #0
    mov  x26, #0
    mov  x27, #0
    mov  x28, #0
    mov  x29, #0
    mov  x30, #0
    eret
.size enter_el0, . - enter_el0

// void return_to_el1(struct kernel_ctx *ctx, u64 retval) __attribute__((noreturn))
.globl return_to_el1
.type return_to_el1, %function
return_to_el1:
    ldp  x9,  x10, [x0, #0x60]
    mov  sp,  x9
    msr  daif, x10
    ldp  x19, x20, [x0, #0x00]
    ldp  x21, x22, [x0, #0x10]
    ldp  x23, x24, [x0, #0x20]
    ldp  x25, x26, [x0, #0x30]
    ldp  x27, x28, [x0, #0x40]
    ldp  x29, x30, [x0, #0x50]
    mov  x0,  x1
    ret
.size return_to_el1, . - return_to_el1

// =========================================================================
// Position-independent EL0 test code blob (copied into user_code_page)
// =========================================================================
.balign 16
.globl el0_blob_start
el0_blob_start:

// Test 6 EL0 routine:
//   x0 = VA of kernel-only page (must fault on EL0 read).
//   Sums 1..100 on SP_EL0 stack, issues SVC #1 with sum in x0,
//   then reads [kernel_page] to trigger EL0 data abort (EC 0x24).
.globl el0_test6_entry
el0_test6_entry:
    sub  sp, sp, #32
    str  xzr, [sp, #0]       // sum = 0
    mov  x2,  #1
    str  x2,  [sp, #8]       // i = 1
    str  x0,  [sp, #16]      // save kernel_page VA
1:
    ldr  x3,  [sp, #0]
    ldr  x4,  [sp, #8]
    add  x3,  x3, x4
    add  x4,  x4, #1
    str  x3,  [sp, #0]
    str  x4,  [sp, #8]
    cmp  x4,  #100
    b.le 1b

    ldr  x0,  [sp, #0]       // x0 = 5050
    svc  #1                  // handler checks EC=0x15, ISS=1, x0==5050

    ldr  x1,  [sp, #16]      // kernel-only page VA
    ldr  x2,  [x1]           // must trigger EL0 data abort (EC=0x24)

    // Fallback if load did not fault: report failure to EL1.
    mov  x0,  #0
    svc  #2
    b    .

// Test 12 EL0 busy loop:
//   x0 = CNTVCT deadline (timeout safeguard)
//   x1 = pointer to u64 iteration counter in user_stack_page
//   x4 = stop flag (cleared on entry; IRQ handler sets tf->x[4] = 1 on tick 3)
.balign 16
.globl el0_test12_entry
el0_test12_entry:
1:
    cbnz x4,  2f             // ended by EL0 IRQ handler after 3 ticks
    ldr  x2,  [x1]
    add  x2,  x2, #1
    str  x2,  [x1]
    tst  x2,  #0xff
    b.ne 1b
    mrs  x3,  cntvct_el0
    cmp  x3,  x0
    b.lo 1b
    svc  #3                  // timeout
    b    .
2:
    svc  #4                  // clean exit after preemption
    b    .

.globl el0_blob_end
el0_blob_end:

// =========================================================================
// Test helpers: high-alias call, SVC, fault probes, atomics, memcpy, PSCI
// =========================================================================

// u64 call_at_high_alias(u64 high_fn, u64 arg0)
.globl call_at_high_alias
.type call_at_high_alias, %function
call_at_high_alias:
    stp  x29, x30, [sp, #-16]!
    mov  x29, sp
    mov  x9,  x0
    mov  x0,  x1
    blr  x9
    ldp  x29, x30, [sp], #16
    ret
.size call_at_high_alias, . - call_at_high_alias

// u64 do_el1_svc_42(u64 *expected_elr_out)
.globl do_el1_svc_42
.type do_el1_svc_42, %function
do_el1_svc_42:
    adr  x1, 1f
    str  x1, [x0]
    mov  x0, #0x1234
    svc  #0x42
1:
    ret
.size do_el1_svc_42, . - do_el1_svc_42

// u64 probe_read64(u64 va) — single faulting LDR so ELR+=4 skips cleanly.
.globl probe_read64
.type probe_read64, %function
probe_read64:
    ldr  x0, [x0]
    ret
.size probe_read64, . - probe_read64

// void probe_write64(u64 va, u64 val) — single faulting STR so ELR+=4 skips cleanly.
.globl probe_write64
.type probe_write64, %function
probe_write64:
    str  x1, [x0]
    ret
.size probe_write64, . - probe_write64

// void atomic_ldxr_stxr_inc(volatile u64 *ptr, u64 count)
.globl atomic_ldxr_stxr_inc
.type atomic_ldxr_stxr_inc, %function
atomic_ldxr_stxr_inc:
    cbz  x1, 2f
1:
    ldxr x2, [x0]
    add  x2, x2, #1
    stxr w3, x2, [x0]
    cbnz w3, 1b
    subs x1, x1, #1
    b.ne 1b
2:
    ret
.size atomic_ldxr_stxr_inc, . - atomic_ldxr_stxr_inc

// u64 atomic_ldadd(volatile u64 *ptr, u64 addend) -> returns old value
.globl atomic_ldadd
.type atomic_ldadd, %function
atomic_ldadd:
    mov   x2, x0
    ldadd x1, x0, [x2]
    ret
.size atomic_ldadd, . - atomic_ldadd

// u64 atomic_ldaddal(volatile u64 *ptr, u64 addend) -> returns old value
.globl atomic_ldaddal
.type atomic_ldaddal, %function
atomic_ldaddal:
    mov     x2, x0
    ldaddal x1, x0, [x2]
    ret
.size atomic_ldaddal, . - atomic_ldaddal

// u64 atomic_cas(volatile u64 *ptr, u64 expected, u64 desired) -> returns old value
.globl atomic_cas
.type atomic_cas, %function
atomic_cas:
    mov  x3, x1
    cas  x3, x2, [x0]
    mov  x0, x3
    ret
.size atomic_cas, . - atomic_cas

// u64 atomic_casal(volatile u64 *ptr, u64 expected, u64 desired) -> returns old value
.globl atomic_casal
.type atomic_casal, %function
atomic_casal:
    mov   x3, x1
    casal x3, x2, [x0]
    mov   x0, x3
    ret
.size atomic_casal, . - atomic_casal

// void ldp_stp_copy(void *dst, const void *src, u64 nbytes)
// Copies nbytes (must be a multiple of 16) using post-indexed LDP/STP pairs.
.globl ldp_stp_copy
.type ldp_stp_copy, %function
ldp_stp_copy:
    lsr  x2, x2, #4
    cbz  x2, 2f
1:
    ldp  x3, x4, [x1], #16
    stp  x3, x4, [x0], #16
    subs x2, x2, #1
    b.ne 1b
2:
    ret
.size ldp_stp_copy, . - ldp_stp_copy

// void large_offset_probe(const void *base, u64 out[4])
// Exercises unsigned large-immediate-offset loads straddling 16 KB page boundaries.
.globl large_offset_probe
.type large_offset_probe, %function
large_offset_probe:
    ldr  x2, [x0, #0x0000]
    ldr  x3, [x0, #0x3ff8]
    ldr  x4, [x0, #0x4000]
    ldr  x5, [x0, #0x7ff8]
    stp  x2, x3, [x1, #0x00]
    stp  x4, x5, [x1, #0x10]
    ret
.size large_offset_probe, . - large_offset_probe

// u64 post_index_byte_sum(const u8 *buf, u64 nbytes)
// Post-indexed byte pointer walk across buffer.
.globl post_index_byte_sum
.type post_index_byte_sum, %function
post_index_byte_sum:
    mov  x2, #0
    cbz  x1, 2f
1:
    ldrb w3, [x0], #1
    add  x2, x2, x3
    subs x1, x1, #1
    b.ne 1b
2:
    mov  x0, x2
    ret
.size post_index_byte_sum, . - post_index_byte_sum

// u64 psci_call(u64 fid)
.globl psci_call
.type psci_call, %function
psci_call:
    hvc  #0
    ret
.size psci_call, . - psci_call

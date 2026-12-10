// Golden AArch64 (ARMv8.6-A + LSE + PAC + BTI) test corpus for hayate-asm.
// One instruction per line, covering every encoder function and every decoder class.
// Assemble with:
//   clang --target=aarch64-linux-gnu -c tests/golden.s -o golden.o
// Extract `HEX<TAB>assembly` lines into tests/golden.txt via llvm-objdump.

.arch armv8.6-a+memtag
.text

// ==================== 1. Data Processing (Immediate) ====================
add x0, x1, #0
add x2, sp, #4095
add sp, sp, #16, lsl #12
add w3, wsp, #255
add wsp, w4, #1, lsl #12
adds x5, x6, #42
adds xzr, sp, #4095, lsl #12
adds wzr, w7, #0
sub x8, sp, #64
sub sp, sp, #4095, lsl #12
sub w9, w10, #100
subs x11, x12, #7, lsl #12
subs xzr, x13, #1
subs wzr, wsp, #12, lsl #12

// MOVZ / MOVN / MOVK (all hw shifts)
movz x0, #0
movz x1, #0x1234
movz x2, #0x5678, lsl #16
movz x3, #0x9abc, lsl #32
movz x4, #0xdef0, lsl #48
movz w5, #0xffff
movz w6, #0x4321, lsl #16
movn x7, #0
movn x8, #0x1111, lsl #16
movn x9, #0x2222, lsl #32
movn x10, #0x3333, lsl #48
movn w11, #0xaaaa
movn w12, #0x5555, lsl #16
movk x13, #0x0001
movk x14, #0x0002, lsl #16
movk x15, #0x0003, lsl #32
movk x16, #0x0004, lsl #48
movk w17, #0xbeef
movk w18, #0xcafe, lsl #16

// Logical immediate
and x0, x1, #0x5555555555555555
and x2, x3, #0x3333333333333333
and sp, x4, #0xfffffffffffffff0
and w5, w6, #0x0f0f0f0f
orr x7, xzr, #0x00ff00ff00ff00ff
orr x8, x9, #0x8000000000000001
orr w10, wzr, #0xffff0000
eor x11, x12, #0x0000ffffffff0000
eor w13, w14, #0x80000003
ands xzr, x15, #0x1
ands w16, w17, #0x7fffffff

// Bitfield: SBFM, BFM, UBFM, UBFX, SBFX, LSL, LSR, ASR
sbfm x0, x1, #4, #19
sbfm w2, w3, #0, #7
bfm x4, x5, #60, #3
ubfm x6, x7, #8, #23
ubfm w8, w9, #31, #30
ubfx x10, x11, #12, #20
ubfx w12, w13, #5, #11
sbfx x14, x15, #16, #8
sbfx w16, w17, #3, #13
lsl x18, x19, #0
lsl x18, x19, #1
lsl x18, x19, #63
lsl w20, w21, #15
lsr x22, x23, #0
lsr x22, x23, #32
lsr w24, w25, #31
asr x26, x27, #12
asr w28, w29, #7

// PC-rel addressing: ADR / ADRP
adr x0, .
adr x1, .+123
adr x2, .-456
adr x3, .+1048575
adr x4, .-1048576
adrp x5, #0
adrp x6, #4096
adrp x7, #-4096
adrp x8, #1048576

// ==================== 2. Data Processing (Register) ====================
// Add/Sub shifted register
add x0, x1, x2
add x3, x4, x5, lsl #12
add x6, x7, x8, lsr #63
add w9, w10, w11, asr #31
adds x12, x13, x14, lsl #3
adds w15, w16, w17, lsr #4
sub x18, x19, x20, asr #5
sub w21, w22, w23, lsl #1
subs xzr, x24, x25, lsr #2
subs wzr, w26, w27

// Add/Sub extended register
add x0, sp, w1, uxtb
add x2, x3, w4, uxth #1
add sp, x5, w6, uxtw #2
add x7, sp, x8, uxtx #3
adds x9, sp, w10, sxtb #4
sub x11, sp, w12, sxth #2
sub x13, x14, w15, sxtw #3
subs xzr, sp, x16, sxtx #4
add w17, wsp, w18, sxtw #1
subs wzr, wsp, w19, uxtb #0

// Logical shifted register
and x0, x1, x2, lsl #1
and w3, w4, w5, ror #7
bic x6, x7, x8, lsr #8
bic w9, w10, w11, asr #9
orr x12, xzr, x13
orr x14, x15, x16, ror #63
orn x17, x18, x19, asr #10
orn w20, wzr, w21
eor x22, x23, x24, lsl #11
eon x25, x26, x27, lsr #12
ands xzr, x28, x29, ror #13
bics w0, w1, w2, lsl #31

// DP 2-source
udiv x0, x1, x2
udiv w3, w4, w5
sdiv x6, x7, x8
sdiv w9, w10, w11
lslv x12, x13, x14
lslv w15, w16, w17
lsrv x18, x19, x20
lsrv w21, w22, w23
asrv x24, x25, x26
asrv w27, w28, w29
rorv x0, x1, x2
rorv w3, w4, w5

// DP 3-source
madd x0, x1, x2, x3
madd w4, w5, w6, wzr
msub x7, x8, x9, x10
msub w11, w12, w13, w14
smulh x15, x16, x17
umulh x18, x19, x20

// Conditional select
csel x0, x1, x2, eq
csel w3, w4, w5, ne
csinc x6, x7, x8, cs
csinc w9, wzr, wzr, lt
csinv x10, x11, x12, ge
csinv w13, w14, w15, hi
csneg x16, x17, x18, le
csneg w19, w20, w21, mi

// Conditional compare
ccmp x0, x1, #0, eq
ccmp w2, w3, #15, ne
ccmn x4, x5, #4, gt
ccmn w6, w7, #9, ls
ccmp x8, #0, #2, pl
ccmp w9, #31, #12, vs
ccmn x10, #15, #5, vc
ccmn w11, #7, #1, cc

// DP 1-source
clz x0, x1
clz w2, w3
cls x4, x5
rbit x6, x7
rbit w8, w9
rev x10, x11
rev w12, w13
rev16 x14, x15
rev16 w16, w17
rev32 x18, x19

// MRS / MSR
mrs x0, nzcv
msr nzcv, x1
mrs x2, tpidr_el0
msr tpidr_el0, x3
mrs x4, fpcr
msr spsr_el1, x5
mrs x6, s2_0_c0_c0_0

// ==================== 3. Loads & Stores (Encodable) ====================
// Unsigned scaled immediate
ldr x0, [x1]
ldr x2, [sp, #32760]
str x3, [x4, #8]
ldr w5, [x6, #16380]
str wzr, [sp, #4]
ldrb w7, [x8, #4095]
strb w9, [x10, #1]
ldrh w11, [x12, #8190]
strh w13, [sp, #2]
ldrsb x14, [x15, #3]
ldrsb w16, [x17, #5]
ldrsh x18, [x19, #6]
ldrsh w20, [x21, #10]
ldrsw x22, [x23, #12]
ldr b0, [x1, #7]
str b31, [sp, #0]
ldr h1, [x2, #14]
str h2, [x3, #2]
ldr s3, [x4, #28]
str s4, [sp, #4]
ldr d5, [x6, #56]
str d6, [x7, #8]
ldr q7, [x8, #65520]
str q31, [sp, #16]

// Unscaled immediate (LDUR / STUR)
ldur x0, [x1, #-256]
stur x2, [sp, #255]
ldur w3, [x4, #-1]
stur w5, [x6, #3]
ldurb w7, [x8, #-17]
sturb w9, [x10, #19]
ldurh w11, [x12, #-3]
sturh w13, [x14, #5]
ldursb x15, [x16, #-8]
ldursb w17, [x18, #9]
ldursh x19, [x20, #-10]
ldursh w21, [x22, #11]
ldursw x23, [x24, #-12]
ldur b1, [x2, #-5]
stur h2, [x3, #-6]
ldur s3, [x4, #-7]
stur d4, [x5, #-8]
ldur q5, [x6, #-16]

// Pre-indexed and post-indexed
ldr x0, [x1, #16]!
str x2, [sp, #-16]!
ldr w3, [x4], #4
str w5, [x6], #-8
ldrb w7, [x8, #1]!
strb w9, [x10], #1
ldrh w11, [x12, #-2]!
strh w13, [x14], #2
ldrsb x15, [x16, #1]!
ldrsh w17, [x18], #2
ldrsw x19, [x20, #-4]!
ldr q0, [x1, #16]!
str d1, [sp], #8
ldr s2, [x3, #-4]!
str h3, [x4], #2
ldr b4, [x5], #1

// Register offset
ldr x0, [x1, x2]
ldr x3, [x4, x5, lsl #3]
str w6, [sp, w7, uxtw #2]
ldr w8, [x9, w10, sxtw]
str x11, [x12, x13, sxtx #3]
ldrb w14, [x15, x16, lsl #0]
strh w17, [x18, w19, sxtw #1]
ldrsb x20, [x21, w22, uxtw]
ldrsh w23, [x24, x25, sxtx #1]
ldrsw x26, [x27, w28, sxtw #2]
ldr q0, [x1, x2, lsl #4]
str d1, [x2, w3, uxtw #3]
ldr s2, [x3, x4, sxtx #2]
str h3, [x4, x5, lsl #1]
ldr b4, [x5, x6]

// Pairs: LDP / STP / LDPSW / LDNP / STNP
ldp x0, x1, [sp]
stp x29, x30, [sp, #-16]!
ldp x29, x30, [sp], #16
stp x2, x3, [x4, #504]
ldp x5, x6, [x7, #-512]
ldp w8, w9, [x10, #-256]
stp w11, w12, [x13, #252]!
ldp w14, w15, [x16], #-4
ldp s0, s1, [x2, #8]
stp d2, d3, [sp, #-16]!
ldp q4, q5, [x6, #1008]
stp q6, q7, [x8], #-1024
ldpsw x0, x1, [x2, #-12]
ldpsw x3, x4, [x5, #8]!
ldpsw x6, x7, [x8], #16
ldnp x9, x10, [x11, #64]
stnp q12, q13, [x14, #-32]

// Literal loads
ldr x0, .+64
ldr w1, .-32
ldrsw x2, .+128
ldr s3, .-16
ldr d4, .+256
ldr q5, .-1024

// Exclusives & Acquire/Release
ldxr x0, [x1]
ldxr w2, [sp]
ldxrb w3, [x4]
ldxrh w5, [x6]
ldaxr x7, [x8]
ldaxrb w9, [x10]
ldaxrh w11, [x12]
stxr w0, x1, [x2]
stxr w3, w4, [sp]
stxrb w5, w6, [x7]
stxrh w8, w9, [x10]
stlxr w11, x12, [x13]
stlxrb w14, w15, [x16]
stlxrh w17, w18, [x19]
ldar x0, [x1]
ldar w2, [sp]
ldarb w3, [x4]
ldarh w5, [x6]
stlr x7, [x8]
stlr w9, [x10]
stlrb w11, [x12]
stlrh w13, [x14]

// ==================== 4. Loads & Stores (Decode-Only) ====================
// Unprivileged LDTR / STTR
ldtr x0, [x1, #8]
sttr x2, [sp, #-16]
ldtr w3, [x4, #4]
sttr w5, [x6, #-4]
ldtrb w7, [x8, #1]
sttrb w9, [x10, #-1]
ldtrh w11, [x12, #2]
sttrh w13, [x14, #-2]
ldtrsb x15, [x16, #3]
ldtrsb w17, [x18, #-3]
ldtrsh x19, [x20, #6]
ldtrsh w21, [x22, #-6]
ldtrsw x23, [x24, #12]

// Exclusive pairs
ldxp x0, x1, [x2]
ldaxp w3, w4, [sp]
stxp w5, x6, x7, [x8]
stlxp w9, w10, w11, [x12]

// RCPC & RCPC2
ldapr x0, [x1]
ldapr w2, [x3]
ldaprb w4, [x5]
ldaprh w6, [x7]
ldapur x0, [x1, #-8]
ldapur w2, [x3, #12]
ldapurb w4, [x5, #-1]
ldapurh w6, [x7, #2]
ldapursb x8, [x9, #-3]
ldapursh w10, [x11, #4]
ldapursw x12, [x13, #-16]
stlur x14, [x15, #24]
stlur w16, [x17, #-4]
stlurb w18, [x19, #1]
stlurh w20, [x21, #-2]

// LSE Atomics
ldadd x0, x1, [x2]
ldadda w3, w4, [x5]
ldaddl w6, w7, [x8]
ldaddal x9, x10, [sp]
ldaddb w11, w12, [x13]
ldaddalh w14, w15, [x16]
ldclr x0, x1, [x2]
ldclral w3, w4, [x5]
ldeor x6, x7, [x8]
ldeora w9, w10, [x11]
ldset x12, x13, [x14]
ldsetl w15, w16, [x17]
ldsmax x0, x1, [x2]
ldsminal w3, w4, [x5]
ldumax x6, x7, [x8]
lduminalb w9, w10, [x11]
swp x0, x1, [x2]
swpa w3, w4, [x5]
swplh w6, w7, [x8]
swpalb w9, w10, [x11]
cas x0, x1, [x2]
casa w3, w4, [x5]
caslh w6, w7, [x8]
casalb w9, w10, [x11]
casp x0, x1, x2, x3, [x4]
caspal x6, x7, x8, x9, [sp]
caspa w10, w11, w12, w13, [x14]
caspl w16, w17, w18, w19, [x20]

// PAC loads
ldraa x0, [x1, #16]
ldraa x2, [x3, #-24]!
ldrab x4, [sp, #4088]
ldrab x5, [x6, #-4096]!

// SIMD structure loads/stores
ld1 {v0.16b}, [x1]
ld1 {v1.8h, v2.8h}, [x3], #32
st1 {v3.2s, v4.2s, v5.2s}, [x6], x7
ld1 {v0.1d, v1.1d, v2.1d, v3.1d}, [x4]
ld2 {v4.4s, v5.4s}, [x8], #32
st2 {v6.8b, v7.8b}, [x9]
ld3 {v8.4h, v9.4h, v10.4h}, [x10], x11
st3 {v12.2d, v13.2d, v14.2d}, [x12], #48
ld4 {v16.16b, v17.16b, v18.16b, v19.16b}, [x13], #64
st4 {v20.2s, v21.2s, v22.2s, v23.2s}, [sp]
ld1 {v0.b}[15], [x1]
st2 {v2.h, v3.h}[5], [x4], #4
ld3 {v5.s, v6.s, v7.s}[2], [x8], x9
st4 {v10.d, v11.d, v12.d, v13.d}[1], [x14], #32
ld1r {v0.16b}, [x1], #1
ld2r {v2.4h, v3.4h}, [x4]
ld3r {v5.4s, v6.4s, v7.4s}, [x8], x9
ld4r {v10.2d, v11.2d, v12.2d, v13.2d}, [x14], #32

// Prefetch
prfm pldl1keep, [x0, #64]
prfm pstl1strm, [x1, x2, lsl #3]
prfm pldl2keep, .+32
prfum pldl1keep, [x3, #-16]

// ==================== 5. Branches ====================
b .
b .+16
b .-64
b .+134217724
b .-134217728
bl .+256
bl .-1024
b.eq .+12
b.ne .-12
b.cs .+20
b.cc .-20
b.mi .+24
b.pl .-24
b.vs .+28
b.vc .-28
b.hi .+32
b.ls .-32
b.ge .+36
b.lt .-36
b.gt .+40
b.le .-40
b.al .+1048572
b.nv .-1048576
cbz x0, .+64
cbz w1, .-64
cbnz x2, .+1048572
cbnz w3, .-1048576
tbz w4, #0, .+16
tbz w5, #31, .-16
tbnz x6, #32, .+32764
tbnz x7, #63, .-32768
br x16
blr x8
ret
ret x9

// PAC branches (decode-only)
braa x0, x1
brab x2, sp
braaz x3
brabz x4
blraa x5, x6
blrab x7, sp
blraaz x8
blrabz x9
retaa
retab

// ==================== 6. System, Barriers, Hints, Exceptions ====================
nop
hint #0
hint #1
hint #25
hint #127
bti
bti c
bti j
bti jc
dmb oshld
dmb oshst
dmb osh
dmb nshld
dmb nshst
dmb nsh
dmb ishld
dmb ishst
dmb ish
dmb ld
dmb st
dmb sy
dsb ish
dsb sy
isb
svc #0
svc #0x80
hvc #1
smc #2
brk #0xf000
hlt #0xffff

// Decode-only system instructions
yield
wfe
wfi
sev
sevl
xpaclri
csdb
paciaz
paciasp
pacibz
pacibsp
autiaz
autiasp
autibz
autibsp
clrex
clrex #7
sb
eret
eretaa
eretab
msr spsel, #1
msr daifset, #15
msr daifclr, #2
msr uao, #1
msr pan, #1
msr ssbs, #1
msr dit, #1
msr tco, #0
dc zva, x0
dc civac, x1
ic iallu
ic ivau, x2
at s1e0r, x3
tlbi vmalle1is
tlbi vae1is, x4
sysl x5, #3, c7, c4, #1
cfinv
xaflag
axflag

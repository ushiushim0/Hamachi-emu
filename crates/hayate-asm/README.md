# `hayate-asm`

Zero-dependency, `#![no_std]` (+ `alloc`) AArch64 (ARMv8.6-A + LSE + PAC + BTI)
instruction encoder and translator-oriented decoder for Hayate's arm64-to-arm64
dynamic binary translator.

## Modules

| File | Role |
|---|---|
| `src/reg.rs` | Typed registers: `X(0..=30)`, `W(0..=30)`, `Q/D/S/H/B(0..=31)`, and distinct `SP`, `WSP`, `XZR`, `WZR` (`X(31)` / `W(31)` are always rejected). |
| `src/types.rs` | Shared architectural types: `Cond`, `Shift`, `Extend`, `MemExtend`, `SysReg`, `BarrierOp`, `BtiTarget`. |
| `src/error.rs` | `EncodeError` covering invalid registers, register-class mismatches, immediate range/alignment, bitmask immediates, shifts/extends, sysregs, and branch patching. |
| `src/enc/dp.rs` | Data processing (immediate & register) and `MRS`/`MSR` (including `NZCV` helpers and `mov_imm64`). |
| `src/enc/mem.rs` | GPR & SIMD/FP loads/stores (unsigned immediate, unscaled, pre/post-index, register offset), pairs (`LDP`/`STP`/`LDPSW`/`LDNP`/`STNP`), literals, exclusives, and acquire/release. |
| `src/enc/branch.rs` | `B`, `BL`, `B.cond`, `CBZ`/`CBNZ`, `TBZ`/`TBNZ`, `BR`, `BLR`, `RET`, and `patch_branch`. |
| `src/enc/sys.rs` | `NOP`, `HINT #n`, `BTI` (`None`/`C`/`J`/`Jc`), `DMB`/`DSB`/`ISB`, `SVC`/`HVC`/`SMC`/`BRK`/`HLT`. |
| `src/dec/mem.rs` | Full A64 load/store decoder (`MemOp`) covering every ARMv8.6-A + LSE + PAC load/store class. |
| `src/dec/branch.rs` | Direct, conditional, compare/test, indirect, and PAC branch decoder (`BranchOp`). |
| `src/dec/sys.rs` | System register, PSTATE immediate, `SYS`/`SYSL`, `HINT`, `CLREX`, barrier, exception, and `ERET` decoder (`SysOp`). |

## Coverage

### Encoder (`enc`)
- **Data processing (immediate):** `ADD`/`ADDS`/`SUB`/`SUBS` (imm12 + optional `LSL #12`),
  `MOVZ`/`MOVN`/`MOVK` (all `hw` shifts), `mov_imm64` (shortest `MOVZ`/`MOVN`/`MOVK` or
  single-instruction `ORR` bitmask immediate), `AND`/`ORR`/`EOR`/`ANDS` (with validated
  `N:immr:imms` bitmask encoder), `SBFM`/`BFM`/`UBFM` and aliases `UBFX`/`SBFX`/`LSL`/`LSR`/`ASR`,
  `ADR`/`ADRP`.
- **Data processing (register):** `ADD`/`ADDS`/`SUB`/`SUBS` (shifted & extended register),
  `AND`/`BIC`/`ORR`/`ORN`/`EOR`/`EON`/`ANDS`/`BICS` (shifted register), `UDIV`/`SDIV`,
  `LSLV`/`LSRV`/`ASRV`/`RORV`, `MADD`/`MSUB`/`SMULH`/`UMULH`, `CSEL`/`CSINC`/`CSINV`/`CSNEG`,
  `CCMP`/`CCMN` (register & immediate), `CLZ`/`CLS`/`RBIT`/`REV`/`REV16`/`REV32`,
  `MRS`/`MSR` (general `SysReg` + `mrs_nzcv`/`msr_nzcv`).
- **Loads & stores:** `LDR`/`STR` (`W`/`X`/`B`/`H`/`S`/`D`/`Q`), `LDRB`/`STRB`, `LDRH`/`STRH`,
  `LDRSB`/`LDRSH`/`LDRSW` across unsigned scaled imm12, unscaled imm9 (`LDUR`/`STUR`),
  pre-index, post-index, and register offset (`UXTW`/`LSL`/`SXTW`/`SXTX` with optional scaling);
  `LDP`/`STP` (offset/pre/post for `W`/`X`/`S`/`D`/`Q`), `LDPSW`, `LDNP`/`STNP`;
  `LDR`/`LDRSW` literal (`W`/`X`/`S`/`D`/`Q`); `LDXR`/`LDAXR`/`STXR`/`STLXR` and `LDAR`/`STLR`
  (`B`/`H`/`W`/`X`).
- **Branches:** `B`, `BL`, `B.cond`, `CBZ`/`CBNZ`, `TBZ`/`TBNZ`, `BR`, `BLR`, `RET`/`ret_lr`,
  plus `patch_branch`.
- **System:** `NOP`, `HINT #n`, `BTI` (`None`/`C`/`J`/`Jc`), `DMB`/`DSB`/`ISB`, `SVC`/`HVC`/`SMC`/`BRK`/`HLT`.

### Decoder (`dec::decode`)
- **`Insn::Mem(MemOp)`:** single-register GPR & SIMD/FP (all sizes, signed, uimm12, unscaled,
  pre/post-index, register offset, literal), pairs (`LDP`/`STP`/`LDPSW`/`LDNP`/`STNP`),
  exclusives (`LDXR`/`LDAXR`/`STXR`/`STLXR`/`LDXP`/`LDAXP`/`STXP`/`STLXP`), ordered
  (`LDAR`/`STLR`/`LDLAR`/`STLLR`/`LDAPR`/`LDAPUR`/`STLUR`), unprivileged (`LDTR`/`STTR` family,
  flagged `unprivileged`), LSE atomics (`LDADD`/`LDCLR`/`LDEOR`/`LDSET`/`LDSMAX`/`LDSMIN`/
  `LDUMAX`/`LDUMIN`/`SWP`/`CAS`/`CASP` with acquire/release), PAC loads (`LDRAA`/`LDRAB`),
  SIMD structures (`LD1`–`LD4`/`ST1`–`ST4` multiple, single lane, replicate `LD1R`–`LD4R`,
  with immediate and register post-index), and prefetch (`PRFM`/`PRFUM`, flagged `prefetch`).
- **`Insn::Branch(BranchOp)`:** `B`, `BL`, `B.cond`, `CBZ`/`CBNZ`, `TBZ`/`TBNZ`, `BR`, `BLR`,
  `RET`, and PAC forms `BRAA`/`BRAB`/`BRAAZ`/`BRABZ`/`BLRAA`/`BLRAB`/`BLRAAZ`/`BLRABZ`/`RETAA`/`RETAB`.
- **`Insn::Sys(SysOp)`:** `MRS`, `MSR` (register & PSTATE immediate: `SPSel`, `DAIFSet`,
  `DAIFClr`, `UAO`, `PAN`, `SSBS`, `DIT`, `TCO`), `SYS`/`SYSL` (`DC`/`IC`/`AT`/`TLBI`),
  `HINT` (identifying `NOP`, `YIELD`, `WFE`, `WFI`, `SEV`, `SEVL`, `CSDB`, `ESB`, PAC hints
  `PACIASP`/`AUTIASP`/etc., `BTI`), `CLREX`, `DMB`/`DSB`/`ISB`/`SB`, `SVC`/`HVC`/`SMC`/`BRK`/`HLT`,
  `ERET`/`ERETAA`/`ERETAB`.
- **`Insn::Plain`:** all other instructions (data processing, FP/SIMD ALU, FlagM `CFINV`/`XAFLAG`/`AXFLAG`).
- **`Insn::Undefined`:** unallocated encodings within the load/store, branch, and system/exception classes.

## Left Out / Not Covered

- **Encoder omissions (not needed for JIT code generation):** LSE atomics, `LDTR`/`STTR`,
  `LDXP`/`STXP`, `LDAPR`/`LDAPUR`/`STLUR`, `LDRAA`/`LDRAB`, SIMD structure `LD1`–`LD4`/`ST1`–`ST4`,
  `PRFM`/`PRFUM`, PAC branches, `MSR` (PSTATE immediate), `SYS`/`SYSL`, `CLREX`, `SB`, `ERET`,
  FP/SIMD arithmetic, and `ADR`/`ADRP` decoding (the translator handles `ADR`/`ADRP` if needed
  or treats DP instructions as `Plain`).
- **Post-ARMv8.6-A extensions:** FEAT_MTE tag loads/stores (`LDG`/`STG`/`STGP`), FEAT_LS64
  (`LD64B`/`ST64B`), FEAT_HBC (`BC.cond`), FEAT_WFxT (`WFET`/`WFIT`), FEAT_XS (`DSB nXS`),
  SVE/SME loads and stores, and debug-state `DCPS1`–`DCPS3`/`DRPS` are decoded as `Undefined`
  (or `Plain` for SVE/SME encoding space).

## Running Golden Tests

```sh
clang --target=aarch64-linux-gnu -c crates/hayate-asm/tests/golden.s -o /tmp/golden.o
llvm-objdump -d --no-show-raw-insn ... # format as `HEX<TAB>assembly` -> crates/hayate-asm/tests/golden.txt
cargo test -p hayate-asm
```

When `tests/golden.txt` is absent, `golden_against_assembler` skips with a message while
all unit, round-trip, and `golden_s_matches_manifest` tests still run.

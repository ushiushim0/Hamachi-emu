# `hayate-cpu::sys` — EL0/EL1 system state

Pure-Rust, platform-independent EL0/EL1 architectural system level for Hayate's vCPU, ported by behaviour from Henge's `core/sysreg.c`, `core/exception.c`, and the system parts of `core/dispatch.c` and `core/mmu.c`.

Translated code keeps hot registers in [`Cpu`](../state.rs) (`x`, current `sp`, `pc`, `nzcv`, `el`, `fpcr`, `fpsr`, `tpidr_el0`, `tpidrro_el0`). Everything else lives in [`SysRegs`](regs.rs), owned next to `Cpu` by the dispatcher.

## Layout

| File | Contents |
|---|---|
| `mod.rs` | `SysDevices` / `NoDevices`, `Trap`, `Regime`, `Wait`, `Effect`, top-level re-exports |
| `reg.rs` | Packed `op0:op1:CRn:CRm:op2` system-register encodings (`enc`, `enc_of_insn`, `fields`) and space predicates (`is_timer`, `is_icc`, `is_pauth_key`, `is_id_space`, `is_debug_or_pmu`, `is_impdef`) |
| `regs.rs` | `SysRegs`, reset values, Henge's ID register constants, PSTATE / SCTLR / TCR bit definitions, `pstate` / `set_pstate` / `sp_switch` / `asid` |
| `access.rs` | `mrs`, `msr`, `msr_imm` (PSTATE immediate writes), `wfi`, `wfe`, and EL0 access gating |
| `op.rs` | `sys_op` (TLBI, IC, DC, AT), `Tlbi::decode` (local/IS/OS, by-VA, by-ASID, range, all), `AtWalker` / `par_of` |
| `exc.rs` | `take`, `eret`, `interrupt_pending`, `fp_trapped`, `Exception`, `ExcInsn`, ESR/EC/FSC builders |
| `tests.rs` | Unit tests covering reset values, MRS/MSR round trips, EL0 traps, exception entry/ERET, DAIF masking, and TLBI/SYS decoding |

## What is modelled

- **vCPU reset (`SysRegs::new`, `SysRegs::reset`)**: EL1h (`el = 1`, `spsel = 1`), `DAIF` all masked (`0xf << 6`), `SCTLR_EL1 = 0x30d0_0800` (MMU and caches off, RES1 bits set), `MPIDR_EL1 = 0x8000_0000 | index` (preserved across `reset`), all other system registers and architectural `Cpu` fields zeroed while leaving translator-owned fields of `Cpu` untouched.
- **System registers and PSTATE**:
  - Control, translation, fault, and thread registers: `SCTLR_EL1`, `ACTLR_EL1`, `CPACR_EL1`, `TTBR0_EL1`, `TTBR1_EL1`, `TCR_EL1`, `MAIR_EL1`, `AMAIR_EL1`, `VBAR_EL1` (low 11 bits cleared), `ESR_EL1`, `FAR_EL1`, `ELR_EL1`, `SPSR_EL1`, `PAR_EL1`, `AFSR0_EL1`, `AFSR1_EL1`, `CONTEXTIDR_EL1`, `TPIDR_EL1`, `TPIDR_EL0`, `TPIDRRO_EL0`, `CNTKCTL_EL1`, `MDSCR_EL1`, `OSLSR_EL1` (`0x8`), `CSSELR_EL1` (low 4 bits), `ISR_EL1` (from `SysDevices::irq_line` / `fiq_line`).
  - PSTATE accessors (`MRS`/`MSR` and `msr_imm`): `NZCV`, `DAIF` (`DAIFSet`/`DAIFClr`), `CurrentEL`, `SPSel`, `SP_EL0` / `SP_EL1` banking, `PAN`, `UAO`, `DIT`, `SSBS`, `TCO`, `FPCR` (masked with `0x07ff_9f00`), `FPSR` (masked with `0xf800_009f`). Note: `TCO` has both a register encoding (`S3_3_C4_C2_7`) and `msr_imm` field (`op1=3, op2=4`), extending Henge which keeps the PSTATE bit without an encoding.
  - Identification registers with Henge's exact values: `MIDR_EL1`, `MPIDR_EL1`, `REVIDR_EL1`, `ID_AA64PFR0_EL1`, `ID_AA64DFR0_EL1`, `ID_AA64ISAR0_EL1`, `ID_AA64ISAR1_EL1`, `ID_AA64MMFR0_EL1`, `ID_AA64MMFR1_EL1`, `CTR_EL0`, `DCZID_EL0` (`4` = 64-byte `DC ZVA`), `CLIDR_EL1`, `AIDR_EL1`, `CCSIDR_EL1` (L1 and L2 geometries selected by `CSSELR_EL1`).
  - Catch-all spaces matching Henge: unmodelled `ID_*` (`S3_0_C0_C1..15_*`) read as zero (writes trap); debug (`op0 == 2`), PMU (`op0 == 3, CRn == 9`), PAuth key (`S3_0_C2_C1..3_*`), and Apple implementation-defined (`op0 == 3, CRn == 15`) registers read as zero and ignore writes.
  - Device-backed registers via `SysDevices`: GICv3 CPU interface (`ICC_PMR_EL1` and `S3_0_C12_C8..15_*`) and generic timer (`CNTFRQ_EL0`, `CNTPCT/CNTVCT[SS]_EL0`, `CNTP/CNTV_{TVAL,CTL,CVAL}_EL0`).
- **EL0 gating**:
  - `NZCV`, `FPCR`, `FPSR`, `TPIDR_EL0`, `DIT`, `SSBS`, `TCO` allowed R/W; `TPIDRRO_EL0` and `DCZID_EL0` read-only.
  - `DAIF` / `DAIFSet` / `DAIFClr` gated by `SCTLR_EL1.UMA`; `CTR_EL0` read gated by `SCTLR_EL1.UCT`; `DC ZVA` gated by `SCTLR_EL1.DZE`; `DC CVAC/CVAU/CVAP/CIVAC` and `IC IVAU` gated by `SCTLR_EL1.UCI` (stricter than Henge, which does not check `UCI`); `WFI`/`WFE` gated by `SCTLR_EL1.nTWI`/`nTWE` (`Trap::Wfx`, EC `0x01`, whereas Henge never traps them).
  - Timer counters and controls gated by `CNTKCTL_EL1` (`EL0PCTEN`, `EL0VCTEN`, `EL0VTEN`, `EL0PTEN`).
- **SYS instructions (`sys_op`)**:
  - `TLBI`: decodes local vs shareable (`broadcast` for `CRm` 1, 2, 3, 5), all (`VMALLE1*`), by-ASID (`ASIDE1*`, 8-bit or 16-bit per `TCR_EL1.AS`), by-VA (`VA[A][L]E1*`, sign-extended from bit 55 and aligned to `TCR_EL1.TG0/TG1`), and by-range (`RVA[A][L]E1*`, decoding `TG`, `SCALE`, `NUM`, sign-extended `BaseADDR`, falling back to `All` on reserved `TG == 0`).
  - `IC`: `IALLU`, `IALLUIS`, `IVAU`.
  - `DC`: `ZVA` (aligned down to 64 bytes), `CVAC`, `CVAU`, `CVAP`, `CIVAC`, `IVAC`, `ISW`, `CSW`, `CISW`.
  - `AT`: `S1E1R`, `S1E1W` (honouring `PSTATE.PAN`), `S1E0R`, `S1E0W`, delegating the stage-1 walk to `AtWalker` and writing `PAR_EL1`.
- **Exceptions, ERET, and interrupts (`exc`)**:
  - Synchronous, IRQ, FIQ, and SError delivery to EL1 with exact vector offsets (`+0x000` from EL1t, `+0x200` from EL1h, `+0x400` from EL0 AArch64; slots `+0x000`/`+0x080`/`+0x100`/`+0x180`).
  - Saves PSTATE to `SPSR_EL1`, return address to `ELR_EL1`, syndrome to `ESR_EL1` (sync/SError), address to `FAR_EL1` (PC alignment and aborts), switches to EL1h with SP banking, masks DAIF, sets `PAN` if `SCTLR_EL1.SPAN == 0`, sets `SSBS` from `SCTLR_EL1.DSSBS`.
  - `eret`: restores PC from `ELR_EL1` and PSTATE + SP bank from `SPSR_EL1`; illegal returns (AArch32, EL2, EL3) stay at EL1 with `M[0]` selecting SP and return `Ok(true)`.
  - `interrupt_pending`: FIQ before IRQ, gated by `PSTATE.F` and `PSTATE.I`.
  - ESR helpers for SVC/HVC/SMC/BRK, UNDEFINED, trapped sysreg (EC `0x18`), instruction/data aborts (with optional `ISV`), PC/SP alignment, FP/SIMD trap (`CPACR_EL1.FPEN`), WFI/WFE trap, `Abort` conversion, and `Exception::decode_insn`.

## What each `Effect` and `SysEffect` means to the dispatcher

`msr`, `msr_imm`, `wfi`, and `wfe` apply any register update first (PC is left for the dispatcher to advance) and return an `Effect`:

| `Effect` | Dispatcher action |
|---|---|
| `None` | Nothing beyond advancing PC. |
| `TranslationRegime(Regime)` | Switch or flush translations/fastmem windows for the changed regime component (`TTBR0` base, `TTBR1`, `TCR`, `MAIR`, or `SCTLR` bits `M`/`WXN`/`E0E`/`EE`). |
| `Asid { old, new }` | Only `TTBR0_EL1`'s ASID changed (same base, `TCR.A1 == 0`); switch active user address space / window by ASID without a full flush. |
| `Vbar` | `VBAR_EL1` changed; refresh any translated exception entry that cached the vector base. |
| `InterruptMask` | `DAIF` lowered `A`, `I`, or `F`; re-check `interrupt_pending` before resuming. |
| `Interrupt` | A GIC `ICC_*_EL1` register was written; re-check pending interrupt lines. |
| `Fp` | `FPCR` or `FPSR` changed in `Cpu`; reload host FP control/status if live. |
| `Pan` | `PSTATE.PAN` changed; switch EL1 translation/window regime (PAN-checked user accesses). |
| `Cpacr` | `CPACR_EL1.FPEN` changed; re-key translations that bake in the FP/SIMD trap check. |
| `Cntkctl` | `CNTKCTL_EL1` changed; refresh cached `el0_cnt` for inline counter reads. |
| `Timer` | A timer control/compare register was written; re-evaluate timer deadlines and PPI lines immediately so a masked timer drops its line before EOI. |
| `Wait(Wait::Wfi)` | Park/sleep the vCPU until an interrupt is pending (masked or unmasked) or the next timer deadline (may return early). |
| `Wait(Wait::Wfe)` | Wait for an event (exclusive-monitor address change, interrupt, TLBI, or SEV; may return early). |

`sys_op` returns a `SysEffect`:

| `SysEffect` | Dispatcher action |
|---|---|
| `None` | Coherent/ignored `CRn == 7` operation; advance PC. |
| `Tlbi(Tlbi)` | Apply the decoded invalidation (`All`, `Asid`, `Va`, or `Range`) to this vCPU's windows/TLB, and broadcast + synchronize with other vCPUs when `broadcast` is true. |
| `Ic(IcOp::Iallu { broadcast })` | Invalidate translated code cache (all vCPUs if `broadcast`, unless write-protection already keeps translations coherent). |
| `Ic(IcOp::Ivau { va })` | Invalidate translations covering `va`'s page (if not already tracked via code-page write protection). |
| `DcZva { va, size }` | Zero `size` (64) bytes at aligned `va` with a store at the current EL; deliver any resulting data abort. |
| `Dc { op, operand }` | Data cache maintenance; guest memory is coherent, so usually a no-op. |
| `At { par }` | `PAR_EL1` has already been updated to `par`; advance PC. |

## What Henge does that is not here

- **PSCI and vmapple PAC hypercalls (`HVC` handling)**: Henge executes PSCI 1.0 (`CPU_ON`, `CPU_OFF`, `SYSTEM_OFF`, `SYSTEM_RESET`, `AFFINITY_INFO`, etc.) and vmapple's paravirtualized PAC HVC calls inside `core/exception.c`. Here `Exception::decode_insn` returns `ExcInsn::Hvc(imm16)` at EL1 so the board/dispatcher owns machine lifecycle and SMP state.
- **Exclusive monitor (`excl_addr` / `CLREX`)**: `Cpu` does not own an exclusive monitor yet, so `take` and `eret` do not clear one; the dispatcher clears it if it models exclusives outside host atomics.
- **Software TLB, IJC/return-table salts, SMP TLBI shootdowns, and heuristics**: Henge's `hv_tlbi_apply` and `hv_sysreg_sys` directly mutate its soft TLB, ASID stashes, indirect-branch cache salts, `HV_SWITCH_FLUSH` / `HV_IC_FLUSH` / `HV_IC_IVAU` knobs, and cross-vCPU TLBI queues. Here `sys_op` only decodes and returns `SysEffect`, leaving fastmem window unmaps and cross-vCPU synchronization to the dispatcher.
- **WFI/WFE sleeping and host timers**: Henge sleeps on a pthread condvar (`wait_for_interrupt`) and runs host `LDAXR`/`WFE` loops (`wfe`), reads `mach_absolute_time()`, and executes host `mrs`/`msr fpcr`/`fpsr`. Here all host- and OS-specific execution stays out of `sys` (`Effect::Wait`, `SysDevices`, and `Cpu.fpcr`/`fpsr`), keeping the module pure Rust and testable on Windows.
- **Diagnostics and stats**: Henge's register histograms, exception ring buffer (`elchg`), EL1 panic backtrace walker, and `stderr` trace logging are omitted.
- **Architectural details neither Henge nor this module models**: EL2/EL3 guest execution, AArch32 execution, `PSTATE.IL` and `PSTATE.SS` (illegal ERET stays at EL1 instead of setting `PSTATE.IL`), `AT S1E1RP`/`WP`, `TLBI` `TTL` hint bits, and actual pointer authentication cryptography (signing is a no-op).

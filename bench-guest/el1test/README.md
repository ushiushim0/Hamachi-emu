# el1test: bare-metal EL1 test kernel for Hayate (vmapple)

Freestanding AArch64 EL1 test kernel exercising Hayate's system-mode core on the `vmapple`
machine (`docs/SYSTEM.md`). Produces a static ELF linked at `0x7008_0000` (physical = virtual
at boot, MMU off) with zero external dependencies.

## Build

```powershell
pwsh bench-guest\el1test\build.ps1   # -> bench-guest\el1test\out\el1test
```

Toolchain: Android NDK r28c LLVM (`clang.exe`, `lld`, `llvm-readelf.exe`), compiled with
`-O2 -march=armv8-a+lse -mgeneral-regs-only -ffreestanding -nostdlib -static`.

## Machine assumptions (`vmapple`)

- RAM: `0x7000_0000` (at least 64 MB). Kernel linked at `0x7008_0000` (~400 KB footprint incl. `.bss` and 64 KB stack).
- PL011 UART: `0x2001_0000` (`DR` at `+0x00`, `FR` at `+0x18`, bit 5 `TXFF`).
- GICv3: Distributor `0x1000_0000`, CPU 0 Redistributor `0x1001_0000` (`RD_base`), `SGI_base` at `+0x10000`.
- Generic timer: `CNTFRQ_EL0`, virtual timer PPI 27 (INTID 27).
- PSCI via `HVC #0`: `0x8400_0000` (`PSCI_VERSION`), `0x8400_0008` (`SYSTEM_OFF`).
- Entry state: EL1h (`SPSel=1`), MMU & caches off (`SCTLR_EL1 = 0x30d0_0800`), DAIF masked, `SP` initialized by `_start`.

## Files

- [link.ld](link.ld): linker script placing `.text.boot` (`_start`) at `0x7008_0000` and 16 KB-aligned page tables / test pages in `.bss.page_aligned`.
- [start.S](start.S): `_start`, 2 KB-aligned 16-entry `vectors` table with full trap frame save/restore, `enter_el0` / `return_to_el1` helpers, position-independent EL0 test routines, atomic/exclusive & LDP/STP/large-offset/post-index assembly helpers, PSCI helper.
- [main.c](main.c): PL011 driver, 16 KB-granule stage-1 page table builder, C exception & GICv3 IRQ handlers, and tests 1–12.
- [build.ps1](build.ps1): compiles and links `out/el1test` and runs `llvm-readelf -h -l`.

## Tests

Output format: `ok <n> <name>` or `FAIL <n> <name>: <detail>`, ending with `el1test: <passed>/<total> passed`, followed by PSCI `SYSTEM_OFF` (and a `WFI` fallback loop).

| # | Name | What it tests |
|---|---|---|
| 1 | `uart` | PL011 banner output with MMU off (`SCTLR_EL1.M == 0`). |
| 2 | `vectors` | 2 KB-aligned `VBAR_EL1` table (all 16 entries saving `x0..x30`, `SP_EL0`, `ELR`, `SPSR`, `ESR`, `FAR` into a modifiable frame) + EL1 `SVC #0x42` (`EC=0x15`, `ISS=0x42`, `ELR` = next insn, frame write-back of `x0`). |
| 3 | `mmu` | 16 KB granule stage-1 tables (`TG0=16K`, `TG1=16K`, `T0SZ=T1SZ=25` / 39-bit VAs, `IPS=40-bit`, `MAIR` attr0=Device nGnRnE, attr1=Normal WB); TTBR0 identity map of 64 MB RAM (L3 pages, EL1 RWX, EL0 none) and `0x1000_0000..0x3000_0000` (L2 32 MB Device XN blocks); TTBR1 high alias of RAM at `0xffff_ff80_0000_0000 + (pa - 0x7000_0000)` (L2 32 MB blocks). Enables `M|C|I`, prints from TTBR0, calls into TTBR1 alias, verifies high PC & PC-relative data load, prints, and returns to TTBR0. |
| 4 | `data_abort` | Reads unmapped VA `0x0000_003f_ffff_c000` (`0x40_0000_0000 - 16 KB` in TTBR0 range); verifies `EC=0x25`, translation fault DFSC (`0x04..0x07`), `FAR=va`, skips via `ELR += 4`. |
| 5 | `permission` | Remaps a dedicated 16 KB page EL1 RO (`AP=0b10`), confirms read succeeds, writes it; verifies `EC=0x25`, permission fault DFSC (`0x0c..0x0f`), `WnR=1`, `FAR=va`, value unchanged. |
| 6 | `el0` | Maps `user_code_page` (EL0 RX, EL1 PXN) and `user_stack_page` (EL0 RW, XN), `ERET` to EL0 (`SPSR_EL1=0`). EL0 sums `1..100` on `SP_EL0`, issues `SVC #1` (checked at `+0x400`: `EC=0x15`, `x0=5050`), then reads a kernel-only page -> EL0 data abort (`EC=0x24`, permission fault) and longjmp return to EL1. |
| 7 | `atomics` | 1000-iteration `LDXR`/`STXR` increment loop plus LSE `LDADD`, `LDADDAL`, `CAS` (hit & miss), and `CASAL` on RAM. |
| 8 | `memcpy` | 64 KB post-indexed `LDP`/`STP` copy between unaligned buffers straddling 16 KB page boundaries, plus guard checks, post-indexed byte walk checksum, large immediate offset loads (`+0x3ff8`, `+0x4000`, `+0x7ff8`), and an SP-relative stack frame test. |
| 9 | `tlbi` | Maps scratch VA `0x8000_0000` to page A, reads `a`, remaps to page B, runs `DSB ISHST; TLBI VAE1IS; DSB ISH; ISB`, verifies `b`; repeats remap cycles with `TLBI VMALLE1`. |
| 10 | `sysregs` | Round-trips `TPIDR_EL1`, `TPIDR_EL0`, `CONTEXTIDR_EL1`, `SP_EL0`; checks `MPIDR_EL1` bit 31 set, `CurrentEL == 1 << 2`, `CNTFRQ_EL0 != 0`, and `CNTVCT_EL0` monotonic increase. |
| 11 | `timer_irq` | Initializes GICv3 (Dist, Redist wake, PPI 27 Group 1 / prio `0x80` / enable, `ICC_SRE/PMR/IGRPEN1`), programs virtual timer (`CNTFRQ/100`), unmasks IRQ, `WFI` for 5 ticks (2 s timeout via `CNTVCT`), prints measured average tick interval. |
| 12 | `el0_timer` | Runs an EL0 busy loop with IRQ unmasked (`SPSR_EL1=0`), verifies 3 timer IRQs taken from EL0 at `+0x480` returning to EL0, then handler disarms timer and ends the EL0 loop via saved frame `x4`. |

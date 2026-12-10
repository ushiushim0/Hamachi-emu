# hbench: freestanding CPU benchmark for Hayate

One static AArch64 Linux ELF (ET_EXEC, no libc, no PT_INTERP, no dynamic section). It uses only
three syscalls: `write` (64), `exit_group` (94) and `clock_gettime` (113, CLOCK_MONOTONIC).
All buffers are static `.bss` (about 59 MB, under the 64 MB limit). Source: [main.c](main.c).

## Build

```powershell
pwsh bench-guest\build.ps1      # -> bench-guest\out\hbench, then prints llvm-readelf -h -l
```

Deviation from the brief: lld rejects `-Ttext-segment`, so the build uses `-Wl,--image-base=0x400000`.
The ELF header is therefore mapped at 0x400000 and `.text` follows it at 0x4042f0. The build also
passes `-Wno-unused-command-line-argument`, because clang reports `-no-pie` as unused here.

## Run

```
adb push out/hbench /data/local/tmp/ && adb shell /data/local/tmp/hbench
adb shell /data/local/tmp/hbench fib        # a single benchmark by name
```

Output is one line per benchmark: `name<TAB>nanoseconds<TAB>checksum(hex)`. The time covers the work
only; data setup happens before the timer starts. The checksums are deterministic, so they must match
between native and translated runs. Exit code is 0, or 2 for an unknown name.

## Benchmarks

Sizes are `#define`s at the top of `main.c`. They are estimates for a ~3 GHz core and have not been
timed on a device, so tune them after a native run.

| name | stresses | size constants |
|---|---|---|
| `intloop` | ALU chain: 64-bit MUL/ADD/EOR/shifts, one biased data-dependent branch (~1/8 taken) | `INTLOOP_ITERS`=100M |
| `fib` | BL/RET, STP/LDP of callee-saved registers, stack loads/stores, return-address prediction | `FIB_N`=38 (~126M calls) |
| `sieve` | LDRB/STRB with strides, cache misses on a 16 MB byte array, memset | `SIEVE_N`=16 MiB, `SIEVE_REPS`=3 |
| `qsort` | 32-bit LDR/STR, compare-and-branch with mispredicts, recursion, insertion sort for n≤16 | `QSORT_N`=1M, `QSORT_ROUNDS`=4 |
| `memcpy` | 8x unrolled LDR/STR x (64-bit), then 128-bit NEON LDR/STR q; 4 MB buffers, bandwidth bound | `MEMCPY_BYTES`=4 MiB, `MEMCPY_ROUNDS`=300 per variant (each round copies a→b and b→a) |
| `ptrchase` | dependent loads, cache and TLB misses, 16-byte nodes in a random single cycle | `PTR_BYTES`=16 MiB, `PTR_STEPS`=8M |
| `interp` | `switch` over a jump table: LDR + indirect BR, bitfield extracts, a taken backward branch | `INTERP_INNER`=1000, `INTERP_RUNS`=14000 (~98M dispatches) |
| `matmul` | double-precision FP (FMLA / FMUL / FADD) and NEON vector loads/stores, 128x128 | `MATMUL_N`=128, `MATMUL_REPS`=100 |
| `crc32` | byte load, table load, EOR/shift dependency chain (software CRC, no CRC32 instructions) | `CRC_BYTES`=4 MiB, `CRC_PASSES`=40 |
| `strops` | byte loads in short loops and early-exit branches: strlen, strcmp, equality on 16-byte-stride strings | `STR_COUNT`=65536, `STR_PASSES`=300 |

## Notes

- `memcpy`, `memmove`, `memset` and `memcmp` are defined in `main.c`. The compiler may still emit calls to them; the built binary has none.
- The build is checked for `bl memcpy` self-recursion (none). Only `fib`, `qs` and `main` contain `bl`.
- The FP checksum (`matmul`) depends on FMA contraction. Both builds use the same binary, so native
  and translated results must still be bit-identical.

# Measurements

All on the Galaxy Z Fold7 (Snapdragon 8 Elite, Oryon), Android, host page 4 KB.

## Host primitives (`hayate-bench`, 2026-12-04)

| | |
|---|---|
| host VA width | 39 bits (fixed mappings succeed up to bit 39): 512 GB for windows |
| map / unmap one 16 KB guest page into a window | 4.9 µs / 4.1 µs |
| SIGSEGV + map + return (fastmem miss) | 10.5 µs |
| mprotect 2 MB / one 16 KB page | 13.1 µs / 2.9 µs |
| random 8-byte load over 4 MB: soft TLB (Henge style) / window (fastmem) | 2.27 ns / 1.58 ns |

The fault cost is why TLB maintenance must not unmap more than it has to: a guest TLBI that unmaps a
hot page costs ~10 µs on the next touch.

## User-mode translator vs native (`hayate-run` on `bench-guest/hbench`)

Pinned to one core (`taskset 80`), minimum of 3 runs, every checksum equal to the native run.
Measure this way: unpinned runs land on cores of different speed and the ratios swing by 2x.

Translator v0.2 (traces of up to 64 instructions, fastmem with a segment table, direct chaining
with patched conditional branches, unchecked forward entries, indirect branches through a table
inside `Cpu`):

| bench | native ms | hayate ms | ratio |
|---|---|---|---|
| intloop | 359.7 | 360.0 | 1.00 |
| fib | 173.5 | 227.9 | 1.31 |
| sieve | 104.2 | 187.4 | 1.80 |
| qsort | 334.5 | 529.0 | 1.58 |
| memcpy | 170.9 | 306.0 | 1.79 |
| ptrchase | 353.0 | 382.2 | 1.08 |
| interp | 256.3 | 572.8 | 2.24 |
| matmul | 50.8 | 103.3 | 2.03 |
| crc32 | 603.7 | 1205.0 | 2.00 |
| strops | 529.6 | 655.8 | 1.24 |
| **geomean** | | | **1.55** |

Static expansion: 2.5 host words per guest instruction including entries and stubs (Henge: 16.8
host instructions executed per guest instruction).

What is left, by cause:

- every guest load/store costs 3 extra instructions, one of them a dependent load (the segment
  table) on the address path: sieve, memcpy, matmul, crc32 (crc32's table lookup is on its serial
  dependency chain, so the extra latency shows fully);
- indirect branches (interp's switch, every RET): table lookup at the branch, VA check at the target.

## Measuring: cycles, not milliseconds

Wall-clock ratios are not good enough to judge a translator change. Even pinned (`taskset 80`) and
taking the minimum of 5 interleaved runs, two builds that emit identical code for crc32 differed by
4-15%: the core's clock wanders (it averaged ~1.9 GHz under `simpleperf`, well below its peak) and
whichever configuration runs later in a round gets a warmer, slower core.

`tools/cyc.py` runs each benchmark alone (`hbench <name>`) under `simpleperf stat -e
cpu-cycles:u,instructions:u` (user-mode counters work without root), natively and in two hayate-run
configurations, alternating the order each round, and reports medians. Cycles do not depend on the
clock; instruction counts are exact (identical code gives identical counts to the last digit), and
their ratio to native is the translator's dynamic expansion. Memory-bound benchmarks (sieve's 16 MB
array, memcpy) still vary by a few percent in cycles between runs of the same code.

To find which guest code a difference comes from: `HAYATE_TRACEMAP=<file>` makes hayate-run write
each trace's guest PC and host range at exit; `simpleperf record -e instructions:u` on hayate-run,
`simpleperf report --sort vaddr_in_file -n`, and `tools/prof.py <report> <tracemap>` attribute the
samples to traces. `HAYATE_DUMP_STEP=4 HAYATE_NOCACHE=1 cargo test --test dump` dumps the
translation of every instruction address for side-by-side reading.

`tools/ab.py` is the wall-clock version (with `HAYATE_NOCACHE`), kept for sanity checks.

## v0.3: cached bases (docs/CPU.md, "Cached bases")

`tools/cyc.py 3 HAYATE_NOCACHE=1 ""`, 2026-12-04, every checksum equal to native (and
`bench-guest/xseg`, which crosses segment boundaries through the slack, equal to native too):

| bench | native Mcycles | off: cycles vs native | on: cycles vs native | on/off | instructions vs native, off → on |
|---|---|---|---|---|---|
| intloop | 706 | 1.03 | 1.03 | 1.00 | 1.23 → 1.23 |
| fib | 368 | 1.27 | 1.16 | **0.92** | 2.70 → 2.15 |
| sieve | 216 | 1.78 | 1.77 | 1.00 | 2.34 → 2.34 |
| qsort | 756 | 1.41 | 1.41 | 1.00 | 1.86 → 1.79 |
| memcpy | 373 | 1.63 | 1.63 | 1.00 | 2.86 → 2.57 |
| ptrchase | 743 | 1.12 | 1.12 | 1.00 | 2.52 → 2.52 |
| interp | 577 | 1.93 | 1.93 | 1.00 | 2.22 → 2.22 |
| matmul | 118 | 1.92 | 1.80 | **0.94** | 2.25 → 1.96 |
| crc32 | 1380 | 1.74 | 1.74 | 1.00 | 2.01 → 2.01 |
| strops | 1048 | 1.26 | 1.26 | 1.00 | 2.03 → 2.03 |
| **geomean** | | **1.474** | **1.451** | | |

Stack frames (fib: prologue/epilogue pairs off SP) and struct-like accesses (matmul's `ldp`/`stp` on
one base) gain; memcpy executes 10% fewer instructions but is bandwidth-bound. Two heuristics
mattered: a zero-offset access only fills a slot if a later immediate-form access through the same
base comes before the base is written or a branch (a register-offset use cannot use the slot: sieve
lost 4% to that), and post-indexed zero-offset accesses with no reuse keep the plain sequence
(strlen-style loops). Aligning main entries to 64 bytes (`HAYATE_ALIGN=1`) made no measurable
difference and is off.

What is left, by the dynamic instruction counts:

- **the back-edge exit check**: every loop iteration through a trace's main entry runs `ldr w16,
  [x28, #exit_request]; cbnz` (intloop: 1.23x instructions, nothing else differs). It also clobbers
  x16, so no cache slot survives a back edge: a loop re-fills its bases every iteration.
- **guest x16/x17 in `Cpu`**: clang uses them as ordinary temporaries in leaf functions (interp,
  sieve, matmul); every use is a load and a store through x28.
- **register-offset accesses** (crc32, interp, sieve: `ldrb w13, [x10, x12]`) still pay add + ubfx +
  table load; a slot would need a bounds check on the index, i.e. a third scratch register.
- **indirect branches** (interp's switch, every RET).

Next: an exit check that needs no register (a load from a page of `Cpu` that the requester
`mprotect`s, so translated code polls with one `ldr wzr`), which lets slots of bases that a loop
never writes stay filled across its back edge; then trace-wide remapping of guest x16/x17 into host
registers the trace does not use.

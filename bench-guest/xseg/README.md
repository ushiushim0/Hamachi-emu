# xseg: accesses across fastmem segment boundaries

A correctness test, not a benchmark. A 300 MB `.bss` spans the 128 MiB segment boundaries at
0x8000000 and 0x10000000; each test reads or writes through one base register across a boundary
(large positive offsets below it, negative offsets above it, a pointer walking across with several
accesses per step, writes on one side read back from the other, a post-indexed `ldp` walk, and an
`ldp` straddling the boundary itself). Hayate's cached bases reach the next segment through the
window's slack (docs/CPU.md, "Cached bases"); the output must equal the native run's.

Build (same flags as hbench):

    clang --target=aarch64-linux-android30 -std=c11 -O2 -static -nostdlib -ffreestanding \
      -fno-stack-protector -fno-builtin -fno-pie -Wl,--image-base=0x400000 -Wl,--build-id=none \
      xseg.c -o xseg

Run on the phone: `./xseg > n.txt; ./hayate-run ./xseg > h.txt; diff n.txt h.txt`, and again with
`HAYATE_NOCACHE=1`.

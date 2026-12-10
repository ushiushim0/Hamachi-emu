# Hayate — macOS on Android, rebuilt for speed

Hayate runs arm64 macOS (Apple's `vmapple` virtual machine, booted by Apple's AVPBooter) on an
Android phone (first target: Galaxy Z Fold7, Snapdragon 8 Elite / Oryon, Adreno 830), with no
hypervisor: Android gives an app no `/dev/kvm` and no AVF to third parties, so the guest's CPUs are
translated (arm64 to arm64). It replaces the Henge-based Android port. The GPU is
reims-vgpu (MAXZVER/reims-vgpu), linked in as a Rust crate.

## Why a new core

Measured on the Henge port (macOS 27.2 guest, Fold7, notes/phase2-gpu.md):

| Where | Measurement |
|---|---|
| Host time | 82% in translated code, 15% in the engine (helpers, MMU walks, TLBI) |
| Code size | 16.8 host instructions per guest instruction; blocks of 4.8 guest instructions |
| Memory accesses | 29% of guest instructions; each about 9.9 host instructions (inline soft-TLB) |
| Exceptions | about 30,000/s (system calls, faults), interrupts 3,000–5,000/s |
| TLB maintenance | 3,000–5,000 TLBI/s; whole-TLB flushes about 10/s |
| Translation | 55,000–72,000 blocks/s, 4–5% of time |

Henge's micro-benchmarks run at 1.25–2.1× native, so plain arithmetic is already close to the
hardware. What a real macOS workload pays for is the frame around it: the soft MMU on every load
and store, tiny blocks with an entry, an exit check and a chained exit each, and guest exceptions
and TLB maintenance that leave translated code for the engine.

## The three changes

### 1. Guest memory through the host MMU ("fastmem")

A guest load or store becomes one or two host instructions against a host window instead of an
inline soft-TLB probe:

- Host address space is reserved as **windows**: one for the kernel half (TTBR1) and several for
  user address spaces (TTBR0), keyed by ASID, so a context switch only changes a base register.
- A guest VA is split into a **segment** (high bits) and an offset. Each window's segment table
  maps the segments a process uses (macOS user memory lies in a few: binaries and heaps near 4 GB,
  the shared cache, the stack, the nano zone at 0x6000_0000_0000) to host regions; a segment the
  table lacks points at a guard region. Generated code: segment lookup + offset extract + access.
  Where the host has 47–48 bits of VA, segments are large and the lookup can often be elided.
- Host pages start inaccessible. The first touch faults (SIGSEGV, on the thread's alternate
  stack); the handler walks the guest page tables and maps the guest RAM page (the RAM is one
  memfd) at that spot with the guest's permissions. Guest TLBI unmaps the range it names.
- Pages holding translated code are mapped read-only, so a write faults and invalidates.
- Device memory never maps: the first fault at a site **backpatches** that access into a call to
  the slow path (as Dolphin does), so MMIO sites stop faulting.
- EL1 code accessing user memory with EL0 permission checks (LDTR/STTR, PAN) uses the slow path.

Open questions this design must measure first, on the phone (crates/hayate-bench):
the host VA width (Android GKI is often 39 bits), the cost of a SIGSEGV round trip, of mapping
and unmapping a 16 KB guest page from the memfd, and the throughput of window access against the
soft-TLB sequence.

### 2. Bigger translation units

- **Traces**: translation follows direct branches and the hot side of conditional branches up to
  a budget, so a unit spans tens of guest instructions; side exits chain directly.
- Guest x0–x30 stay in host registers across a trace; flags stay in NZCV.
- Exit-request checks only on backward branches and indirect jumps.

### 3. Exceptions and TLB maintenance inside translated code

- SVC/HVC from EL0 and returns (ERET) switch EL, swap SP and jump to the vector inside the code
  cache, without returning to the dispatcher.
- TLBI by VA/ASID unmaps only the window range it names; whole-TLB flushes drop a window.
- Timer and interrupt delivery: the device threads raise a per-vCPU flag the backward-branch
  checks read.

## Layout

| Crate | Role |
|---|---|
| `hayate-cpu` | Decoder, AArch64 emitter, translator, dispatcher, system registers, exceptions |
| `hayate-mem` | Guest RAM (memfd), windows, segment tables, fault handling, page-table walks |
| `hayate-board` | vmapple devices: GIC, timers, UART, RTC, AES, virtio (block, net, input, sound, balloon), PCIe |
| `hayate-gpu` | reims-vgpu's device, linked directly (no dlopen), presenting to the Android surface |
| `hayate-android` | The JNI library the app loads; the app itself is Henge's Android app, kept |
| `hayate-bench` | Feasibility and regression benchmarks that run on the phone |

Everything is Rust, so reims-vgpu links into the same library. Devices are ported from Henge's C
by behaviour, as the GPU was taken from reims; the AVPBooter boot path, the restore flow and the
Android app stay as they are.

## Order of work

1. hayate-bench: measure the fastmem questions on the phone. Decide window/segment sizes.
2. hayate-cpu decoder and emitter (from Henge's classify/operands tables), with tests.
3. A user-mode runner: translate and run arm64 Linux test programs on the phone, fastmem on,
   to measure the translator against native before any device exists.
4. System mode: EL1, exceptions, page-table walks, system registers; boot AVPBooter.
5. Devices, then reims-vgpu, then the app.

Each step is measured on the phone against Henge before the next.

# System mode (EL1/EL0, the vmapple machine)

Where `hayate-run` emulates Linux syscalls for one EL0 program, system mode runs a whole guest: the
boot ROM, iBoot and the macOS kernel at EL1, their processes at EL0, on the vmapple board
(`hayate-board`, addresses in `hayate_board::vmapple`). Milestones:

1. **System-mode core** (this document's first part): EL1 and EL0 code under the guest's MMU,
   exceptions and ERET, system registers through `hayate_cpu::sys`, MMIO through the board's bus,
   the GIC and generic timer, PSCI. Proven by `bench-guest/el1test`, a bare-metal kernel that checks
   each piece and prints over the PL011.
2. AVPBooter (the vmapple boot ROM) runs: cfg, bdif, aes, the avp-* stubs; then iBoot from disk.
3. The macOS kernel boots to a console; then PCIe/virtio, graphics (reims-vgpu), the Android app.

## Address spaces and translations

**Fastmem spaces.** A space is one segment table (host x27). Which pages a guest access may touch
depends on the translation regime *and* on the EL (and PAN): EL0 must fault on a kernel-only page
that EL1 may read. So a space is keyed by **(view, TTBR0 base and ASID, TTBR1 base)**, `view` one of
EL0, EL1, EL1 with PAN. The dispatcher selects the space whenever any part of the key changes (every
exception entry and ERET passes through it), loads `Cpu.seg_table`, and all spaces share the window
pool (`Windows`, LRU eviction across spaces). With the MMU off (`SCTLR_EL1.M == 0`) the "walk" is the
identity, RAM only, all permissions.

**Translations** are keyed by (guest VA, EL, context), where context is 0 for VAs in the TTBR1 half
and the TTBR0 base+ASID for the lower half (and the MMU state). A trace never crosses a 4 KB page,
fetches through the walk (EL's execute permission), and records the pages it came from. Direct
chaining stays within one key (branches do not change EL or TTBRs); the indirect-branch table is
per context and is reset when the context changes.

**Invalidation.** Guest code changes are announced by the architecture's maintenance: `IC IALLU`,
`IC IVAU` and TLBIs. First version: any IC, or a TLBI whose range covers a page translations came
from, flushes the code cache; every TLBI also unmaps the affected pages from all spaces (TLBI by
VA: that page in every space of the ASID or global; by ASID/all: whole spaces). Finer-grained code
invalidation comes later, measured.

## Exits and what the dispatcher does

| Exit | Dispatcher |
|---|---|
| `Lookup` | find or translate (key above); a fetch fault is an instruction abort to the guest |
| `Exception` (SVC, HVC, SMC, BRK, UDF and unallocated) | `sys::Exception::decode_insn` then `sys::take`; HVC #0 at EL1 is PSCI (the board) |
| `System` (MRS/MSR/SYS/ERET/WFI the translator does not do inline) | `sys::mrs/msr/msr_imm/sys_op/eret/wfi`, apply the `Effect` (switch space, flush, wait), `pc += 4` |
| `System` from a fault site (device memory) | `memop::emulate` the access against the bus, `pc += 4` |
| `Abort` | `sys::take` a data abort (EC by EL) with FAR/ISS from the fault handler |
| `Requested` | interrupts: `sys::interrupt_pending` with the GIC's lines, `sys::take` IRQ/FIQ; timer update |

WFI parks the vCPU thread until the GIC's kick (an interrupt became pending) or the timer's next
deadline. Device threads and the timer set `Cpu.exit_request` and kick.

## What translated code does differently at EL1

- MRS/MSR of registers other than NZCV/FPCR/FPSR/TPIDR*_EL0 leave to the dispatcher (later: the hot
  ones, TPIDR_EL1 and SP_EL0, in `Cpu`); the timer's counter is read natively only if the board's
  timer counts in host counter ticks.
- WFI exits; ERET exits; MSR DAIF* exits (an interrupt may become deliverable).
- LDTR/STTR (unprivileged) use the EL0 space's table (a second table pointer in `Cpu`): later; the
  first version sends them to the dispatcher.

## Status (2026-12-04)

`crates/hayate-vm` runs `bench-guest/el1test` on the Fold 7: **12/12 pass** (UART, vectors and SVC,
MMU on with a TTBR1 alias, data and permission aborts, EL0 with SVC and aborts, exclusives and LSE,
cross-page copies, TLBI, system registers, the virtual timer's IRQ through the GICv3, EL0
preemption), then PSCI SYSTEM_OFF. What it does, as this document plans:

- spaces keyed by (view, MMU on, TTBR0, TTBR1, TCR); translation contexts by (EL, MMU, TTBRs, TCR);
  `Translator::set_context` and an indirect-branch table reset when it changes;
- traces stop at 4 KB guest pages (`Config.system`);
- device memory: the fault site's `Exit::System` (insn 0) → `memop::emulate` → `hayate_board::Bus`;
- every TLBI unmaps all spaces and flushes the code cache; every IC flushes the code cache;
- interrupts: the GIC's kick and a timer thread set `Cpu.exit_request` (and unpark a WFI); the
  dispatcher takes IRQ/FIQ at each entry.

Fixed on the way: a fault-site exit (`fault::leave`) handed the exit routine the host SP (the
routine saves SP into `Cpu.sp`) and the borrowed host registers' borrowed values; user mode never
resumed after such an exit, system mode does.

WFI in system mode leaves to the dispatcher (it had been copied as a host WFI, which sleeps the
host core until any host interrupt). Cost seen in the run (0.106 s): 28.9k system exits, almost all
`CNTVCT_EL0` reads (test 12's EL0 loop checks the counter), because the board's timer counts at 24 MHz from `Instant` and the host counter does not
match it. Next: let the board's timer count in host counter ticks (scaled) so the translator can read
the counter inline; MMIO sites stay SIGSEGV + emulate (1k accesses here) until a device-access fast
path is worth it.

## Status: macOS (2026-12-04, later)

`hayate-vm --rom AVPBooter.vmapple2.bin --disk disk.img --aux auxiliary.bin` boots the installed
macOS 15.6.1 on the Fold 7 (disks read-only, writes in memory): AVPBooter → iBoot → XNU 24.6.0 →
kexts → APFS root → launchd and its boot tasks. The board now has PCIe (virtio-blk aux + root,
virtio keyboard and mouse) and the paravirtual GPU through reims-vgpu (`src/gpu.rs`, a port of
Henge's pvg_reims.c: libreims_vgpu.so loaded at run time, Vulkan backend). The app is
`android/` + `crates/hayate-android` (libhayate.so).

What the profile (HAYATE_STATS=<s>: counters and the hottest exiting system instructions) found,
and what changed, in the order it mattered:

| problem | fix | effect (first ~60 s of boot) |
|---|---|---|
| every TLBI flushed all code | TLBI by VA/range/ASID/all unmaps only what it names; code dropped only where `has_code_in` | flushes 9.9k → 10 |
| every IC IVAU flushed all code | only when the page has translations | flushes 132k → 17, traces 2.7M → 0.27M |
| MRS TPIDR_EL1 exited (80% of exits) | `Cpu.tpidr_el1`, MRS/MSR at EL1 are a load/store | 5.9M exits gone |
| 16 fastmem windows for ~40 spaces | 384 windows, holders in a hash map | faults 4.6M → 1.0M, evictions 0 |
| user-code invalidation dropped the kernel's translations | contexts split per VA half (cross-half branches never chain); user changes drop low-half contexts only | traces 3.3M → 0.7M |
| indirect-branch table reset at every user-context switch | only the low-half entries are reset when only TTBR0 changed | |
| launchd killed (CASP on x16/x17 left to the dispatcher stopped the VM at 95 s) | memory instructions the translator leaves are emulated (`memop`) | boot passes "Early boot complete" at ~63 s |

Tried and reverted: contexts without the EL (so a syscall would keep the indirect-branch table):
launchd then fails code signing ("initproc failed to start", namespace 2) — some code runs in a
half at both ELs. The table is still reset at every exception entry and return.

Still exiting, by count: MRS DAIF, CNTVCT_EL0, IC IVAU, MSR DAIF / DAIFSet / DAIFClr, SPSel.

9-minute run after LDRAA/LDRAB were made to strip (they had been copied as host AUTDZA → SIGILL at
242 s): no panic; launchd's services start (AirPlayXPCHelper, AppleCredentialManager clients); the
GPU gets its first scanout (1920x1080) at a few minutes, still black (`scanout_copy` answers EMPTY).
At 160 spaces the 768 windows run out (evictions 264k by 480 s, faults 10M): next is sharing the
kernel half's windows between spaces (one holder per (view, TTBR1, TCR) for high-half segments,
eviction resetting every table that points at the window).

App: `android/build-apk.ps1` → build/android-apk/Hayate.apk (dev.hayate.android, libhayate.so +
libreims_vgpu.so). It boots files/machines/Mac (copied from Henge's with `sparse-write`); the
engine runs in the :vm process alongside ART (its SIGSEGV handler chains through libsigchain).

## GPU (reims-vgpu): why the screen was black (2026-12-05)

Three layers, found in order (second opinion: gemini-4-neon-medium, briefs/*.out.md):

1. **No `llvm-dis` / `spirv-val` on Android.** metal2vulkan runs both as programs; every shader
   translation failed, so every draw. For now `tools/device/m2v-bridge.py` runs the NDK's host
   tools on the PC and `tools/device/m2v-tool.sh` (in the APK as `libm2vtool.so`, the only place
   an app may exec from) forwards to it over `adb reverse tcp:47011 tcp:47011`. Translations land
   in `REIMS_VGPU_LAB_M2V_DISK` (files/m2v-cache), so each shader crosses once. Permanent fix:
   build both tools for aarch64-linux-android.
2. **MappingInternal layout.** reims reads the IOSurface mapper object with macOS 26's layout
   (+0x48/+0x50/+0x70). macOS 15.6.1 keeps them 16 bytes later (+0x58/+0x60/+0x80). `gpu.rs`
   `mapper15` answers reims's reads from 15's places when the object has 15's shape. With it the
   mapper resolves and scanout returns OK.
3. **APVObjectType 9** (`rt_resolve rt_wrong_type object_type=9`): macOS 15's render targets use
   a tag reims (built for AppleParavirtGPUMetal 64.4.7, macOS 26) has no decoder for. Draws still
   fail, so the frame is still black. Either the guest moves to macOS 26 or reims gets a macOS 15
   decoder. (26B123 is macOS 27.2, not 26; Tahoe 26.6.2 is 25G83.) The phone's machine is now
   Tahoe 25G83, installed with hengevm as the shell user (run-as has no network for the TSS call).

## macOS 26 (Tahoe): iBootStage1 firebloom panic (2026-12-05)

Tahoe's iBootStage1 panicked under Hayate (`__firebloom_panic`, right after `89994699affdef:139`)
and booted under hengevm. Found by diffing the two emulators' execution:

- `HAYATE_SEED=1` (cfg `rnd`, like `hengevm --seed 1`) makes iBoot's heap randomisation repeat;
  `HAYATE_MAX_INSNS=1` + `HAYATE_BLOCKTRACE=lo-hi` print every executed instruction (no chaining,
  no indirect-branch table), to compare with `hengevm --trace 1 --no-chain`;
  `HAYATE_BREAK=pc:hits[,...]` prints the registers at a trace entry, to compare with
  `hengevm --break PC --break-hits N`. (Hit counts agree between runs as long as both use the seed.)
- The first register difference: an EL0 task read the size field of an IPC message as 1 where the
  sender had written 8, through another VA of the same memory: a stale fastmem page.
- Cause: `tlbi aside1` dropped the spaces whose TTBR0 carries the ASID. iBoot's microkernel sets
  TCR_EL1.A1, so the ASID lives in TTBR1 and no space matched. Fixed in `Vm::tlbi` (the ASID comes
  from TTBR1 when the space's TCR has A1; user-half translations all go then).
  `HAYATE_TLBI_ALL=1|va|asid` (every / by-VA / by-ASID TLBI treated as TLBI ALL) is the quick test
  for this class of bug.

With the fix Tahoe boots: iBoot stages 1 and 2, XNU, launchd's boot tasks within ~90 s.

GPU on Tahoe (first 15-minute run, hy.sh): reims scans out 1920x1080 but the frame is still black.
reims-vgpu-fail.log still shows `rt_resolve rt_wrong_type object_type=9`, plus
`mapper_capture_request_type_mismatch rtype=2679550048` (a garbage-looking value: check whether
reims's guest-memory reads, `read_kva` and the `mapper15` adapter, see what the guest wrote).

GPU on Tahoe, continued (2026-12-05):

- **Mapper handoff registers.** `HAYATE_REIMS_XDUMP=1` dumps x0..x30 at the iosfc producer write.
  Tahoe 26.6's driver leaves the mapper in x19, the request type in **x20** and MappingInternal*
  in **x21**; reims reads x19/x21/x22 (the garbage `rtype` was a pointer's low half). `gpu.rs`
  `handoff_reg` answers x21/x22 from x20/x21 when x20 is 1/2 and x21's +0x40 is 0x200. With it the
  mapper captures and scanout cycles mappings 1/2/3 (rc 0), still all zero.
- **Object tag 9 = a private serializer texture.** A reims copy
  (`dev/reference/reims-vgpu-hayate`, built like Henge's; tag 9 read as 8, `REIMS_VGPU_DUMP_VIEW`)
  shows the render target is opcode 1 (`newTextureWithDescriptor:`), 1920x1080 RGBA16Float
  (0x73): a GPU-only texture with no guest memory. reims's render-target resolver only knows
  guest-backed targets (mapper ref texture, x86 backing, linear GVA), so every WindowServer pass
  is refused. Its arm (sysbus) rail was never driven by its authors ("the sysbus pathway ... this
  checkout cannot drive"), and this is a missing model, not a missing decoder.
- Henge's own `pvg_lite` + `pvg-vk` (henge-android/pvg-vk; tags 8 and 9 decoded alike by opcode)
  drew the macOS 27.2 desktop, Dock and wallpaper on this phone before Henge switched to reims on
  2026-12-01; the black screen dates from that switch.

## GPU: pvg-vk on Android (2026-12-05)

On Android the GPU is Henge's own paravirtual device: `crates/hayate-vm/src/pvg.rs` (a Rust port
of henge-03's `pvg_lite.c`: the gfx and iosfc windows, the root and channel rings, the display
page, the task-memory reader and the IOSurface mapper) feeding `crates/hayate-pvg` (Henge's
`pvg-vk`, renamed: it decodes the guest's Metal command stream and replays it on Vulkan through
metal2vulkan, which parses AIR itself, so no `llvm-dis` and no PC bridge). `HAYATE_GPU=reims` still
selects reims-vgpu; elsewhere reims stays the default. Switches: `HV_PVG_LITE_LOG=1` (device
protocol), `HV_PVG_SHOT=prefix` + `HV_PVG_SHOT_SECS` (PNG of the screen, written on presents),
`HV_PVG_VK_CACHE` (pipeline cache).

On Tahoe the device protocol works end to end: WindowServer registers its task, creates its
1920x1080 RGBA16Float surfaces, runs its command buffers (op 0x43) and swaps (display page), all
completed. The frames up to loginwindow are black, which is what WindowServer draws then: the rest
was the VM being too slow to reach the login/setup screen within a 17-minute run.

## Speed: what a profile of the Tahoe boot found (2026-12-05)

`simpleperf record -p $(pidof hayate-vm) -g` works under `run-as dev.hayate.android` (the app is
debuggable). In the first profile the guest's own code (JIT, "unknown") was ~12% of the time; the
rest was management:

| problem (share of time) | fix |
|---|---|
| `drop_all` (20%): every TLBI range over 64 pages dropped every space, each reset over its whole 64k-entry table | range TLBIs unmap one span per window (`Windows::invalidate_range`, one `mmap` per window met); `drop_space` touches only the windows and entries the space used |
| kernel half refaulted in every process (spaces hit the 160 cap at ~2 min; 25k window evictions/min) | **shared kernel half**: a space's TTBR1-half segments are held by an owner per (view, TTBR1, TCR), shared by every space of that regime (window.rs, `Space::hi_owner`); non-global kernel pages are refused there when TCR.A1 is clear (counted: "nG refused", 0 so far). `MAX_SPACES` 160 → 320. `HAYATE_NOSHARE=1` turns sharing off |
| every user-half code change dropped every process's translations (~6/s) | `flush_code_at` narrows it: a TLBI that names an ASID drops that ASID's contexts; IC IVAU drops the contexts that map the VA to the same physical page. `HAYATE_WIDE_FLUSH=1`: as before |
| SipHash (9%) | `hayate_mem::fxhash` for the VM's own tables (windows, spaces, contexts, translations) |
| malloc (~15%): two `Vec<u8>` per copied instruction in `Translator::copy` | stack arrays |
| `std::env::var` on every TLBI | read once |
| the indirect-branch table reset at every exception entry and return (lookups ~1M/s, `hayate_enter`/`hayate_exit` 23%) | one half of the table per EL (EL1 traces index the upper half with one `orr`); `Vcpu::select_lut` resets a half only when that EL's contexts change: lookups at 4 min 167M → 54M |
| per-trace `Vec`s in the translator; `drop_contexts` a pass over every translation | buffers reused between translations (`Em::reset`); translations keyed by context first, so a context drops in one removal; IC IVAU walks only contexts that still have translations |

Mapped pages are now counted (one bit per window page): every mapped 16 KB page is a host VMA, and
past ~65k the kernel refuses `mmap` (the first build without the frequent `drop_all`s died of it at
~3 min). Past 40k mapped pages the least recently assigned windows (private first) are emptied down
to 28k ("evictions (for room N)" in the stats).

Effect: the boot reaches the same point (uart pid ~160) in about half the time; faults per minute
~1M → ~0.5M. Still large: translation (~40M guest instructions translated per minute, mostly the
same shared-cache code again in every new process: translations are keyed by context) and the
JIT↔dispatcher transitions (`hayate_enter`/`hayate_exit` ~13%).

### Second round (2026-12-05 evening)

Measured with `HAYATE_STATS=30` (one line per 30 s in `hy-err.log`) and
`HAYATE_TRANSLATION_STATS=1` (counts guest instructions translated again for the same VA and
context). ~98% of all translation was code translated before *in the same context*: dropped by a
TLBI ALL/ASID (iBoot and xnu use TCR.A1, so every address-space switch looked like a full drop) or by
a full 128 MB code cache.

| problem | fix |
|---|---|
| retranslation after a TLBI drop (958M guest insns translated in 14 min) | **graveyard**: `drop_contexts` moves a context's translations to `grave` instead of freeing them; `translate()` first looks there and revives a trace if `Fetch::ident` (hash of physical page, offset and the words) is unchanged. Chains patched in a context are logged and undone (LIFO) at its first revival. 60 s: 115M → 25M insns translated, 121M revived, full flushes 13 → 2 |
| `ident` walk + memmove (27% of translate) | `GuestFetch` caches the host page of the last fetched VA (reset per translation) |
| `hayate_enter`/`hayate_exit` 21% | FPCR/FPSR are written only when they differ from the host's (an `msr fpcr` costs a pipeline flush): 7% |
| system-register exits (~480M in 14 min) | EL1 fast paths in translated code (`Translator::system`, `msr_imm_el1`): MRS/MSR of SPSR/ELR/ESR/FAR/CONTEXTIDR, MRS of SCTLR/TTBRn/TCR/MAIR/VBAR/MPIDR/DAIF/SPSel/PAN, SP_EL0 while SPSel=1, DAIFSet, SPSel #imm, PAN #imm (switches x27 between the two PAN views' segment tables, `Cpu.seg_pan`; `Env::sync_view` follows in the fault hook and after `dispatch::run`), DAIFClr (exits only if the GIC's IRQ/FIQ line mirror is up). `Cpu.sysregs` points at the VM's `SysRegs` |
| CNTVCT exits | the guest counter runs on the host's: guest = ((cntvct − base) · mul) >> 16 − offset (Fold7: 19.2 MHz → 24 MHz, mul 81920, exact). Inline at EL1, and at EL0 when CNTKCTL.EL0VCTEN is set. `host_now_ns` uses the same clock so timer deadlines round-trip exactly |
| indirect-branch misses leaving translated code | a 32K-entry second-level table (`Cpu.l2`, entries {va, ctx, host}) probed by the miss stub without exiting; filled by the dispatcher after a successful lookup, cleared with the LUT |

Switches: `HAYATE_NO_HWCLOCK=1` (virtual counter as before), `HAYATE_EXIT_DAIFCLR=1`,
`HAYATE_EXIT_PAN=1` (exit for those instead of inlining), `HAYATE_TRANSLATION_STATS=1`.
`crates/hayate-cpu/tests/sysinline.rs` prints the host code of the inline paths
(`HAYATE_OBJDUMP=<llvm-objdump>`).

Then (v12 → v16), with the system exits down ~8x, the profile showed the translator again: dyld's
shared cache translated anew in every process (185M of 215M insns translated in 6 min, 26 full
flushes):

| problem | fix |
|---|---|
| shared-cache code translated per process | **pool** (`Translator::pool`): EL0 traces in `0x1_8000_0000..0x3_0000_0000` are kept by VA and used as they are in any context whose page there has the same identity. `Fetch::ident` is now the hash of the whole 4 KB physical page (PA and all words; a system-mode trace never leaves its page), which also fixes the graveyard's old identity (it hashed `n` contiguous words, not the words a trace that jumps within its page was made from). A pooled trace chains only to traces of its own page and identity (`share_links`); its other direct branches go through the indirect-branch tables (`rt.far`). 4 min: 19M insns translated (was 215M at 6 min), 2 full flushes |
| page hashing (7.6%) | `PAGE_IDS` (hayate-vm): identity by physical page, forgotten on IC IVAU of that page or IC IALLU(IS). Sound because the guest sees CTR_EL0.DIC = 0: it must invalidate the I-cache after writing code |
| FxHash lookups (6% in one map) | `FxHasher::finish` rotates (as rustc-hash 2): the product's low bits were zero for aligned keys (pages, instructions, host code), and hashbrown picks buckets by the low bits |
| second-level hits never filled the first level (the probe ~6%) | a hit stores the entry into `Cpu.lut` (see `select_lut` below for which) |
| MSR DAIF, Xt (2.5M exits / 6 min) | inline at EL1 like DAIFClr: exits only if an IRQ/FIQ line mirror is up |
| a `Vec` per trace for fault sites | one sorted `Vec<Site>` (`fault::SITES`): traces only append |
| `msr fpsr` in `hayate_enter`/`hayate_exit` (~14% of all time while many processes ran): the guest's cumulative FP flags differ from the host's, so both directions wrote FPSR | the exit leaves the guest's FPSR in place (the host never reads it); the entry writes it only if host code raised a flag since |
| `select_lut` (4.7%): every user context switch (~23K/s) scanned half the table against `lut_va` | EL0's half is reset whole (`fill`); EL1's is scanned only if the dispatcher put a low VA there (`low_in_el1`); the second-level probe fills EL1's half only for kernel VAs |
| MRS CurrentEL, MRS/MSR UAO and DIT (~7–14M each in 10 min, xnu's exception paths) | inline at EL1: a constant; bits of `pstate_extra` (`new = old ^ ((old ^ v) & bit)`, no flags) |

After these ~76% of the time is the guest's own translated code.

Still open: a full code cache still flushes everything (B imm26 limits it to 128 MB without
islands); code quality (~4 host words per guest instruction).

## The first boot after the install, and restarts (2026-12-05)

A freshly installed Tahoe's first boot is not yet the desktop: `com.apple.MobileSoftwareUpdate`
finishes the install (snapshot revert, the sealed volume remounted, a userspace reboot) and then
asks for a restart (PSCI SYSTEM_RESET). Every test run used to open the disks read-only (writes in
memory), so each boot did that work again and never got past it.

- `tools/device/hy.sh`: `HY_WRITABLE=1` passes `--writable` (writes go to the machine's files) and
  boots again when hayate-vm exits 3 (SYSTEM_RESET), within the same time limit; earlier boots' logs
  stay as `hy-uart.N.log` / `hy-err.N.log`.
- The app opens its machine writable. `hayate_vm::POWER_HOOK` replaces the process exit: the app
  stops the engine and reports state 3 (restart) / 4 (shut down); on 3 the activity starts itself
  again in a fresh process (a new engine) and exits. Default RAM in the app: 4096 MB.
- The untouched install stays in `/data/local/tmp/inst/Mac` (shell user): copy it over
  `files/machines/Mac` to start from a fresh install again.

The second writable boot died at ~8 min: `mmap failed (12)` in the fault path, then a thread could
not be created: the process was at the kernel's VMA limit (65530) with only 23.7k guest pages mapped,
and the eviction meant to make room itself needs a VMA to split the window's range. Now: lower marks
(`MAPPED_HIGH`/`MAPPED_LOW` 19k/13k); `clear_window` falls back to replacing each mapped run and
alias page alone (whole mappings: no split) when the kernel refuses; `evict` empties a window before
forgetting its holder (a refusal leaves it intact); and a mapping the host still refuses sends that
access to the slow path ("mmap failed ... slow path" in the log) instead of a panic.

The third writable boot reached the Setup Assistant's first frames (~10 min) and died in a TLBI:
`invalidate range: 12`. The windows were at 17.9k pages, but the GPU's own views of guest memory
(hayate-pvg `guest::Mapping`, one VMA per run of consecutive guest pages: a scattered 1920x1080
RGBA16Float surface is ~1000) had grown with 29 live surfaces to tens of thousands of VMAs in two
minutes. Now the GPU counts its VMAs in `hayate_mem::window::EXTERNAL_VMAS` before mapping, the
windows keep their pages under `(56000 - EXTERNAL_VMAS) / 2` (`Windows::high_now`), and the GPU
retries a refused mapping for up to 400 ms while the windows shrink. `invalidate_range` unmaps only
the mapped runs in the range (no syscall for an empty range, no split of the reservation), falls
back to emptying the whole window at the limit, and the TLBI handler drops the space instead of
panicking if even that fails.

That budget alone was not enough: the fourth boot reached the Setup Assistant (the Lake Tahoe
wallpaper and the animated "hello", ~7 min after power-on) with 54 live surfaces, 4K `444f` and
RGBA32Uint ones among them (~2000 VMAs each), and the GPU's views took ~60k VMAs, squeezing the
windows to their 1024-page floor. On Adreno the GPU's buffers are copies of the guest pages anyway
(host-memory import fails), so the view was only the copies' source and destination. Now an object
whose view would take more than 16 VMAs is **gathered** (`guest::Mapping::pages`): its copy is
filled from the guest pages one by one (`objects::copy_in`), written back the same way
(`copy_out`), fingerprinted page by page (`guest_hash`), and the GPU's replies into its argument
buffers go through `Mapping::write`; `base` is an untouched reservation (one VMA, no RAM) that
debugging readers fill with `Mapping::snapshot`. With 22 surfaces the process stays at ~22k VMAs.

Still wrong on that screen: the Liquid Glass panel (the "Get Started" button's backdrop) shows
blocky, too-bright green-white tiles instead of a blurred copy of the wallpaper; the `444f` wallpaper
tiles themselves are right (both planes checked with `HV_PVG_DUMP`).

The fifth boot stalled the GPU after ~42000 execs: a gathered object's GPU replies (`write_guest`)
went into `base`, which no longer aliases the guest pages, so the guest waited forever on values it
never saw. `Mapping::write` writes to the pages themselves (and to the snapshot); the seventh boot
ran past 48000 execs.

For unattended runs `HAYATE_INPUT=PATH` (crates/hayate-vm/src/control.rs) reads keyboard and pointer
commands from a named pipe, one per line (`m dx dy`, `home`, `c`, `k codes`, `t text`, `s ms`, ...);
`tools/device/hy.sh` makes `files/hy-input` and sets it. The input goes only to the guest.

`HV_PVG_PASSDUMP` now dumps compute encoders as well ("compute NNNN": the kernels, the dispatch
sizes, every texture bound, after the encoder ran), every mip level of a mipmapped texture (`-mL`),
and the samplers bound; `HV_PVG_SAMPLER_LOG=1` prints each sampler the guest makes, decoded.
In the Setup screen's frame the glass draw (`...TghnA2Xhf_Isrc_Isrc`) samples a 128x128 texture whose
level 0 is already 32x32 flat blocks, and the 64x64 ones are one flat colour: the backdrop chain
(`Tds4` downsample, then a compute exec, then the glass) loses its detail in the compute step.

The compute step is CoreAnimation's `variable_blur_copy_base_mip_compute` (threadgroups of 20x20,
an explicit imageblock of 32x32 half4 cells written per thread, then
`write_imageblock_slice_to_texture`). Run alone on the phone through metal2vulkan-runtime (a local
probe, the dumped metallib) every 32x32 tile came out as the value of the one cell stored last. The
cause is Adreno's driver: the kernel's threadgroup arena is one `Workgroup` array whose length is an
`OpSpecConstantOp` of the imageblock size (and of `setThreadgroupMemoryLength` regions), and the
driver gives such an array the storage of the defaults, not of the pipeline's specialization (with
the `Select` of the arena's minimum it is a few words; without it, the 3200 static bytes rounded to
4 KiB): the cells past that alias one word. Changing only the defaults does not help; folding the
operations does. metal2vulkan-runtime (`pipeline/objects.rs`, `baked_spirv`) now makes each compute
pipeline of a stage with such an array from words specialized in place: the constants' defaults set
to the pipeline's values and every `OpSpecConstantOp` of them a plain constant (a module per
pipeline, destroyed once it is made). The probe then copies all 4096 texels exactly. Every kernel
with threadgroup memory lengths set by the encoder had the same fault.

The phone hard-reset twice while the Setup screen ran (Samsung dropbox `SYSTEM_LAST_KMSG_*_KP`):
started from adb the VM inherited adbd's `oom_score_adj` -1000, so at ~3.7 GB (the GPU's copies of
the guest's 3840x2160 RGBA16Float surfaces, 66 MB each, ~1.6 GB of kgsl) nothing was left to kill.
`hy.sh` now sets 200 (`HY_OOM_ADJ`).

In the app (`dev.hayate.android:vm`, oom_score_adj 0 while in front) lmkd killed the VM twice before
the Setup screen with the default 4096 MB guest (min watermark, RSS ~2.8 GB and climbing, mostly the
guest RAM's shmem). With `--ei ram 3072` it reached the Setup screen (Liquid Glass right) at ~4.5 min,
RSS ~3.8 GB, ~2 GB left on the phone.

## Input and the app (2026-12-06)

macOS ignored the virtio-input keyboard and mouse: the app's trackpad and the input FIFO never moved
the guest's pointer (Henge found the same and moved to USB). `hayate-board/src/xhci.rs` is a port of
Henge's `devices/xhci.c` (xHCI 1.0, one INTx, a HID boot keyboard on port 1 and a Magic Trackpad 2 on
port 2) with a third device on port 3: a USB HID absolute pointer (QEMU's usb-tablet layout: three
buttons, X/Y 0..32767, wheel, AC Pan). `hayate-vm/src/input.rs` (`INPUT`) keeps the pointer's
position in the Mac's pixels, so a touch puts it where the finger is and relative movement (the
trackpad mode, a captured mouse, the FIFO's `m`) moves it from where it is. Keys go to the USB
keyboard by Linux code (122/123 are LANG1/LANG2, a JIS Mac's かな/英数). The FIFO gained `p X Y`.

The app is now Henge's Android UI in Japanese: a home screen (`HomeActivity`, the Macs in
files/machines), per-Mac settings (`MacSettingsActivity`: memory, resolution, touch mode, tracking
speed, scrolling direction, verbose boot), the session (`MainActivity` in ":vm", kept in front by
`MacService`, a foreground service) with a boot panel, a menu (keyboard, special keys, touch mode,
settings, home, shut down through the GPIO power button, force stop) and `KeyBar` (sticky ⌘⌥⌃⇧,
Esc, Tab, arrows, chords). The display's one mode follows the app's screen: "標準" is two thirds of
the largest window (1456x1312 on the Fold7's inner screen, about 1920x1080's pixel count), "高精細"
all of it with the panel's size (HiDPI), or 1920x1080; the view keeps the mode's shape. The default
guest RAM is 3 GB on a 12 GB phone (`Machines.defaultRamMb`). `--es env "NAME=value;..."` sets
engine variables (e.g. `HV_PVG_PASSDUMP`) for a debugging start; `HAYATE_DISPLAY=WxH[:WMMxHMM]`
does the display for command-line runs.

The keyboard and the tablet are driven by a DriverKit (user-space) HID driver,
com.apple.driverkit.AppleUserHIDDrivers; the Magic Trackpad by an in-kernel one. The DriverKit
server starts only some two minutes into boot ("DK: ... waiting for server" until then), and only then
does macOS configure the keyboard's and the tablet's endpoints (xHCI command 12 for slots 1 and 2).
Reports sent before that stay queued (256 deep) and arrive once it runs: a tap made on the black
screen moved the pointer when the Setup screen came up, and taps and drags then worked there
(Get Started, the language list). Early in boot macOS resets the ports a few hundred times
(`portsc write ...611`) before it enumerates them.

The animated "hello" of the Setup screen is drawn by an app pipeline (no CoreAnimation label) that
samples the wallpaper (RGBA16Unorm 2397x2160, 12 mips) and an RGBA16Float texture of the same size.
That second texture is CoreImage's Gaussian blur of the wallpaper (`D4F10V/H` downsample, `F11V/H`,
`U4P3F3H/V` upsample, written by `U4P3F3V`'s texture 0, run again every few hundred execs while the
letters animate). Its stages pass the image through textures CoreImage makes anew each run in its
private heaps, over the bytes of the last run's. Bound into the heap's memory at the guest's offsets
(the runtime's in-place heap images), the blur came out black from some row down, a different row
each run and on most runs from the top, on Adreno: the letters refracted nothing and showed flat grey.
Neither the kernels' parameters, the wallpaper, a barrier between the dispatches nor the guest's
size and alignment answers (the image made with both shader usages, `info 451`, answers the larger
of the two) changed that; each heap texture an image in memory of its own did, every run whole
(three quarters of the rows, as on the first run, are what CoreImage asks for), and the letters show
lit glass. So that is the default (objects.rs' `make_linear_texture_made`); `HV_PVG_HEAP_PLACED`
binds them into their heaps again. The heaps are private, so no CPU write of their bytes is lost.
A texture the guest makes again at an offset of a heap and of a description an earlier one there
had is that image again (`Objects::heap_images`, at most the heap's length of images per heap,
dropped with the heap or its task), as a Metal heap texture is those bytes again: a new image each
run churned some 40 MB per blur, and the VM's memory grew until Android's low-memory killer took the
whole device's apps and then the VM, about ten minutes into the hello. With the images kept, the
hello's blur holds some 15–100 MB of them (the stats' `live:` line: heaps, textures, kept heap
images) and the VM's graphics memory (`dumpsys meminfo`'s Graphics) stays about 2 GB through the
hello and the Language screen. It is not flat: idle on the Country screen, Setup Assistant made some
2,400 functions and 1,000 pipelines in ten minutes and the graphics memory rose to 5.8 GB (the
device's available memory to 1.1 GB), then fell back to 2.4 GB as they were done; the objects the
replay holds stayed under 0.6 GB meanwhile, so the rest is the runtime's and the driver's (the
runtime's `METAL2VULKAN_LOG_MEMORY` lists each block it allocates and frees). The pass dump
(`HV_PVG_PASSDUMP*`) reads every level of every texture a pass binds back into a buffer of its own
until the exec completes (the wallpaper alone is some 55 MB a pass): with it on, the hello took the
VM to 5.6 GB and the low-memory killer.
`HV_PVG_PASSDUMP_KERNEL=NAME` arms the pass dump in the compute encoder whose kernel's name holds
NAME (once; exec numbers vary from boot to boot, so `HV_PVG_PASSDUMP_AT=N,M` rarely hits it). A
dumped texture is read after its whole encoder ran: textures that share heap bytes show the last
writer's texels.

Killing the VM is a power cut. Several during a boot made macOS find its sealed system volume
broken and revert it to its snapshot (`revert_to_snapshot DONE` in the serial log, after minutes in
the purgatory cleaner); the next boot was whole. Install a new APK while the guest is idle (the
Setup screen) or shut down, not while it boots.
After such a revert the guest once turned its display off two minutes into the boot
(`request_power_change ... powerstate 0` in the serial log, before the Setup screen came up): the
screen stays black with the busy cursor and the GPU gets no work, which looks like a hang. A key or a
tap wakes it (`am start -a dev.hayate.android.KEY -n dev.hayate.android/.MainActivity --ei code 42`,
a Shift), and the Setup screen then came up as usual.

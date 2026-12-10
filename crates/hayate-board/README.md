# hayate-board

Core `vmapple` board primitives and devices for Hayate, ported by behaviour from Henge's C implementation (`devices/*.c`, `devices/vmapple.c`, and `core/sysreg.c`).

All modules are portable Rust (no Unix-only code) and safe for concurrent access from multiple vCPU and device threads.

## Shared Traits & Constants (`src/lib.rs`)

- `Mmio`, `Bus`, `Irq`, `GuestMem` — core board traits and lock-free MMIO bus.
- `BlockDevice` — byte-addressed block storage trait (`size`, `read`, `write`) used by `bdif` (and future virtio-blk).
- `sysreg(op0, op1, crn, crm, op2)` — packs AArch64 system register encodings into `u32` (matching Henge's `R()` / `SR()` macro).
- `vmapple` — physical base addresses and SPI/MSI/PPI interrupt numbers matching Henge's `devices/vmapple.h`.

## Ported Devices

| Module | Base PA / Size | Interrupts | What is ported | Gaps / Differences vs Henge |
|---|---|---|---|---|
| `gic` (`src/gic.rs`) | Dist `0x1000_0000` (64 KB)<br>Redist `0x1001_0000` (4 MB, 128 KB/CPU)<br>MSI `0x1fff_0000` (64 KB) | 256 SPIs (32–287), 16 PPIs (16–31), 16 SGIs (0–15); MSI INTIDs 96–159 | GICv3 distributor (`GICD_*`, `DS=1`, `ARE=1`), per-CPU redistributors (`GICR_*`, `WAKER`, SGI/PPI bank), GICv2m-style MSI frame (`gic,vmapple1`), CPU interface (`icc_read`/`icc_write` for `ICC_*_EL1`, EOImode 0 & 1, priority preemption, SGIs), `gic.line(intid) -> Arc<dyn Irq>`, atomic `irq_pending`/`fiq_pending`, lock-free PPI unchanged-level fast path, and per-CPU `set_kick` wake hooks. | Same architectural scope as Henge (single security state, no LPIs/ITS, single-cluster `IROUTER` Aff0). `GICD_IROUTER<n>` is strictly bounds-checked to `32..288` and recomputes lines on write. `set_kick` fires on any 0→1 IRQ/FIQ transition even when `ncpus == 1` (Henge only woke when `ncpus > 1`). |
| `timer` (`src/timer.rs`) | System registers (`S3_3_C14_*`) | PPI 27 (virtual), PPI 30 (physical) | Per-vCPU ARM generic timer at 24 MHz (`CNTFRQ`), `CNTPCT`/`CNTPCTSS`, `CNTVCT`/`CNTVCTSS` with `CNTVOFF` initialized at creation/reset so guest virtual uptime starts near 0, `CNTP_*`/`CNTV_*` (`CTL`, `CVAL`, `TVAL`) read/write with immediate PPI update on write, `deadline(cpu) -> Option<u64>` (host nanoseconds, ceiling-rounded, saturating on `u64::MAX`), and `update(cpu, now_ns)` asserting PPI 27/30 on `Gic`. | Uses portable `std::time::Instant` scaled by `3/125` (ns → 24 MHz ticks) rather than Darwin `mach_absolute_time` or ARM64 inline `CNTVCT_EL0`. EL0 access gating (`CNTKCTL_EL1`) belongs in the CPU sysreg dispatcher (`hayate-cpu`). |
| `pl011` (`src/pl011.rs`) | `0x2001_0000` (4 KB) | SPI 1 (INTID 33) | Full PrimeCell PL011 register set (`DR`, `RSR/ECR`, `FR`, `IBRD`, `FBRD`, `LCR`, `CR`, `IFLS`, `IMSC`, `RIS`, `MIS`, `ICR`, `DMACR`), reset values (`CR=0x300`, `IFLS=0x12`, `RIS=INT_TX`), PrimeCell IDs (`0xfe0..0x1000`), immediate TX via host callback (`Pl011::new` / `Pl011::with_stdout`), and 64-byte RX queue (`Pl011::receive`). | None vs Henge's `pl011.c`. |
| `pl031` (`src/pl031.rs`) | `0x2005_0000` (4 KB) | SPI 2 (INTID 34) | PrimeCell PL031 RTC: Unix seconds from `SystemTime::now()` (or custom test clock) plus guest-writable offset (`LR`), alarm match (`MR`) + `tick()`, `CR=1`, `IMSC`/`RIS`/`MIS`/`ICR`, and PrimeCell IDs (`0xfe0..0x1000`). | None vs Henge's `pl031.c`. Board-level `rtc-select` / `avp-rtc` (`0x3024_0000`) from `vmapple.c` is not included here. |
| `pl061` (`src/pl061.rs`) | `0x2006_0000` (4 KB) | SPI 5 (INTID 37) | PrimeCell PL061 8-pin GPIO: address-masked data reads/writes (`0x000..0x3fc`), `DIR`/`IS`/`IBE`/`IEV`/`IE`/`RIS`/`MIS`/`IC`/`AFSEL`, rising/falling/both-edge and level interrupt detection, PrimeCell IDs (`0xfd0..0x1000`), and power-button helpers on pin 3 (`POWER_BUTTON_PIN`). | None vs Henge's `pl061.c`. |
| `aes` (`src/aes.rs`) | `0x3022_0000` (16 KB)<br>`0x3023_0000` (16 KB) | SPI `0x12` (INTID 50) | vmapple AES engine (`aes` + zero-reading `aes2`): 9-word command FIFO (`KEY`, `IV`, `DATA`, `STORE_IV`, `FLAG`, invalid-command IRQ), AES-128/192/256 ECB & CBC (no padding) via the `aes` crate, built-in keys 1–3, status/queue/IRQ/flag registers, and reset values (`STATUS=0x3f80`, `Q_STATUS=2`). | Same unmodelled modes as Henge (`mode > 1`, 64-byte keys, built-in key selectors > 3, `aes2` writes). No code-cache DMA invalidation hook (`hv_dma_written`) yet because `GuestMem` does not carry one. |
| `cfg` (`src/cfg.rs`) | `0x0040_0000` (64 KB MMIO / 1 MB window) | None | vmapple configuration region matching QEMU/Henge `VMAppleCfg` offsets (`version=2`, `nr_cpus`, `ecid`, `ram_size`, `run_installer1/2`, MACs, `cpu_ids`, `scratch`, `serial`, `"D/A"`, `model`, `soc_name`), 1 MB backing window (`CFG_WINDOW`) for iBootStage2 writes up to `+0xffff8`, and per-read RNG at `+0x38..+0x3c` (deterministic xorshift64 when `seed != 0`, OS CSPRNG via `getrandom` otherwise). | `HV_CFG_POKE` env-var parsing is replaced by an explicit `Cfg::poke(off, val)` method. |
| `bdif` (`src/bdif.rs`) | `0x3000_0000` (2 MB) | None | vmapple backdoor block interface (`DEVID_ROOT`, `DEVID_AUX`) over `BlockDevice`: status/config/busy/sector-capacity registers and `DATA_FLAGS_READ` (`0x0003_0001`) / `DATA_FLAGS_WRITE` (`0x0001_0001`) DMA transfers (zero-copy via `GuestMem::host_ptr` when available, chunked fallback otherwise). | Installer-only USB backdoor channel (`DEVID_USB = 0x0010_0000`, `hv_bdif_poll`) is omitted because `virtio_usb` is not ported yet; reads/writes on `DEVID_USB` behave as in Henge with `usb == NULL`. No `hv_dma_written` hook yet. |

### Not Yet Ported (Board Glue in `vmapple.c`)

Small inline MMIO stubs from Henge's `vmapple.c` (`pvpanic` at `0x2007_0000`, `rtc-select`/`avp-rtc` at `0x3024_0000`, `avp-ctrr` at `0x3026_0000`, and `avp-sealed-registers` at `0x3027_0000`) and PCIe/virtio/GPU devices are outside this initial core-device port; their addresses are defined in `hayate_board::vmapple`.

## Testing

```sh
cargo test -p hayate-board
```

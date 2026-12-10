# hayate-user

Guest loader for Hayate's user-mode test runner. Prepares static AArch64 Linux binaries (`ET_EXEC`
or static-PIE `ET_DYN` without `PT_INTERP`) to execute with guest memory accessed through the
guest's own VMSAv8-64 stage-1 page tables (16 KB granule, 47-bit VA), matching `hayate-mem`.

## Components

- `ram`:
  - `Ram` trait (extends `hayate_mem::walk::PhysMem`) with 16 KB bump allocation and guest-PA
    `read`/`write` helpers.
  - `GuestRam` (`#[cfg(unix)]`): one Linux `memfd` mapped `MAP_SHARED` into the host so the loader
    writes directly while `hayate_mem::window::Windows` maps pages by `fd`.
  - `VecRam`: portable `Vec<u8>` backing so all page-table, ELF, and stack logic runs in tests on
    Windows and Unix alike.
- `pagetable`:
  - `PageTables`: builds 3-level (L1–L3) 16 KB TTBR0 page tables in guest RAM (`T0SZ=17`,
    `TG0=16K`, `EPD1=1`, `AS=1`, ASID 1 in `TTBR0[63:48]`), with macOS-style user page attributes
    (`AP=01` RW, `AP=11` RO, `UXN` for non-exec, `PXN` always set, `AF`, `nG`).
- `elf`:
  - `load_elf`: loads 64-bit little-endian AArch64 `ET_EXEC` and static-PIE `ET_DYN` (placed at
    `0x4000_0000_0`) binaries, rejects `PT_INTERP`, zeroes BSS, and merges permissions (most
    permissive wins) when non-16 KB-aligned segments share a page.
- `stack`:
  - `setup_stack`: maps an 8 MB RW non-exec stack below `0x7f_ffff_c000` and writes the 16-byte
    aligned Linux `argc`/`argv`/`envp`/`auxv` startup frame (`AT_PHDR`, `AT_PHENT`, `AT_PHNUM`,
    `AT_PAGESZ=16384`, `AT_ENTRY`, `AT_RANDOM`, `AT_HWCAP`, `AT_HWCAP2`, `AT_NULL`).

## Testing

```sh
cargo test -p hayate-user
```

# Third-party code in Hayate for Android

DRAFT (2026-12-10), for the release. Before publishing, confirm each entry against the exact sources
shipped. Hayate itself is GPL-3.0-or-later (`LICENSE`), and so is the app as a whole.

The app's native library `libhayate.so` (built by `make -f android/Makefile ... hayate-lib` in the
hamachi-engine tree, a fork of Henge) is one combined work of the code below. Because GPL code is linked into it, the APK is
distributed under the GPL version 3 (every component below allows it), and its complete corresponding source (including the Android changes to
Henge (hamachi-engine) and metal2vulkan, this repository, and the build scripts) must be offered with it.

| Component | Upstream | Licence | In the APK as |
| --- | --- | --- | --- |
| Hayate (this repository) | — | GPL-3.0-or-later | Java app, `hayate-pvg` in `libhayate.so` |
| Henge, as hamachi-engine (Android port, modified: https://github.com/ushiushim0/hamachi-engine) | https://github.com/Leviidev/Henge | GPL-2.0-or-later | `libhayate.so` |
| metal2vulkan (modified) | https://github.com/steelbrain/metal2vulkan | GPL-2.0-or-later OR LGPL-3.0-or-later | `libhayate.so` (through `hayate-pvg`) |
| Henge's restore stack: idevicerestore, libimobiledevice, libplist, libirecovery, usbmuxd, libzip, mbedtls | see `henge/third_party/` | LGPL-2.1/3.0, GPL-2.0/3.0, BSD, Apache-2.0 OR GPL-2.0-or-later | `libhayate.so` (`RESTORE_LIBS`) |
| libslirp | https://gitlab.freedesktop.org/slirp/libslirp | BSD-3-Clause | `libhayate.so` (networking) |
| LZFSE | https://github.com/lzfse/lzfse | BSD-3-Clause (Apple Inc.) | `libhayate.so` |
| libadrenotools, linkernsbypass | https://github.com/bylaws/libadrenotools | BSD-2-Clause (Billy Laws) | `libhook_impl.so`, `libmain_hook.so`, `libfile_redirect_hook.so`, `libhayate_vk_shim.so` |
| Rust crates in `Cargo.lock` | crates.io | mostly MIT OR Apache-2.0 (generate the list with `cargo about`) | `libhayate.so` |

Notes

- idevicerestore's `COPYING` is LGPL-3.0 while its source headers say LGPL-2.1-or-later. If the
  `COPYING` file governs, the combined library is GPL-3.0 (which GPL-2.0-or-later code allows), as
  the app is anyway. The restore stack stays linked into `libhayate.so` for an in-app installer.
- BSD licences require their copyright notices and disclaimers in the app (an "Open-source
  licences" screen).
- Not shipped: GPU drivers (Mesa Turnip) are downloaded or imported by the user at run time; no
  Apple software (firmware, AVPBooter, IPSW, macOS) is part of the app or this repository. The user
  provides macOS from Apple's own servers.

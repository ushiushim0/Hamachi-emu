# Building Hamachi

Hamachi is built on Windows (PowerShell and Git Bash), without Gradle. The APK holds three parts:

| Part | Built from | Output |
| --- | --- | --- |
| GPU replayer (`hayate-pvg`, Metal → Vulkan) | this repository's `crates/` plus [metal2vulkan's `hamachi` branch](https://github.com/ushiushim0/metal2vulkan/tree/hamachi) | `libpvg_vk.a` |
| Engine (`libhayate.so`: JIT, devices, installer) | [hamachi-engine](https://github.com/ushiushim0/hamachi-engine/tree/hamachi), `hamachi` branch (a fork of Henge) (`android/`) | `libhayate.so` + Vulkan driver hooks |
| App (Java, resources) | this repository's `android/` | `Hamachi.apk` |

## Tools

- Rust (the version in `crates/*/Cargo.toml`'s `rust-version`) with `rustup target add aarch64-linux-android`
- Android NDK r28c (`ANDROID_NDK_HOME`)
- A folder with `jdk\` (JDK 17 or later) and `android-sdk\` (build-tools 36.0.0, platforms\android-36): `HAYATE_ANDROID_TOOLS`
- CMake, with `ninja.exe` in the same folder as `cmake.exe` (they build libzip, for the installer)
- Git for Windows (Git Bash) and GNU make

## Steps

```powershell
git clone https://github.com/ushiushim0/Hamachi-emu.git
git clone --recursive -b hamachi https://github.com/ushiushim0/hamachi-engine.git
```

1. The Rust linker: copy `Hamachi-emu\.cargo\config.toml.example` to `.cargo\config.toml` and put your NDK's path in it.
2. The GPU replayer, in `Hamachi-emu` (fetches metal2vulkan's `hamachi` branch):

   ```powershell
   cargo rustc --release --target aarch64-linux-android -p hayate-pvg --crate-type staticlib
   ```

3. The engine, in `hamachi-engine` from Git Bash (the first line once: Hamachi's fixes to linkernsbypass):

   ```sh
   git -C android/third_party/libadrenotools/lib/linkernsbypass apply ../../../linkernsbypass.patch
   make -f android/Makefile NDK="$ANDROID_NDK_HOME" CMAKE=<path>/cmake.exe B=build/android-app PIC=1 PVG_VK=1 \
     PVG_VK_LIB=../Hamachi-emu/target/aarch64-linux-android/release/libpvg_vk.a hayate-lib
   ```

4. The APK, in PowerShell:

   ```powershell
   $env:HAYATE_LIB = "<path>\hamachi-engine\build\android-app\libhayate.so"
   .\Hamachi-emu\android\build-apk.ps1
   ```

   `HAYATE_RELEASE=1` makes a release build (not debuggable, without the adb debugging intents). The
   first build makes a signing key in `HAYATE_KEYS` (default: a `hayate-keys` folder beside the
   repository), kept outside the repository.

The APK is `build\android-apk\Hamachi.apk`.

## Notes

- The app's code, package id (`dev.hayate.android`) and libraries keep the development name, Hayate.
- Nothing of Apple's is in the repository or the APK: the app downloads macOS and the boot ROM from
  Apple on the phone. Do not commit restore images, firmware, or shaders dumped from a guest
  (`.gitignore` lists them).

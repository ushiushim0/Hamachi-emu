$ErrorActionPreference = 'Stop'
$bin = Join-Path $env:ANDROID_NDK_HOME 'toolchains\llvm\prebuilt\windows-x86_64\bin' # the Android NDK r28c
$here = $PSScriptRoot
New-Item -ItemType Directory -Force "$here\out" | Out-Null

& "$bin\clang.exe" --target=aarch64-linux-android30 -march=armv8-a+lse -mgeneral-regs-only `
    -std=c11 -O2 -Wall -Wextra -Wno-unused-command-line-argument `
    -static -nostdlib -ffreestanding -fno-stack-protector -fno-builtin -fno-pie -no-pie `
    -fuse-ld=lld `
    "-Wl,-T,$here\link.ld" "-Wl,--build-id=none" "-Wl,-z,max-page-size=16384" `
    "$here\start.S" "$here\main.c" -o "$here\out\el1test"
if ($LASTEXITCODE -ne 0) { throw "clang failed" }

& "$bin\llvm-readelf.exe" -h -l "$here\out\el1test"
if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed" }

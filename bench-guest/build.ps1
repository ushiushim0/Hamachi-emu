$ErrorActionPreference = 'Stop'
$bin = Join-Path $env:ANDROID_NDK_HOME 'toolchains\llvm\prebuilt\windows-x86_64\bin' # the Android NDK r28c
$here = $PSScriptRoot
New-Item -ItemType Directory -Force "$here\out" | Out-Null
& "$bin\clang.exe" --target=aarch64-linux-android30 -std=c11 -O2 -Wall -Wextra -Wno-unused-command-line-argument `
    -static -nostdlib -ffreestanding -fno-stack-protector -fno-builtin -fno-pie -no-pie `
    "-Wl,--image-base=0x400000" "-Wl,--build-id=none" `
    "$here\main.c" -o "$here\out\hbench"
if ($LASTEXITCODE -ne 0) { throw "clang failed" }
& "$bin\llvm-readelf.exe" -h -l "$here\out\hbench"




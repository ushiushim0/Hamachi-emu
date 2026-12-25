# Builds the Hamachi app (development name Hayate) (android/) with the Android SDK tools only, no Gradle (as Henge's
# android/app/build-apk.ps1). libhayate.so: cargo build --release --target aarch64-linux-android -p hayate-android
# libreims_vgpu.so (Hayate's own engine's GPU) comes from Henge's build (HAYATE_REIMS_LIB to use another).
$ErrorActionPreference='Stop'
$here=$PSScriptRoot
$repo=Split-Path -Parent $here
# Where the tools are (defaults: the folders beside this repository, as on the machine it was made on):
#   HAYATE_ANDROID_TOOLS  a folder with jdk\ and android-sdk\ (build-tools 36.0.0, platforms\android-36)
#   ANDROID_NDK_HOME      the Android NDK r28c
#   HAYATE_KEYS           where the signing key is kept (made there on the first build)
# HAYATE_RELEASE=1: a release build (not debuggable, no debugging intents from other apps, no m2v
# bridge); HAYATE_VERSION_CODE / HAYATE_VERSION_NAME: its version (default 20 / 0.2.0).
$dev=Split-Path -Parent $repo
$tools=if($env:HAYATE_ANDROID_TOOLS){$env:HAYATE_ANDROID_TOOLS}else{Join-Path $dev 'fold-display\tools'}
$bundledJdk=Join-Path $tools 'jdk'
if(Test-Path $bundledJdk){
  $env:JAVA_HOME=$bundledJdk
  $env:Path="$env:JAVA_HOME\bin;$env:Path"
}
$sdk=if(Test-Path (Join-Path $tools 'android-sdk')){Join-Path $tools 'android-sdk'}elseif($env:ANDROID_HOME){$env:ANDROID_HOME}elseif($env:ANDROID_SDK_ROOT){$env:ANDROID_SDK_ROOT}else{Join-Path $tools 'android-sdk'}
$bt=Join-Path $sdk 'build-tools\36.0.0'
$jar=Join-Path $sdk 'platforms\android-36\android.jar'
$ndk=if($env:ANDROID_NDK_HOME){$env:ANDROID_NDK_HOME}else{Join-Path $dev 'henge-android\toolchain\android-ndk-r28c'}
$ndkbin=Join-Path $ndk 'toolchains\llvm\prebuilt\windows-x86_64\bin'
$release=[bool]$env:HAYATE_RELEASE
$versionCode=if($env:HAYATE_VERSION_CODE){$env:HAYATE_VERSION_CODE}else{'20'}
$versionName=if($env:HAYATE_VERSION_NAME){$env:HAYATE_VERSION_NAME}else{'0.2.0'}
# HAYATE_LIB: another engine's libhayate.so (Henge's: make -f android/Makefile ... hayate-lib in henge-android/henge)
$lib=if($env:HAYATE_LIB){$env:HAYATE_LIB}else{Join-Path $repo 'target\aarch64-linux-android\release\libhayate.so'}
if(-not (Test-Path $lib)){ throw "no ${lib}: cargo build --release --target aarch64-linux-android -p hayate-android" }
$reims=if($env:HAYATE_REIMS_LIB){$env:HAYATE_REIMS_LIB}else{Join-Path $dev 'henge-android\henge-03\build\android-apk\lib\arm64-v8a\libreims_vgpu.so'}
$out=if($env:HAYATE_OUT){$env:HAYATE_OUT}else{Join-Path $repo 'build\android-apk'}
if(Test-Path $out){ Remove-Item -LiteralPath $out -Recurse -Force }
foreach($d in 'gen','classes','dex','lib\arm64-v8a'){ New-Item -ItemType Directory -Force -Path (Join-Path $out $d) | Out-Null }

# --strip-all: no symbol tables (14 MB of libhayate.so); the unstripped $lib names a crash's
# addresses (llvm-addr2line -f -e $lib). HAYATE_KEEP_SYMBOLS=1 keeps them in the app.
$strip=if($env:HAYATE_KEEP_SYMBOLS){'--strip-debug'}else{'--strip-all'}
& (Join-Path $ndkbin 'llvm-strip.exe') $strip -o (Join-Path $out 'lib\arm64-v8a\libhayate.so') $lib
if($LASTEXITCODE){ throw 'strip failed' }
$libs=@('libhayate.so')
# metal2vulkan's llvm-dis/spirv-val stand-in (an app may only run files from its native lib folder).
# A development bridge to a PC (adb reverse): not in a release build.
if(-not $release){ Copy-Item (Join-Path $repo 'tools\device\m2v-tool.sh') (Join-Path $out 'lib\arm64-v8a\libm2vtool.so'); $libs+='libm2vtool.so' }
# libadrenotools hooks + custom Vulkan loader shim (next to libhayate.so when built with Henge Makefile)
$libDir = Split-Path -Parent $lib
foreach($extra in 'libhook_impl.so','libmain_hook.so','libfile_redirect_hook.so','libhayate_vk_shim.so'){
  $srcExtra = Join-Path $libDir $extra
  if(Test-Path $srcExtra){
    & (Join-Path $ndkbin 'llvm-strip.exe') $strip -o (Join-Path $out "lib\arm64-v8a\$extra") $srcExtra
    if($LASTEXITCODE){ throw "strip $extra failed" }
    $libs += $extra
  }
}
# Henge's engine (HAYATE_LIB) draws through hayate-pvg inside libhayate.so and never loads
# libreims_vgpu.so (only its folder is used): it goes in for Hayate's own engine, or when
# HAYATE_REIMS_LIB names one (21 MB, 8 MB of the APK).
if($env:HAYATE_LIB -and -not $env:HAYATE_REIMS_LIB){ 'libreims_vgpu.so left out: Henge engine' }
elseif(Test-Path $reims){ Copy-Item $reims (Join-Path $out 'lib\arm64-v8a\libreims_vgpu.so'); $libs+='libreims_vgpu.so' } else { "no ${reims}: the app has no GPU" }

# Verify Android 15+ 16 KB ELF LOAD alignment on every real native .so bundled in the APK.
$readelf=Join-Path $ndkbin 'llvm-readelf.exe'
if(Test-Path $readelf){
  foreach($l in $libs){
    if($l -eq 'libm2vtool.so'){ continue }
    $soPath=Join-Path $out "lib\arm64-v8a\$l"
    $phdrs=& $readelf -l $soPath 2>&1
    $badAlign=@()
    foreach($line in $phdrs){
      if($line -match '^\s*LOAD\s+.*\s+(0x[0-9a-fA-F]+)\s*$'){
        $align=[Convert]::ToInt64($Matches[1], 16)
        if($align -lt 0x4000){ $badAlign += $Matches[1] }
      }
    }
    if($badAlign.Count -gt 0){
      Write-Warning "16 KB page alignment warning: $l has LOAD align $($badAlign -join ', ')"
    }
  }
}

$compiled=Join-Path $out 'res.zip'
& "$bt\aapt2.exe" compile --dir (Join-Path $here 'res') -o $compiled
if($LASTEXITCODE){ throw 'aapt2 compile failed' }
$unsigned=Join-Path $out 'unsigned.apk'
$manifest=Join-Path $here 'AndroidManifest.xml'
if($release){
  # Not debuggable; the Mac's activity started only from inside the app, without the adb debugging
  # intents (keys, power, resize, an env extra) that any other app could send it.
  $m=[IO.File]::ReadAllText($manifest)
  $m=$m.Replace('android:debuggable="true"','android:debuggable="false"')
  $m=[Regex]::Replace($m,'(android:name="\.MainActivity"\s+)android:exported="true"','${1}android:exported="false"')
  $m=[Regex]::Replace($m,'\s*<!-- Debugging: keys[^>]*-->\s*<intent-filter>\s*<action android:name="dev\.hayate\.android\.KEY" />[\s\S]*?</intent-filter>','')
  if($m.Contains('debuggable="true"') -or $m.Contains('dev.hayate.android.KEY')){ throw 'release manifest: debugging left in' }
  $manifest=Join-Path $out 'AndroidManifest.xml'
  [IO.File]::WriteAllText($manifest,$m)
}
& "$bt\aapt2.exe" link -o $unsigned -I $jar --manifest $manifest --java (Join-Path $out 'gen') --min-sdk-version 33 --target-sdk-version 34 --version-code $versionCode --version-name $versionName $compiled
if($LASTEXITCODE){ throw 'aapt2 link failed' }

$sources=@(Get-ChildItem (Join-Path $here 'src') -Recurse -Filter *.java | ForEach-Object FullName) + @(Get-ChildItem (Join-Path $out 'gen') -Recurse -Filter *.java | ForEach-Object FullName)
& javac -encoding UTF-8 --release 11 -Xlint:-options -classpath $jar -d (Join-Path $out 'classes') @sources
if($LASTEXITCODE){ throw 'javac failed' }
$classes=@(Get-ChildItem (Join-Path $out 'classes') -Recurse -Filter *.class | ForEach-Object FullName)
# By a list: a batch file's command line ends at 8191 characters, too few for all of them in a long path.
$list=Join-Path $out 'classes.txt'
[IO.File]::WriteAllLines($list,[string[]]$classes)
& "$bt\d8.bat" --release --min-api 33 --lib $jar --output (Join-Path $out 'dex') "@$list"
if($LASTEXITCODE){ throw 'd8 failed' }

Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip=[IO.Compression.ZipFile]::Open($unsigned,'Update')
[void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,(Join-Path $out 'dex\classes.dex'),'classes.dex',[IO.Compression.CompressionLevel]::NoCompression)
foreach($l in $libs){
  [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,(Join-Path $out "lib\arm64-v8a\$l"),"lib/arm64-v8a/$l",[IO.Compression.CompressionLevel]::Optimal)
}
$zip.Dispose()

$aligned=Join-Path $out 'aligned.apk'
& "$bt\zipalign.exe" -f -p 4 $unsigned $aligned
if($LASTEXITCODE){ throw 'zipalign failed' }

# Its own signing key, made once on this PC and kept outside the project.
$keys=if($env:HAYATE_KEYS){$env:HAYATE_KEYS}else{Join-Path $dev 'hayate-keys'}
New-Item -ItemType Directory -Force -Path $keys | Out-Null
$ks=Join-Path $keys 'hayate.keystore'
$pwFile=Join-Path $keys 'keystore.pass'
if(-not (Test-Path $ks)){
  $pw=[Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(24))
  [IO.File]::WriteAllText($pwFile,$pw)
  & keytool -genkeypair -keystore $ks -storepass $pw -keypass $pw -alias hayate -keyalg EC -groupname secp256r1 -sigalg SHA256withECDSA -validity 9000 -dname 'CN=Hayate for Android' 2>&1 | Out-Null
  if($LASTEXITCODE){ throw 'keytool failed' }
}
$pw=[IO.File]::ReadAllText($pwFile)
$apk=Join-Path $out 'Hamachi.apk'
& "$bt\apksigner.bat" sign --ks $ks --ks-pass "pass:$pw" --key-pass "pass:$pw" --min-sdk-version 33 --out $apk $aligned
if($LASTEXITCODE){ throw 'apksigner failed' }
"built $apk ({0:N0} KB)" -f ((Get-Item $apk).Length/1KB)

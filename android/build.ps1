# Builds the Android APK. Toolchain lives in D:\Android (ASCII paths: Gradle and
# Java break on the Cyrillic profile path, including %TEMP%).
param(
    [ValidateSet('release', 'debug')] [string] $Variant = 'release',
    [switch] $Install
)
$ErrorActionPreference = 'Stop'
$root = 'D:\Android'
$env:JAVA_HOME = Get-ChildItem "$root\jdk-17*" -Directory | Select-Object -First 1 -ExpandProperty FullName
$env:ANDROID_HOME = "$root\sdk"
$env:ANDROID_SDK_ROOT = "$root\sdk"
$env:ANDROID_USER_HOME = "$root\android-home"
$env:GRADLE_USER_HOME = "$root\gradle-home"
New-Item -ItemType Directory -Force "$root\tmp" | Out-Null
$env:TEMP = "$root\tmp"
$env:TMP = "$root\tmp"

# 1) The player itself: the desktop Rust code (../src) built for arm64 Android as libmusic.so.
$ndk = Get-ChildItem "$root\sdk\ndk" -Directory | Sort-Object Name | Select-Object -Last 1 -ExpandProperty FullName
$bin = "$ndk\toolchains\llvm\prebuilt\windows-x86_64\bin"
$api = 28
# lld cannot open paths with Cyrillic, so the Rust sysroot is reached through an ASCII junction.
$rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { "$env:USERPROFILE\.rustup" }
if (-not (Test-Path "$root\rustup")) { New-Item -ItemType Junction -Path "$root\rustup" -Target $rustup | Out-Null }
$toolchain = Get-ChildItem "$root\rustup\toolchains" -Directory | Where-Object Name -like 'stable-*' | Select-Object -First 1 -ExpandProperty FullName
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$bin\clang.exe"
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS = "--sysroot=$toolchain -C link-arg=--target=aarch64-linux-android$api"
$env:CC_aarch64_linux_android = "$bin\aarch64-linux-android$api-clang.cmd"
$env:AR_aarch64_linux_android = "$bin\llvm-ar.exe"
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
$rustTarget = "$root\rust-target"
# Cargo and Gradle print progress to stderr; in Windows PowerShell that must not abort the script.
$ErrorActionPreference = 'Continue'
& rustup target add aarch64-linux-android 2>$null | Out-Null
& cargo build --release -p music-jni --target aarch64-linux-android --target-dir $rustTarget --manifest-path (Join-Path $PSScriptRoot '..\Cargo.toml')
$ErrorActionPreference = 'Stop'
if ($LASTEXITCODE -ne 0) { throw "cargo failed ($LASTEXITCODE)" }
$jniLibs = Join-Path $PSScriptRoot 'app\src\main\jniLibs\arm64-v8a'
New-Item -ItemType Directory -Force $jniLibs | Out-Null
Copy-Item "$rustTarget\aarch64-linux-android\release\libmusic.so" $jniLibs -Force

# 2) The Android shell around it.
Push-Location $PSScriptRoot
try {
    $task = if ($Variant -eq 'release') { 'assembleRelease' } else { 'assembleDebug' }
    $ErrorActionPreference = 'Continue'
    & .\gradlew.bat $task --console=plain
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw "Gradle failed ($LASTEXITCODE)" }
    $apk = Get-ChildItem "app\build\outputs\apk\$Variant\*.apk" | Select-Object -First 1
    $out = Join-Path $PSScriptRoot "music-$Variant.apk"
    Copy-Item $apk.FullName $out -Force
    Write-Host "APK: $out ($([math]::Round((Get-Item $out).Length / 1MB, 1)) MB)"
    if ($Install) {
        & "$root\sdk\platform-tools\adb.exe" install -r $out
    }
} finally {
    Pop-Location
}

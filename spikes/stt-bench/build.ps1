# Release build of stt-bench, including whisper.cpp.
#
# ggml refuses to build its ARM CPU backend with MSVC ("MSVC is not supported
# for ARM, use clang"), and the VS installation has no clang component. We use
# a portable LLVM in .toolchain\ (clang+llvm-*-aarch64-pc-windows-msvc from the
# LLVM GitHub releases, unpacked, nothing installed) and drive it as clang-cl
# so it stays ABI- and CRT-compatible with the MSVC-built Rust side.
#
# Usage: powershell -ExecutionPolicy Bypass -File build.ps1 [-NoWhisper]
param([switch]$NoWhisper)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot

$llvm = Get-ChildItem (Join-Path $root ".toolchain") -Directory -Filter "clang+llvm-*" -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $NoWhisper -and -not $llvm) {
    throw "LLVM toolchain missing: unpack clang+llvm-<ver>-aarch64-pc-windows-msvc.tar.zst into $root\.toolchain (see RESULTS.md)"
}

$vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -property installationPath
# Import the ARM64 developer environment (INCLUDE/LIB for the Windows SDK,
# which clang-cl needs as well).
$dump = cmd /c "`"$vs\VC\Auxiliary\Build\vcvarsall.bat`" arm64 >nul && set"
foreach ($line in $dump) {
    if ($line -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}

$cmakeBin = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
$ninjaBin = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja"
$env:PATH = "$cmakeBin;$ninjaBin;$env:PATH"

if ($NoWhisper) {
    cargo build --release --no-default-features
    exit $LASTEXITCODE
}

$env:PATH = "$($llvm.FullName)\bin;$env:PATH"
# bindgen (whisper-rs-sys) loads libclang at build time.
$env:LIBCLANG_PATH = "$($llvm.FullName)\bin"
# Target-specific so no other C dependency is affected.
${env:CC_aarch64-pc-windows-msvc} = "clang-cl"
${env:CXX_aarch64-pc-windows-msvc} = "clang-cl"
# cmake-rs replaces CMake's default CXX flags (which contain /EHsc); cl.exe
# only warns about try/catch without it, clang-cl refuses to compile.
${env:CXXFLAGS_aarch64-pc-windows-msvc} = "/EHsc"
# The Visual Studio generator ignores CMAKE_C_COMPILER; Ninja honours it.
$env:CMAKE_GENERATOR = "Ninja"
# Explicit ISA instead of -mcpu=native: ggml's native probe pipes /dev/null
# into the compiler, which does not exist on Windows. Every Snapdragon X
# (Oryon) has these extensions; dotprod + i8mm are what the q5_0/q8_0 matmul
# kernels use.
$env:GGML_NATIVE = "OFF"
$env:GGML_CPU_ARM_ARCH = "armv8.7-a+fp16+dotprod+i8mm"

cargo build --release
exit $LASTEXITCODE

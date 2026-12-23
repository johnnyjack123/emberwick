# Runs cargo with the environment whisper.cpp needs on Windows ARM64.
#
# ggml refuses to build its ARM CPU backend with MSVC ("MSVC is not supported
# for ARM, use clang"), and Visual Studio has no clang component installed.
# We use a portable LLVM (clang+llvm-*-aarch64-pc-windows-msvc from the LLVM
# GitHub releases, unpacked, nothing installed) as clang-cl, so it stays ABI-
# and CRT-compatible with the MSVC-built Rust side.
#
# Usage (all arguments go to cargo):
#   powershell -ExecutionPolicy Bypass -File crates\speech\cargo-whisper.ps1 build --release -p pilotlight-speech --features whisper
#   powershell -ExecutionPolicy Bypass -File crates\speech\cargo-whisper.ps1 run --release -p pilotlight-speech --features whisper --example dictate_file -- --engine whisper
#
# LLVM is looked up in $env:PILOTLIGHT_LLVM_DIR, then in third_party\ and
# spikes\stt-bench\.toolchain\ of this checkout and of the main checkout
# (a git worktree has neither).
$ErrorActionPreference = "Stop"

function Find-Llvm {
    if ($env:PILOTLIGHT_LLVM_DIR) { return Get-Item $env:PILOTLIGHT_LLVM_DIR }
    $roots = @((Resolve-Path "$PSScriptRoot\..\..").Path)
    $common = git -C $PSScriptRoot rev-parse --path-format=absolute --git-common-dir 2>$null
    if ($common) { $roots += (Split-Path $common -Parent) }
    foreach ($root in $roots | Select-Object -Unique) {
        foreach ($dir in @("third_party", "spikes\stt-bench\.toolchain")) {
            $found = Get-ChildItem (Join-Path $root $dir) -Directory -Filter "clang+llvm-*" -ErrorAction SilentlyContinue |
                Select-Object -First 1
            if ($found) { return $found }
        }
    }
    throw "LLVM fehlt: clang+llvm-<Version>-aarch64-pc-windows-msvc nach third_party\ entpacken oder PILOTLIGHT_LLVM_DIR setzen"
}

$llvm = Find-Llvm
$vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -property installationPath
# The ARM64 developer environment provides INCLUDE/LIB for the Windows SDK,
# which clang-cl needs as well.
$dump = cmd /c "`"$vs\VC\Auxiliary\Build\vcvarsall.bat`" arm64 >nul && set"
foreach ($line in $dump) {
    if ($line -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}
$cmakeBin = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
$ninjaBin = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja"
$env:PATH = "$($llvm.FullName)\bin;$cmakeBin;$ninjaBin;$env:PATH"
# bindgen (whisper-rs-sys) loads libclang at build time.
$env:LIBCLANG_PATH = "$($llvm.FullName)\bin"
# Target-specific, so no other C dependency is affected.
${env:CC_aarch64-pc-windows-msvc} = "clang-cl"
${env:CXX_aarch64-pc-windows-msvc} = "clang-cl"
# cmake-rs replaces CMake's default CXX flags (which contain /EHsc); cl.exe
# only warns about try/catch without it, clang-cl refuses to compile.
${env:CXXFLAGS_aarch64-pc-windows-msvc} = "/EHsc"
# The Visual Studio generator ignores CMAKE_C_COMPILER; Ninja honours it.
$env:CMAKE_GENERATOR = "Ninja"
# Explicit ISA instead of -mcpu=native: ggml's native probe pipes /dev/null
# into the compiler, which does not exist on Windows. Every Snapdragon X
# (Oryon) has these extensions; dotprod + i8mm drive the q8_0 matmul kernels.
$env:GGML_NATIVE = "OFF"
$env:GGML_CPU_ARM_ARCH = "armv8.7-a+fp16+dotprod+i8mm"

Write-Host "LLVM: $($llvm.FullName)"
& cargo @args
exit $LASTEXITCODE

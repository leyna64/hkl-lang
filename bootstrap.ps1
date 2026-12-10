# Builds the hkl compiler without any other compiler than clang.
#
#   .\bootstrap.ps1            build\hklc.exe from the code in bootstrap\ and src\
#   .\bootstrap.ps1 -Update    ... and write the compiler's own code to bootstrap\ anew
#
# The compiler is written in hkl (src\), so it takes a compiler to build it. bootstrap\
# holds the LLVM IR that the compiler writes for its own source, once per system: clang
# turns that into a first compiler, which then builds the real one from src\. Run it
# with -Update and commit bootstrap\ whenever src\ uses something the compiler in
# bootstrap\ does not know yet. -Update writes the code for every system, not only
# for this one.

param(
    [switch]$Update
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$build = Join-Path $root 'build'
New-Item -ItemType Directory -Force $build | Out-Null

function Invoke-Step([string]$What, [scriptblock]$Run) {
    Write-Host "== $What" -ForegroundColor Cyan
    & $Run
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (exit code $LASTEXITCODE)"
    }
}

# LLVM 15 and later want pointers written as `ptr`; before that as `i8*`.
$clang = if ($env:HKL_CC) { $env:HKL_CC } else { 'clang' }
$version = (& cmd /c "$clang --version") | Select-Object -First 1
$major = if ($version -match 'version (\d+)') { [int]$Matches[1] } else { 15 }
$ir = if ($major -ge 15) { 'hklc-windows.ll' } else { 'hklc-windows-typed.ll' }

$main = Join-Path $root 'src\main.hkl'
$stage0 = Join-Path $build 'hklc0.exe'
$stage1 = Join-Path $build 'hklc1.exe'
$final = Join-Path $build 'hklc.exe'

# The compiler goes deep into its own calls: like every hkl program, it gets 8 MB of
# stack, which Windows only gives when it is asked for.
Invoke-Step "stage 0: clang builds bootstrap\$ir" { cmd /c "$clang -w -O1 `"$(Join-Path $root "bootstrap\$ir")`" -Wl,/STACK:8388608 -o `"$stage0`"" }
Invoke-Step 'stage 1: it builds the compiler from src\' { & $stage0 build $main -o $stage1 }
Invoke-Step 'stage 2: the compiler builds itself' { & $stage1 build $main -o $final }
Remove-Item $stage0, $stage1 -Force

if ($Update) {
    $bootstrap = Join-Path $root 'bootstrap'
    foreach ($system in @('windows', 'linux', 'macos')) {
        Invoke-Step "writing bootstrap\hklc-$system.ll" { cmd /c "`"$final`" ir --target $system `"$main`" > `"$(Join-Path $bootstrap "hklc-$system.ll")`"" }
        Invoke-Step "writing bootstrap\hklc-$system-typed.ll" { cmd /c "`"$final`" ir-typed --target $system `"$main`" > `"$(Join-Path $bootstrap "hklc-$system-typed.ll")`"" }
    }
    Write-Host 'bootstrap\ is up to date: commit it.' -ForegroundColor Green
}
Write-Host "Built $final" -ForegroundColor Green

# Builds the compiler and the language server for the usual systems, each in an
# archive of its own in dist\.
#
#   .\dist.ps1                 all of them
#   .\dist.ps1 -Only linux     only those whose name contains "linux"
#
# It takes zig besides the compiler in build\ (see bootstrap.ps1): `zig cc` builds for
# every system from any one, which clang alone does not. What comes out needs nothing
# installed to run; to build programs, the machine it runs on needs clang.

param(
    [string]$Only = ''
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$hklc = Join-Path $root 'build\hklc.exe'
if (-not (Test-Path $hklc)) {
    & (Join-Path $root 'bootstrap.ps1')
}
if (-not (Get-Command zig -ErrorAction SilentlyContinue)) {
    Write-Host 'zig is not there: it is what builds for the other systems (https://ziglang.org)' -ForegroundColor Red
    exit 2
}

function Invoke-Step([string]$What, [scriptblock]$Run) {
    Write-Host "== $What" -ForegroundColor Cyan
    & $Run
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (exit code $LASTEXITCODE)"
    }
}

# The name of each archive, and what zig calls the system. On Linux the C library is
# part of the program (musl), so it runs on every Linux whatever C library that has.
$systems = @(
    @('windows-x64', 'x86_64-windows-gnu'),
    @('windows-arm64', 'aarch64-windows-gnu'),
    @('linux-x64', 'x86_64-linux-musl'),
    @('linux-arm64', 'aarch64-linux-musl'),
    @('macos-x64', 'x86_64-macos'),
    @('macos-arm64', 'aarch64-macos')
)
$wanted = @($systems | Where-Object { $_[0] -like "*$Only*" })
if ($wanted.Count -eq 0) {
    Write-Host "no system has `"$Only`" in its name: $(($systems | ForEach-Object { $_[0] }) -join ', ')" -ForegroundColor Red
    exit 2
}

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
# The tar of Windows, not one that happens to be first on the path: it is the one
# that reads the list below.
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$before = $env:HKL_CC
# `-s` leaves out the names a debugger would want: the programs are half as big.
$env:HKL_CC = 'zig cc -s'
Push-Location $root
try {
    foreach ($system in $wanted) {
        $name = $system[0]
        $triple = $system[1]
        $ending = if ($name -like 'windows*') { '.exe' } else { '' }
        $dir = Join-Path $dist "hkl-$name"
        if (Test-Path $dir) { Remove-Item $dir -Recurse -Force }
        New-Item -ItemType Directory -Force $dir | Out-Null
        Invoke-Step "${name}: the compiler" { & $hklc build 'src/main.hkl' --target $triple -o (Join-Path $dir "hklc$ending") }
        Invoke-Step "${name}: the language server" { & $hklc build 'lsp/server/main.hkl' --target $triple -o (Join-Path $dir "hkl-lsp$ending") }
        Copy-Item (Join-Path $root 'SPEC.md') $dir
        if ($ending) {
            # A zip for Windows.
            $archive = Join-Path $dist "hkl-$name.zip"
            if (Test-Path $archive) { Remove-Item $archive -Force }
            Compress-Archive -Path $dir -DestinationPath $archive
        } else {
            # Elsewhere a tar, which keeps that the programs may be run. Windows does
            # not know that of a file, so a list says it of each.
            $archive = Join-Path $dist "hkl-$name.tar.gz"
            $list = Join-Path $dist "hkl-$name.mtree"
            $lines = @(
                '#mtree',
                "hkl-$name type=dir mode=0755",
                "hkl-$name/hklc type=file mode=0755 content=dist/hkl-$name/hklc",
                "hkl-$name/hkl-lsp type=file mode=0755 content=dist/hkl-$name/hkl-lsp",
                "hkl-$name/SPEC.md type=file mode=0644 content=dist/hkl-$name/SPEC.md"
            )
            [System.IO.File]::WriteAllText($list, ($lines -join "`n") + "`n", (New-Object System.Text.ASCIIEncoding))
            Invoke-Step "${name}: the archive" { & $tar -czf $archive "@$list" }
            Remove-Item $list -Force
        }
        Remove-Item $dir -Recurse -Force
        Write-Host "Built $archive" -ForegroundColor Green
    }
} finally {
    Pop-Location
    $env:HKL_CC = $before
}

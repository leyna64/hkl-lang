# Runs the tests of the compiler.
#
#   .\test.ps1                 all cases in tests\cases, the examples, and the bootstrap
#   .\test.ps1 -Accept         write what the compiler does now to the .expect files
#   .\test.ps1 -Only switch    only the cases whose name contains "switch"
#
# It builds the compiler first if build\hklc.exe is not there (see bootstrap.ps1).
# After changing the compiler: .\bootstrap.ps1, then .\test.ps1.

param(
    [switch]$Accept,
    [string]$Only = ''
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$hklc = Join-Path $root 'build\hklc.exe'
if (-not (Test-Path $hklc)) {
    & (Join-Path $root 'bootstrap.ps1')
}

Push-Location $root
try {
    $runner = Join-Path $root 'build\runner.exe'
    & $hklc build tests\runner.hkl -o $runner
    if ($LASTEXITCODE -ne 0) { throw 'the test runner does not build' }

    $arguments = @($hklc)
    if ($Accept) { $arguments += '--accept' }
    if ($Only) { $arguments += $Only }
    & $runner @arguments
    $failed = $LASTEXITCODE -ne 0
    if ($Only -or $Accept) {
        if ($failed) { exit 1 }
        return
    }

    # Every example is a program the compiler accepts.
    $examples = Get-ChildItem examples -Recurse -Filter *.hkl | Where-Object { $_.FullName -notmatch '\\build\\' }
    $bad = 0
    foreach ($example in $examples) {
        $path = (Resolve-Path -Relative $example.FullName) -replace '\\', '/' -replace '^\./', ''
        # A file that belongs to a package is checked through the package's main file.
        if ($example.Name -ne 'main.hkl' -and (Test-Path (Join-Path $example.DirectoryName 'hkl.toml'))) { continue }
        & $hklc check $path *> $null
        if ($LASTEXITCODE -ne 0) {
            Write-Host "FAILED example $path"
            $bad += 1
        }
    }
    Write-Host "$($examples.Count - $bad) of $($examples.Count) examples are accepted"

    # The code in bootstrap\ is what the compiler writes for its own source.
    $stale = $false
    foreach ($system in @('windows', 'linux', 'macos')) {
        foreach ($pair in @(@('ir', "hklc-$system.ll"), @('ir-typed', "hklc-$system-typed.ll"))) {
            $kept = Join-Path $root "bootstrap\$($pair[1])"
            if (-not (Test-Path $kept)) { $stale = $true; continue }
            $now = Join-Path $root "build\$($pair[1])"
            cmd /c "`"$hklc`" $($pair[0]) --target $system src\main.hkl > `"$now`""
            $same = (Get-FileHash $now).Hash -eq (Get-FileHash $kept).Hash
            Remove-Item $now -Force
            if (-not $same) { $stale = $true }
        }
    }
    if ($stale) {
        Write-Host 'bootstrap\ is behind src\: run .\bootstrap.ps1 -Update and commit it' -ForegroundColor Yellow
    } else {
        Write-Host 'bootstrap\ is up to date'
    }

    if ($failed -or $bad -gt 0) { exit 1 }
} finally {
    Pop-Location
}

# Builds the hkl language server and the VS Code extension that contains it and the compiler.
#
#   .\lsp\build.ps1             build, test, package lsp\vscode\hkl-vscode.vsix
#   .\lsp\build.ps1 -Install    ... and install the extension into VS Code
#   .\lsp\build.ps1 -SkipTests  leave out the tests
#
# The server (lsp\server, written in hkl) is built by the compiler in build\hklc.exe,
# and contains the compiler's own front end. Run this again whenever the compiler
# changes: that is how the editor learns the new rules.

param(
    [switch]$Install,
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$lsp = $PSScriptRoot
$root = Split-Path $lsp -Parent
$extension = Join-Path $lsp 'vscode'
$build = Join-Path $root 'build'
$hklc = Join-Path $build 'hklc.exe'
$server = Join-Path $build 'hkl-lsp.exe'

function Invoke-Step([string]$What, [scriptblock]$Run) {
    Write-Host "== $What" -ForegroundColor Cyan
    & $Run
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (exit code $LASTEXITCODE)"
    }
}

# The compiler builds the server, and goes into the extension too.
if (-not (Test-Path $hklc)) {
    Invoke-Step 'compiler (bootstrap.ps1)' { & (Join-Path $root 'bootstrap.ps1') }
}

# The compiler and the tests take paths from the root of the repository.
Push-Location $root
try {
    Invoke-Step 'server build' { & $hklc build 'lsp\server\main.hkl' -o $server }
    if (-not $SkipTests) {
        $tests = Join-Path $build 'hkl-lsp-tests.exe'
        Invoke-Step 'server tests build' { & $hklc build 'lsp\server\tests\protocol.hkl' -o $tests }
        Invoke-Step 'server tests' { & $tests $server }
        # The parts of the server, each tested by itself.
        foreach ($part in @('json', 'scan', 'analysis')) {
            $partTests = Join-Path $build "hkl-lsp-$part-tests.exe"
            Invoke-Step "$part tests build" { & $hklc build "lsp/server/tests/$part.hkl" -o $partTests }
            if ($part -eq 'analysis') {
                Invoke-Step "$part tests" { & $partTests all | Select-Object -Last 1 }
            } else {
                Invoke-Step "$part tests" { & $partTests | Select-Object -Last 1 }
            }
        }
    }
} finally {
    Pop-Location
}

# The extension carries the server and the compiler, so installing the .vsix is all a
# machine needs (besides clang for building programs).
$bundled = Join-Path $extension 'server'
New-Item -ItemType Directory -Force $bundled | Out-Null
Copy-Item $server $bundled -Force
Copy-Item $hklc $bundled -Force

Push-Location $extension
try {
    if (-not (Test-Path 'node_modules')) {
        Invoke-Step 'npm install' { npm install --no-audit --no-fund }
    }
    if (-not $SkipTests) {
        Invoke-Step 'grammar tests' { npm test --silent }
    }
    Invoke-Step 'extension package' { npm run --silent package }
    $vsix = Join-Path $extension 'hkl-vscode.vsix'
    if ($Install) {
        Invoke-Step 'install into VS Code' { code --install-extension $vsix --force }
        Write-Host 'Installed. Reload open VS Code windows (Developer: Reload Window).' -ForegroundColor Green
    } else {
        Write-Host "Built $vsix" -ForegroundColor Green
        Write-Host "Install it with: code --install-extension `"$vsix`" --force"
    }
} finally {
    Pop-Location
}

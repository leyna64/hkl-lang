# Builds the hkl language server, the compiler, and the VS Code extension that contains both.
#
#   .\lsp\build.ps1             build, test, package lsp\vscode\hkl-vscode.vsix
#   .\lsp\build.ps1 -Install    ... and install the extension into VS Code
#   .\lsp\build.ps1 -SkipTests  leave out the tests
#
# Run it again whenever the compiler changes: the server is built from the compiler's
# own source, so that is how the editor learns the new rules.

param(
    [switch]$Install,
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$lsp = $PSScriptRoot
$server = Join-Path $lsp 'server'
$extension = Join-Path $lsp 'vscode'

function Invoke-Step([string]$What, [scriptblock]$Run) {
    Write-Host "== $What" -ForegroundColor Cyan
    & $Run
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (exit code $LASTEXITCODE)"
    }
}

$manifest = Join-Path $server 'Cargo.toml'
if (-not $SkipTests) {
    Invoke-Step 'server tests' { cargo test --quiet --manifest-path $manifest }
}
Invoke-Step 'server build' { cargo build --release --manifest-path $manifest }

# The extension carries the server, so installing the .vsix is all a machine needs.
$bundled = Join-Path $extension 'server'
New-Item -ItemType Directory -Force $bundled | Out-Null
Copy-Item (Join-Path $server 'target\release\hkl-lsp.exe') $bundled -Force

# The compiler goes in too: the extension builds, runs and debugs programs with it.
$root = Split-Path $lsp -Parent
Invoke-Step 'compiler build' { cargo build --release --manifest-path (Join-Path $root 'Cargo.toml') }
Copy-Item (Join-Path $root 'target\release\hklc.exe') $bundled -Force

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

# Build on Windows 11 (PowerShell). Needs Rust from https://rustup.rs
# Produces dist\revenue-estimator.exe and dist\revenue-estimator-windows.zip
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

# Stop on the first failing command (PowerShell doesn't for native programs by default)
function Run([string]$cmd, [string[]]$cmdArgs) {
    & $cmd @cmdArgs
    if ($LASTEXITCODE -ne 0) { throw "$cmd $($cmdArgs -join ' ') failed with exit code $LASTEXITCODE" }
}

Run rustup @("target", "add", "wasm32-unknown-unknown")
if (-not (Get-Command wasm-bindgen -ErrorAction SilentlyContinue)) { Run cargo @("install", "wasm-bindgen-cli", "--version", "0.2.100", "--locked") }
Run cargo @("test", "--workspace")
Run cargo @("build", "-p", "wage_wasm", "--release", "--target", "wasm32-unknown-unknown")
Run wasm-bindgen @("--target", "web", "--no-typescript", "--out-dir", "web/pkg", "target/wasm32-unknown-unknown/release/wage_wasm.wasm")
Run cargo @("build", "-p", "revenue-estimator", "--release")
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target/release/revenue-estimator.exe dist/ -Force
Copy-Item README.md dist/ -Force
Compress-Archive -Force -Path dist/revenue-estimator.exe, dist/README.md -DestinationPath dist/revenue-estimator-windows.zip
Write-Host "Built: dist\revenue-estimator.exe and dist\revenue-estimator-windows.zip"

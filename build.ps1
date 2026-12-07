# Build on Windows 11 (PowerShell). Needs Rust from https://rustup.rs
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
rustup target add wasm32-unknown-unknown
if (-not (Get-Command wasm-bindgen -ErrorAction SilentlyContinue)) { cargo install wasm-bindgen-cli --version 0.2.100 }
cargo test -p wage_core
cargo build -p wage_wasm --release --target wasm32-unknown-unknown
wasm-bindgen --target web --no-typescript --out-dir web/pkg target/wasm32-unknown-unknown/release/wage_wasm.wasm
cargo build -p revenue-estimator --release
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target/release/revenue-estimator.exe dist/
Write-Host "Built: dist\revenue-estimator.exe"

#!/usr/bin/env bash
# Build everything: WebAssembly engine for the phone UI, then the desktop app.
# Usage: ./build.sh            (native)
#        ./build.sh windows    (cross-compile revenue-estimator.exe; needs mingw-w64)
#        ./build.sh pages [dir] (phone-only web app for GitHub Pages; default dist/pages)
set -euo pipefail
cd "$(dirname "$0")"
rustup target add wasm32-unknown-unknown >/dev/null
command -v wasm-bindgen >/dev/null || cargo install wasm-bindgen-cli --version 0.2.100
cargo test --workspace
cargo build -p wage_wasm --release --target wasm32-unknown-unknown
wasm-bindgen --target web --no-typescript --out-dir web/pkg target/wasm32-unknown-unknown/release/wage_wasm.wasm
if [ "${1:-}" = "pages" ]; then
  # Phone-only build: the same web app, with no PC sync. Data stays on the phone.
  out="${2:-dist/pages}"
  rm -rf "$out" && mkdir -p "$out"
  cp -R web/. "$out/"
  sed -i.bak 's|<meta name="revest-mode" content="hub">|<meta name="revest-mode" content="standalone">|' "$out/index.html" && rm "$out/index.html.bak"
  grep -q 'content="standalone"' "$out/index.html"
  touch "$out/.nojekyll"
  echo "Built: $out/"
  exit 0
fi
if [ "${1:-}" = "windows" ]; then
  rustup target add x86_64-pc-windows-gnu >/dev/null
  cargo build -p revenue-estimator --release --target x86_64-pc-windows-gnu
  mkdir -p dist && cp target/x86_64-pc-windows-gnu/release/revenue-estimator.exe dist/
else
  cargo build -p revenue-estimator --release
  mkdir -p dist && cp target/release/revenue-estimator dist/
fi
echo "Built: dist/"

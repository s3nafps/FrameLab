#!/bin/bash
set -eu
cd "$(dirname "$0")"
source env.sh
cargo test --locked
cargo build --locked --release --target x86_64-pc-windows-gnu
mkdir -p dist
cp target/x86_64-pc-windows-gnu/release/framelab.exe dist/FrameLab.exe
makensis -V2 package.nsi
(cd dist && sha256sum FrameLab.exe FrameLab-Setup.exe >SHA256SUMS)

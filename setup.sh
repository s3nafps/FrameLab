#!/bin/bash
set -eu
cd "$(dirname "$0")"
source env.sh
mkdir -p /workspace/cross
if ! command -v rustup >/dev/null; then
 (cd /workspace/cross
 url=https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init
 curl -fsSL "$url" -o rustup-init
 curl -fsSL "$url.sha256" | sha256sum -c -
 chmod +x rustup-init
 ./rustup-init -y --no-modify-path --profile minimal --default-toolchain none)
fi
rustup toolchain install 1.88.0 --profile minimal --target x86_64-pc-windows-gnu --component rustfmt
export RUSTUP_TOOLCHAIN=1.88.0
while read -r hash path; do
 file=/workspace/cross/${path##*/}
 if [ ! -f "$file" ]; then curl -fsSL https://deb.debian.org/debian/"$path" -o "$file"; fi
 echo "$hash  $file"|sha256sum -c -
 dpkg-deb -x "$file" /workspace/cross
done < toolchain.sha256
cargo fetch --locked

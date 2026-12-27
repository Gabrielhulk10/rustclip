#!/bin/bash
# For test.ps1: a clip-update.exe that thinks it is version 0.0.1 and reads from this PC, and what it finds there.
# It has a key of its own, made here and thrown away. Run it after build.py, which packs the real one.
set -euo pipefail
cd "$(dirname "$0")/.."
target=x86_64-pc-windows-gnu
old=target/old
rm -rf "$old"
mkdir -p "$old"

sign() { cargo run -q --release --locked --target "$target" -p clip-update --example sign -- "$@"; }
CIAK_TEST_KEY=$(sign new "$old/secret")
export CIAK_TEST_KEY CIAK_TEST_ADDRESS=http://127.0.0.1:8765 CIAK_TEST_VERSION=0.0.1
cargo build --release --locked --target "$target" -p clip-update --bins
cp "target/$target/release/clip-update.exe" "$old/"

setup=$(echo target/installer/*-Setup-*.exe)
version=${setup##*-}
version=${version%.exe}
UPDATE_KEY=$(cat "$old/secret") sign "$setup" "$version" "$old/update.txt"
# The same version, signed by somebody else.
CIAK_TEST_KEY=$(sign new "$old/other")
UPDATE_KEY=$(cat "$old/other") sign "$setup" "$version" "$old/forged.txt"
rm "$old/secret" "$old/other"

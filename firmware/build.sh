#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
: "${IDF_PATH:?source ESP-IDF export.sh first}"
cargo +esp build --manifest-path rust/Cargo.toml --target xtensa-esp32s3-none-elf -Zbuild-std=core --release --locked
IDF_TARGET=esp32s3 idf.py build

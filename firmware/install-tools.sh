#!/usr/bin/env bash
# Linux x86-64, alongside an existing rustup installation.
set -euo pipefail
dest=${1:?usage: install-tools.sh EMPTY_TOOL_DIRECTORY}
mkdir -p "$dest"
dest=$(cd "$dest" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
fetch() {
    curl --fail --location --retry 3 "$1" -o "$2"
    echo "$3  $2" | sha256sum --check -
}
fetch https://github.com/esp-rs/rust-build/releases/download/v1.97.0.0/rust-1.97.0.0-x86_64-unknown-linux-gnu.tar.xz rust.xz a99bfee69221e9ff6d86388f6811ee688cd405e6a0400a3cd1784e8d463e9d99
tar xf rust.xz
./rust-nightly-x86_64-unknown-linux-gnu/install.sh --prefix="$dest/rust" \
    --components=rustc,rust-std-x86_64-unknown-linux-gnu,cargo --disable-ldconfig
rev=8ea53bcd7257011cbf96f6398551bdc650b04334
fetch "https://codeload.github.com/esp-rs/rust/tar.gz/$rev" src.tgz 5430e6cc58f41d060174510c54e79f8da63aebcd7c0ff767b7ce3d8a11d63afb
mkdir -p "$dest/rust/lib/rustlib/src/rust"
tar xf src.tgz -C "$dest/rust/lib/rustlib/src/rust" --strip-components=1 "rust-$rev/library"
rustup toolchain link esp "$dest/rust"
fetch https://github.com/espressif/qemu/releases/download/esp-develop-9.2.2-20261109/qemu-xtensa-softmmu-esp_develop_9.2.2_20261109-x86_64-linux-gnu.tar.xz qemu.xz fbc3bffa9fa71192847969a627a584aabe2e86d85bed4902a096ff06c2b8a815
tar xf qemu.xz -C "$dest"
echo "Add $dest/qemu/bin to PATH before running qemu_test.py"

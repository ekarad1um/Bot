#!/bin/sh
# Release build of `bot` for aarch64-unknown-linux-musl, the edge target.
# Native on Linux aarch64 (needs musl-tools); cross through cargo-zigbuild elsewhere. Prints the binary's path.
set -eu
cd "$(dirname "$0")/.."

target=aarch64-unknown-linux-musl
if [ "$(uname -s)-$(uname -m)" = Linux-aarch64 ]; then
  # ring compiles C for the target; musl-tools provides the compiler wrapper.
  CC_aarch64_unknown_linux_musl=${CC_aarch64_unknown_linux_musl:-musl-gcc} \
    cargo build --release --locked --target $target -p daemon >&2
else
  cargo zigbuild --release --locked --target $target -p daemon >&2
fi
echo "${CARGO_TARGET_DIR:-target}/$target/release/bot"

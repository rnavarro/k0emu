#!/bin/sh
# Build libk0emu_native.so in a pinned Rust container: no toolchain on the
# host.  usage: build.sh <crate dir as seen by docker> [docker args...]
# The .so lands in <crate>/target/release/.  Glibc of the bookworm image
# (2.36) is older than hp-worker:1's (2.41), so the library loads there.
set -e
RUST_IMAGE=rust:1.86-slim-bookworm
exec docker run --rm "$@" "$RUST_IMAGE" sh -c \
  'rustc --version && cargo build --release --locked'

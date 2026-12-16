#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo test --locked --workspace -j 3
cargo clippy --locked --workspace --all-targets -j 3 -- -D warnings
for target in "$@"; do
  cargo check --locked --workspace --all-targets --target "$target" -j 3
done

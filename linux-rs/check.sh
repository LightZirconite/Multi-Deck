#!/usr/bin/env bash
set -euo pipefail
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Unit helpers that log or resolve XDG paths must never use the desktop's data.
test_root="$(mktemp -d -t multideck-check.XXXXXX)"
trap 'rm -rf "$test_root"' EXIT
export XDG_CONFIG_HOME="$test_root/config"
export XDG_DATA_HOME="$test_root/data"
cargo fmt --manifest-path "$project_root/linux-rs/Cargo.toml" --check
cargo clippy --manifest-path "$project_root/linux-rs/Cargo.toml" --locked --offline --all-targets -- -D warnings
cargo test --manifest-path "$project_root/linux-rs/Cargo.toml" --locked --offline
node --check "$project_root/linux/kwin-script/contents/code/main.js"
node --test "$project_root/linux-rs/tests/kwin.test.cjs"

#!/usr/bin/env bash
# Builds the single Linux distribution artifact; never installs or changes KDE.
set -euo pipefail
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ $# -gt 0 && ( $# -ne 1 || "$1" != '--offline' ) ]]; then
    printf 'Usage: %s [--offline]\n' "$0" >&2
    exit 2
fi
cargo build --manifest-path "$project_root/linux-rs/Cargo.toml" --locked --release "$@"
mkdir -p "$project_root/dist"
# Stage then rename, so rebuilding works even with the previous binary running.
staging_file="$(mktemp "$project_root/dist/.multideck.XXXXXX")"
trap 'rm -f "$staging_file"' EXIT
install -m 755 "$project_root/linux-rs/target/release/multideck" "$staging_file"
mv -f "$staging_file" "$project_root/dist/multideck"
printf 'Built: %s/dist/multideck\n' "$project_root"

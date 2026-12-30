#!/usr/bin/env bash
# Build and install Multi-Deck for the current Plasma user.
set -euo pipefail
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ $# -gt 0 ]]; then
    printf 'Build with ./build-linux.sh, then use ./dist/multideck install. This wrapper takes no arguments.\n' >&2
    exit 2
fi
"$project_root/build-linux.sh"
exec "$project_root/dist/multideck" install

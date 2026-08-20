#!/usr/bin/env bash
# Multi-Deck installer (Linux/KDE). No root, no network.
# Thin wrapper: the deploy logic lives in multideck/install.py so that
# `python3 -m multideck --install` and this script do exactly the same thing.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHONPATH="$here" exec python3 -m multideck --install "$@"

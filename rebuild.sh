#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
if [[ -f /etc/NIXOS ]]; then
    exec nix-shell --run 'cargo build --locked --release && ./run.sh'
fi
cargo build --locked --release
exec ./run.sh

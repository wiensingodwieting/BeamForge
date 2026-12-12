#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
# A portable archive is a writable, user-owned directory. Do not build on launch
# or load library paths from an editable cache in that directory.
if [[ -f ./beamforge && -x ./beamforge ]]; then
    exec ./beamforge "$@"
fi
if [[ -f Cargo.toml && -f ./target/release/beamforge && -x ./target/release/beamforge ]]; then
    exec ./target/release/beamforge "$@"
fi
printf '%s\n' 'BeamForge binary missing. Extract a complete portable archive or build explicitly with cargo build --locked --release.' >&2
exit 1

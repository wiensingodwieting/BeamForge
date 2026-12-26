#!/usr/bin/env bash
# Test source/portable binary selection using only disposable fixture executables.
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
dir="$work/checkout with spaces"
mkdir -p "$dir/target/release"
cp -p "$root/run.sh" "$dir/run.sh"
[[ -x "$dir/run.sh" ]]
printf '%s\n' '#!/bin/sh' 'printf "portable:%s\n" "$1"' > "$dir/beamforge"
printf '%s\n' '#!/bin/sh' 'printf "source:%s\n" "$1"' > "$dir/target/release/beamforge"
chmod +x "$dir/beamforge" "$dir/target/release/beamforge"
touch "$dir/Cargo.toml"
[[ $("$dir/run.sh" 'with spaces') == 'source:with spaces' ]]
mv "$dir/target/release/beamforge" "$dir/target/release/disabled"
if "$dir/run.sh" 'with spaces' > "$work/error" 2>&1; then
    echo 'Source launcher used stale portable binary' >&2
    exit 1
fi
grep -F 'BeamForge binary missing.' "$work/error"
rm "$dir/Cargo.toml"
[[ $("$dir/run.sh" 'with spaces') == 'portable:with spaces' ]]
echo 'Source/portable launcher selection: PASS'

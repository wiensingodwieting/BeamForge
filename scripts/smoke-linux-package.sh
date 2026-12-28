#!/usr/bin/env bash
set -euo pipefail
[[ $# == 2 ]] || { echo 'Usage: smoke-linux-package.sh VERSION ARCHIVE_DIRECTORY' >&2; exit 2; }
version=$1
out=$(realpath -- "$2")
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
name="beamforge-v$version-linux-x86_64"
# This script is for trusted, locally built candidates only, not arbitrary tar files.
(cd -- "$out" && sha256sum --check --strict "$name.tar.gz.sha256")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/Install with spaces" "$work/home" "$work/data" "$work/config" "$work/cache" "$work/tmp" "$work/bin"
export HOME="$work/home" XDG_DATA_HOME="$work/data" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" TMPDIR="$work/tmp"
# A Cargo invocation must never occur in the portable launcher.
export BF_SMOKE_CARGO_MARKER="$work/cargo-invoked"
printf '#!/bin/sh\ntouch "$BF_SMOKE_CARGO_MARKER"\necho "Unexpected Cargo invocation" >&2\nexit 97\n' > "$work/bin/cargo"
chmod +x "$work/bin/cargo"
export PATH="$work/bin:$PATH"
tar -xzf "$out/$name.tar.gz" -C "$work/Install with spaces"
dir="$work/Install with spaces/$name"
cd -- "$work"
[[ $("$dir/run.sh" --version) == "BeamForge $version" ]]
python3 - "$work/sample.zip" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'w') as z:
    z.writestr('sample.txt', 'beamforge smoke test')
PY
"$dir/run.sh" --check-archive "$work/sample.zip" | grep -F "STRUCTURE OK: 1 entries"
"$dir/run.sh" --verify-archive "$work/sample.zip" | grep -F "PAYLOAD CHECK OK: 1 entries"
printf 'not a zip' > "$work/bad.zip"
if "$dir/run.sh" --check-archive "$work/bad.zip" > "$work/rejected" 2>&1; then echo 'Invalid ZIP accepted' >&2; exit 1; else [[ $? == 1 ]]; fi
grep -F "Archive rejected:" "$work/rejected"
if "$dir/run.sh" --version extra; then echo "Unexpected argument accepted" >&2; exit 1; else [[ $? == 1 ]]; fi
[[ ! -e "$dir/config.json" && ! -e "$work/config.json" ]]
# Every bundled README reference to its platform notes must resolve.
[[ -f "$dir/docs/PLATFORMS.md" ]]
[[ $(find "$dir/profiles" -mindepth 1 -maxdepth 1 -printf '%f\n') == .gitkeep ]]
"$dir/install-desktop.sh"
entry="$XDG_DATA_HOME/applications/beamforge.desktop"
grep -Fx -- "Exec=\"$dir/run.sh\"" "$entry"
if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$entry"; fi
# A missing binary must fail, not fall back to a build.
mv -- "$dir/beamforge" "$dir/beamforge.disabled"
if "$dir/run.sh" --version > "$work/missing" 2>&1; then echo 'Missing binary unexpectedly accepted' >&2; exit 1; else [[ $? == 1 ]]; fi
grep -F "BeamForge binary missing." "$work/missing"
[[ ! -e "$BF_SMOKE_CARGO_MARKER" ]]
# Unsupported field code in path must be rejected without modifying existing entry.
before=$(sha256sum "$entry")
mv -- "$dir" "$work/percent%f"
if "$work/percent%f/install-desktop.sh"; then echo 'Unsafe desktop path accepted' >&2; exit 1; fi
[[ $(sha256sum "$entry") == "$before" ]]
# A desktop entry symlink must not overwrite its destination.
printf "original\n" > "$work/sentinel"
mv -- "$entry" "$work/original.desktop"
ln -s "$work/sentinel" "$entry"
mv -- "$work/percent%f" "$dir"
if "$dir/install-desktop.sh"; then echo "Symlink desktop entry accepted" >&2; exit 1; fi
[[ -L "$entry" && $(cat "$work/sentinel") == original ]]
printf '%s\n' 'PACKAGED CLI/LAUNCHER SMOKE OK (not GUI or real BeamMP)'

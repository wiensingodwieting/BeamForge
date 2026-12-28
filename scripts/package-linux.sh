#!/usr/bin/env bash
set -euo pipefail
[[ $# == 3 ]] || { echo 'Usage: package-linux.sh VERSION BINARY NEW_OUTPUT_DIR' >&2; exit 2; }
version=$1
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || { echo "Linux x86_64 host required." >&2; exit 2; }
binary=$(realpath -- "$2")
out=$(realpath -m -- "$3")
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Invalid version.' >&2; exit 2; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$root"
python3 - "$version" <<'PY'
import sys, tomllib
from pathlib import Path
v=sys.argv[1]
manifest=tomllib.loads(Path('Cargo.toml').read_text())['package']
lock=tomllib.loads(Path('Cargo.lock').read_text())['package']
if manifest['name'] != 'beamforge' or manifest['version'] != v:
    raise SystemExit('Manifest version mismatch')
if [p['version'] for p in lock if p['name']=='beamforge' and 'source' not in p] != [v]:
    raise SystemExit('Lockfile version mismatch')
PY
[[ -f "$binary" && -x "$binary" ]] || { echo 'Missing compiled binary.' >&2; exit 1; }
[[ $("$binary" --version) == "BeamForge $version" ]] || { echo 'Binary version mismatch.' >&2; exit 1; }
# Refuse existing output directories; no accidental overwrite of earlier artifacts.
mkdir -- "$out"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
name="beamforge-v$version-linux-x86_64"
dir="$stage/$name"
mkdir -p -- "$dir/ui/icons" "$dir/ui/fonts" "$dir/profiles" "$dir/docs" "$dir/screenshots" "$dir/aur"
install -m755 -- "$binary" "$dir/beamforge"
install -m755 -- run.sh install-desktop.sh "$dir/"
install -m644 -- README.md CHANGELOG.md LICENSE "$dir/"
install -m644 -- ui/icons/*.svg ui/icons/beamforge.png "$dir/ui/icons/"
install -m644 -- ui/fonts/*.ttf "$dir/ui/fonts/"
install -m644 -- profiles/.gitkeep "$dir/profiles/"
install -m644 -- screenshots/preview.png "$dir/screenshots/"
install -m644 -- docs/RECOVERY.md docs/ARCHIVE-CHECKS.md docs/SERVER-LIFECYCLE.md docs/RELEASE.md docs/PLATFORMS.md "$dir/docs/"
install -m644 -- aur/README.md "$dir/aur/"
# Explicit allowlist: no configs, actual profiles, logs, caches or secret keys.
tar -C "$stage" -czf "$out/$name.tar.gz" -- "$name"
(cd -- "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
printf 'Packaged %s\n' "$out/$name.tar.gz"

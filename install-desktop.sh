#!/usr/bin/env bash
set -euo pipefail
DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P && printf .)
DIR=${DIR%$'\n.'}
# Support spaces and Unicode. Fail closed on ambiguous Desktop Entry quoting,
# field codes, or control characters instead of generating an unsafe launcher.
if [[ "$DIR" =~ [[:cntrl:]] || "$DIR" == *'%'* || "$DIR" == *'"'* || "$DIR" == *'\'* || "$DIR" == *'$'* || "$DIR" == *'`'* || "$DIR" == *'='* ]]; then
    printf '%s\n' 'Unsupported character in installation path; move BeamForge to a simpler directory.' >&2
    exit 1
fi
[[ -x "$DIR/run.sh" && -f "$DIR/ui/icons/beamforge.svg" ]] || { echo 'Incomplete BeamForge directory.' >&2; exit 1; }
DATA=${XDG_DATA_HOME:-"$HOME/.local/share"}
[[ "$DATA" == /* ]] || { echo 'XDG_DATA_HOME must be absolute.' >&2; exit 1; }
DEST="$DATA/applications"
mkdir -p -- "$DEST"
# This directory must be controlled by the user, not an untrusted writer.
[[ ! -L "$DEST" && -O "$DEST" ]] || { echo 'Unsafe applications directory.' >&2; exit 1; }
FILE="$DEST/beamforge.desktop"
if [[ -e "$FILE" || -L "$FILE" ]]; then
    [[ -f "$FILE" && ! -L "$FILE" && -O "$FILE" ]] || { echo 'Unsafe existing desktop entry.' >&2; exit 1; }
fi
TMP=$(mktemp -- "$DEST/.beamforge.XXXXXX.desktop")
trap 'rm -f -- "$TMP"' EXIT
cat > "$TMP" <<ENTRY
[Desktop Entry]
Name=BeamForge
Comment=BeamMP Server Mod and Profile Manager
Exec="$DIR/run.sh"
Icon=$DIR/ui/icons/beamforge.svg
Terminal=false
Type=Application
Categories=Game;
Keywords=beammp;beamng;mods;manager;
ENTRY
chmod 0644 "$TMP"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$TMP"
fi
mv -T -- "$TMP" "$FILE"
printf 'Created desktop launcher: %s\n' "$FILE"

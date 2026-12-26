#!/usr/bin/env bash
# Register this portable FotoScan folder in the current user's desktop.
# No root rights, no installation of the executable and no change to settings.
set -euo pipefail

app_id=io.github.User14558.FotoScan
dir="$(cd -- "$(dirname -- "$0")" && pwd -P)"
exe="$dir/FotoScan"
icon="$dir/$app_id.svg"
desktop="$dir/$app_id.desktop"

if [[ ! -x "$exe" || ! -f "$icon" || ! -f "$desktop" ]]; then
    echo "Bitte dieses Skript im entpackten FotoScan-Ordner ausführen." >&2
    exit 1
fi

if [[ "$exe" == *$'\n'* || "$exe" == *$'\r'* || "$exe" == *$'\t'* ]]; then
    echo "Der FotoScan-Ordner darf keine Zeilenumbrüche oder Tabulatoren im Pfad enthalten." >&2
    exit 1
fi

data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
apps="$data_dir/applications"
icons="$data_dir/icons/hicolor/scalable/apps"
mkdir -p -- "$apps" "$icons"
install -m 644 -- "$icon" "$icons/$app_id.svg"

# Desktop Entry Exec uses two escaping layers (key value and quoted
# argument). Escape percent signs as well to prevent field-code expansion.
exec_arg="$(printf '%s' "$exe" | sed -e 's/\\/\\\\\\\\/g' -e 's/["\x60$]/\\\\&/g' -e 's/%/%%/g')"
tmp="$(mktemp "$apps/.$app_id.XXXXXX")"
trap 'rm -f -- "$tmp"' EXIT
sed '/^Exec=/d' "$desktop" > "$tmp"
printf 'Exec="%s"\n' "$exec_arg" >> "$tmp"
chmod 644 "$tmp"
mv -f -- "$tmp" "$apps/$app_id.desktop"
touch -- "$data_dir/icons/hicolor"

echo "FotoScan wurde im Anwendungsmenü registriert."
echo "Nach Verschieben oder Aktualisieren des FotoScan-Ordners dieses Skript erneut ausführen."

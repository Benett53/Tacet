#!/bin/sh
# Removes Tacet.
#   uninstall.sh          -> program, menu entry, icons, autostart entry,
#                            noise filter and shortcuts
#   uninstall.sh --purge  -> also the settings and program rules
set -eu

case "$(cd "$(dirname "$0")" && pwd)" in
    /usr/local/*) PREFIX=/usr/local ;;
    *) PREFIX="$HOME/.local" ;;
esac

"$PREFIX/bin/tacet" --unmute 2>/dev/null || true
"$PREFIX/bin/tacet" --quit 2>/dev/null || true
# Quitting unmutes what Tacet muted; give it time to finish.
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    pgrep -x tacet >/dev/null 2>&1 || break
    sleep 0.5
done
# Left over if Tacet crashed earlier.
"$PREFIX/bin/tacet" --release 2>/dev/null || true

CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}"

# The noise filter: hand the default input back to the microphone first.
FILTER="$CONFIG/pipewire/filter-chain.conf.d/tacet-noise.conf"
if [ -f "$FILTER" ]; then
    MIC=$(sed -n 's/.*target\.object *= *"\(.*\)".*/\1/p' "$FILTER" | head -n 1)
    if [ "$(pactl get-default-source 2>/dev/null)" = "tacet_noise" ] && [ -n "$MIC" ]; then
        pactl set-default-source "$MIC" 2>/dev/null || true
    fi
    rm -f "$FILTER"
    systemctl --user try-restart filter-chain.service 2>/dev/null || true
fi

# Shortcuts registered with KDE.
busctl --user call org.kde.kglobalaccel /component/tacet org.kde.kglobalaccel.Component cleanUp >/dev/null 2>&1 || true

rm -f "$PREFIX/bin/tacet" "$PREFIX/share/applications/tacet.desktop"
for size in 32 48 64 128 256; do
    rm -f "$PREFIX/share/icons/hicolor/${size}x${size}/apps/tacet.png"
done
rm -f "$CONFIG/autostart/tacet.desktop"
if [ "${1:-}" = "--purge" ]; then
    rm -rf "$CONFIG/tacet"
fi

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$PREFIX/share/applications" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$PREFIX/share/icons/hicolor" || true

rm -rf "$PREFIX/share/tacet"
echo "Tacet removed."

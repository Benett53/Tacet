#!/bin/sh
# Installs Tacet from a release archive.
#   ./install.sh               -> for the current user, into ~/.local
#   sudo ./install.sh --system -> system wide, into /usr/local
# Running it again updates an existing installation; settings in
# ~/.config/tacet are kept.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
if [ "${1:-}" = "--system" ]; then
    PREFIX=/usr/local
else
    PREFIX="$HOME/.local"
fi

# A running copy keeps the old file; ask it to quit and start the new one.
RUNNING=0
if pgrep -x tacet >/dev/null 2>&1; then
    RUNNING=1
    "$PREFIX/bin/tacet" --quit 2>/dev/null || tacet --quit 2>/dev/null || true
    # Quitting unmutes what Tacet muted; give it time to finish.
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
        pgrep -x tacet >/dev/null 2>&1 || break
        sleep 0.5
    done
fi

install -Dm755 "$HERE/tacet" "$PREFIX/bin/tacet"
install -Dm755 "$HERE/uninstall.sh" "$PREFIX/share/tacet/uninstall.sh"
install -Dm644 "$HERE/tacet.desktop" "$PREFIX/share/applications/tacet.desktop"
for size in 32 48 64 128 256; do
    install -Dm644 "$HERE/icons/tacet-$size.png" "$PREFIX/share/icons/hicolor/${size}x${size}/apps/tacet.png"
done

# An existing autostart entry points at wherever Tacet was before.
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/tacet.desktop"
if [ "$PREFIX" = "$HOME/.local" ] && [ -f "$AUTOSTART" ]; then
    sed -i "s|^Exec=.*|Exec=$PREFIX/bin/tacet --background|" "$AUTOSTART"
fi

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$PREFIX/share/applications" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$PREFIX/share/icons/hicolor" || true

echo "Tacet installed to $PREFIX/bin/tacet"
echo "Uninstall with: $PREFIX/share/tacet/uninstall.sh"

if [ "$RUNNING" = 1 ] && [ "$(id -u)" != 0 ]; then
    nohup "$PREFIX/bin/tacet" --background >/dev/null 2>&1 &
fi

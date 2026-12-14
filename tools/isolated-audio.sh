#!/bin/sh
# Runs a command against a private PipeWire, WirePlumber and pipewire-pulse
# without any hardware. The sound server of the desktop session is not touched.
#   tools/isolated-audio.sh cargo test --test release -- --ignored
set -eu

ROOT=$(mktemp -d)
CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
export CARGO_HOME RUSTUP_HOME
export XDG_RUNTIME_DIR="$ROOT/run"
export XDG_STATE_HOME="$ROOT/state"
export XDG_CONFIG_HOME="$ROOT/config"
export HOME="$ROOT/home"
export TACET_ISOLATED_AUDIO=1
unset PULSE_SERVER PULSE_RUNTIME_PATH PIPEWIRE_REMOTE PIPEWIRE_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS
mkdir -m 700 "$XDG_RUNTIME_DIR"
mkdir "$XDG_STATE_HOME" "$XDG_CONFIG_HOME" "$HOME"

PIDS=""
cleanup() {
    for pid in $PIDS; do kill "$pid" 2>/dev/null || true; done
    wait 2>/dev/null || true
    rm -rf "$ROOT"
}
trap cleanup EXIT INT TERM

pipewire >"$ROOT/pipewire.log" 2>&1 &
PIDS="$PIDS $!"
sleep 1
# The "policy" profile loads no device monitors, so no real hardware is opened.
wireplumber --profile policy >"$ROOT/wireplumber.log" 2>&1 &
PIDS="$PIDS $!"
pipewire-pulse >"$ROOT/pulse.log" 2>&1 &
PIDS="$PIDS $!"
sleep 2

"$@"

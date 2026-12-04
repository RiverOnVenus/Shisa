#!/usr/bin/env bash
# Regression test for Portable private-layer gating through the real user
# service manager.
#
# Run as the normal user from a terminal inside the Plasma session, after
# `cargo build --release`, with Portable 20.2 installed and passwordless sudo
# (`sudo -n`) available. It installs a temporary app under
# /usr/lib/portable/info, starts a private system bus with tests/fake-polkit,
# and drives the real Portable user service on the session bus.
#
# The sandbox is stopped with SIGKILL, so it leaves a failed
# app-portable-<id>@*.service unit and the instance directories under
# $XDG_RUNTIME_DIR that the desktop's background-app list reads. A leftover
# entry shows up as a nameless tray item even after the sandbox is gone, so
# cleanup_all removes both. See docs/subsystems/launch-gate.md.
set -u

HERE="$(cd "$(dirname "$0")/.." && pwd)"
SHISAD="$HERE/target/release/shisad"
CLI="$HERE/target/release/shisa"
FAKE="$HERE/target/release/fake-polkit"
app_id="org.shisa.PrivateLayerVerify.p$$"
app_root="/usr/lib/portable/info/$app_id"
W="${TMPDIR:-$HOME/.cache/agent-scratch}/shisa-portable-gate"
LOG="$W/shisad.log"
OUT="$W/results.txt"
ME="$(id -un)"
FAILED=0

[ -x "$SHISAD" ] && [ -x "$CLI" ] || { echo "build first: cargo build --release"; exit 1; }
[ "$(id -u)" -ne 0 ] || { echo "run as the normal user, not root"; exit 1; }
[ -x /usr/bin/portable ] || { echo "Portable is not installed"; exit 1; }
command -v kwin_wayland >/dev/null || { echo "kwin_wayland is not installed"; exit 1; }
rm -rf "$W"; mkdir -p "$W"
export LC_ALL=C
: > "$OUT"

. "$HERE/tests/lib.sh"
build_helper
[ -x "$FAKE" ] || { echo "fake polkit missing"; exit 1; }

# The portable run needs the real runtime directory: Portable talks to the
# user service manager and the session bus. Everything else stays under $W.
XDG_RUNTIME_DIR="/run/user/$(id -u)"
export XDG_RUNTIME_DIR
export HOME="$W/home" XDG_DATA_HOME="$W/home/data" XDG_CONFIG_HOME="$W/home/config"
export XDG_CACHE_HOME="$W/home/cache" XDG_STATE_HOME="$W/home/state"
export WAYLAND_DISPLAY="$W/virtual-wayland" QT_QPA_PLATFORM=wayland XDG_SESSION_TYPE=wayland
unset DISPLAY
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"
real_bus="unix:path=$XDG_RUNTIME_DIR/bus"
export PORTABLE_LOGGING=debug PORTABLE_CONF="$app_id"
run_portable() {
  DBUS_SESSION_BUS_ADDRESS="$real_bus" timeout 12 /usr/bin/portable "$@"
}

# The sandbox leaves its unit failed and keeps the instance directories that
# the desktop's background-app list reads. Only this run's app id is removed.
cleanup_app() {
  local dir name
  systemctl --user stop "app-portable-$app_id@*.service" 2>/dev/null
  systemctl --user reset-failed "app-portable-$app_id@*.service" 2>/dev/null
  rm -rf -- "$XDG_RUNTIME_DIR/portable/$app_id"
  for dir in "$XDG_RUNTIME_DIR"/.flatpak/*; do
    [ -f "$dir/info" ] || continue
    name=$(sed -n 's/^name=//p' "$dir/info" | head -1)
    [ "$name" = "$app_id" ] || continue
    rm -rf -- "$dir" "$dir-private"
  done
}

cleanup_all() {
  if [ -n "${compositor:-}" ]; then
    run_portable --quit >"$W/quit-final.log" 2>&1
    kill "$compositor" 2>/dev/null
    wait "$compositor" 2>/dev/null
  fi
  if [ -n "${BUS_PID:-}" ]; then cleanup; fi
  cleanup_app
  sudo -n rm -f -- "$app_root/bin/shisa-private-layer-probe" "$app_root/config.toml"
  sudo -n rmdir -- "$app_root/bin" "$app_root"
}
trap cleanup_all EXIT

say "== Portable private-layer launch as $ME through the real user service =="
expect 0 "create the temporary app" sudo -n mkdir -p "$app_root/bin"
expect 0 "install the private-layer target" \
  sudo -n install -m 755 /usr/bin/touch "$app_root/bin/shisa-private-layer-probe"
printf '[metadata]\nappID = "%s"\nfriendlyName = "ShisaVerify"\nstateDirectory = "shisa-private-layer-verify"\n[exec]\ntarget = "shisa-private-layer-probe"\noverlay = true\narguments = ["portable-private-layer-marker"]\n[network]\nenable = false\n[privacy]\nx11 = false\nclassicNotifications = false\npipeWire = false\n' "$app_id" > "$W/portable.toml"
expect 0 "install the Portable config" sudo -n install -m 644 "$W/portable.toml" "$app_root/config.toml"
printf '[global]\nprompt_timeout_seconds = 5\n\n[[apps]]\nid = "%s"\npaths = ["%s/bin/shisa-private-layer-probe"]\n' "$app_id" "$app_root" > "$W/user.toml"

kwin_wayland --virtual --socket "$WAYLAND_DISPLAY" --no-lockscreen > "$W/kwin.log" 2>&1 &
compositor=$!
for _ in $(seq 100); do [ -S "$WAYLAND_DISPLAY" ] && break; sleep 0.1; done
[ -S "$WAYLAND_DISPLAY" ] || { say "  FAIL  virtual KWin did not start"; exit 1; }
control deny
start_bus
start_fake
start_shisad

run_portable > "$W/denied.log" 2>&1
new_checks=$(checks)
if [ "$new_checks" -eq 1 ]; then
  say "  ok    one authentication check for the denied launch"
else
  say "  FAIL  expected 1 authentication check, saw $new_checks"
  FAILED=$((FAILED + 1))
fi
if [ -z "$(find "$HOME" -name portable-private-layer-marker -print -quit)" ]; then
  say "  ok    the target did not run"
else
  say "  FAIL  the target ran without authentication"
  FAILED=$((FAILED + 1))
fi
run_portable --quit > "$W/quit-denied.log" 2>&1

control allow
run_portable > "$W/allowed.log" 2>&1
new_checks=$(checks)
if [ "$new_checks" -eq 2 ]; then
  say "  ok    one authentication check for the approved launch"
else
  say "  FAIL  expected 2 authentication checks, saw $new_checks"
  FAILED=$((FAILED + 1))
fi
if [ -n "$(find "$HOME" -name portable-private-layer-marker -print -quit)" ]; then
  say "  ok    the target ran after authentication"
else
  say "  FAIL  the target did not run after authentication"
  FAILED=$((FAILED + 1))
fi

say "== done: $FAILED failed. logs under $W =="
cat "$LOG" >> "$OUT"
echo "results: $OUT"
exit $((FAILED > 0))

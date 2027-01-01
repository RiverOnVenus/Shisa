#!/usr/bin/env bash
# Regression test: settings changes through the bus.
#
# Covers `shisa protect`/`unprotect`, `SetOption`, the written config file and
# `shisa resolve`. Every change is authenticated on its own: a ticket does not
# stand in for it. A private dbus-daemon and tests/fake-polkit are used, so no
# real password is involved. Throwaway files live under $W, and T3 protects
# and unprotects /usr/bin/kwrite to exercise the desktop entry resolution. It
# never launches KWrite.
set -u

HERE="$(cd "$(dirname "$0")/.." && pwd)"
SHISAD="$HERE/target/release/shisad"
CLI="$HERE/target/release/shisa"
FAKE="$HERE/target/release/fake-polkit"
W="${TMPDIR:-$HOME/.cache/agent-scratch}/shisa-settings"
LOG="$W/shisad.log"
OUT="$W/results.txt"
ME="$(id -un)"
APP=org.kde.kwrite
FAILED=0

for b in "$SHISAD" "$CLI"; do
  [ -x "$b" ] || { echo "build first: cargo build --release"; exit 1; }
done
[ "$(id -u)" -ne 0 ] || { echo "run as the normal user, not root"; exit 1; }
rm -rf "$W"; mkdir -p "$W"
# The assertions below match the English interface. The saved language choice
# lives under XDG_CONFIG_HOME, so point it at the test directory and force the
# C locale instead of depending on the caller's session.
export LC_ALL=C
export XDG_CONFIG_HOME="$W/config"
mkdir -p "$XDG_CONFIG_HOME"
: > "$OUT"

. "$HERE/tests/lib.sh"
build_helper
[ -x "$FAKE" ] || { echo "fake polkit missing"; exit 1; }

cat > "$W/user.toml" <<EOF
[global]
grace_seconds = 300
prompt_timeout_seconds = 5
EOF

DEST="io.github.RiverOnVenus.Shisa"
PATH_="/io/github/RiverOnVenus/Shisa/Manager"
IFACE="io.github.RiverOnVenus.Shisa.Manager"
gcall() { gdbus call --address "$DBUS_SYSTEM_BUS_ADDRESS" --dest "$DEST" --object-path "$PATH_" --method "$IFACE.$1" "${@:2}"; }

say "== start private bus, fake polkit and shisad =="
control deny
start_bus
start_fake
trap cleanup EXIT
start_shisad

say "== T0 GetGlobalConfig reports the file =="
gcall GetGlobalConfig > "$W/global.txt" 2>&1
grep -q "'grace_seconds': <uint64 300>" "$W/global.txt" \
  && grep -q "'clear_on_screen_lock': <true>" "$W/global.txt" \
  && grep -q "'prompt_timeout_seconds': <uint64 5>" "$W/global.txt" \
  && say "  ok    300, true, 5" \
  || { say "  FAIL  unexpected answer: $(cat "$W/global.txt")"; FAILED=$((FAILED + 1)); }

say "== T1 resolve needs no authentication =="
expect 0 "shisa resolve $APP" "$CLI" resolve "$APP"
grep -q '/usr/bin/kwrite' "$OUT" && say "  ok    path resolved" \
  || { say "  FAIL  no /usr/bin/kwrite in the output"; FAILED=$((FAILED + 1)); }

say "== T2 a refused change writes nothing =="
expect 1 "protect refused by polkit" "$CLI" protect "$APP"
# The daemon keeps the config directory at 0700, so the file has to be read
# through sudo even when it does not exist yet.
if sudo test -f "$W/etc/$ME.toml" && sudo grep -q "id = \"$APP\"" "$W/etc/$ME.toml"; then
  say "  FAIL  config written without authentication"
  FAILED=$((FAILED + 1))
else
  say "  ok    no config written"
fi

say "== T3 an allowed change is written as root =="
control allow
before=$(checks)
expect 0 "protect $APP" timeout 30 "$CLI" protect "$APP"
[ "$(( $(checks) - before ))" -eq 1 ] && say "  ok    one polkit check" \
  || { say "  FAIL  expected one check"; FAILED=$((FAILED + 1)); }
if "$CLI" status > "$W/status.txt" 2>>"$OUT"; then
  say "  ok    status (rc=0)"
else
  say "  FAIL  status"; FAILED=$((FAILED + 1))
fi
grep -q "$APP" "$W/status.txt" && say "  ok    app listed" \
  || { say "  FAIL  app not listed"; FAILED=$((FAILED + 1)); }
sudo test -f "$W/etc/$ME.toml" && say "  ok    config file written" \
  || { say "  FAIL  config file missing"; FAILED=$((FAILED + 1)); }
sudo stat -c '%a %U' "$W/etc/$ME.toml" | grep -q '^600 root' && say "  ok    mode 600 owned by root" \
  || { say "  FAIL  wrong owner or mode: $(sudo stat -c '%a %U' "$W/etc/$ME.toml")"; FAILED=$((FAILED + 1)); }
sudo stat -c '%a' "$W/etc" | grep -q '^700$' && say "  ok    config directory mode 700" \
  || { say "  FAIL  wrong directory mode: $(sudo stat -c '%a' "$W/etc")"; FAILED=$((FAILED + 1)); }
sudo grep -q "id = \"$APP\"" "$W/etc/$ME.toml" && sudo grep -q '/usr/bin/kwrite' "$W/etc/$ME.toml" \
  && say "  ok    app and its path are in the file" \
  || { say "  FAIL  file content unexpected"; sudo cat "$W/etc/$ME.toml" | tee -a "$OUT"; FAILED=$((FAILED + 1)); }
tail -4 "$OUT" | grep -q "locked *$APP" && say "  ok    approving the change left no ticket" \
  || { grep -q "locked *$APP" "$W/status.txt" && say "  ok    approving the change left no ticket" \
       || { say "  FAIL  the app is unlocked after a settings change"; FAILED=$((FAILED + 1)); }; }

say "== T4 a ticket does not approve a waiting change =="
control deny "delay 8"
timeout 15 "$CLI" unprotect "$APP" >>"$OUT" 2>&1 &
WAITING=$!
sleep 1
control allow
expect 0 "unlock $APP while the change waits" unlock "$APP"
sleep 1
sudo grep -q "id = \"$APP\"" "$W/etc/$ME.toml" && say "  ok    app still protected" \
  || { say "  FAIL  the unlock approved the waiting unprotect"; FAILED=$((FAILED + 1)); }
wait $WAITING; rc=$?
[ "$rc" -ne 0 ] && say "  ok    the waiting change did not succeed (rc=$rc)" \
  || { say "  FAIL  the waiting change succeeded"; FAILED=$((FAILED + 1)); }

say "== T4b with a ticket in hand the next change still asks =="
control allow
before=$(checks)
expect 0 "unprotect $APP" timeout 30 "$CLI" unprotect "$APP"
[ "$(( $(checks) - before ))" -eq 1 ] && say "  ok    one polkit check for the change" \
  || { say "  FAIL  expected one check"; FAILED=$((FAILED + 1)); }
sudo grep -q "id = \"$APP\"" "$W/etc/$ME.toml" \
  && { say "  FAIL  app still in the file"; FAILED=$((FAILED + 1)); } \
  || say "  ok    app removed from the file"
if "$CLI" status > "$W/status.txt" 2>>"$OUT"; then
  say "  ok    status (rc=0)"
else
  say "  FAIL  status"; FAILED=$((FAILED + 1))
fi
grep -q "$APP" "$W/status.txt" \
  && { say "  FAIL  app still listed"; FAILED=$((FAILED + 1)); } \
  || say "  ok    app no longer listed"

say "== T5 SetOption follows the same rule =="
control allow
expect 0 "set the global grace" gcall SetOption "" grace_seconds "<uint64 42>"
gcall GetGlobalConfig > "$W/global.txt" 2>&1
grep -q "'grace_seconds': <uint64 42>" "$W/global.txt" && say "  ok    grace changed to 42" \
  || { say "  FAIL  unexpected answer: $(cat "$W/global.txt")"; FAILED=$((FAILED + 1)); }
control deny
gcall SetOption "" grace_seconds "<uint64 99>" >>"$OUT" 2>&1 \
  && { say "  FAIL  a refused option was written"; FAILED=$((FAILED + 1)); } \
  || say "  ok    refused option rejected"
gcall GetGlobalConfig > "$W/global.txt" 2>&1
grep -q "'grace_seconds': <uint64 42>" "$W/global.txt" && say "  ok    grace still 42" \
  || { say "  FAIL  the refused value landed: $(cat "$W/global.txt")"; FAILED=$((FAILED + 1)); }

say "== T6 notification hiding has three per-app modes =="
control allow
expect 0 "protect $APP again" timeout 30 "$CLI" protect "$APP"
expect 0 "select with_windows" gcall SetOption "$APP" notification_hiding '<"with_windows">'
gcall GetAgentSnapshot > "$W/hide.txt" 2>&1
grep -q "('$APP', false)" "$W/hide.txt" && say "  ok    the app hides with its windows" \
  || { say "  FAIL  unexpected answer: $(cat "$W/hide.txt")"; FAILED=$((FAILED + 1)); }
sudo grep -q '^hide_notifications = true$' "$W/etc/$ME.toml" && say "  ok    the mode is in the file" \
  || { say "  FAIL  mode missing from the file"; sudo cat "$W/etc/$ME.toml" | tee -a "$OUT"; FAILED=$((FAILED + 1)); }
sudo grep -q '^mute_notifications' "$W/etc/$ME.toml" \
  && { say "  FAIL  the other mode is also written"; FAILED=$((FAILED + 1)); } \
  || say "  ok    the other mode is left out"
control deny
gcall SetOption "$APP" notification_hiding '<"always">' >>"$OUT" 2>&1 \
  && { say "  FAIL  a refused mode was written"; FAILED=$((FAILED + 1)); } \
  || say "  ok    refused mode rejected"
sudo grep -q '^hide_notifications = true$' "$W/etc/$ME.toml" && say "  ok    the mode is still with_windows" \
  || { say "  FAIL  the refused mode landed"; FAILED=$((FAILED + 1)); }
control allow
expect 0 "select always" gcall SetOption "$APP" notification_hiding '<"always">'
gcall GetAgentSnapshot > "$W/hide.txt" 2>&1
grep -q "('$APP', true)" "$W/hide.txt" && say "  ok    the app hides while visible" \
  || { say "  FAIL  unexpected answer: $(cat "$W/hide.txt")"; FAILED=$((FAILED + 1)); }
sudo grep -q '^mute_notifications = true$' "$W/etc/$ME.toml" && say "  ok    the always mode is in the file" \
  || { say "  FAIL  always mode missing from the file"; sudo cat "$W/etc/$ME.toml" | tee -a "$OUT"; FAILED=$((FAILED + 1)); }
sudo grep -q '^hide_notifications' "$W/etc/$ME.toml" \
  && { say "  FAIL  the window mode is also written"; FAILED=$((FAILED + 1)); } \
  || say "  ok    the window mode is left out"
expect 0 "select off" gcall SetOption "$APP" notification_hiding '<"off">'
gcall GetAgentSnapshot > "$W/hide.txt" 2>&1
grep -q '@a(sb) \[\]' "$W/hide.txt" && say "  ok    no app is listed" \
  || { say "  FAIL  unexpected answer: $(cat "$W/hide.txt")"; FAILED=$((FAILED + 1)); }
sudo grep -qE '^(hide|mute)_notifications' "$W/etc/$ME.toml" \
  && { say "  FAIL  a default mode is still written"; FAILED=$((FAILED + 1)); } \
  || say "  ok    the default modes are left out of the file"
expect 0 "unprotect $APP" timeout 30 "$CLI" unprotect "$APP"

say "== T7 a config the daemon cannot parse is reported by status =="
# A restart is what leaves the daemon with no policy for an account whose file
# does not parse. Before this check, `shisa status` printed the same "no
# protected apps" hint it prints for an account that never configured one, so
# the user went looking for a setting instead of at the file.
stop_shisad
# The copy belongs to the invoking user, so the redirect stays outside sudo.
# shellcheck disable=SC2024
sudo cat "$W/user.toml" > "$W/attempt.txt" 2>/dev/null
printf 'unknown_key = 1\n' >> "$W/user.toml"
start_shisad
grep -q 'unknown_key' "$LOG" && say "  ok    the daemon logged the parse error" \
  || { say "  FAIL  the daemon did not reject the file"; tail -5 "$LOG" | tee -a "$OUT"; FAILED=$((FAILED + 1)); }
"$CLI" status > "$W/status.txt" 2>&1
grep -q 'could not read a configuration file' "$W/status.txt" && say "  ok    status names the unreadable config" \
  || { say "  FAIL  unexpected status: $(cat "$W/status.txt")"; FAILED=$((FAILED + 1)); }
grep -q 'no protected apps for this user' "$W/status.txt" \
  && { say "  FAIL  status still claims the account configured nothing"; FAILED=$((FAILED + 1)); } \
  || say "  ok    status does not suggest adding protection"
cp "$W/attempt.txt" "$W/user.toml"

say "== done: $FAILED failed. logs follow =="
printf -- '--- shisad ---\n' >> "$OUT"; cat "$LOG" >> "$OUT"
printf -- '--- fake polkit ---\n' >> "$OUT"; cat "$W/fake.log" >> "$OUT"
echo "results: $OUT"
exit $((FAILED > 0))

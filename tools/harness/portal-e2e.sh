#!/usr/bin/env bash
# portal-e2e.sh SCOUT_BIN: drive real file chooser dialogs and "Show in folder"
# through D-Bus on a private session bus. Exits 1 unless every dialog returns
# the expected path.
source "$(dirname "$0")/lib.sh"
BIN=$(realpath "${1:?usage: portal-e2e.sh path/to/scout}")
: "${SCOUT_XDP:?run inside nix develop, which sets SCOUT_XDP}"
start_sway
printf '%s\n' "${SCOUT_HARNESS_CONFIG:-}" > "$XDG_CONFIG_HOME/scout/scout.conf"

E=$HARNESS/portal
rm -rf "$E"
mkdir -p "$E/share/dbus-1/services" "$E/portals" "$E/files/sub"
echo "# a" > "$E/files/a.md"
echo b > "$E/files/b.txt"
echo c > "$E/files/c.md"

# The private bus starts scout and a wrapped xdg-desktop-portal on demand. The
# wrapper points the portal at scout.portal only, so the system's portal
# backends never answer.
for name in org.freedesktop.FileManager1 org.freedesktop.impl.portal.desktop.scout; do
    printf '[D-BUS Service]\nName=%s\nExec=%s --service\n' "$name" "$BIN" > "$E/share/dbus-1/services/$name.service"
done
cp "$(dirname "$BIN")/../share/xdg-desktop-portal/portals/scout.portal" "$E/portals/"
printf '[preferred]\ndefault=scout\n' > "$E/portals/scouttest-portals.conf"
cat > "$E/xdp.sh" <<EOF
#!/usr/bin/env bash
export XDG_DESKTOP_PORTAL_DIR=$E/portals XDG_CURRENT_DESKTOP=scouttest
unset NIX_XDG_DESKTOP_PORTAL_DIR
exec $SCOUT_XDP --verbose >> $OUT/xdp.log 2>&1
EOF
chmod +x "$E/xdp.sh"
printf '[D-BUS Service]\nName=org.freedesktop.portal.Desktop\nExec=%s/xdp.sh\n' "$E" \
    > "$E/share/dbus-1/services/org.freedesktop.portal.Desktop.service"
rm -f "$OUT/xdp.log"

cat > "$E/dialogs.sh" <<'EOF'
source "$LIB"
open_keyboard
# Everything on the private bus, to see what the dialogs answer.
dbus-monitor --session > "$E/bus.log" 2>&1 8>&- 9<&- &
until_true 5 test -s "$E/bus.log" || fail "dbus-monitor did not start"
# Portal paths are byte strings ("ay"); a bare b'...' in gdbus loses all but two bytes.
bytes() { printf '%s\0' "$1" | od -An -tx1 -v | tr -s ' \n' ' ' | sed 's/^ //; s/ $//; s/ /, 0x/g; s/^/[byte 0x/; s/$/]/'; }
FOLDER=$(bytes "$E/files")
# gdbus hangs up once a call returns, and the portal withdraws the dialogs of a program that has gone. An app stays,
# so these calls go through a proxy that keeps each connection open.
socat "UNIX-LISTEN:$E/proxy,fork,ignoreeof" "UNIX-CONNECT:$(sed 's/^unix:path=//; s/,.*//' <<< "$DBUS_SESSION_BUS_ADDRESS")" 8>&- 9<&- &
PROXY=$!
until_true 5 test -S "$E/proxy" || fail "the proxy did not start"
has_window() { swaymsg -t get_tree | grep -q "\"name\": \"$1"; }
no_window() { ! has_window "$1"; }
open_dialog() { # METHOD TITLE OPTIONS
    DBUS_SESSION_BUS_ADDRESS=unix:path=$E/proxy gdbus call --session -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop \
        -m "org.freedesktop.portal.FileChooser.$1" "" "$2" "$3" > /dev/null
    until_true 12 has_window "$2" || fail "no window titled $2"
    await_change 400
}
closes() { # TITLE
    until_true 5 no_window "$1" || fail "the dialog $1 is still open"
    tell settle 200 "$LIMIT" || fail "after $1: $ANSWER"
}
open_dialog OpenFile "Pick a note" "{'handle_token': <'t1'>, 'current_folder': <$FOLDER>, 'filters': <[('Markdown', [(uint32 0, '*.md')]), ('All', [(uint32 0, '*')])]>}"
shot portal-1-open
keys jj
keys -k Return
closes "Pick a note"
open_dialog SaveFile "Save report" "{'handle_token': <'t2'>, 'current_name': <'report.txt'>, 'current_folder': <$FOLDER>}"
shot portal-2-save
keys -M ctrl a -m ctrl final.txt
keys -k Return
closes "Save report"
open_dialog OpenFile "Choose folder" "{'handle_token': <'t3'>, 'directory': <true>, 'current_folder': <$FOLDER>}"
keys l
keys -M ctrl -k Return -m ctrl
closes "Choose folder"
# With the second filter, so that an answer that always names the first one shows.
open_dialog OpenFile "Find one" "{'handle_token': <'t4'>, 'current_folder': <$FOLDER>, 'filters': <[('Markdown', [(uint32 0, '*.md')]), ('All', [(uint32 0, '*')])]>}"
keys -M alt f -m alt
keys -M ctrl f -m ctrl
keys --settle 500 b.t
keys -k Return
keys -k Return
closes "Find one"
open_dialog OpenFile "Cancel me" "{'handle_token': <'t5'>}"
keys -k Escape
closes "Cancel me"
gdbus call --session -d org.freedesktop.FileManager1 -o /org/freedesktop/FileManager1 \
    -m org.freedesktop.FileManager1.ShowItems "['file://$E/files/c.md']" "" > /dev/null
until_true 12 has_window "scout — " || fail "Show in folder opened no window"
await_change 400
shot portal-3-show-in-folder
all_answered() { [ "$(answers "$E/bus.log" | wc -l)" -ge 5 ]; }
until_true 5 all_answered || fail "not every dialog was answered"
# The connections it holds have processes of their own.
pkill -P "$PROXY"
kill "$PROXY"
echo "FAILED=$FAILED" > "$E/result"
EOF
mark_log
LIB=$(dirname "$0")/lib.sh
LIB=$(realpath "$LIB") E=$E OUT=$OUT XDG_DATA_DIRS=$E/share:${XDG_DATA_DIRS:-/run/current-system/sw/share} \
    dbus-run-session -- bash -c 'source "$E/dialogs.sh"' 8>&- 9<&-
# Only this run's service: others, and the user's own, may run the same binary.
SERVICES=0
for pid in $(pgrep -f -- "$BIN --service"); do
    tr '\0' '\n' < "/proc/$pid/environ" 2> /dev/null | grep -qxF "SCOUT_HARNESS_DIR=$HARNESS" || continue
    SERVICES=$((SERVICES + 1))
    kill "$pid"
done
# D-Bus starts the service again after a crash, so only the log tells.
[ "$SERVICES" = 1 ] || fail "$SERVICES services were running at the end, not 1"
service_ended() { log_since_mark | grep "terminated by signal 15" > /dev/null; }
until_true 5 service_ended || fail "scout.log doesn't say that the service was ended"
service_log=$(log_since_mark)
grep "crash:" <<< "$service_log" >&2 && fail "scout.log has a crash trace"
starts=$(grep -c "starting: mode service" <<< "$service_log")
[ "$starts" = 1 ] || fail "the service started $starts times"

# 0 is a choice, 1 cancelled by the user, 2 ended some other way. Then the
# filter that was chosen, and whether the app may write to the file.
want=$'Pick a note\t0\tMarkdown\ttrue
Save report\t0\t-\t-
Choose folder\t0\t-\ttrue
Find one\t0\tAll\ttrue
Cancel me\t1\t-\t-'
got=$(answers "$E/bus.log")
[ "$got" = "$want" ] || fail "the dialogs answered:"$'\n'"$got"
grep -q "FAILED=0" "$E/result" 2> /dev/null || FAILED=1

# The portal logs every path it hands back to the calling app.
for want in files/c.md files/final.txt files/sub files/b.txt; do
    grep -q "convert uri file://$E/$want " "$OUT/xdp.log" || fail "no dialog returned $want"
done
[ "$FAILED" = 0 ] && echo "portal-e2e: OK" || echo "portal-e2e: FAILED"
exit "$FAILED"

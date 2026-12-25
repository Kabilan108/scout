#!/usr/bin/env bash
# selftest.sh SCOUT_BIN: shows that the harness notices what it exists to
# notice. Each planted mistake must make a step fail, and the guard must refuse
# the caller's session however it is named.
source "$(dirname "$0")/lib.sh"
BIN=${1:?usage: selftest.sh path/to/scout}
LIMIT=1500
WRONG=0

# expect pass|fail WHAT CMD...: runs a step and checks its verdict.
expect() {
    local want=$1 what=$2 got=pass
    shift 2
    FAILED=0
    "$@" 2> "$RUN/verdict"
    [ "$FAILED" = 0 ] || got=fail
    if [ "$got" = "$want" ]; then
        echo "ok: $what ($got) $(head -c 200 "$RUN/verdict")"
    else
        echo "WRONG: $what: wanted $want, got $got $(cat "$RUN/verdict")"
        WRONG=1
    fi
}

start_sway
FILES=$HARNESS/selftest
mkdir -p "$FILES/a" "$FILES/b" "$FILES/c"

guard() { # DISPLAY REAL_DISPLAY: with REAL_DISPLAY as the caller's session, may DISPLAY be used?
    (
        WAYLAND_DISPLAY=$2 source "$HARNESS_SOURCE/lib.sh"
        is_private "$1" || fail "refused"
        exit "$FAILED"
    ) || FAILED=1
}
ln -sf "$(socket_file "$WAYLAND_DISPLAY")" "$RUN/link"
ln -f "$(socket_file "$WAYLAND_DISPLAY")" "$RUN/hard" 2> /dev/null
expect fail "guard: the session itself" guard "$WAYLAND_DISPLAY" "$WAYLAND_DISPLAY"
expect fail "guard: the session through a symlink" guard "$RUN/link" "$WAYLAND_DISPLAY"
[ -S "$RUN/hard" ] && expect fail "guard: the session through a hard link" guard "$RUN/hard" "$WAYLAND_DISPLAY"
expect fail "guard: no such socket" guard wayland-none "$WAYLAND_DISPLAY"
expect fail "guard: no display" guard "" ""
expect pass "guard: a private display, no session" guard "$WAYLAND_DISPLAY" ""
# With a private XDG_RUNTIME_DIR the session's name means nothing: no such socket is there.
expect pass "guard: a private display, a session elsewhere" guard "$WAYLAND_DISPLAY" wayland-elsewhere
not_ours() {
    sleep 5 &
    local answer
    answer=$("$INPUT" "$(socket_file "$WAYLAND_DISPLAY")" $! 2>&1 < /dev/null) || fail "$answer"
}
expect fail "keyboard: a compositor the harness did not start" not_ours

launch "$BIN" --no-config "$FILES"
expect pass "a key that does something" keys j
expect fail "a key that does nothing" keys -k F9
expect pass "a key declared to do nothing" keys --same -k F9
expect fail "a key wrongly declared to do nothing" keys --same j
expect pass "keys that may do nothing" keys --any -k F9
expect pass "a prompt" keys r
expect pass "a prompt whose cursor blinks holds still" shot selftest 1.5
expect fail "a blinking cursor is not a reaction" keys -k F9
expect pass "closing it" keys -k Escape
expect fail "a character the keyboard lacks" keys é
kill -STOP "$SCOUT_PID"
expect fail "keys that are lost" keys k
kill -CONT "$SCOUT_PID"
FAILED=0
quit_scout
expect fail "a window that never opens" launch sleep 3
SCOUT_PID=

# What an independent reviewer got past an earlier version.
liar() { { echo "#!$BASH"; cat; } > "$RUN/$1"; chmod +x "$RUN/$1"; }
quits() { # LIAR: a whole run that only quitting can find fault with
    launch "$RUN/$1" --no-config "$FILES"
    quit_scout
}
liar honest <<< "'$BIN' \"\$@\""
liar complains <<< "echo 'libfoo: ERROR: no such surface' >&2; '$BIN' \"\$@\""
liar chats <<< "echo 'libfoo: using the fast path' >&2; '$BIN' \"\$@\""
liar exits-42 <<< "'$BIN' \"\$@\"; exit 42"
liar crashes-and-rotates <<EOF
'$BIN' "\$@"
cd "\$XDG_STATE_HOME/scout"
echo "2026-01-01 00:00:00.000 [1] F crash: signal 11 (SIGSEGV), backtrace follows" >> scout.log
mv scout.log scout.log.1
echo "2026-01-01 00:00:00.000 [1] I exit status 0" > scout.log
EOF
expect pass "a clean exit" quits honest
expect fail "an exit status of 42" quits exits-42
expect fail "a crash that rotation moved away" quits crashes-and-rotates
expect fail "an error that only stderr has" quits complains
expect pass "other words on stderr" quits chats
launch "$BIN" --no-config "$FILES"
expect fail "a lost key after Escape" keys v -k Escape -k F9
keys --any -k Escape
expect fail "a lost key before one that works" keys -k F9 j
expect fail "a tab in the text" keys $'a\tb'
quit_scout

no_session() {
    [[ $XDG_RUNTIME_DIR == "$RUN"/* || $XDG_RUNTIME_DIR == /tmp/scout-harness.* ]] || fail "runtime folder $XDG_RUNTIME_DIR"
    [ ! -e "${DBUS_SESSION_BUS_ADDRESS#unix:path=}" ] || fail "bus $DBUS_SESSION_BUS_ADDRESS"
    [ -z "${NIRI_SOCKET:-}${DISPLAY:-}${WAYLAND_SOCKET:-}" ] || fail "a compositor's socket"
}
expect pass "nothing leads to the caller's session" no_session

# What a wait is for may come after the first try.
rm -f "${RUN:?}/late"
(sleep 0.5; echo here > "$RUN/late") &
late() { grep -q here "$RUN/late" 2> /dev/null; }
waits() { until_true 3 late || fail "gave up"; }
waits_on_a_pipe() { until_true 1 grep -q here <(cat "$RUN/late") || fail "gave up"; }
expect pass "waiting for something that comes later" waits
expect fail "waiting on a pipe, which is empty after the first try" waits_on_a_pipe

# One dialog as dbus-monitor shows it, with what the portal passes on to the app.
bus_log() { # FILTER WRITABLE
    cat <<EOF
method call time=1.1 sender=:1.2 -> destination=:1.5 serial=53 path=/org/freedesktop/portal/desktop; interface=org.freedesktop.impl.portal.FileChooser; member=OpenFile
   object path "/org/freedesktop/portal/desktop/request/1_6/t1"
   string ""
   string ""
   string "Pick a note"
   array [
      dict entry(
         string "current_filter"
         variant             struct {
               string "Asked for"
            }
      )
   ]
method return time=1.2 sender=:1.5 -> destination=:1.2 serial=23 reply_serial=53
   uint32 0
   array [
      dict entry(
         string "current_filter"
         variant             struct {
               string "$1"
               array [
                  struct {
                     uint32 0
                     string "*.md"
                  }
               ]
            }
      )
      dict entry(
         string "writable"
         variant             boolean $2
      )
   ]
EOF
}
answer_is() { # FILTER WRITABLE
    bus_log "$1" "$2" > "$RUN/bus.log"
    [ "$(answers "$RUN/bus.log")" = $'Pick a note\t0\tMarkdown\ttrue' ] || fail "$(answers "$RUN/bus.log")"
}
expect pass "a dialog's answer" answer_is Markdown true
expect fail "a dialog that names another filter" answer_is All true
expect fail "a dialog that forbids writing" answer_is Markdown false

# A service that dies after its first dialog, which D-Bus starts again.
if [ -n "${SCOUT_INSTALLED:-}" ]; then
    mkdir -p "$RUN/prefix/bin"
    ln -sfn "$(realpath "$(dirname "$SCOUT_INSTALLED")/../share")" "$RUN/prefix/share"
    rm -f "${RUN:?}/died"
    liar prefix/bin/scout <<EOF
if [ -e "$RUN/died" ]; then exec '$SCOUT_INSTALLED' "\$@"; fi
'$SCOUT_INSTALLED' "\$@" &
until grep -q "file chooser accepted" "\$XDG_STATE_HOME/scout/scout.log"; do sleep 0.1; done
sleep 0.3
touch "$RUN/died"
kill -SEGV \$!
wait
EOF
    dies() {
        SCOUT_HARNESS_DIR=$HARNESS/dies "$HARNESS_SOURCE/portal-e2e.sh" "$RUN/prefix/bin/scout" 2>&1 | grep -E "FAIL:|crash:" >&2
        [ "${PIPESTATUS[0]}" = 0 ] || FAILED=1
    }
    expect fail "a service that crashes between dialogs" dies
else
    echo "skipped: a service that crashes between dialogs; set SCOUT_INSTALLED to an installed scout"
fi
[ "$WRONG" = 0 ] && echo "selftest: OK" || echo "selftest: FAILED"
exit "$WRONG"

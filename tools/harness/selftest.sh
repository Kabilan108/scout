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
[ "$WRONG" = 0 ] && echo "selftest: OK" || echo "selftest: FAILED"
exit "$WRONG"

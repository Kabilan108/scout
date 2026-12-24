# Sourced by the harness scripts. Runs scout inside a headless sway that only
# the harness sees, with XDG dirs of its own, so the user's session, config,
# state and trash stay untouched.
set -u

HARNESS=${SCOUT_HARNESS_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/scout-harness}
OUT=${HARNESS:?}/out
# Files that change during a run, away from folders scout shows.
RUN=$HARNESS/run
FAILED=0
# How long to wait for the screen to react, in ms. Raise it on a busy machine.
LIMIT=${SCOUT_HARNESS_LIMIT:-8000}
HARNESS_SOURCE=$(dirname "$(realpath "${BASH_SOURCE[0]}")")

fail() {
    echo "FAIL: $*" >&2
    FAILED=1
}

refuse() {
    echo "harness: $*; refusing to run" >&2
    exit 1
}

# socket_file DISPLAY: the file behind a WAYLAND_DISPLAY value.
socket_file() {
    case $1 in
        "") ;;
        /*) realpath -m -- "$1" ;;
        *) [ -n "${XDG_RUNTIME_DIR:-}" ] && realpath -m -- "$XDG_RUNTIME_DIR/$1" ;;
    esac
}

# The caller's own session, by path and by inode, so another name for the same
# socket is recognised. A display whose socket doesn't exist is no session.
REAL_SOCKET=$(socket_file "${WAYLAND_DISPLAY:-}")
[ -S "$REAL_SOCKET" ] || REAL_SOCKET=
REAL_INODE=$([ -n "$REAL_SOCKET" ] && stat -Lc %d:%i -- "$REAL_SOCKET")

# is_private DISPLAY: true if it names a live socket other than the caller's session.
is_private() {
    local socket
    socket=$(socket_file "$1")
    [ -S "$socket" ] || return 1
    [ -z "$REAL_SOCKET" ] || { [ "$socket" != "$REAL_SOCKET" ] && [ "$(stat -Lc %d:%i -- "$socket")" != "$REAL_INODE" ]; }
}

start_sway() {
    local renderer
    case ${SCOUT_HARNESS_RENDERER:-cpu} in
        cpu)
            renderer=pixman
            export RUNE_CPU_FIRST=only
            ;;
        gpu)
            renderer=gles2
            unset RUNE_CPU_FIRST
            ;;
        *) refuse "SCOUT_HARNESS_RENDERER is cpu or gpu" ;;
    esac
    INPUT=${SCOUT_HARNESS_INPUT:-$(nix build -f "$HARNESS_SOURCE/input/default.nix" --no-link --print-out-paths)/bin/harness-input}
    [ -x "$INPUT" ] || refuse "no harness-input at $INPUT"
    # Pinned, since XDG_CACHE_HOME changes below and child scripts source this file.
    export SCOUT_HARNESS_DIR=$HARNESS
    mkdir -p "$OUT" "$RUN"
    rm -f "${RUN:?}/wl" "${RUN:?}/sock" "${RUN:?}/keys" "${RUN:?}/answers"
    cat > "$RUN/sway.conf" <<CONF
output HEADLESS-1 resolution 1280x800 scale 1
default_border none
gaps inner 0
exec sh -c 'echo \$WAYLAND_DISPLAY > "$RUN/wl"; echo \$SWAYSOCK > "$RUN/sock"'
CONF
    WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=$renderer WAYLAND_DISPLAY= DISPLAY= \
        sway -V -c "$RUN/sway.conf" > "$RUN/sway.log" 2>&1 &
    SWAY_PID=$!
    trap stop_sway EXIT
    until_true 10 test -s "$RUN/sock"
    WAYLAND_DISPLAY=$(cat "$RUN/wl" 2> /dev/null || true)
    SWAYSOCK=$(cat "$RUN/sock" 2> /dev/null || true)
    export WAYLAND_DISPLAY SWAYSOCK
    unset DISPLAY
    is_private "$WAYLAND_DISPLAY" && swaymsg -t get_version > /dev/null 2>&1 ||
        refuse "headless sway did not start, or its socket is the real session's"
    if [ "$renderer" = gles2 ]; then
        grep -q "GL renderer:" "$RUN/sway.log" && ! grep -qiE "GL renderer:.*(llvmpipe|softpipe|swrast)" "$RUN/sway.log" ||
            refuse "sway has no GPU (see $RUN/sway.log)"
    fi
    # One keyboard for the whole run. It connects only if the socket belongs to
    # the sway started above, and quits when the last script closes the pipe.
    mkfifo "$RUN/keys" "$RUN/answers"
    "$INPUT" "$(socket_file "$WAYLAND_DISPLAY")" "$SWAY_PID" < "$RUN/keys" > "$RUN/answers" 2> "$RUN/input.log" &
    open_keyboard
    answered || refuse "$ANSWER"
    export XDG_CONFIG_HOME=$HARNESS/xdg/config XDG_STATE_HOME=$HARNESS/xdg/state
    export XDG_DATA_HOME=$HARNESS/xdg/data XDG_CACHE_HOME=$HARNESS/xdg/cache
    rm -rf "${HARNESS:?}/xdg"
    mkdir -p "$XDG_CONFIG_HOME/scout" "$XDG_STATE_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
}

stop_sway() {
    [ -n "${SCOUT_PID:-}" ] && kill "$SCOUT_PID" 2> /dev/null
    exec 8>&- 9<&-
    [ -n "${SWAY_PID:-}" ] && kill "$SWAY_PID" 2> /dev/null && wait "$SWAY_PID" 2> /dev/null
}

# until_true SECONDS CMD...: retry CMD until it succeeds.
until_true() {
    local tries=$(($1 * 10))
    shift
    for _ in $(seq "$tries"); do
        "$@" && return 0
        sleep 0.1
    done
    return 1
}

# open_keyboard: once per script: start_sway does it, and so must a child script
# that sources this file. Close descriptors 8 and 9 for programs that may outlive
# the script, or the keyboard outlives it too.
open_keyboard() {
    exec 8> "$RUN/keys" 9< "$RUN/answers"
}

# answered: waits for the reply to a command, and puts the reason for a failure in ANSWER.
answered() {
    local state reason
    if ! IFS=$'\t' read -r -t $((LIMIT / 1000 * 3 + 30)) -u 9 state reason; then
        ANSWER="no answer from harness-input: $(tail -n 1 "$RUN/input.log")"
        return 1
    fi
    ANSWER=$reason
    [ "$state" = ok ]
}

# tell FIELDS...: one command for harness-input; see input/src/main.rs.
tell() {
    local IFS=$'\t'
    printf '%s\n' "$*" >&8
    answered
}

# launch [--settle MS] BIN [ARGS...]: start scout and wait for its window; its
# pid lands in SCOUT_PID. "--settle 0" is for a window that never holds still.
launch() {
    local settle=500
    if [ "$1" = --settle ]; then
        settle=$2
        shift 2
    fi
    LOG_LINES=$(cat "$XDG_STATE_HOME/scout/scout.log" 2> /dev/null | wc -l)
    "$@" >> "$OUT/scout.stderr" 2>&1 8>&- 9<&- &
    SCOUT_PID=$!
    tell change "$settle" $((LIMIT * 2)) || fail "launch $*: $ANSWER"
    kill -0 "$SCOUT_PID" 2> /dev/null || fail "scout exited at startup (see $XDG_STATE_HOME/scout/scout.log)"
}

# keys [--same|--any] [--settle MS] ARGS...: type, then wait until the screen has
# changed and held still for MS (250). Fails if it never changes.
#   --same  the screen must not change within MS (600), for a key that does nothing
#   --any   it may or may not change
# ARGS are wtype's: -k KEY, -M MOD (hold), -m MOD (let go), -s MS (pause), or
# text. A run of keys goes in one word ("vjj"); separate words get a space typed
# between them, and Space is a scout key.
keys() {
    local expect=change settle=
    while :; do
        case $1 in
            --same) expect=same ;;
            --any) expect=any ;;
            --settle)
                settle=$2
                shift
                ;;
            *) break ;;
        esac
        shift
    done
    [ -n "$settle" ] || settle=$([ "$expect" = same ] && echo 600 || echo 250)
    tell keys "$expect" "$settle" "$LIMIT" "$@" || fail "keys $*: $ANSWER"
}

# await_change [SETTLE_MS]: wait for something the last keys set off to finish.
await_change() {
    tell change "${1:-250}" "$LIMIT" || fail "await_change: $ANSWER"
}

milliseconds() { awk -v s="$1" 'BEGIN { print int(s * 1000) }'; }

# keys_during SECONDS NAME ARGS...: send the start of a key sequence, screenshot
# once the screen has held still for SECONDS, then cancel the sequence with Escape.
keys_during() {
    local settle name=$2
    settle=$(milliseconds "$1")
    shift 2
    keys --settle "$settle" "$@"
    shot "$name" 0
    keys -k Escape
}

# shot NAME [SECONDS]: screenshot to $OUT/NAME.png once the screen has held still
# for SECONDS (0.3); 0 takes it at once.
shot() {
    local settle
    settle=$(milliseconds "${2:-0.3}")
    # An older run's picture must not pass for this one's.
    rm -f "${OUT:?}/${1:?}.png"
    if [ "$settle" -gt 0 ]; then
        tell settle "$settle" "$LIMIT" || fail "shot $1: $ANSWER"
    fi
    grim "$OUT/$1.png" || fail "shot $1: grim failed"
}

scout_is_gone() { ! kill -0 "$SCOUT_PID" 2> /dev/null; }

# quit_scout: Ctrl-q, then check the log for a clean exit and no crash.
quit_scout() {
    keys --any --settle 0 -M ctrl q -m ctrl
    if ! until_true 5 scout_is_gone; then
        fail "scout still running after Ctrl-q"
        kill "$SCOUT_PID"
    fi
    wait "$SCOUT_PID" 2> /dev/null
    tell settle 100 "$LIMIT" || fail "quit_scout: $ANSWER"
    local run
    run=$(tail -n +$((LOG_LINES + 1)) "$XDG_STATE_HOME/scout/scout.log")
    grep -q "crash:" <<< "$run" && fail "scout.log has a crash trace"
    grep -q "exit status 0" <<< "$run" || fail "scout.log has no clean exit"
    SCOUT_PID=
}

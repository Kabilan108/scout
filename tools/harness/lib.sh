# Sourced by the harness scripts. Runs scout inside a headless sway that only
# the harness sees, with XDG dirs of its own, so the user's session, config,
# state and trash stay untouched.
set -u

HARNESS=${SCOUT_HARNESS_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/scout-harness}
OUT=$HARNESS/out
FAILED=0
REAL_WAYLAND=${WAYLAND_DISPLAY:-}

fail() {
    echo "FAIL: $*" >&2
    FAILED=1
}

start_sway() {
    # Pinned, since XDG_CACHE_HOME changes below and child scripts source this file.
    export SCOUT_HARNESS_DIR=$HARNESS
    mkdir -p "$HARNESS" "$OUT"
    rm -f "$HARNESS/wl" "$HARNESS/sock"
    cat > "$HARNESS/sway.conf" <<EOF
output HEADLESS-1 resolution 1280x800 scale 1
default_border none
gaps inner 0
exec sh -c 'echo \$WAYLAND_DISPLAY > $HARNESS/wl; echo \$SWAYSOCK > $HARNESS/sock'
EOF
    WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman WAYLAND_DISPLAY= DISPLAY= \
        sway -c "$HARNESS/sway.conf" > "$HARNESS/sway.log" 2>&1 &
    SWAY_PID=$!
    for _ in $(seq 50); do
        [ -s "$HARNESS/sock" ] && break
        sleep 0.1
    done
    WAYLAND_DISPLAY=$(cat "$HARNESS/wl" 2>/dev/null || true)
    SWAYSOCK=$(cat "$HARNESS/sock" 2>/dev/null || true)
    export WAYLAND_DISPLAY SWAYSOCK
    unset DISPLAY
    if [ -z "$WAYLAND_DISPLAY" ] || [ "$WAYLAND_DISPLAY" = "$REAL_WAYLAND" ] ||
        ! swaymsg -t get_version > /dev/null 2>&1; then
        echo "harness: headless sway did not start; refusing to run against the real session" >&2
        kill "$SWAY_PID" 2> /dev/null
        exit 1
    fi
    # An idle virtual keyboard for the whole run. Without one, each wtype session
    # adds the seat's keyboard and takes it away again, and a scout busy for longer
    # than the session never sees its keys. 4000000 ms is the longest wtype sleeps.
    wtype -s 4000000 &
    KEYBOARD_PID=$!
    export XDG_CONFIG_HOME=$HARNESS/xdg/config XDG_STATE_HOME=$HARNESS/xdg/state
    export XDG_DATA_HOME=$HARNESS/xdg/data XDG_CACHE_HOME=$HARNESS/xdg/cache
    [ -n "${SCOUT_FONTS:-}" ] && export FONTCONFIG_FILE=$SCOUT_FONTS
    rm -rf "$HARNESS/xdg"
    mkdir -p "$XDG_CONFIG_HOME/scout" "$XDG_STATE_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
    trap stop_sway EXIT
}

stop_sway() {
    [ -n "${SCOUT_PID:-}" ] && kill "$SCOUT_PID" 2> /dev/null
    kill "$KEYBOARD_PID" "$SWAY_PID" 2> /dev/null
}

# launch BIN [ARGS...]: start scout in the background, wait for its window, and
# give the preview time to load; its pid lands in SCOUT_PID. A loaded machine
# can take seconds to start it, and keys sent before the window are lost.
launch() {
    LOG_LINES=$(cat "$XDG_STATE_HOME/scout/scout.log" 2> /dev/null | wc -l)
    "$@" >> "$OUT/scout.stderr" 2>&1 &
    SCOUT_PID=$!
    local start=${EPOCHREALTIME/[.,]/} ms
    until swaymsg -t get_tree | grep -q "\"pid\": $SCOUT_PID,"; do
        if ! kill -0 "$SCOUT_PID" 2> /dev/null; then
            fail "scout exited at startup (see $XDG_STATE_HOME/scout/scout.log)"
            return
        fi
        if ((${EPOCHREALTIME/[.,]/} - start >= 30000000)); then
            fail "scout showed no window 30 s after launch"
            kill "$SCOUT_PID"
            wait "$SCOUT_PID" 2> /dev/null
            return
        fi
        sleep 0.1
    done
    ms=$(((${EPOCHREALTIME/[.,]/} - start) / 1000))
    ((ms > 1000)) && echo "note: scout took $((ms / 1000)).$((ms % 1000 / 100)) s to show its window" >&2
    sleep 2.5
    kill -0 "$SCOUT_PID" 2> /dev/null || fail "scout exited at startup (see $XDG_STATE_HOME/scout/scout.log)"
}

# keys ARGS...: one wtype session. A run of keys goes in one word ("vjj");
# separate words get a space typed between them, and Space is a scout key.
# Pending prefix keys stay pending after the session, so screenshot a
# which-key popup with keys_during, which cancels them after.
keys() {
    wtype -s 400 "$@" -s 200
}

# keys_during SECONDS NAME ARGS...: send keys, screenshot after SECONDS, then
# cancel what they left pending with Escape. Leave Escape out of ARGS.
keys_during() {
    local delay=$1 name=$2
    shift 2
    wtype -s 400 "$@" -s 2000 &
    local typing=$!
    sleep "$delay"
    shot "$name" 0
    wait "$typing"
    keys -k Escape
}

# shot NAME [DELAY]: screenshot the headless output to $OUT/NAME.png.
shot() {
    sleep "${2:-0.6}"
    grim "$OUT/$1.png"
}

# quit_scout: Ctrl-q, then check the log for a clean exit and no crash. A
# loaded machine can take a few seconds to quit; a hang still fails.
quit_scout() {
    keys -M ctrl q -m ctrl
    local start=${EPOCHREALTIME/[.,]/} ms
    while kill -0 "$SCOUT_PID" 2> /dev/null && ((${EPOCHREALTIME/[.,]/} - start < 10000000)); do
        sleep 0.1
    done
    ms=$(((${EPOCHREALTIME/[.,]/} - start) / 1000))
    if kill -0 "$SCOUT_PID" 2> /dev/null; then
        fail "scout still running 10 s after Ctrl-q"
        kill "$SCOUT_PID"
        # Gone before the next launch, which would otherwise wait on its state lock.
        wait "$SCOUT_PID" 2> /dev/null
    elif ((ms > 1000)); then
        echo "note: scout took $((ms / 1000)).$((ms % 1000 / 100)) s to quit" >&2
    fi
    local run
    run=$(tail -n +$((LOG_LINES + 1)) "$XDG_STATE_HOME/scout/scout.log")
    grep -q "crash:" <<< "$run" && fail "scout.log has a crash trace"
    grep -q "exit status 0" <<< "$run" || fail "scout.log has no clean exit"
    SCOUT_PID=
}

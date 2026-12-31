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
            # Rune only looks for drivers in the first 32 folders, and a dev shell lists more. It then loads every
            # driver there is, and the ones for other cards print errors.
            [ ! -d /run/opengl-driver/share/vulkan ] ||
                export XDG_DATA_DIRS=/run/opengl-driver/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}
            ;;
        *) refuse "SCOUT_HARNESS_RENDERER is cpu or gpu" ;;
    esac
    INPUT=${SCOUT_HARNESS_INPUT:-$(nix build -f "$HARNESS_SOURCE/input/default.nix" --no-link --print-out-paths)/bin/harness-input}
    [ -x "$INPUT" ] || refuse "no harness-input at $INPUT"
    leave_session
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
    until_true 40 test -s "$RUN/sock"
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
    [ -n "${SCOUT_FONTS:-}" ] && export FONTCONFIG_FILE=$SCOUT_FONTS
    rm -rf "${HARNESS:?}/xdg"
    mkdir -p "$XDG_CONFIG_HOME/scout" "$XDG_STATE_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
}

# leave_session: from here on nothing in the environment leads to the caller's
# compositor, session bus or runtime folder. The bus address names a socket that
# doesn't exist, since without one libraries would go looking for a bus.
leave_session() {
    RUNTIME=$RUN/runtime
    # A socket's path can't be longer than 107 bytes.
    [ ${#RUNTIME} -le 70 ] || RUNTIME=$(mktemp -d /tmp/scout-harness.XXXXXX)
    mkdir -p "$RUNTIME"
    chmod 700 "$RUNTIME"
    export XDG_RUNTIME_DIR=$RUNTIME DBUS_SESSION_BUS_ADDRESS=unix:path=$RUNTIME/no-bus
    unset WAYLAND_DISPLAY WAYLAND_SOCKET DISPLAY XAUTHORITY SWAYSOCK I3SOCK NIRI_SOCKET HYPRLAND_INSTANCE_SIGNATURE \
        DESKTOP_STARTUP_ID XDG_ACTIVATION_TOKEN
}

stop_sway() {
    [ -n "${SCOUT_PID:-}" ] && kill "$SCOUT_PID" 2> /dev/null
    exec 8>&- 9<&-
    [ -n "${SWAY_PID:-}" ] && kill "$SWAY_PID" 2> /dev/null && wait "$SWAY_PID" 2> /dev/null
    [ -n "${RUNTIME:-}" ] && rm -rf "${RUNTIME:?}"
}

# until_true SECONDS CMD...: retry CMD until it succeeds.
# CMD is run again each time, but a <(...) in it isn't: it would be empty after the
# first try. Pass a function instead.
until_true() {
    local tries=$(($1 * 10))
    shift
    if [[ " $* " == *" /dev/fd/"* || " $* " == *" /proc/self/fd/"* ]]; then
        fail "until_true $*: a pipe can only be read once"
        return 1
    fi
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
    local field IFS=$'\t'
    for field; do
        case $field in
            *$'\t'* | *$'\n'*)
                ANSWER="can't type a tab or a line break as text: use -k Tab or -k Return"
                return 1
                ;;
        esac
    done
    printf '%s\n' "$*" >&8
    answered
}

# mark_log, then log_since_mark: what was logged in between, through one rotation.
mark_log() {
    LOG=$XDG_STATE_HOME/scout/scout.log
    LOG_FILE=$(stat -c %i -- "$LOG" 2> /dev/null)
    LOG_BYTES=$(stat -c %s -- "$LOG" 2> /dev/null || echo 0)
    STDERR_BYTES=$(stat -c %s -- "$OUT/scout.stderr" 2> /dev/null || echo 0)
}
log_since_mark() {
    if [ -z "$LOG_FILE" ]; then
        cat "$LOG.1" "$LOG" 2> /dev/null
    elif [ "$(stat -c %i -- "$LOG" 2> /dev/null)" = "$LOG_FILE" ]; then
        tail -c +$((LOG_BYTES + 1)) "$LOG"
    elif [ "$(stat -c %i -- "$LOG.1" 2> /dev/null)" = "$LOG_FILE" ]; then
        tail -c +$((LOG_BYTES + 1)) "$LOG.1"
        cat "$LOG"
    else
        echo "crash: unknown, since scout.log rotated twice"
    fi
}

# stray_errors: what sounds like an error on scout's stderr since mark_log and isn't
# in the log, which gets everything scout itself reports. Libraries print here.
stray_errors() {
    tail -c +$((STDERR_BYTES + 1)) "$OUT/scout.stderr" 2> /dev/null |
        grep -aiE "error|warning|critical|panick|fatal|fail|abort|assert|can'?t |cannot|could not|unable to|invalid|overflow" |
        grep -avxFf <(log_since_mark)
}

# launch [--settle MS] BIN [ARGS...]: start scout and wait for its window; its
# pid lands in SCOUT_PID. "--settle 0" is for a window that never holds still.
launch() {
    local settle=500
    if [ "$1" = --settle ]; then
        settle=$2
        shift 2
    fi
    mark_log
    "$@" >> "$OUT/scout.stderr" 2>&1 8>&- 9<&- &
    SCOUT_PID=$!
    tell change "$settle" $((LIMIT * 2)) || fail "launch $*: $ANSWER"
    kill -0 "$SCOUT_PID" 2> /dev/null || fail "scout exited at startup (see $XDG_STATE_HOME/scout/scout.log)"
}

# keys [--same|--any] [--settle MS] ARGS...: type key by key, waiting for each to
# change the screen, then until it has held still for MS (250). Fails at the first
# key that changes nothing.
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

# quit_scout: Ctrl-q, then check the exit status, the log for a clean exit and no
# crash, and stderr for errors that aren't in the log.
quit_scout() {
    keys --any --settle 0 -M ctrl q -m ctrl
    # Saving the session waits for the disk, which a busy machine can hold up for long.
    if ! until_true 30 scout_is_gone; then
        fail "scout still running after Ctrl-q"
        kill "$SCOUT_PID"
    fi
    wait "$SCOUT_PID" 2> /dev/null
    local status=$?
    [ "$status" = 0 ] || fail "scout exited with $status"
    tell settle 100 "$LIMIT" || fail "quit_scout: $ANSWER"
    local run
    run=$(log_since_mark)
    grep -q "crash:" <<< "$run" && fail "scout.log has a crash trace"
    grep -q "exit status 0" <<< "$run" || fail "scout.log has no clean exit"
    run=$(stray_errors) && fail "on stderr, but not in scout.log:"$'\n'"$run"
    SCOUT_PID=
}

# answers BUS_LOG: what each dialog the portal asked scout for answered, in order,
# from what dbus-monitor printed: "title<Tab>response<Tab>current_filter<Tab>writable",
# with "-" for what the answer leaves out.
answers() {
    awk '
        function finish() {
            if (code != "") print title[reply] "\t" code "\t" filter "\t" writable
            call = reply = code = key = ""
            filter = writable = "-"
        }
        BEGIN { finish() }
        /^(method|signal|error)/ { finish() }
        /^method call/ && /interface=org.freedesktop.impl.portal.FileChooser;/ {
            match($0, /sender=[^ ]+/); sender = substr($0, RSTART + 7, RLENGTH - 7)
            match($0, / serial=[0-9]+/); call = sender " " substr($0, RSTART + 8, RLENGTH - 8)
            strings = 0
        }
        /^(method return|error)/ {
            match($0, /destination=[^ ]+/); to = substr($0, RSTART + 12, RLENGTH - 12)
            match($0, /reply_serial=[0-9]+/); reply = to " " substr($0, RSTART + 13, RLENGTH - 13)
            if (!(reply in title)) reply = ""
            else if (/^error/) code = "error"
        }
        # Of the arguments (handle, app, parent window, title, options), the title is the third string.
        call != "" && /^   string "/ && ++strings == 3 { title[call] = text() }
        reply != "" && /^   uint32 / { code = $2 }
        # The keys of the results are indented by nine, their values by more.
        reply != "" && /^         string "/ { key = text(); next }
        reply != "" && key == "current_filter" && filter == "-" && /string "/ { filter = text() }
        reply != "" && key == "writable" && /boolean/ { writable = $NF }
        function text(  line) { line = $0; sub(/^ *(variant *)?string "/, "", line); sub(/"$/, "", line); return line }
        END { finish() }
    ' "$1"
}

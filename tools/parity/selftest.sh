#!/usr/bin/env bash
# selftest.sh QTKEYS QTFILEOPS: shows that each comparison catches a difference.
# The Qt programs are compared with themselves, then with copies that lie a
# little. PARITY names the parity binary. Run inside `nix develop`.
set -u
PARITY=${PARITY:?the parity binary}
QTKEYS=$(realpath "$1") QTFILEOPS=$(realpath "$2")
cd "$(dirname "$0")" || exit 2
DIR=$(mktemp -d)
trap 'rm -rf "${DIR:?}"' EXIT
WRONG=0
SH=$(realpath "$(command -v bash)") SED=$(realpath "$(command -v sed)") TOOLS=$(realpath "$(command -v touch)") OTHER=$(realpath "$(command -v grep)")
RUNTIME=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}

# liar NAME < BODY: a program that is allowed to run the real ones and a few tools.
liar() { { echo "#!$SH"; cat; } > "$DIR/$1"; chmod +x "$DIR/$1"; }
ALLOW=(--allow-exec "$SED" --allow-exec "$TOOLS" --allow-exec "$QTKEYS" --allow-exec "$QTFILEOPS")

# expect STATUS TEXT WHAT CMD...: the exit status, and TEXT somewhere in the
# output. Checks run side by side; `verdicts` waits for them and prints them in order.
CHECKS=0
expect() {
    CHECKS=$((CHECKS + 1))
    [ "$(jobs -rp | wc -l)" -lt 6 ] || wait -n
    check "$DIR/check-$CHECKS" "$@" > "$DIR/check-$CHECKS.verdict" 2>&1 &
}
check() {
    local out=$1 want=$2 text=$3 what=$4 status
    shift 4
    "$@" > "$out" 2>&1
    status=$?
    if [ "$status" != "$want" ] || ! grep -qF -- "$text" "$out"; then
        echo "WRONG: $what: exit $status, wanted $want and \"$text\""
        head -c 1500 "$out"
    elif grep -F "is there" "$out" | grep -qv "other is there"; then
        echo "WRONG: $what: $(grep -m1 "is there" "$out")"
    else
        echo "ok: $what: $(grep -m1 -F -- "$text" "$out" | cut -c1-230)"
    fi
}
verdicts() {
    wait
    for n in $(seq "$CHECKS"); do
        cat "$DIR/check-$n.verdict"
        grep -q "^ok: " "$DIR/check-$n.verdict" || WRONG=1
    done
}

fileops() { "$PARITY" fileops "${ALLOW[@]}" "$QTFILEOPS" "$DIR/$1" "fileops/$2.json"; }
keys() { "$PARITY" keys "${ALLOW[@]}" "$QTKEYS" "$DIR/$1" "keys/$2.json"; }

liar honest-files <<< "exec '$QTFILEOPS' \"\$@\""
liar wrong-time <<< "'$QTFILEOPS' \"\$@\" && '$TOOLS' --coreutils-prog=touch -d 2020-01-01 \"\$HOME/files/to/src/a/one.txt\""
liar wrong-mode <<< "'$QTFILEOPS' \"\$@\" && '$TOOLS' --coreutils-prog=chmod 644 \"\$HOME/files/to/src/a/one.txt\""
liar loses-link <<< "'$QTFILEOPS' \"\$@\" && cd \"\$HOME/files/src\" && '$TOOLS' --coreutils-prog=rm 'pair too' && '$TOOLS' --coreutils-prog=cp -p pair 'pair too'"
liar leaves-staging <<< "'$QTFILEOPS' \"\$@\" && echo x > \"\$HOME/files/to/.src.scout-partial-00000000\""
liar wrong-origin <<< "'$QTFILEOPS' \"\$@\" && '$SED' -i 's|^Path=.*/a\$|Path=/elsewhere/a|' \"\$HOME/.local/share/Trash/info/a.trashinfo\""
liar old-date <<< "'$QTFILEOPS' \"\$@\" && '$SED' -i 's/^DeletionDate=.*/DeletionDate=1970-01-01T00:00:00/' \"\$HOME/.local/share/Trash/info/a.trashinfo\""
liar no-date <<< "'$QTFILEOPS' \"\$@\" && '$SED' -i -E 's/^(DeletionDate=....)-../\\1-99/' \"\$HOME/.local/share/Trash/info/a.trashinfo\""
liar never-cancels <<< "'$SED' -E 's/,\"cancel_at_bytes\":[0-9]+//g; s/\"cancel_at_bytes\":[0-9]+,//g' \"\$1\" > \"\$TMPDIR/list\" && exec '$QTFILEOPS' \"\$TMPDIR/list\" \"\$2\""
liar wrong-words <<< "'$QTFILEOPS' \"\$@\" | '$SED' 's/already exists/is there/'"
liar honest-keys <<< "exec '$QTKEYS' \"\$@\""
liar deaf <<< "'$SED' 's/{\"keys\":\"3k\"}/{\"keys\":\"2k\"}/' \"\$1\" > \"\$TMPDIR/steps\" && exec '$QTKEYS' \"\$TMPDIR/steps\" \"\$2\""
# deaf_to NAME KEYS: a scout in which KEYS do nothing.
deaf_to() { liar "$1" <<< "'$SED' 's/{\"keys\":\"$2\"}/{\"keys\":\"\"}/g' \"\$1\" > \"\$TMPDIR/steps\" && exec '$QTKEYS' \"\$TMPDIR/steps\" \"\$2\""; }
deaf_to no-J J
deaf_to no-K K
deaf_to no-zp zp
deaf_to no-zoom '<C-=>'
deaf_to no-zoom-out '<C-->'
deaf_to no-properties '<A-CR>'
deaf_to no-down '<Down>'
deaf_to no-search n
liar no-menu <<< "'$SED' 's/{\"menu\":true}/{\"keys\":\"\"}/g' \"\$1\" > \"\$TMPDIR/steps\" && exec '$QTKEYS' \"\$TMPDIR/steps\" \"\$2\""
liar scrolled-away <<< "'$QTKEYS' \"\$@\" | '$SED' -E 's/\"first_row\":[0-9]+/\"first_row\":1/'"
liar tabs-lose-marks <<< "'$QTKEYS' \"\$@\" | '$SED' -E '/\"active_tab\":0/!s/\"marks\":\[[^]]*\]/\"marks\":[]/'"
liar from-the-future <<< "'$QTKEYS' \"\$@\" | '$SED' -E 's/\"$(date -u +%Y)-(..-.. ..:..)\"/\"2999-\\1\"/g'"
liar wrong-status <<< "'$QTKEYS' \"\$@\" | '$SED' 's/1 marked/1 mark/'"
liar short <<< "'$QTKEYS' \"\$@\" | '$SED' '\$d'"
liar escapes <<< "echo x > \"\$SCOUT_PARITY_ROOT/../outside\" && echo escaped >&2; exit 9"
liar launches <<< "'$OTHER' --version && echo launched >&2; exit 9"
liar changes-modes <<< "'$TOOLS' --coreutils-prog=chmod 777 '$DIR/victim'; exit 9"
liar changes-times <<< "'$TOOLS' --coreutils-prog=touch -c -d 2001-01-01 /etc/passwd; exit 9"
liar finds-the-bus <<< "for f in '$RUNTIME' '$RUNTIME/bus' '$DIR/victim'; do [ ! -e \"\$f\" ] || echo \"\$f is there\" >&2; done; echo looked >&2; exit 9"
echo victim > "$DIR/victim"

expect 0 "1 of 1 the same" "fileops: an honest program" fileops honest-files 01-copy
expect 1 "modified: 2020-03-01" "fileops: a copy with another time" fileops wrong-time 01-copy
expect 1 "mode: 0600 in A, 0644 in B" "fileops: a copy with another mode" fileops wrong-mode 01-copy
expect 1 "hard links" "fileops: a hard link turned into a copy" fileops loses-link 01-copy
expect 1 "only in B" "fileops: a staging file left behind" fileops leaves-staging 01-copy
expect 1 "trash info" "fileops: another origin in the trash info" fileops wrong-origin 05-trash
expect 1 "not during the run" "fileops: a trash date of 1970" fileops old-date 05-trash
expect 1 "not during the run" "fileops: a trash date in month 99" fileops no-date 05-trash
expect 2 "times: operation 1 in program B, operation 2 in program B" "fileops: cancelling does nothing" fileops never-cancels 09-cancel
expect 2 "times: operation 1 in program A" "fileops: cancelling does nothing in either program" \
    "$PARITY" fileops "${ALLOW[@]}" "$DIR/never-cancels" "$DIR/never-cancels" fileops/09-cancel.json
expect 1 "operation 3" "fileops: another error text" fileops wrong-words 07-rename-all
expect 0 "1 of 1 the same" "keys: an honest program" keys honest-keys 03-jumps
expect 1 'after step 12 {"keys":"3k"}: cursor: "item03.txt" in A, "item04.txt" in B' "keys: a key that moves less" keys deaf 03-jumps
expect 1 'status: ' "keys: another status text" keys wrong-status 15-marks
expect 1 '"keys":"J"}: preview: ' "keys: J does nothing" keys no-J 29-preview-keys
expect 1 '"keys":"K"}: preview: ' "keys: K does nothing" keys no-K 29-preview-keys
expect 1 '"keys":"zp"}: preview: ' "keys: zp does nothing" keys no-zp 29-preview-keys
expect 1 '"keys":"<C-=>"}: text_size: 31 in A, 30 in B' "keys: zooming in does nothing" keys no-zoom 32-zoom
expect 1 '"keys":"<C-->"}: text_size: ' "keys: zooming out does nothing" keys no-zoom-out 32-zoom
expect 1 '"keys":"<A-CR>"}: properties: true in A, false in B' "keys: Alt-Enter does nothing" keys no-properties 30-tasks-and-properties
expect 1 'picker: ' "keys: moving in a list does nothing" keys no-down 12-find
expect 1 'first_row: ' "keys: the cursor scrolled out of sight" keys scrolled-away 03-jumps
expect 1 'marks: ' "keys: a new tab loses the marks" keys tabs-lose-marks 07-new-tabs
expect 1 'marks: ' "keys: another tab loses the marks" keys tabs-lose-marks 08-switch-tabs
expect 1 '2999-' "keys: a time in the future" keys from-the-future 25-create
expect 1 'message: ' "keys: n does nothing" keys no-search 13-search
expect 1 '{"menu":true}: ' "keys: no right-click menu" keys no-menu 36-context-menu
expect 2 "states for 24 steps" "keys: a state missing" keys short 03-jumps
expect 2 "Permission denied" "confinement: writing outside the workspace" fileops escapes 01-copy
expect 2 "Permission denied" "confinement: starting another program" fileops launches 01-copy
expect 2 "No such file or directory" "confinement: changing a mode outside" fileops changes-modes 01-copy
expect 2 "Read-only file system" "confinement: changing a time outside" fileops changes-times 01-copy
expect 2 "looked" "confinement: the runtime folder, the session bus and other files" fileops finds-the-bus 01-copy
expect 2 "not confined" "confinement: the Qt programs refuse to run without it" "$QTFILEOPS" fileops/01-copy.json /tmp/Trash

mkdir -p "$DIR/a/x" "$DIR/b/x"
echo same | tee "$DIR/a/x/f" > "$DIR/b/x/f"
touch -d 2020-01-01 "$DIR"/{a,b}/x/f "$DIR"/{a,b}/x
expect 0 "no differences" "treecmp: equal trees" "$PARITY" treecmp "$DIR/a" "$DIR/b"
cp -a "$DIR/b" "$DIR/c"
ln -s f "$DIR/c/x/$(printf 'l\377')"
touch -d 2020-01-01 "$DIR/c/x"
expect 1 '"x/l\xFF": a symlink only in B' "treecmp: a name that isn't UTF-8" "$PARITY" treecmp "$DIR/a" "$DIR/c"

verdicts
[ "$(stat -c %a "$DIR/victim")" = 644 ] || { echo "WRONG: the victim's mode changed"; WRONG=1; }
[ "$WRONG" = 0 ] && echo "selftest: OK" || echo "selftest: FAILED"
exit "$WRONG"

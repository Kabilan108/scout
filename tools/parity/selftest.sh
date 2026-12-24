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
SH=$(realpath "$(command -v bash)") SED=$(realpath "$(command -v sed)") TOOLS=$(realpath "$(command -v touch)")

# liar NAME < BODY: a program that is allowed to run the real ones and a few tools.
liar() { { echo "#!$SH"; cat; } > "$DIR/$1"; chmod +x "$DIR/$1"; }
ALLOW=(--allow-exec "$SED" --allow-exec "$TOOLS" --allow-exec "$QTKEYS" --allow-exec "$QTFILEOPS")

# expect STATUS TEXT WHAT CMD...: the exit status, and TEXT somewhere in the output.
expect() {
    local want=$1 text=$2 what=$3 status
    shift 3
    "$@" > "$DIR/out" 2>&1
    status=$?
    if [ "$status" = "$want" ] && grep -qF -- "$text" "$DIR/out"; then
        echo "ok: $what: $(grep -m1 -F -- "$text" "$DIR/out" | cut -c1-230)"
    else
        echo "WRONG: $what: exit $status, wanted $want and \"$text\""
        head -c 1500 "$DIR/out"
        WRONG=1
    fi
}
fileops() { "$PARITY" fileops "${ALLOW[@]}" "$QTFILEOPS" "$DIR/$1" "fileops/$2.json"; }
keys() { "$PARITY" keys "${ALLOW[@]}" "$QTKEYS" "$DIR/$1" "keys/$2.json"; }

liar honest-files <<< "exec '$QTFILEOPS' \"\$@\""
liar wrong-time <<< "'$QTFILEOPS' \"\$@\" && '$TOOLS' --coreutils-prog=touch -d 2020-01-01 \"\$HOME/files/to/src/a/one.txt\""
liar wrong-mode <<< "'$QTFILEOPS' \"\$@\" && '$TOOLS' --coreutils-prog=chmod 644 \"\$HOME/files/to/src/a/one.txt\""
liar loses-link <<< "'$QTFILEOPS' \"\$@\" && cd \"\$HOME/files/src\" && '$TOOLS' --coreutils-prog=rm 'pair too' && '$TOOLS' --coreutils-prog=cp -p pair 'pair too'"
liar leaves-staging <<< "'$QTFILEOPS' \"\$@\" && echo x > \"\$HOME/files/to/.src.scout-partial-00000000\""
liar wrong-origin <<< "'$QTFILEOPS' \"\$@\" && '$SED' -i 's|^Path=.*/a\$|Path=/elsewhere/a|' \"\$HOME/.local/share/Trash/info/a.trashinfo\""
liar wrong-words <<< "'$QTFILEOPS' \"\$@\" | '$SED' 's/already exists/is there/'"
liar honest-keys <<< "exec '$QTKEYS' \"\$@\""
liar deaf <<< "'$SED' 's/{\"keys\":\"3k\"}/{\"keys\":\"2k\"}/' \"\$1\" > \"\$TMPDIR/steps\" && exec '$QTKEYS' \"\$TMPDIR/steps\" \"\$2\""
liar wrong-status <<< "'$QTKEYS' \"\$@\" | '$SED' 's/1 marked/1 mark/'"
liar short <<< "'$QTKEYS' \"\$@\" | '$SED' '\$d'"
liar escapes <<< "echo x > \"\$SCOUT_PARITY_ROOT/../outside\" && echo escaped >&2; exit 9"
liar launches <<< "/run/current-system/sw/bin/ls && echo launched >&2; exit 9"

expect 0 "1 of 1 the same" "fileops: an honest program" fileops honest-files 01-copy
expect 1 "modified: 2020-03-01" "fileops: a copy with another time" fileops wrong-time 01-copy
expect 1 "mode: 0600 in A, 0644 in B" "fileops: a copy with another mode" fileops wrong-mode 01-copy
expect 1 "hard links" "fileops: a hard link turned into a copy" fileops loses-link 01-copy
expect 1 "only in B" "fileops: a staging file left behind" fileops leaves-staging 01-copy
expect 1 "trash info" "fileops: another origin in the trash info" fileops wrong-origin 05-trash
expect 1 "operation 3" "fileops: another error text" fileops wrong-words 07-rename-all
expect 0 "1 of 1 the same" "keys: an honest program" keys honest-keys 03-jumps
expect 1 'after step 4 {"keys":"3k"}: cursor: "item03.txt" in A, "item04.txt" in B' "keys: a key that moves less" keys deaf 03-jumps
expect 1 'status: ' "keys: another status text" keys wrong-status 15-marks
expect 2 "states for 16 steps" "keys: a state missing" keys short 03-jumps
expect 2 "Permission denied" "confinement: writing outside the workspace" fileops escapes 01-copy
expect 2 "Permission denied" "confinement: starting another program" fileops launches 01-copy
expect 2 "not confined" "confinement: the Qt programs refuse to run without it" "$QTFILEOPS" fileops/01-copy.json /tmp/Trash

mkdir -p "$DIR/a/x" "$DIR/b/x"
echo same | tee "$DIR/a/x/f" > "$DIR/b/x/f"
touch -d 2020-01-01 "$DIR"/{a,b}/x/f "$DIR"/{a,b}/x
expect 0 "no differences" "treecmp: equal trees" "$PARITY" treecmp "$DIR/a" "$DIR/b"
ln -s f "$DIR/b/x/$(printf 'l\377')"
touch -d 2020-01-01 "$DIR/b/x"
expect 1 '"x/l\xFF": a symlink only in B' "treecmp: a name that isn't UTF-8" "$PARITY" treecmp "$DIR/a" "$DIR/b"

[ "$WRONG" = 0 ] && echo "selftest: OK" || echo "selftest: FAILED"
exit "$WRONG"

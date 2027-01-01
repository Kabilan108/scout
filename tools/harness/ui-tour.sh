#!/usr/bin/env bash
# ui-tour.sh SCOUT_BIN [THEME...]: screenshot every surface, in the dark, light and layered
# themes or only those named, into $OUT. Exits 1 if scout crashes, fails to start,
# exits uncleanly, or a step leaves the screen as it was.
source "$(dirname "$0")/lib.sh"
BIN=${1:?usage: ui-tour.sh path/to/scout [theme...]}
shift
[ $# -gt 0 ] || set -- dark light layered
start_sway

# A folder with something for every preview kind.
TREE=$HARNESS/tree
rm -rf "$TREE"
mkdir -p "$TREE/folder/inner" "$TREE/moving" "$TREE/notes"
for i in $(seq 40); do echo "/* block $i"; echo "still a comment */ int x$i = $i;"; done > "$TREE/code.cpp"
printf '# Notes\n\nSome *markdown* with a list:\n\n- one\n- two\n' > "$TREE/notes/today.md"
printf 'plain text\n' > "$TREE/readme.txt"
head -c 512 /dev/urandom > "$TREE/blob.bin"
grim "$TREE/picture.png"
cat > "$TREE/paper.pdf" << 'PDF'
%PDF-1.4
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R
  /Resources << /Font << /F1 5 0 R >> >> >> endobj
4 0 obj << >> stream
BT /F1 28 Tf 40 90 Td (PDF page one) Tj ET
endstream endobj
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj
6 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 7 0 R
  /Resources << /Font << /F1 5 0 R >> >> >> endobj
7 0 obj << >> stream
BT /F1 28 Tf 40 90 Td (PDF page two) Tj ET
endstream endobj
trailer << /Root 1 0 R >>
%%EOF
PDF
# Black strokes on a transparent background, 24x24: shows the checkerboard and
# that small SVGs are drawn at the pane's size.
printf '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><path d="M4 20 L12 4 L20 20 Z" stroke="#000" stroke-width="1.5" fill="none"/></svg>\n' > "$TREE/icon.svg"
# Two 8x8 frames, red then blue, looping. In a folder of its own, since a preview
# that never holds still would stop the steps that pass it.
printf '\x47\x49\x46\x38\x39\x61\x08\x00\x08\x00\xf0\x00\x00\xff\x00\x00\x00\x00\x00\x21\xff\x0b\x4e\x45\x54\x53\x43\x41\x50\x45\x32\x2e\x30\x03\x01\x00\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x80\x00\x00\xff\x00\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x3b' > "$TREE/moving/blink.gif"

# Pictures of one color each, to hold j over. PPMs, which Qt reads without a plugin.
PICTURES=$HARNESS/pictures
rm -rf "$PICTURES"
mkdir -p "$PICTURES"
for i in $(seq 0 29); do
    rgb=$(printf '\\x%02x\\x%02x\\x%02x' $((40 + i % 4 * 60)) $((40 + i / 4 % 4 * 60)) $((220 - i * 6)))
    { printf 'P6\n1000 1000\n255\n'; LC_ALL=C yes "$(printf "$rgb")" | LC_ALL=C tr -d '\n' | head -c 3000000; } > "$PICTURES/$(printf '%02d' "$i").ppm"
done

printf '#!/bin/sh\nsleep 3\necho https://example.com/shared\n' > "$HARNESS/share-ok"
printf '#!/bin/sh\necho "connecting to nas.example" >&2\necho "upload failed: connection to nas.example timed out after 30 seconds, check that the server is reachable" >&2\nexit 1\n' > "$HARNESS/share-fail"
chmod +x "$HARNESS/share-ok" "$HARNESS/share-fail"

# gif_frames A B: two shots that differ, and the first picture again, which only
# an animation that loops gives.
gif_frames() {
    # The window opens before the preview starts to play. And Rune begins on the CPU, whose
    # text is a hair different, so a picture from before it changes to the GPU never comes back.
    for _ in 1 2 3; do
        sleep 1
        shot "$1" 0
        for _ in $(seq 40); do
            shot "$2" 0
            cmp -s "$OUT/$1.png" "$OUT/$2.png" || break
        done
        for _ in $(seq 40); do
            shot gif-again 0
            cmp -s "$OUT/$1.png" "$OUT/gif-again.png" && ! cmp -s "$OUT/$1.png" "$OUT/$2.png" && return
        done
    done
    fail "the GIF isn't playing"
}

tour() {
    local theme=$1
    printf 'set theme %s\n%s\n' "$theme" "${SCOUT_HARNESS_CONFIG:-}" > "$XDG_CONFIG_HOME/scout/scout.conf"
    launch "$BIN" "$TREE/code.cpp"
    shot "$theme-01-text-preview"
    keys gg
    shot "$theme-02-folder"
    keys -M ctrl k -m ctrl
    shot "$theme-03-palette"
    keys hidden
    shot "$theme-04-palette-query"
    keys -k BackSpace -k BackSpace -k BackSpace -k BackSpace -k BackSpace -k BackSpace zzzq
    shot "$theme-05-palette-empty"
    keys -k Escape -M ctrl f -m ctrl
    keys --settle 500 tod
    shot "$theme-06-find"
    keys -k Escape /o
    shot "$theme-07-search"
    keys -k Escape -M alt -k Return -m alt
    shot "$theme-08-properties-shelf"
    keys -M alt -k Return -m alt
    keys_during 1.2 "$theme-09-whichkey" g
    keys vjj
    shot "$theme-10-visual"
    keys -k Escape -k Escape w
    shot "$theme-11-tasks"
    keys -k Escape -M ctrl k -m ctrl "show key" -k Return
    shot "$theme-12-keymap"
    keys -k Escape
    quit_scout
    launch "$BIN" "$TREE/paper.pdf"
    shot "$theme-13-pdf-preview" 1
    keys J
    shot "$theme-14-pdf-page-two" 1
    quit_scout
    launch "$BIN" "$TREE/icon.svg"
    shot "$theme-15-svg-checkerboard"
    quit_scout
    launch --settle 0 "$BIN" "$TREE/moving/blink.gif"
    gif_frames "$theme-16-gif-frame-a" "$theme-17-gif-frame-b"
    quit_scout
    # j held down: pictures follow the cursor, and the last one stays until the next is there.
    launch "$BIN" "$PICTURES/00.ppm"
    wtype -P j -s 1600 -p j &
    local holding=$!
    sleep 0.9
    shot "$theme-21-held-j-a" 0
    sleep 0.25
    shot "$theme-22-held-j-b" 0
    sleep 0.25
    shot "$theme-23-held-j-c" 0
    wait "$holding"
    shot "$theme-24-held-j-released" 1
    local -a held=("$OUT/$theme"-2[1-4]-held-j-*.png)
    [ "$(sha256sum "${held[@]}" | cut -d' ' -f1 | sort -u | wc -l)" = 4 ] || fail "the screen stood still while j was held"
    quit_scout
    cat >> "$XDG_CONFIG_HOME/scout/scout.conf" <<EOF
action share 'Share on PageBin' --files-only --copy-output $HARNESS/share-ok
action nas 'Send to NAS' $HARNESS/share-fail
map bs run-action share
map bn run-action nas
EOF
    launch "$BIN" "$TREE/readme.txt"
    keys bs
    shot "$theme-18-action-running" 0
    await_change
    shot "$theme-19-action-done" 0
    keys --settle 1000 bn
    shot "$theme-20-action-failed"
    keys -k Escape
    quit_scout
}

for theme in "$@"; do tour "$theme"; done
for theme in "$@"; do ls "$OUT/$theme"-*.png; done
[ "$FAILED" = 0 ] && echo "ui-tour: OK" || echo "ui-tour: FAILED"
exit "$FAILED"

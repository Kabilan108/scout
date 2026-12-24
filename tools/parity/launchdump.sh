#!/usr/bin/env bash
# launchdump.sh BUILD_DIR: rewrites the golden files launchdump.cpp answers for,
# with a pinned environment. Run inside `nix develop` after building the
# launchdump target.
set -eu
bin=$(realpath "$1/launchdump")
cd "$(dirname "$0")/../.."
data=${SCOUT_MIME_DIR:?set it to shared-mime-info/share}
scratch=$(mktemp -d)
trap 'chmod -R u+rwX "$scratch"; rm -rf "$scratch"' EXIT
mkdir -p "$scratch/data/mime/packages" "$scratch/tmp"
cp tools/parity/layered-types.xml "$scratch/data/mime/packages/"
"$data/../bin/update-mime-database" "$scratch/data/mime"
dump() { # TOPIC DATA_HOME [ARG]
    env -i PATH=/nonexistent HOME=/home/you LC_ALL=C.UTF-8 TZ=UTC QT_QPA_PLATFORM=offscreen TMPDIR="$scratch/tmp" \
        QT_PLUGIN_PATH="${QT_PLUGIN_PATH:-}" XDG_CONFIG_HOME=/nonexistent XDG_DATA_HOME="$2" \
        XDG_DATA_DIRS="$data" "$bin" "$1" "${@:3}" > "$scratch/$1.json"
    mv "$scratch/$1.json" "rust/golden/$1.json"
}
dump mime_content /nonexistent
dump mime_layers "$scratch/data" "$scratch/data/mime"
dump launch_urls /nonexistent
dump failure_output /nonexistent
dump pastes /nonexistent
dump downloads /nonexistent
dump start_failures /nonexistent
dump associations /nonexistent "$data"

#!/usr/bin/env bash
# dump.sh BUILD_DIR: rewrites rust/golden from the Qt build, with a pinned
# environment. Run inside `nix develop` after building the qtdump target.
set -eu
bin=$(realpath "$1/qtdump")
cd "$(dirname "$0")/../.."
mkdir -p rust/golden
env -i PATH=/nonexistent HOME=/home/you LC_ALL=C.UTF-8 TZ=UTC QT_QPA_PLATFORM=offscreen \
    QT_PLUGIN_PATH="${QT_PLUGIN_PATH:-}" XDG_CONFIG_HOME=/nonexistent XDG_DATA_HOME=/nonexistent \
    XDG_DATA_DIRS="${SCOUT_MIME_DIR:?set it to shared-mime-info/share}" "$bin" rust/golden

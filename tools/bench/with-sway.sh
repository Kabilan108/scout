#!/usr/bin/env bash
# with-sway.sh CMD...: runs CMD in the harness's private headless sway, with its keyboard on descriptors 8 and 9.
source "$(dirname "$0")/../harness/lib.sh"
start_sway
export SWAY_PID RUN OUT
"$@"

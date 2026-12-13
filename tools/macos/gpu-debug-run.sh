#!/bin/bash
# Preserve the game's exit status while saving all stdout/stderr alongside
# automatic Metal snapshots. Only used when ./macbox.sh --gpu-debug is set.
set -o pipefail

if [ "$#" -lt 3 ]; then
    echo "usage: gpu-debug-run.sh <bundle> <run-script> <run-args...>" >&2
    exit 2
fi

bundle="$1"
shift
run_script="$1"
shift

sh "$run_script" "$@" 2>&1 | /usr/bin/tee "$bundle/session.log"
exit "${PIPESTATUS[0]}"

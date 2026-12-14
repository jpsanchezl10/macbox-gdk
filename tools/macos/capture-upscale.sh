#!/usr/bin/env bash
# Capture the native MetalFX input/output boundary of the currently running
# --gpu-debug session. Requires MACBOX_SNAP_MFX=1 at launch.
set -euo pipefail

ROOT="${MACBOX_CAPTURE_ROOT:-$HOME/Library/Logs/macbox-gdk/graphics-debug}"
# macbox.sh names the session with its PID and execs gpu-debug-run.sh,
# which preserves that PID for the life of the game. A quiet game may stop
# updating its log for many minutes, so log age is NOT proof of inactivity.
# Choose the newest MFX-armed session whose launcher process still exists.
# Explicit MACBOX_CAPTURE_SESSION always wins.
DIR="${MACBOX_CAPTURE_SESSION:-}"
if [[ -z "$DIR" ]]; then
  shopt -s nullglob
  latest_armed=""
  for log in "$ROOT"/session-*/session.log; do
    grep -q 'mfx_boundary=true' "$log" || continue
    candidate=${log%/session.log}
    latest_armed="$candidate"
    pid=${candidate##*-}
    if [[ "$pid" =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null; then
      DIR="$candidate"
    fi
  done
  if [[ -z "$DIR" && -n "$latest_armed" ]]; then
    # A custom launcher may not preserve the normal macbox.sh PID.
    # Try the most recent armed session rather than falsely rejecting it;
    # the manual trigger's completion check will detect an inactive game.
    DIR="$latest_armed"
    echo "WARNING: session process could not be confirmed; attempting capture in $DIR" >&2
  fi
fi
if [[ -z "$DIR" || ! -f "$DIR/session.log" ]]; then
  echo "No MetalFX-enabled graphics-debug session found in $ROOT." >&2
  echo "Use MACBOX_CAPTURE_SESSION=/exact/session/path to select one." >&2
  exit 1
fi
if ! grep -q 'mfx_boundary=true' "$DIR/session.log"; then
  echo "Selected session is not MetalFX-enabled: $DIR" >&2
  exit 1
fi

echo "Using session: $DIR"
rm -f "$DIR/done"
touch "$DIR/go"

complete=0
for ((i=0; i<300; i++)); do
  if [[ -s "$DIR/done" ]]; then
    complete=1
    break
  fi
  sleep 0.2
done
if [[ "$complete" != 1 ]]; then
  echo "Capture not completed. The game must be running and rendering." >&2
  tail -25 "$DIR/session.log" >&2
  exit 1
fi

SNAP=$(tr '\\' '/' < "$DIR/done" | tail -1 | awk -F/ '{print $NF}')
case "$SNAP" in
  metal-snap-*) ;;
  *) echo "Unexpected snapshot name: $SNAP" >&2; exit 1 ;;
esac
if [[ ! -s "$DIR/$SNAP/summary.txt" ]]; then
  echo "Snapshot directory is incomplete: $DIR/$SNAP" >&2
  exit 1
fi

OUT="$HOME/Desktop/macbox-upscale-boundary.zip"
rm -f "$OUT"
(cd "$DIR" && zip -qr "$OUT" "$SNAP" session.log README.txt)

if grep -q '^=== METALFX UPSCALE BOUNDARY ===' "$DIR/$SNAP/summary.txt"; then
  echo "MFX input/output evidence captured."
else
  echo "WARNING: no MetalFX dispatch was recorded in this frame."
  echo "Make a new manual capture while gameplay is rendering the artifact."
fi
echo "Capture: $SNAP"
echo "Upload this file: $OUT"
ls -lh "$OUT"

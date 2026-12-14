#!/usr/bin/env bash
# Capture the native MetalFX input/output boundary of the currently running
# --gpu-debug session. Requires MACBOX_SNAP_MFX=1 at launch.
set -euo pipefail

ROOT="$HOME/Library/Logs/macbox-gdk/graphics-debug"
# Newer session directories can belong to dead or unrelated game instances.
# Choose a recently *written* log that actually armed the MFX probe instead.
# An optional explicit directory overrides discovery for unusual setups.
DIR="${MACBOX_CAPTURE_SESSION:-}"
if [[ -z "$DIR" ]]; then
  now=$(date +%s)
  newest=0
  shopt -s nullglob
  for log in "$ROOT"/session-*/session.log; do
    grep -q 'mfx_boundary=true' "$log" || continue
    modified=$(stat -f %m "$log" 2>/dev/null || echo 0)
    age=$((now - modified))
    if (( age >= 0 && age < 120 && modified > newest )); then
      newest=$modified
      DIR=${log%/session.log}
    fi
  done
fi
if [[ -z "$DIR" || ! -f "$DIR/session.log" ]]; then
  echo "No active MetalFX-enabled graphics session was found." >&2
  echo "You can select the directory explicitly with MACBOX_CAPTURE_SESSION=/path/to/session." >&2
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

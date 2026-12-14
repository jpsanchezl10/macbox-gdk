#!/usr/bin/env bash
# Capture the native MetalFX input/output boundary of the currently running
# --gpu-debug session. Requires MACBOX_SNAP_MFX=1 at launch.
set -euo pipefail

ROOT="${MACBOX_CAPTURE_ROOT:-$HOME/Library/Logs/macbox-gdk/graphics-debug}"
DIR="${MACBOX_CAPTURE_SESSION:-}"
MODE="${1:-}"
case "$MODE" in
  ""|--list|--probe) ;;
  *) echo "Usage: bash tools/macos/capture-upscale.sh [--list|--probe]" >&2; exit 2 ;;
esac

# The launch-time capture.meta is authoritative. Older sessions can only be
# identified by an optional runtime startup message in session.log.
armed() {
  local candidate="$1"
  if [[ -f "$candidate/capture.meta" ]]; then
    grep -qx 'mfx_boundary=true' "$candidate/capture.meta"
  else
    [[ -f "$candidate/session.log" ]] &&
      grep -q 'mfx_boundary=true' "$candidate/session.log"
  fi
}
disabled() {
  local candidate="$1"
  [[ -f "$candidate/capture.meta" ]] &&
    grep -qx 'mfx_boundary=false' "$candidate/capture.meta"
}
session_pid() {
  local candidate="$1" pid=""
  if [[ -f "$candidate/capture.meta" ]]; then
    pid=$(sed -n 's/^launcher_pid=//p' "$candidate/capture.meta" | head -n 1)
  fi
  [[ -n "$pid" ]] || pid="${candidate##*-}"
  if [[ "$pid" =~ ^[0-9]+$ ]]; then printf '%s\n' "$pid"; fi
}
live_session() {
  local pid=""
  pid=$(session_pid "$1")
  [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null
}
describe_session() {
  local candidate="$1" state="unverified (legacy)" active="launcher PID absent; game unknown"
  if armed "$candidate"; then state="MFX requested"; fi
  if disabled "$candidate"; then state="MFX disabled"; fi
  if live_session "$candidate"; then active="launcher PID running"; fi
  printf '  %s [%s; %s]\n' "$candidate" "$state" "$active"
}
shopt -s nullglob
# This session PID is the launch shell PID, NOT guaranteed to be the Wine
# game PID. It can exit while the game keeps running. Only a responsive
# go/done capture handshake establishes that the snapshot collector is alive.
verified_live=""
verified_latest=""
legacy_live=""
legacy_latest=""
seen=0
# Timestamped names sort from oldest to newest.
for candidate in "$ROOT"/session-*; do
  [[ -d "$candidate" ]] || continue
  [[ -f "$candidate/README.txt" || -f "$candidate/session.log" || -f "$candidate/capture.meta" ]] || continue
  seen=$((seen + 1))
  if armed "$candidate"; then
    verified_latest="$candidate"
    if live_session "$candidate"; then verified_live="$candidate"; fi
  elif ! disabled "$candidate"; then
    legacy_latest="$candidate"
    if live_session "$candidate"; then legacy_live="$candidate"; fi
  fi
done

if [[ "$MODE" == "--list" ]]; then
  echo "Graphics-debug sessions in $ROOT:"
  if (( seen == 0 )); then
    echo "  (none; --gpu-debug may not have been enabled)"
  else
    for candidate in "$ROOT"/session-*; do
      [[ -d "$candidate" ]] || continue
      [[ -f "$candidate/README.txt" || -f "$candidate/session.log" || -f "$candidate/capture.meta" ]] || continue
      describe_session "$candidate"
    done
  fi
  exit 0
fi

if [[ -z "$DIR" ]]; then
  # Prefer MFX-enabled sessions; a live launcher is helpful but not required.
  DIR="${verified_live:-${verified_latest:-${legacy_live:-$legacy_latest}}}"
fi
if [[ -z "$DIR" || ! -d "$DIR" ]]; then
  echo "No suitable MetalFX graphics-debug session found in $ROOT." >&2
  echo "Run 'bash tools/macos/capture-upscale.sh --list' to inspect sessions." >&2
  echo "Launch with MACBOX_SNAP_MFX=1 and ./macbox.sh --gpu-debug." >&2
  echo "For a custom directory, set MACBOX_CAPTURE_SESSION=/exact/session/path." >&2
  exit 1
fi
if disabled "$DIR"; then
  echo "MFX capture was disabled for session: $DIR" >&2
  echo "Restart with MACBOX_SNAP_MFX=1 and --gpu-debug." >&2
  exit 1
fi
if ! armed "$DIR"; then
  echo "WARNING: legacy session has no verified MetalFX capture marker." >&2
  echo "Attempting a trigger; a completed snapshot will confirm whether the MFX boundary was captured." >&2
fi
if ! live_session "$DIR"; then
  echo "NOTICE: launcher PID is absent; the Wine game may still be running." >&2
  echo "Attempting the capture handshake to check whether the collector responds." >&2
fi
echo "Using session: $DIR"
if [[ "$MODE" == "--probe" ]]; then exit 0; fi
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
  if [[ -f "$DIR/session.log" ]]; then
    tail -25 "$DIR/session.log" >&2
  else
    echo "No session.log in $DIR; inspect game launch output." >&2
  fi
  exit 1
fi

SNAP=$(tr '\\' '/' < "$DIR/done" | tail -1 | awk -F/ '{print $NF}')
case "$SNAP" in
  metal-snap-*|d3d12-snap-*) ;;
  *) echo "Unexpected snapshot name: $SNAP" >&2; exit 1 ;;
esac
if [[ ! -s "$DIR/$SNAP/summary.txt" ]]; then
  echo "Snapshot directory is incomplete: $DIR/$SNAP" >&2
  exit 1
fi

OUT="$HOME/Desktop/macbox-upscale-boundary.zip"
rm -f "$OUT"
items=("$SNAP")
for file in session.log README.txt capture.meta; do
  [[ ! -f "$DIR/$file" ]] || items+=("$file")
done
(cd "$DIR" && zip -qr "$OUT" "${items[@]}")

STATUS=$(sed -n 's/^capture_status=\\([^ ]*\\).*/\\1/p' "$DIR/$SNAP/summary.txt" | tail -1)
case "$STATUS" in
  complete)
    echo "Capture status: COMPLETE for the selected pass window and filters."
    ;;
  partial)
    echo "WARNING: capture status PARTIAL. Do not treat missing inputs or skipped passes as clean."
    grep '^capture_skipped ' "$DIR/$SNAP/summary.txt" | head -12 || true
    grep '^late_readback=' "$DIR/$SNAP/summary.txt" || true
    ;;
  *)
    echo "WARNING: capture completeness is UNKNOWN (missing status marker)."
    ;;
esac
if grep -q '^=== METALFX UPSCALE BOUNDARY ===' "$DIR/$SNAP/summary.txt"; then
  if grep -q 'enqueued=false' "$DIR/$SNAP/summary.txt"; then
    echo "WARNING: some MetalFX input/output resources could not be captured."
  else
    echo "MetalFX dispatch and available input/output resources were recorded."
  fi
else
  echo "WARNING: no MetalFX dispatch was recorded in this capture."
fi
echo "Capture: $SNAP"
echo "Upload this file: $OUT"
ls -lh "$OUT"

# Automatic Graphics Debug Capture

Use **`./macbox.sh --gpu-debug`** to begin recording diagnostic evidence **when the
game starts**. No manual `go` trigger, screenshot timing, or extra terminal is
required. This is an opt-in debugging mode; normal launches are unaffected.

```sh
cd ~/macbox-gdk
./macbox.sh --gpu-debug --fg --stats 2 --log info
```

`--fg` is optional. `--gpu-debug` never changes frame-generation or texture
rendering settings. You can use `--no-fg` to diagnose the original rendered
frames without MetalFX interpolation.

## Artifacts and limits

Each launch creates a **fresh** folder outside the checkout, e.g.:

```text
~/Library/Logs/macbox-gdk/graphics-debug/session-20261213-151500-12345/
  README.txt
  session.log
  metal-snap-001-f.../
    summary.txt
    present.png
    shadow-*.png
    pass-*.png
    buf-*.bin
  metal-snap-002-f.../
    ...
```

The runner captures complete startup/runtime stdout and stderr in
`session.log`. Metal's per-present trace is enabled, including command-list
activity, pipeline requests, submission timing and archive information. The
existing statistics logger is enabled at level 2 unless `--stats` explicitly
overrides it.

The existing frame-snapshot state machine automatically captures a snapshot
after **90 presented frames** and once per **450 additional presented frames**,
up to **48 automatic captures per session**. These are **frame counts, not
seconds**: their wall-clock spacing depends on the game's FPS, and snapshots
may cause brief stalls. Default matched shader passes are compute pipelines
(`cs:`); all existing shadow and trace diagnostics are enabled. Individual
texture and buffer readbacks still obey the snapshot subsystem's per-frame
caps.

To change cadence/limits only when needed:

```sh
MACBOX_SNAP_AUTO_EVERY=240 MACBOX_SNAP_AUTO_MAX=24 ./macbox.sh --gpu-debug
```

The hard limit is **120 automatically triggered snapshots per session**.
Once the limit is reached, `session.log` and frame telemetry continue.
Manual snapshots remain possible with `touch <session-folder>/go`. A new
launch creates a new session and resets the automatic count.

All snapshot settings are read once at game startup. Set the flag **before
launching**. Turning it on in another Terminal later does not enable it for
an already-running process.

## After playing

Find the newest session directory:

```sh
ls -td ~/Library/Logs/macbox-gdk/graphics-debug/session-* | head -1
```

Upload `README.txt`, `session.log`, and the `summary.txt`/`present.png`
and `pass-*.png` files from interesting `metal-snap-*` directories. If
those are insufficient, package the full session folder to preserve all
available artifacts. Correlate `frame=...` IDs in snapshot summaries with
`frame=...` in the log.

**Limitations:** This is sampled GPU diagnostic capture, **not continuous
gameplay video** or a guaranteed deterministic GPU replay. A short flicker
between samples may not be recorded. `--gpu-debug` also does not identify
a broken shader automatically; it provides evidence for code-level
investigation. Detailed per-frame logging and readbacks increase CPU, GPU,
memory, and disk use. Captures can contain title assets, rendered imagery,
local file paths, and sensitive in-game content; review before sharing.

The existing heavyweight frame replay recorder is separate
(`MACBOX_RECORD`; see [replay.md](replay.md)); it has a different set of
capabilities and substantial memory/disk overhead.

See [frame-snapshots.md](frame-snapshots.md) for manual triggers and advanced
pass filters (`MACBOX_SNAP_PIPES=cs:,ps:` captures more pass types at
significantly higher cost).

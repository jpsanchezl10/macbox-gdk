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

## Physical texture remake continuity audit (source-only, Dec 14 2026)

Branch: `fix/metal-scene-color-tile-corruption`. Source implementation is
**not** a verified fix for the game's 128x128 scene-color artifact. The game,
Metal bridge and regression tests have not been run for these changes.

### Replacement triggers in `texture_of`

The cache key combines title memory layout and compressed view class; it is
**not** a D3D12 resource-object ID. A cached allocation is physically remade
when either the requested `MTLTextureUsage` needs bits the old allocation
lacks, or a finer mip is requested / arrives in newly wrapped title memory.
Different resources placed at the same address can reuse the same key, so a
remake alone never proves that GPU-only data belongs to the new resource.
A different key produces a separate allocation, not this replacement path.
Creating/rendering a target does not prove its pixels have been written.

### Verified source invariant and correction

The old path allocated a new private Metal texture, installed it in the cache,
marked the prior backing evicted, and refreshed descriptors without copying
the old GPU-only pixels. This can lose valid produced contents even when the
same D3D12 resource merely needs more usage flags.

A **conservative, opt-in-by-eligibility** preservation path now uses the
existing `Stream::copy_texture` blit, the established upload FIFO and
GPU-late descriptor writes. It is eligible only if **all** are true:

- The source and replacement are physically compatible single-sample
  uncompressed 2D/2D-array textures, with identical native/console formats,
  dimensions, layers, and mip range.
- The old texture has a completed-frame GPU-write mark (not just a
  render-target/UAV creation flag).
- The sole observed logical D3D12 owner matches, and the live resource
  registry confirms no other registered texture overlapping the complete
  allocation footprint, including placed aliases never bound to Metal.
- The source has no recorded, submitted or bindless users holding another
  Arc, and no current-frame write. A chained remake while migration is
  outstanding is rejected rather than silently overwriting the only copy.

The GPU-to-GPU copies go after prepared CPU texture uploads and before
`take_late` writes the replacement resource ID to descriptor heaps. The
existing FIFO submit queue preserves ordering. Both physical allocations are
held in the upload staging guard until the GPU completion serial is paid.
The new private backing remains classified GPU-written (never reuploaded
from stale title memory). If command submission is rejected, the copy
migration is requeued rather than reported as complete; the descriptor
publication failure path remains a risk, below.

### Regression coverage added (not executed)

- `gpu_content_preservation_rejects_aliases_and_inflight_writers`: pure
  safety predicate for ownership, stale/unknown GPU writes, current-frame
  writes, outstanding Arcs and live descriptor slots.
- `gpu_content_replacement_requires_no_live_overlapping_texture_alias`:
  actual D3D12 resource registry, same-address placed aliases, and
  different-start overlapping placements.
- `compatible_gpu_texture_remake_encodes_ordered_copy_and_keeps_both_allocations`:
  rejects incompatible physical layouts, verifies the blit + barrier
  command stream and old/new GPU-resource retention; on real Metal, seeds
  the source, submits migration, reads back the new texture, and compares
  every pixel with no intermediate CPU wait.
- `replacement_descriptor_is_never_published_before_its_gpu_copy`:
  GPU-late descriptor policy, old entry remaining visible until the
  deferred write completes, and unchanged ordinary-descriptor fast path.

### Unresolved risks / intentionally excluded cases

1. GPU-written finer-mip promotions, 3D/MSAA/compressed/format-changing
   remakes, dynamic/bindless UAV writes without an attributable
   `written` timestamp, and existing in-flight/recorded work do not
   qualify for the safe copy path. They still need specific preservation
   and queue-order contracts before any data migration.
2. `TEXTURES_AT` tracks live registered D3D12 textures; overlap with a
   buffer alias, an unregistered mapping, or an externally reused console
   address may be invisible. Hence this is conservative but **not** proof
   of global logical ownership.
3. A rejected Metal submission requeues the pixel copy, but the existing
   GPU-late descriptor `Published` bookkeeping may treat rejected
   publication as retired. Precise retry of those descriptor words must
   be audited before claiming recovery is complete. Likewise GPU errors
   discovered **after** a successful CPU-side submit are not correlated to
   the individual migration's completion token here.
4. Multiple threads can record/submit lists while a texture is replaced.
   The strong-Arc guard excludes known in-flight holders but does not
   constitute a cross-queue GPU hazard or memory-alias proof.
5. No change to global Metal barriers, texture trimming/detiling, MetalFX,
   or general render-target allocation policy was made.

**Owner validation:** Review/build this branch first, then run the game's
original camera/material scenario. The image artifact remains unresolved
until a real game test shows otherwise; do not merge into `dev` on source
evidence alone.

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


## Investigating persistent rectangular image tiles (MetalFX boundary capture)

A full-frame screenshot does **not** establish whether the problem starts in
material rendering, a render-target copy, MetalFX temporal reconstruction,
or frame generation. Enable the opt-in native upscale-boundary readbacks:

```sh
cd ~/macbox-gdk
MACBOX_SNAP_MFX=1 MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

`MACBOX_SNAP_MFX=1` is deliberately **off by default**, because GPU
readbacks and raw HDR snapshots are expensive. It captures at most **one**
upscale dispatch during a triggered frame, independently of
`MACBOX_SNAP_PIPES`. `MACBOX_SNAP_AUTO_EVERY=0` disables automatic
snapshots for this targeted test; new `--gpu-debug` launches also default to manual capture only (`AUTO_EVERY=0`).

While the artifacts are on screen, run this **single command** in a
second Terminal; it selects the correct session, triggers a capture and
packages the matching snapshot and log:

```sh
cd ~/macbox-gdk
bash tools/macos/capture-upscale.sh
```

Upload `~/Desktop/macbox-upscale-boundary.zip`. The helper warns if
the session was not started with MFX boundary capture or if the
selected frame contained no upscale dispatch.

Alternatively, the equivalent manual sequence is:

```sh
DIR=$(ls -td "$HOME"/Library/Logs/macbox-gdk/graphics-debug/session-* | head -1)
rm -f "$DIR/done"
touch "$DIR/go"
for i in {1..300}; do
  [ -s "$DIR/done" ] && break
  sleep 0.2
done
if [ -s "$DIR/done" ]; then
  SNAP=$(tr '\\' '/' < "$DIR/done" | tail -1 | awk -F/ '{print $NF}')
  (cd "$DIR" && zip -qr "$HOME/Desktop/macbox-upscale-boundary.zip" "$SNAP" session.log)
  echo "Saved: $HOME/Desktop/macbox-upscale-boundary.zip"
else
  echo "Capture did not complete; inspect $DIR/session.log"
fi
```

In the resulting `summary.txt`, look for
`=== METALFX UPSCALE BOUNDARY ===`. The `mfx-`-tagged captures have
explicitly named roles:

- `mfx-color-before`: GPU-visible input color immediately before upscaling.
- `mfx-depth-before`, `mfx-motion-before`: depth and motion inputs, if supplied.
- `mfx-exposure-before`, `mfx-reactive-before`: optional inputs, if supplied.
- `mfx-output-after`: destination immediately after the upscale command.

Every successfully captured role has a PNG approximation plus a bounded
`.raw` file containing the original padded GPU download bytes (up to
32 MiB per role), which is important for floating-point/HDR and motion
data. The summary records the row pitch, dimensions, formats, scale,
jitter, requested mode, flags, and `enqueued=false` when a format or allocation cannot
be read. Do not interpret absent or unsupported inputs as zero-valued
textures.

**Interpretation:** If tile artifacts are already present in
`mfx-color-before`, investigate the earlier render/copy/texture path.
If they first appear in `mfx-output-after`, investigate MetalFX inputs,
history/reset, motion/depth scaling and output handling. If neither has
the defects but `present.png` does, investigate the subsequent
render-target/presentation path. These are hypotheses until the actual
images are compared. The native boundary capture does not modify scaling,
history, frame generation, or shader behavior.

Raw captures may include proprietary scene data; review before sharing
and keep them out of Git.


## Tracing tile-aligned corruption before MetalFX

The 2026-12-13 captured frames (5696, 5798, 10313) show tile-aligned
stale or missing *color* already present in the native MetalFX input.
The frame 10313 depth image still contains the full character silhouette
where the color has rectangular cutouts. This places the leading fault
upstream of temporal scaling, most likely in color rendering, shading,
post-processing, or resource synchronization; it does not identify a
specific faulty pass.

For the **next single-frame investigation only**, opt in to all pixel
and compute shader names along with the pre/post-upscale boundary:

```sh
cd ~/macbox-gdk
MACBOX_SNAP_PIPES='PS_,CS_' MACBOX_SNAP_MFX=1 MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

The stage-label matching also understands `ps:` and `cs:` as aliases
for Metal labels `pixel:` and `compute:`. Both previously matched no
shader labels because the literal colon was on the wrong side of the
shader prefix. `CS_,PS_` is explicit and easier to audit.

While the corrupt tiles are visible, trigger and ZIP exactly one snapshot:

```sh
cd ~/macbox-gdk
bash tools/macos/capture-upscale.sh
```

**Session discovery:** `macbox.sh --gpu-debug` now writes a
`capture.meta` file *before* launching Wine, including whether
`MACBOX_SNAP_MFX=1` was requested. The helper reads this launch-time
metadata rather than requiring the optional `mfx_boundary=true` runtime
log line. It still recognizes the old log marker and can attempt a live
pre-fix session whose metadata/log marker is missing (with an explicit
warning). In a separate Terminal you can inspect sessions without triggering
a capture:

```sh
bash tools/macos/capture-upscale.sh --list
bash tools/macos/capture-upscale.sh --probe
```

If you supplied `MACBOX_GPU_DEBUG_DIR` to place the session outside the
normal graphics-debug directory, use
`MACBOX_CAPTURE_SESSION=/absolute/path/to/that/session` with the helper.
New sessions report whether MFX was requested from the launch flags; a
requested capture does not guarantee an actual MFX dispatch occurs.

The session directory's PID identifies the **launch shell**, which may
exit before the Wine game does. A missing launcher PID is **not proof that
the game or GPU snapshot collector has stopped**. The helper first prefers
an MFX-armed session with a live launcher PID, then the most recent
MFX-armed session even if the launcher is gone; it attempts the actual
`go` / `done` capture handshake to establish whether the game is still
rendering. Sessions without launch-time metadata are lower-priority
fallbacks. The `--list` output says "launcher PID absent; game unknown",
not "stopped", for this reason. To target a specific session, use
`MACBOX_CAPTURE_SESSION=/exact/path/to/session`.

This broad shader capture is expensive and bounded. The snapshot
reserves six inline readback slots for MFX color/depth/motion/exposure/
reactive/output, even if upstream shader captures consume most other
slots. Compare early post-pass textures with `mfx-color-before` to find
the first color buffer containing the missing/stale 128-pixel tiles.
**Do not infer that a partially rendered intermediate image is corrupt
merely because it is incomplete at that point in the pass.** Capture
readbacks after a known pass boundary when determining the cause.


### Full-screen color-pass capture after diagnosing the MFX input

When the pre-upscale color already contains the 128-pixel tile artifacts,
the next step is to capture screen-sized rendering outputs without wasting
the bounded inline texture slots (48 by default; 160 absolute maximum) on unrelated small or 3D UAVs:

```sh
cd ~/macbox-gdk
MACBOX_SNAP_PIPES='PS_,CS_' MACBOX_SNAP_SCREEN_ONLY=1 \
MACBOX_SNAP_MFX=1 MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

`MACBOX_SNAP_SCREEN_ONLY=1` limits normal post-pass texture readbacks to
single-layer, two-dimensional textures at least 640x360. It does **not**
suppress the MetalFX input/output boundary textures, which may be smaller
(e.g. exposure). Shader-call metadata is still recorded.

The opt-in MFX capture no longer ends at the first Present merely because
the geometry passes ran: it continues until the first native upscale dispatch
is observed, **up to six Present events**. If no upscale is observed, the
snapshot still completes with `mfx_dispatch_seen=false` in the summary.
This avoids falsely treating a geometry-only snapshot as a complete
post-processing capture. A capture may span multiple title presentation
intervals, so correlate textures by their order and actual resource identity,
not by the assumption that they all represent a single instant.

Reproduce the corruption while the game is running, then trigger using
`bash tools/macos/capture-upscale.sh` in a second Terminal. Upload the ZIP.
These flags are for this investigation, not recommended normal-play settings.


## Diagnostic pass census and bounded late-pass capture (2026-12-13)

These source changes do **not** repair the texture artifact. They allow the
developer to identify the first actually corrupted color-producing pass before
changing texture aliasing, barriers, or GPU storage semantics. All switches
below apply only to a graphics-debug launch. Automatic snapshots now default
to off, preventing unexpected capture stalls during normal testing.

### 1. Record a low-impact census of compute and pixel passes

```sh
cd ~/macbox-gdk
git pull --ff-only origin fix/gfx-correctness-20261213
MACBOX_SNAP_MFX=1 MACBOX_SNAP_CENSUS_ONLY=1 \
MACBOX_SNAP_SHADOWS=0 MACBOX_SNAP_TRACE=none \
MACBOX_SNAP_PIPES='cs:,ps:' MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

While the visible corruption is present, use another terminal:

```sh
cd ~/macbox-gdk
bash tools/macos/capture-upscale.sh
```

In the resulting `summary.txt`, `=== MATCHED CALLS ===` enumerates
matching shader calls with their **recording** ordinal and shader identity.
`capture_mode=census_only` means ordinary shader-pass GPU textures were
deliberately not read back; `capture_status=partial` is expected. MFX
input/output evidence is still attempted when requested. Census ordinals
are not guaranteed GPU submission order and may change across launches.

### 2. Capture the relevant late-pass window

Relauch the same problem scene after selecting a modest matching ordinal
window based on the census; the example ordinals below are illustrative,
not predetermined values for any game:

```sh
MACBOX_SNAP_MFX=1 MACBOX_SNAP_CENSUS_ONLY=0 \
MACBOX_SNAP_PIPES='cs:,ps:' MACBOX_SNAP_SCREEN_ONLY=1 \
MACBOX_SNAP_SHADOWS=0 MACBOX_SNAP_TRACE=none \
MACBOX_SNAP_CALL_START=100 MACBOX_SNAP_CALL_END=140 \
MACBOX_SNAP_MAX_TEX=48 MACBOX_SNAP_MAX_MIB=192 \
MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

Trigger using `bash tools/macos/capture-upscale.sh`. Examine
`pass-*.png` alongside `mfx-color-before`, and correlate
`pass_ord`, shader hash, source physical resource ID, mip, format and
the bounded `RECENT TEXTURE PHYSICAL REMAKES` ledger. Refine the
ordinal range if the first suspect stage is not included. The MFX
boundary has reserved headroom independent of the ordinary shader range.

The summary reports `capture_status=complete|partial`,
`capture_skipped` reasons, MFX missing inputs, late-readback failures,
and decode/write failures. **Complete only means the selected capture
window and requested evidence were collected without detected omissions**;
it does not prove that other unselected passes are correct. Partial or
census-only evidence must not be interpreted as clean input/output.
A missing renderer or late readback still requires investigation.

Captured GPU work is synchronously submitted and waited as needed.
PNG encoding and filesystem output run off the presentation path, but a
capture can still visibly stall the game. No GPU-pass capture should
be considered proof of a fault until its output is compared with the
prior **completed** pass; an intermediate unfinished render target can
legitimately be incomplete.

### Still unresolved

GPU-written texture content preservation versus placed-resource alias
invalidation, per-resource descriptor synchronization, streaming/detiling
integrity, and original scene correctness all require further source and
in-game evidence. Do not automatically copy the old Metal allocation
into a new aliased resource merely because it shares a memory address.
The owner must confirm the artifact disappears, with MetalFX on and off,
before the rendering issue can be marked fixed.


## Corrective source changes — mixed-domain barriers and coherent descriptors

Branch: `fix/gfx-upstream-resource-correctness-20261214`

Capture 7 shows a defective pre-render-pass 128x128 scene-color tile at
1280x720. It does **not** establish the shader or synchronization operation
that first wrote the tile, so the corrections below are based on independently
verifiable source invariants. Neither is claimed to be the proven origin of the
observed artifact.

1. **Compute-wave implicit-barrier suppression:** Previously the recorder
   could set `DISPATCH_NO_IMP_BARRIER` whenever *any* explicit compute barrier
   had been emitted, even if the current dispatch conflicted in both buffer
   and texture domains and the explicit barrier covered only one. The bridge
   could then omit its implicit barrier for the uncovered domain. The recorder
   now suppresses the implicit barrier only when every conflicting domain has
   explicit coverage (or there is no conflict). A regression test covers
   both partial and full scopes.
2. **Coherent static descriptor hazard identities:** Previously
   `MetalHeap::slot_resource()` loaded the physical texture root and its
   24-byte entry without the stripe lock used for descriptor updates, and
   could trust stale entries while an asynchronous GPU-late publication was
   pending. The read now uses the descriptor's stripe lock; pending late
   publications are classified as unknown resources, causing conservative
   compute hazard handling. Existing late-descriptor regression coverage was
   extended to require unknown identities during pending publication and
   correct identities after completion.

This deliberately does **not** rewrite shader math, bindless indexing,
texture layout, render-pass load actions, or MetalFX. Capturing the first
corrupt pixel writer remains a separate question.

### Owner verification (no new GPU capture required)

```sh
cd ~/macbox-gdk
git fetch origin
git switch fix/gfx-upstream-resource-correctness-20261214
git pull --ff-only origin fix/gfx-upstream-resource-correctness-20261214
./macbox.sh --fg --stats 2 --log info
```

Revisit the same camera position and materials that previously displayed
the screen-aligned square. Report whether it **disappears, changes, or remains
unchanged**, and note obvious changes in frame rate or GPU warnings. If the
square persists, the next engineering step is an upstream source-level
audit of the tile-producing shader and its actual descriptors—not blindly
adding more global barriers. No runtime tests, builds or gameplay verification
have been executed as part of these repository edits.

## Scene-color first-writer ROI probe (opt-in; 128x128 tile)

Capture 5 established a hard-edged bad tile at X=384..511, Y=384..511
in 1280x720 RGBA16F **before** temporal resolve and MetalFX. The shader's
dynamic base-slot candidates do not prove which descriptor the GPU sampled.

**Capture 6 (frame 2400) result:** 6/6 scene-color 256x128 ROI snapshots are
byte-identical to each other **and** exactly match those same pixels in the
1280x720 pre-MetalFX RGBA16F input. `scene_roi seen=9 captured=6 failed=0`;
the six captured render-pass labels include textured mesh, skin alpha
transmission, water resolve, tiled indirect blend and moon. No scene ROI
copy/resolve/clear request was observed in that capture. It did not identify
the origin: the **earliest captured post-pass tile was already bad**.
Do not interpret the first pipeline label as the shader that produced the
wrong pixels. There are no reported GPU errors or failed uploads in the log.

The next instrumented capture records the **first encountered scene-color
render-pass load action** and, when its load action is `Load` (0), adds a
pre-pass ROI readback *before the pass starts*. For `Clear` (1) or `DontCare`
(2), it records that load action but correctly does **not** treat the old
texture contents as valid pre-pass evidence. Compare the pre-pass image to
the first post-pass image to distinguish inherited/stale contents from a
new write in that pass. This is still a diagnostic, not a rendering fix.

On the dedicated investigation branch:

```sh
cd ~/macbox-gdk
git fetch origin
git switch fix/metal-scene-color-tile-corruption
git pull --ff-only origin fix/metal-scene-color-tile-corruption
MACBOX_SNAP_SCENE_ROI=1 MACBOX_SNAP_SCENE_ROI_START=0 MACBOX_SNAP_SCENE_ROI_MAX=8 \
MACBOX_SNAP_PIPES=io_probe_only MACBOX_SNAP_MFX=1 MACBOX_SNAP_SCREEN_ONLY=1 \
MACBOX_SNAP_SHADOWS=0 MACBOX_SNAP_TRACE=none MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

After the game has produced several normal frames and the visible square is
present, trigger **one** manual capture in another Terminal:

```sh
cd ~/macbox-gdk
bash tools/macos/capture-upscale.sh
```

The new summary section `COMPLETED SCENE-COLOR WRITER ROI` lists
`first_pass_seen`, `prepass_captured`, the first pass's attachment load/store
actions, `scene_roi` writer hints and exact physical resource IDs.
Each `io-scene-roi-...` image is a **256x128** crop: **left 128x128 is
the suspect tile** `[384,512)x[384,512)`, and **right 128x128 is the
adjacent left control tile** `[256,384)x[384,512)`. Raw half-float
bytes are also saved. Inspect the images in the reported ordinal order,
using the same physical resource ID, and identify the earliest *completed*
captured boundary at which the square is corrupted. If the first crop is
already corrupt, move the probe earlier in a subsequent source investigation;
do not label the first captured writer the origin automatically.

The probe recognizes the actual physical scene-color input of a *previous*
native MetalFX handoff (not a guessed descriptor candidate), then captures
that same physical texture **before its first valid Load render pass**, **after
complete render passes**, or after **statically resolved** compute UAV writes. It does not sample unfinished
render encoders and does not stall at each writer; existing bounded manual
snapshot completion still waits for the GPU. The default is at most six
256-KiB crops (1.5 MiB total), using the existing snapshot byte/slot
reservation. The example sets eight crops (2 MiB) to accommodate the
additional pre-pass sample. `MACBOX_SNAP_SCENE_ROI_START=N` skips the
first N eligible capture boundaries, including a valid pre-pass sample,
and `..._MAX=N` limits the number stored (max 12).
The resulting hints are command-**recording** order, not guaranteed GPU
execution/submit order; reconcile with completed command-list submissions
before attributing causality.

**Limits:** An alternated/recreated physical scene-color target may not
match the previous MetalFX input; then `scene_roi captured=0` honestly
reports no evidence and marks the capture partial. Texture copies,
buffer-to-texture uploads, resolves, RTV clears and UAV clears can appear
as `candidate_request_only` metadata;
**none of these requests is confirmed to have executed or to be the first
writer**, and they do not receive an extra GPU readback. This diagnostic
cannot attribute dynamic/bindless compute writes, unseen physical aliases,
or actual upload/copy completion. It cannot prove correct barriers, resource aliasing,
source texture contents, or a repaired visual output. It also cannot
magically eliminate the one-time manual capture stall. Do not enable it
during normal play, disable mip trimming, globally disable compute-wave
planning, or call the observed preceding writer a definitive fix.

## One-shot shader input/output tracer — rectangular material bug

The shader-pass comparison for frame 3317 showed a rectangular patch in the
output captured after `CS_SceneColorTemporalResolveDualOutputDOFAware`; this
does **not** prove that shader created the defect. To distinguish inherited
corruption from corruption introduced at this stage, the native Metal capture
has an opt-in **pre/post dispatch probe** keyed by shader stage name.

Use **normal mip and texture settings**; do not disable mip trimming or cap
streamed-texture dimensions. This investigation targets one shader dispatch
and limits pre/post GPU texture readbacks to 10 textures / 32 MiB, reserving
three texture slots and a quarter of the byte budget for outputs.

```sh
cd ~/macbox-gdk
git switch fix/gfx-correctness-20261213
git pull --ff-only origin fix/gfx-correctness-20261213
MACBOX_SNAP_IO_PIPE=CS_SceneColorTemporalResolveDualOutputDOFAware \
MACBOX_SNAP_IO_MAX_TEX=10 MACBOX_SNAP_IO_MAX_MIB=32 \
MACBOX_SNAP_PIPES=io_probe_only MACBOX_SNAP_MFX=1 MACBOX_SNAP_SCREEN_ONLY=1 \
MACBOX_SNAP_SHADOWS=0 MACBOX_SNAP_TRACE=none \
MACBOX_SNAP_AUTO_EVERY=0 \
  ./macbox.sh --gpu-debug --fg --stats 2 --log info
```

With the rectangles on screen, in a second Terminal:

```sh
cd ~/macbox-gdk
bash tools/macos/capture-upscale.sh
```

Upload `~/Desktop/macbox-upscale-boundary.zip`. The `summary.txt`
section `TARGETED SHADER INPUT/OUTPUT` lists each **statically resolved**
shader descriptor with its source D3D12 view, mirrored Metal entry, physical
texture ID/handle, format, mip base, last known written frame and associated
`io-pre-*` or `io-post-*` readback. Input capture happens in command-stream
order **before** that dispatch, output capture **after** it. Their shared
`pass_ord` identifies the same probed dispatch, independent of the later
ordinary shader census ordinal.

FSSM shaders can report nonzero descriptor strides: those are
dynamically indexed ranges. The tracer now captures the **base-slot texture
candidate** when one is mirrored; `dynamic_base_candidate=true` and
`candidate` in the filename mean it is not proven to be the index actually
sampled by the GPU. Dynamic indexing is still reported as unresolved.
Four-dword buffer descriptors are listed as non-texture dependencies rather
than falsely counted as missing textures. Other unresolved bindless
descriptors, missing Metal mirrors, unsupported formats and exhausted
readback budgets are flagged explicitly. `io_target=... claimed=false`
means the shader was not encountered during the manual capture interval. `capture_status=partial` is expected if any
requested dependency was not captured; do not interpret absent images as
correct textures. Producer hints are **recording-order, statically resolved
compute writes only**, not proof of GPU execution order or the actual last
writer. Render passes, clears, copies, uploads and dynamic descriptor writes
are not yet covered by those hints.

`MACBOX_SNAP_PIPES=io_probe_only` deliberately matches no ordinary shader
passes. The launcher otherwise defaults this to `cs:`, which would capture
extra textures and exhaust the budget. The targeted probe is independently
armed by `MACBOX_SNAP_IO_PIPE`. Its readbacks are
exempt from `MACBOX_SNAP_SCREEN_ONLY`: smaller material/history textures
might be the source of the defect.

This is diagnostic instrumentation, **not a rendering fix**. Snapshot
readbacks still need GPU command submission and completion; gameplay can
briefly stall on capture. If it hangs rather than completing, stop the test
and provide `session.log` from the newest graphics-debug session.

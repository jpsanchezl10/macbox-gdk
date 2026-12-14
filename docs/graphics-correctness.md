# Graphics Correctness Remediation — Reproducible Baseline

This is a title-agnostic engineering procedure for the Native Metal backend.
Do **not** place commercial title identifiers, binaries, screenshots, shaders,
captured textures, or derived game content in the repository. Keep all captures
outside the checkout and review them before sharing.

## Scope and current source-level remediation

The rendering path spans console resource memory, mapped/watched pages,
`MetalTexture` identity, subresource/mip planning, detiling, upload streams,
descriptor publication, shader sampling, G-buffer passes, lighting and
presentation. A screenshot alone cannot distinguish these stages.

The untracked-memory refresh path originally copied the full CPU region but
computed its change checksum from one 8-byte word every 256 bytes. Changes in
the gaps (including the final bytes) could be missed indefinitely. The
correctness remediation now computes a digest over **all bytes already read**
and distinguishes an unavailable source (sentinel `1`) from a valid, fully
zero-filled source (sentinel `3`). A texture previously uploaded from memory
without a working write watch is also rechecked when its live descriptor count
rises from zero to one, before its new binding can be consumed.

A second source-level correction marks staged-upload and detile failures
as retryable work. Failed or unattempted subresources lose their cached
content-validity hash, and an upload failure makes the next full texture scan
check those mips even when its previous write-watch bit is clean. New
descriptor bindings also enqueue outstanding mip retries. Concurrent
preparation retains the retry signal rather than clearing it prematurely.

These changes address **verified source-code correctness gaps**. They are not
proof that any particular graphical artifact is resolved; only scene
reproduction and GPU evidence on the target Mac can establish that.

## Baseline protocol (target Mac)

1. Update to the intended commit. Record `git rev-parse HEAD`, `sw_vers`,
   the Apple Silicon GPU/physical RAM, display resolution, and game graphics
   settings. Record shader-cache state as either **cold** or **warm**. Do not
   change cache state between A/B runs unintentionally.
2. Confirm `./macbox.sh --help` lists `--gpu-debug`.
3. Run the **same scene and route** on unmodified `dev` and the candidate fix,
   with matched preset, cache state, render resolution, frame-generation choice,
   FPS constraints, and camera motion. Capture an initially visible interior,
   a settled interior (after 20 seconds), an outdoor approach, vegetation,
   particles, and lighting.
4. For the native pre-interpolation rendering diagnosis, launch with:
   ```sh
   ./macbox.sh --gpu-debug --no-fg --stats 2 --log info
   ```
   Capture additional `--fg` runs only to distinguish original rendering
   artifacts from interpolation artifacts. Do not use either setting to mask
   corruption as a permanent workaround.
5. GPU-debug sessions are saved under
   `~/Library/Logs/macbox-gdk/graphics-debug/session-*/`. Each has
   `session.log`, `README.txt`, and bounded `metal-snap-*/` directories.
   Automatic snapshots begin after 90 presented frames and recur every 450
   frames, up to 48 captures by default. See [graphics-debug.md](graphics-debug.md)
   and [frame-snapshots.md](frame-snapshots.md). The schedule is in **frames**,
   not seconds, and does not guarantee a short-lived artifact is sampled.
6. Preserve the initial corrupted frame and the first visibly correct frame
   when available. Correlate `frame=...` in a snapshot's `summary.txt` with
   `session.log`. If the default compute-pass filter is insufficient, use a
   shorter targeted session with `MACBOX_SNAP_PIPES=cs:,ps:`; this increases
   GPU readback overhead considerably.
7. Record frame-time distribution (median, p95, p99), GPU submission/upload
   time, stalls, tracked/untracked texture counts if exposed by telemetry,
   peak working-set memory, total capture size, and any new rendering errors.
   Gather normal-run frame times separately from snapshot sessions because
   readbacks deliberately stall the GPU.

## Comparison matrix

| Scenario | Required visible behavior | Record for both revisions |
| --- | --- | --- |
| First visible interior frame | Face, walls and fabrics have correct colors immediately | First bad frame / first good frame; intermediate pass if captured |
| Interior after 20 seconds | No gradual recovery required | Recovery delay, if any |
| Outdoor approach | Road/terrain textures correct on first appearance | Changed texture/mip observations |
| Moving camera / vegetation | Stable foliage identity and LOD | Visibility transitions and camera distance |
| Dust/particles | Proper alpha shapes, no square billboards | Blending and alpha-test pipeline metadata |
| Static lights | No unexpected blinking | G-buffer and lighting pass observations |
| Fast scene return | Previously evicted/aliased textures correct on first reuse | Cache and memory pressure metadata |

Treat texture correctness, LOD/culling, particles/alpha and lighting as
**separate hypotheses** until captures identify a common cause.

## Synthetic regression expectations

- A full-content digest detects changes at offsets previously omitted by
  the 256-byte sampler and at the last byte of small and large regions.
- Zero-filled, successfully read CPU memory must not be mistaken for a failed
  read; missing/unmapped data must not be presented as successfully uploaded.
- A texture with untracked memory is queued for validation once on transition
  from zero to one live descriptor, not redundantly for every additional slot.
- Follow-mip promotion, texture replacement, queue deduplication, dirty-page
  retries and upload-before-descriptor ordering must continue to pass existing
  Metal tests.
- Before integration, run `cargo xtask policy`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`, and the repository's
  Metal bridge and Wine/Metal tests as documented in `CONTRIBUTING.md`.

## Acceptance gate

Do not declare graphics-correctness remediation complete until a target-Mac
comparison demonstrates **no visibly corrupted first frames or delayed texture
recovery** across the scene matrix, with no regression to GPU errors, crashes,
frame-time tails or memory usage. Preserve evidence without committing
proprietary capture content.

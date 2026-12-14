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

The cache-retirement path also now locks the texture shard and secondary
address index together, and retires previously GPU-written targets when the
last title resource is released even if an old descriptor still holds them.
The descriptor retains the original Metal handle until it is replaced, while
a newly created resource at the reused address receives a new texture
incarnation. The final render-target eviction check now rechecks live slots.

A live heap's descriptor slots are reconsidered when the console memory-wrap
epoch changes and a trimmed texture now has finer mapped mips. This uses the
existing mip-promotion, descriptor-mirroring and upload-ordering paths rather
than redirecting existing descriptors to a possibly stale coarse view.

Uncompressed pixel-format views with different bytes per texel are no longer
attempted as in-place Metal views. Such resources instead use the existing
separate backing-texture path with the appropriate layout.

A bridge-rejected upload submission now raises a recovery request, handled
on the next upload-preparation pass (not under GPU submit-worker locks).
This includes rejected command batches with zero-copy uploads and no staging
buffer; those cases cannot be detected from staging-resource counts alone.
Previously bound and newly bound CPU-fed textures have cached subresource
hashes invalidated and receive retries; temporarily unbound textures retain
that requirement until rebound. A failed submission may still produce an
incorrect in-flight frame; no runtime replay guarantee is claimed.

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

## Diagnosing the remaining rendering symptoms

Every Native Metal snapshot's `summary.txt` now includes the following
metadata-only fields in its header:

- `texture_lifecycle`: untracked rebinds, failed upload batches and
  subresources, rejected submissions, and finer-mip remakes.
- `live_mip_descriptor_refreshes`: descriptor slots invalidated when
  previously unavailable finer mips become mapped.
- `texture_cache`: cached/active/zero/untried textures and subresource
  coverage statistics from the existing Metal texture telemetry.
- For matched graphics calls, a `render` line includes the Metal-translated
  blend words per color attachment, sample count, alpha-to-coverage, depth
  comparison/write, stencil, culling, front-face winding, depth clipping and
  topology. The metadata comes from the immutable pipeline description,
  not from title shader source or image data. Enable `ps:` in the snapshot
  filter for targeted foliage, particle and lighting draw inspection.
  These fields are retained per pipeline **only with snapshots enabled**,
  avoiding significant overhead during normal sessions.

These are cumulative counters from process startup, **not** a proof that
the corresponding defect occurred in the captured pass. Compare snapshots
by frame number and use the log to isolate temporal transitions.

### Texture and descriptor hypothesis

When a wrong-colored material later becomes correct, compare the first bad
and first correct snapshots. Look for initially missing/zero subresources,
failed uploads, untracked-rebind refreshes, finer-mip remakes, changed
descriptor residency and whether the incorrect texel values already appear
in an intermediate G-buffer. If none of these transitions occur, investigate
detiling/format views and shader sampling before changing memory tracking.

### Vegetation geometry and LOD hypothesis

Compare identical camera positions before and after the pop. Check whether
the foliage draw/mesh work is absent, explicitly culled, or present but
samples an incorrect/zero alpha texture. Record the mesh/vertex and pixel
pipeline metadata, depth output, any indirection counts, and distance. Do
not change culling sign, winding, LOD thresholds, or depth clipping globally
without a synthetic reproduction showing the disagreement.

### Particle alpha and billboard hypothesis

A translucent square may result from wrong alpha texels, sampling,
shader discard, or blending. Correlate the particle's source alpha
texture/subresource, G-buffer or transparent-pass output, coverage and
blend state. If alpha is correct entering the pixel shader, inspect
translation/discard behavior; if the alpha channel was already wrong in
the uploaded texture, investigate the format/detile path first. Do not
globally discard low-alpha fragments or force alpha blending as a symptom
workaround.

### Lighting and render-pass hypothesis

For a static camera and static light, compare shadow/depth and lighting
intermediate targets across adjacent frames. Distinguish missing shadows,
unstable resource identities, barriers, and actual shader output changes
from presentation/interpolation. Consider a barrier only after identifying
the specific producer-to-consumer dependency; do not enable blanket GPU
synchronization or CPU waits.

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
- A newly mapped finer mip invalidates live and cached descriptor views even
  when their title-side descriptor words did not change.
- Retiring a target with an old live descriptor preserves its old Metal handle
  without allowing a new resource incarnation to retrieve it by address.
- A staged upload or rejected GPU submission does not permanently mark
  unsent contents valid; retries are retained across temporary unbinding.
- Uncompressed views with unequal per-texel storage sizes are rejected before
  they reach Metal's texture-view allocation.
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

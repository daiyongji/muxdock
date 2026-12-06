# Vendored graphics/runtime patches

The crates below began as pristine crates.io sources plus MuxDock's maintained
patches, wired in via `[patch.crates-io]` in the root `Cargo.toml`. Full diffs
against pristine live in `vendor/patches/*.diff` (regenerate with
`git diff --no-index <pristine>/src vendor/<crate>/src`).

## iced_wgpu 0.14.0

**Why:** N15 per-channel ClearType needs wgpu dual-source blending
(`dest*(1-weights)+color`); iced never requests the feature, so the
terminal cell shader would silently fall back to grayscale AA everywhere.
See ADR-0010.

- `src/lib.rs` (`// doyen patch (N15)`): headless device creation requests
  `DUAL_SOURCE_BLENDING` when the adapter supports it, else `Features::empty()`.
- `src/window/compositor.rs` (`// doyen patch (N15)`): same gate in the
  windowed compositor device-request loop (`extra_features`).

Behavior without the patch: app still runs; `doyen-render` detects the
missing feature and uses the grayscale shader (`cell.wgsl`) instead of
`cell_dual_source.wgsl`.

## iced_winit 0.14.1

Ported from 0.14.0 on 2026-11-26. Upstream 0.14.1 changes only the
`ControlFlow::WaitUntil` merge in `src/lib.rs`; MuxDock's hunks below are
unchanged.

**Why:** The file-drop events (`FileHovered`/`FileDropped`/`FilesHoveredLeft`)
already exist in pristine 0.14.0 and required no patch for N16. The actual
patches fix two iced runtime bugs that surfaced during doyen development:
a channel API mismatch (`try_next` → `try_recv`) and a minimized-window
CPU-spin / redraw guard.

- `src/lib.rs` (channel API): `self.receiver.try_next()` and
  `event_receiver.try_next()` replaced with `try_recv()` to match the
  `futures::channel::mpsc` unbounded-receiver API; the old calls failed to
  compile against the actual dependency version.
- `src/lib.rs` (minimized-window redraw guard): `RedrawRequested` handler
  gains an early `can_redraw()` check; when the window is minimized or has
  zero physical size, accumulated subscription messages are still drained
  (to prevent unbounded queue growth) but rendering is skipped entirely with
  `continue`. The zero-size physical guard that previously blocked in the
  present path is removed in favour of this earlier gate.
- `src/lib.rs` (resize event guard): `WindowEvent::Resized` handler only
  calls `request_redraw` when the new size is non-zero and the window is not
  minimized; otherwise clears `redraw_at`.
- `src/lib.rs` (redraw call sites): all `window.raw.request_redraw()` call
  sites in the event loop and `run_action` are replaced with
  `window.request_redraw_now()`, which silently no-ops on minimized windows.
- `src/lib.rs` (mixed-DPI stable frame, ADR-0021): on Windows,
  `ScaleFactorChanged` uses its `InnerSizeWriter` to retain iced's cached
  pre-event physical viewport size. The raw HWND must not be queried here:
  winit can buffer the event until after it has already applied the DPI-scaled
  frame. iced/winit still adopt the destination DPI, but a 100%-to-150%
  monitor crossing no longer expands the native frame by 50% under the
  pointer. See also ADR-0024.
- `src/window.rs`: adds two new methods — `can_redraw() -> bool` (returns
  false when `is_minimized()`, physical size is zero, or the registered
  Windows occlusion callback reports the native window fully covered) and
  `request_redraw_now()` (calls `raw.request_redraw()` only when
  `can_redraw()`, else clears `redraw_at`); `request_redraw` gains an early
  `can_redraw()` guard at the top.
- `src/window.rs` and `src/lib.rs` (ADR-0091): expose one process-wide
  `WindowOcclusionQuery` callback. MuxDock's 250 ms platform worker performs the
  conservative HWND/Z-order query; only a generation-validated landing updates
  the cache, and iced's callback reads only that Boolean. No native window walk
  or DWM query runs on the UI or present path, and stale workers cannot overwrite
  a newer focus transition.
- `src/window.rs` and `src/lib.rs` (ADR-0094): expose one optional process-wide
  `WindowFrameLifecycleHook`. Each real render cycle emits `Begin` with a
  process-monotonic, non-reused serial immediately before widget draw/renderer
  prepare, and emits the matching `Presented` only when the compositor present
  returns `Ok(())`. This is the portable-frame side of the native terminal
  fallback barrier; failed presents deliberately remain unacknowledged.

- `src/window.rs` and `src/lib.rs` (ADR-0115): consume an expired widget redraw
  deadline before requesting its frame. A one-shot tooltip deadline followed
  by `RedrawRequest::Wait` can no longer leave a past `WaitUntil` armed and
  continuously redraw an otherwise idle window. Future deadlines and explicit
  rearming remain intact. Run the excluded dependency's tests with
  `cargo test -p iced_winit --lib` in addition to the workspace gate.
- `src/ime_area.rs` (new), `src/window.rs`, `src/lib.rs` and `Cargo.toml`
  (ADR-0281): on Windows, `enable_ime` follows winit's `set_ime_cursor_area`
  with `align_to_caret_cell`, which sets the IMM composition point to the
  caret cell's top-left and the composition font's height to the cell's.
  winit puts the point at the cell's bottom, and a TSF input method (through
  the IMM32 compatibility layer) that had no room below placed its candidate
  window above that point, over the caret row. `Cargo.toml` adds
  `windows-sys` 0.52 (the version winit already uses) with the IME features.

The remaining diff in `src/clipboard.rs`, `src/conversion.rs`,
`src/proxy.rs`, and `src/window/state.rs` is purely mechanical rustfmt
reformatting (long function signatures and match arms collapsed to shorter
lines); no semantic changes.

## wgpu-hal 30.0.2

Ported from 30.0.1 on 2026-11-26. Upstream 30.0.2 changes only
`src/metal/surface.rs`; MuxDock's `src/gles` and `src/vulkan` hunks are
unchanged.

**Why:** ADR-0075 routes the Windows wgpu GL backend through ANGLE/D3D11 and
keeps the required backend-selection and presentation fixes local to the
vendored HAL. ADR-0092 adds an explicitly experimental comparison against
ANGLE's default COPY present path.

- `src/gles/mod.rs` (ADR-0075): retains MuxDock's Windows ANGLE/D3D11 adapter
  and display integration used by the production GL fallback.
- `src/gles/egl.rs` (ADR-0092): recognizes only
  `MUXDOCK_ANGLE_PRESENT_PATH=fast`, requires the exact
  `EGL_ANGLE_experimental_present_path` extension token, and adds ANGLE's FAST
  display attribute without changing validation or attribute termination.
  Unset/invalid values keep COPY. If FAST display creation is rejected, the
  builder warns and retries COPY so the opt-in experiment cannot prevent app
  startup.

FAST remains runtime opt-in: ANGLE documents it as experimental and potentially
non-conformant. Same-binary GPU counters are evidence for continued testing,
not permission to make it the default without orientation, color, resize,
zoom, IME, multi-window, and recovery acceptance.

## Upgrading to a new iced release

1. Copy the new pristine crate sources into `vendor/<crate>-<ver>/`.
2. Re-apply each hunk listed above (use the .diff files; the wgpu hunks are
   ~13 lines total and only touch `wgpu::DeviceDescriptor.required_features`).
3. Mark every re-applied hunk with a `// doyen patch (...)` comment.
4. Update `[patch.crates-io]` paths + the `exclude` list in root `Cargo.toml`.
5. Regenerate the diffs in `vendor/patches/`.
6. Run the verification gate; the `cell.wgsl`/`cell_dual_source.wgsl` sync
   test and `shader_variants_share_constants_and_vertex_layout` guard the
   shader side.

# MuxDock patch

Base: crates.io `wgpu-hal` 30.0.2 (ported from the 30.0.1 patch on 2026-11-26).

MuxDock backports the Windows ANGLE implementation already merged upstream in
gfx-rs/wgpu pull request 9422 (merge commit
`25b4cda52484a0d58711f8dcd1a634ceb8beca90`). The patch selects EGL when
compiled with `--cfg windows_angle`, loads application-local `libEGL.dll`, and
requests ANGLE's D3D11 platform display. Non-Windows and Windows builds without
that cfg retain the upstream 30.0.2 paths.

Remove this patch when the selected published wgpu release includes that
upstream change. See ADR-0075.

# Pinned Windows ANGLE runtime

MuxDock's Windows `wgpu` GL backend is compiled with `windows_angle`, so GL
means ANGLE over Direct3D 11 instead of the display driver's native WGL/OpenGL
implementation. The x86-64 release carries these application-local DLLs next
to `muxdock.exe`; end users do not install ANGLE separately.

Pinned input:

- Binary build: `mmozeiko/build-angle` release `2026-08-22`
- Archive: `angle-x64-2026-08-22.zip`
- Archive URL: <https://github.com/mmozeiko/build-angle/releases/download/2026-08-22/angle-x64-2026-08-22.zip>
- Archive SHA-256: `e5478e31c1b34acbccfe7564b24577a7ecda0b776a1e2dca84c7d1757edcd190`
- Upstream ANGLE commit: `80760643c85e1dfe07d389ee5c9baa9198e3f870`

Packaged files:

- `x64/libEGL.dll`: `cc89ac986688c3bcdec9799fc589d415950c5e0c4d1fc88124e672108c98ea70`
- `x64/libGLESv2.dll`: `2399d8f1d1d3ce7c729a8ceb6bda5a1df6f7c5b722cde8f4e482667b5799cb1d`

The public build script builds ANGLE release DLLs with the static MSVC runtime
and disables the GL, Vulkan, WebGPU, D3D9, and null backends. D3D11 remains the
Windows renderer. MuxDock deliberately does not carry the archive's
`d3dcompiler_47.dll`: Windows 10 includes a serviced system copy, and Windows
10 21H2 is already the application's minimum supported release.

A portable or developer install must copy `muxdock.exe`, `libEGL.dll`, and
`libGLESv2.dll` as one unit. Copying only the executable leaves iced able to
draw its tiny-skia chrome fallback but unable to draw MuxDock's custom terminal
shader, which presents as an otherwise responsive window with a blank terminal.

When updating ANGLE, verify the downloaded archive, replace only the two DLLs,
then update the pinned hashes here, in `crates/muxdock/build.rs`,
`xtask/src/main.rs`, and `verify_portable_windows.ps1`. The build and release
preflight fail closed if any bytes do not match.

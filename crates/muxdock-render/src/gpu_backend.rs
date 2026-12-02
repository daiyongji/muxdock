//! Windows GPU defaults — ANGLE/D3D11 on AMD, DX12 otherwise.
//!
//! On Windows with an AMD adapter, the wgpu DX12 (`amdxc64.dll`) and Vulkan
//! (`amdvlk64.dll`) backends spin an internal driver thread at ~100% of a CPU
//! core whenever a surface exists, starving the Win32 message pump (the window
//! shows a busy cursor and stops handling mouse input). The spin is internal to
//! the AMD driver — wgpu already presents via a frame-latency waitable swapchain
//! exactly like Windows Terminal's AtlasEngine, yet every present mode and
//! waitable setting still spins. Windows Terminal avoids it by using D3D11 (a
//! different driver module), which wgpu does not expose as a native backend.
//!
//! MuxDock compiles wgpu's GL backend with Windows ANGLE support and ships
//! application-local ANGLE DLLs. Therefore `WGPU_BACKEND=gl` means GLES over
//! D3D11, not the AMD native WGL/OpenGL driver (`atio6axx.dll`) that caused the
//! long-running access violations. Feature support, including dual-source
//! blending, remains adapter-probed. ADR-0070 keeps the conservative `vsync`
//! present mode by default. The user can still override either choice
//! explicitly for diagnostics.
//!
//! See ADR-0075 for the dependency pin, packaged-runtime contract, and soak
//! acceptance criteria. ADR-0183 pins other Windows adapters to DX12 while
//! leaving non-Windows backend selection unchanged.

/// PCI vendor ID for AMD (used by `wgpu::AdapterInfo::vendor`).
const PCI_VENDOR_AMD: u32 = 0x1002;

/// Default Windows to ANGLE/D3D11 (`gl`) when any AMD adapter is detected,
/// otherwise DX12 (`dx12`). The AMD path avoids the DX12/Vulkan driver spin.
///
/// Call once at process start, BEFORE iced creates its wgpu instance. No-op on
/// non-Windows or when `WGPU_BACKEND` is already set. An empty adapter probe
/// selects DX12; mixed-GPU machines retain the conservative AMD route.
pub fn apply_default_backend() {
    // Respect an explicit user choice — never override a pinned backend.
    if let Some(backend) = std::env::var_os("WGPU_BACKEND") {
        if debug_enabled() {
            let angle_note = if cfg!(windows)
                && backend
                    .to_str()
                    .is_some_and(|value| value.eq_ignore_ascii_case("gl"))
            {
                " (Windows ANGLE/D3D11)"
            } else {
                ""
            };
            eprintln!(
                "[muxdock-render] honoring explicit WGPU_BACKEND={}{}",
                backend.to_string_lossy(),
                angle_note
            );
        }
        return;
    }

    // Keep other platforms on their existing backend selection (e.g. Metal).
    if !cfg!(windows) {
        return;
    }

    let (backend, reason) = if has_amd_adapter() {
        (
            "gl",
            "AMD adapter detected; using ANGLE/D3D11 to avoid the driver CPU spin and native OpenGL crash path",
        )
    } else {
        ("dx12", "no AMD adapter detected; using native DirectX 12")
    };
    // SAFETY: set at process start, before any threads read WGPU_BACKEND
    // (iced's wgpu instance is created later, on the main thread).
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("WGPU_BACKEND", backend);
    }
    if debug_enabled() {
        eprintln!(
            "[muxdock-render] Windows default WGPU_BACKEND={backend}: {reason} \
             (set WGPU_BACKEND yourself to override)."
        );
    }
}

/// Default the wgpu surface present mode via `ICED_PRESENT_MODE`.
///
/// `iced_wgpu` honors that env (`present_mode_from_env`). Precedence: an
/// explicit `ICED_PRESENT_MODE` env wins (we never clobber it) → `configured`
/// (from `[ui] present_mode`) → the stable `vsync` default.
///
/// The stable default is `vsync` on every backend. It was required by the old
/// native-GL path after `immediate` eventually blocked the UI thread in
/// `atio6axx.dll`; keeping it across the ANGLE migration avoids changing the
/// presentation policy and graphics implementation simultaneously. An explicit
/// env or `[ui] present_mode = "immediate"` remains available for short-lived
/// latency testing. See ADR-0070 and ADR-0075.
///
/// Call once at process start, AFTER `apply_default_backend` (so debug
/// diagnostics can report whether GL was selected) and BEFORE iced creates its
/// surface.
pub fn apply_present_mode(configured: Option<String>) {
    if std::env::var_os("ICED_PRESENT_MODE").is_some() {
        return;
    }
    let on_gl = std::env::var("WGPU_BACKEND").is_ok_and(|b| b.eq_ignore_ascii_case("gl"));
    let mode = select_present_mode(configured);
    // SAFETY: set at process start, before any threads read ICED_PRESENT_MODE
    // (iced's wgpu surface is created later, on the main thread).
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("ICED_PRESENT_MODE", &mode);
    }
    if debug_enabled() {
        eprintln!("[muxdock-render] present mode = {mode} (on_gl={on_gl})");
    }
}

fn select_present_mode(configured: Option<String>) -> String {
    configured.unwrap_or_else(|| "vsync".to_owned())
}

fn debug_enabled() -> bool {
    std::env::var_os("MUXDOCK_DEBUG").is_some() || std::env::var_os("DOYEN_DEBUG").is_some()
}

/// Probe whether any DX12/Vulkan adapter is AMD. An empty probe returns `false`.
fn has_amd_adapter() -> bool {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        // Probe the backends that actually exhibit the spin. GL is excluded —
        // we only care whether the *native* adapter we'd otherwise use is AMD.
        backends: wgpu::Backends::DX12 | wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });

    let adapters = pollster::block_on(
        instance.enumerate_adapters(wgpu::Backends::DX12 | wgpu::Backends::VULKAN),
    );
    // Retain the conservative mixed-GPU policy: if any adapter is AMD, wgpu
    // could select it, so use ANGLE/D3D11 for the process (ADR-0011).
    adapters
        .iter()
        .any(|a| a.get_info().vendor == PCI_VENDOR_AMD)
}

#[cfg(test)]
mod tests {
    use super::select_present_mode;

    #[test]
    fn present_mode_defaults_to_stable_vsync() {
        assert_eq!(select_present_mode(None), "vsync");
    }

    #[test]
    fn configured_present_mode_still_wins() {
        assert_eq!(
            select_present_mode(Some("immediate".to_owned())),
            "immediate"
        );
    }
}

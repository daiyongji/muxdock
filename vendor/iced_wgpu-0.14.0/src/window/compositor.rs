//! Connect a window with a renderer.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::core::Color;
use crate::graphics::color;
use crate::graphics::compositor;
use crate::graphics::error;
use crate::graphics::{self, Shell, Viewport};
use crate::settings::{self, Settings};
use crate::{Engine, Renderer};

#[derive(Clone, Copy)]
enum PresentOutcome {
    Success,
    Timeout,
    Outdated,
    Lost,
    Other,
}

struct PresentStats {
    started_at: Instant,
    last_success: Option<Instant>,
    success: u64,
    timeout: u64,
    outdated: u64,
    lost: u64,
    other: u64,
    gap_under_12_ms: u64,
    gap_under_20_ms: u64,
    gap_under_40_ms: u64,
    gap_at_least_40_ms: u64,
}

impl PresentStats {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            last_success: None,
            success: 0,
            timeout: 0,
            outdated: 0,
            lost: 0,
            other: 0,
            gap_under_12_ms: 0,
            gap_under_20_ms: 0,
            gap_under_40_ms: 0,
            gap_at_least_40_ms: 0,
        }
    }
}

fn record_present(outcome: PresentOutcome) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static STATS: OnceLock<Mutex<PresentStats>> = OnceLock::new();

    if !*ENABLED.get_or_init(|| std::env::var_os("MUXDOCK_RENDER_STATS").is_some()) {
        return;
    }

    let Ok(mut stats) = STATS
        .get_or_init(|| Mutex::new(PresentStats::new()))
        .lock()
    else {
        return;
    };
    match outcome {
        PresentOutcome::Success => {
            let now = Instant::now();
            if let Some(previous) = stats.last_success {
                let gap = now.duration_since(previous);
                if gap < Duration::from_millis(12) {
                    stats.gap_under_12_ms += 1;
                } else if gap < Duration::from_millis(20) {
                    stats.gap_under_20_ms += 1;
                } else if gap < Duration::from_millis(40) {
                    stats.gap_under_40_ms += 1;
                } else {
                    stats.gap_at_least_40_ms += 1;
                }
            }
            stats.last_success = Some(now);
            stats.success += 1;
        }
        PresentOutcome::Timeout => stats.timeout += 1,
        PresentOutcome::Outdated => stats.outdated += 1,
        PresentOutcome::Lost => stats.lost += 1,
        PresentOutcome::Other => stats.other += 1,
    }

    let elapsed = stats.started_at.elapsed();
    if elapsed >= Duration::from_secs(1) {
        let seconds = elapsed.as_secs_f64();
        eprintln!(
            "MUXDOCK_RENDER_STATS presents success={:.1}/s timeout={} outdated={} lost={} other={} gaps_ms_lt12={} lt20={} lt40={} ge40={}",
            stats.success as f64 / seconds,
            stats.timeout,
            stats.outdated,
            stats.lost,
            stats.other,
            stats.gap_under_12_ms,
            stats.gap_under_20_ms,
            stats.gap_under_40_ms,
            stats.gap_at_least_40_ms,
        );
        let last_success = stats.last_success;
        *stats = PresentStats::new();
        stats.last_success = last_success;
    }
}

/// A window graphics backend for iced powered by `wgpu`.
pub struct Compositor {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    engine: Engine,
    settings: Settings,
}

/// A compositor error.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// The surface creation failed.
    #[error("the surface creation failed: {0}")]
    SurfaceCreationFailed(#[from] wgpu::CreateSurfaceError),
    /// The surface is not compatible.
    #[error("the surface is not compatible")]
    IncompatibleSurface,
    /// No adapter was found for the options requested.
    #[error("no adapter was found for the options requested: {0:?}")]
    NoAdapterFound(String),
    /// No device request succeeded.
    #[error("no device request succeeded: {0:?}")]
    RequestDeviceFailed(Vec<(wgpu::Limits, wgpu::RequestDeviceError)>),
}

impl From<Error> for graphics::Error {
    fn from(error: Error) -> Self {
        Self::GraphicsAdapterNotFound {
            backend: "wgpu",
            reason: error::Reason::RequestFailed(error.to_string()),
        }
    }
}

impl Compositor {
    /// Requests a new [`Compositor`] with the given [`Settings`].
    ///
    /// Returns `None` if no compatible graphics adapter could be found.
    pub async fn request<W: compositor::Window>(
        settings: Settings,
        compatible_window: Option<W>,
        shell: Shell,
    ) -> Result<Self, Error> {
        let mut instance_descriptor =
            wgpu::InstanceDescriptor::new_without_display_handle();
        instance_descriptor.backends = settings.backends;
        instance_descriptor.flags = if cfg!(feature = "strict-assertions") {
            wgpu::InstanceFlags::debugging()
        } else {
            wgpu::InstanceFlags::empty()
        };

        let instance = wgpu::util::new_instance_with_webgpu_detection(
            instance_descriptor,
        )
        .await;

        log::info!("{settings:#?}");

        #[cfg(not(target_arch = "wasm32"))]
        if log::max_level() >= log::LevelFilter::Info {
            let available_adapters: Vec<_> = instance
                .enumerate_adapters(settings.backends)
                .await
                .iter()
                .map(wgpu::Adapter::get_info)
                .collect();
            log::info!("Available adapters: {available_adapters:#?}");
        }

        #[allow(unsafe_code)]
        let compatible_surface = compatible_window
            .and_then(|window| instance.create_surface(window).ok());

        let adapter_options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::from_env()
                .unwrap_or(wgpu::PowerPreference::HighPerformance),
            compatible_surface: compatible_surface.as_ref(),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        };

        let adapter =
            instance.request_adapter(&adapter_options).await.map_err(
                |_error| Error::NoAdapterFound(format!("{adapter_options:?}")),
            )?;

        let adapter_info = adapter.get_info();
        log::info!("Selected: {adapter_info:#?}");
        if std::env::var_os("MUXDOCK_DEBUG").is_some()
            || std::env::var_os("DOYEN_DEBUG").is_some()
        {
            eprintln!("[iced_wgpu] selected adapter: {adapter_info:#?}");
        }

        let (format, alpha_mode) = compatible_surface
            .as_ref()
            .and_then(|surface| {
                let capabilities = surface.get_capabilities(&adapter);

                let formats = capabilities.formats.iter().copied();

                log::info!("Available formats: {formats:#?}");

                let mut formats = formats.filter(|format| {
                    format.required_features() == wgpu::Features::empty()
                });

                let format = if color::GAMMA_CORRECTION {
                    formats.find(wgpu::TextureFormat::is_srgb)
                } else {
                    formats.find(|format| !wgpu::TextureFormat::is_srgb(format))
                };

                let format = format.or_else(|| {
                    log::warn!("No format found!");

                    capabilities.formats.first().copied()
                });

                let alpha_modes = capabilities.alpha_modes;

                log::info!("Available alpha modes: {alpha_modes:#?}");

                let preferred_alpha = if alpha_modes
                    .contains(&wgpu::CompositeAlphaMode::PostMultiplied)
                {
                    wgpu::CompositeAlphaMode::PostMultiplied
                } else if alpha_modes
                    .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
                {
                    wgpu::CompositeAlphaMode::PreMultiplied
                } else {
                    wgpu::CompositeAlphaMode::Auto
                };

                format.zip(Some(preferred_alpha))
            })
            .ok_or(Error::IncompatibleSurface)?;

        log::info!(
            "Selected format: {format:?} with alpha mode: {alpha_mode:?}"
        );

        #[cfg(target_arch = "wasm32")]
        let limits = [wgpu::Limits::downlevel_webgl2_defaults()
            .using_resolution(adapter.limits())];

        #[cfg(not(target_arch = "wasm32"))]
        let limits =
            [wgpu::Limits::default(), wgpu::Limits::downlevel_defaults()];

        let adapter_limits = adapter.limits();
        let limits = limits.into_iter().map(|limits| {
            crate::supported_device_limits(
                wgpu::Limits {
                    max_bind_groups: 2,
                    max_non_sampler_bindings: 2048,
                    ..limits
                },
                &adapter_limits,
            )
        });

        let mut errors = Vec::new();

        // doyen patch (N15): request DUAL_SOURCE_BLENDING when the adapter
        // supports it, so the terminal cell shader can use dual-source
        // ClearType blending. Falls back to empty (grayscale path) otherwise.
        let extra_features = if adapter
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING)
        {
            wgpu::Features::DUAL_SOURCE_BLENDING
        } else {
            wgpu::Features::empty()
        };

        for required_limits in limits {
            let result = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some(
                        "iced_wgpu::window::compositor device descriptor",
                    ),
                    required_features: extra_features,
                    required_limits: required_limits.clone(),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    trace: wgpu::Trace::Off,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(
                    ),
                })
                .await;

            match result {
                Ok((device, queue)) => {
                    let engine = Engine::new(
                        &adapter,
                        device,
                        queue,
                        format,
                        settings.antialiasing,
                        shell,
                    );

                    return Ok(Compositor {
                        instance,
                        adapter,
                        format,
                        alpha_mode,
                        engine,
                        settings,
                    });
                }
                Err(error) => {
                    if std::env::var_os("MUXDOCK_DEBUG").is_some()
                        || std::env::var_os("DOYEN_DEBUG").is_some()
                    {
                        eprintln!(
                            "[iced_wgpu] request_device failed: required_limits={required_limits:#?}, error={error}"
                        );
                    }
                    errors.push((required_limits, error));
                }
            }
        }

        Err(Error::RequestDeviceFailed(errors))
    }
}

/// Creates a [`Compositor`] with the given [`Settings`] and window.
pub async fn new<W: compositor::Window>(
    settings: Settings,
    compatible_window: W,
    shell: Shell,
) -> Result<Compositor, Error> {
    Compositor::request(settings, Some(compatible_window), shell).await
}

/// Presents the given primitives with the given [`Compositor`].
pub fn present(
    renderer: &mut Renderer,
    surface: &mut wgpu::Surface<'static>,
    viewport: &Viewport,
    background_color: Color,
    on_pre_present: impl FnOnce(),
) -> Result<(), compositor::SurfaceError> {
    match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(frame)
        | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
            let view = &frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());

            let _submission = renderer.present(
                Some(background_color),
                frame.texture.format(),
                view,
                viewport,
            );

            // Present the frame
            on_pre_present();
            renderer.engine.queue.present(frame);
            record_present(PresentOutcome::Success);

            Ok(())
        }
        wgpu::CurrentSurfaceTexture::Timeout
        | wgpu::CurrentSurfaceTexture::Occluded => {
            record_present(PresentOutcome::Timeout);
            Err(compositor::SurfaceError::Timeout)
        }
        wgpu::CurrentSurfaceTexture::Outdated => {
            record_present(PresentOutcome::Outdated);
            Err(compositor::SurfaceError::Outdated)
        }
        wgpu::CurrentSurfaceTexture::Lost => {
            record_present(PresentOutcome::Lost);
            Err(compositor::SurfaceError::Lost)
        }
        wgpu::CurrentSurfaceTexture::Validation => {
            record_present(PresentOutcome::Other);
            Err(compositor::SurfaceError::Other)
        }
    }
}

impl graphics::Compositor for Compositor {
    type Renderer = Renderer;
    type Surface = wgpu::Surface<'static>;

    async fn with_backend(
        settings: graphics::Settings,
        _display: impl compositor::Display,
        compatible_window: impl compositor::Window,
        shell: Shell,
        backend: Option<&str>,
    ) -> Result<Self, graphics::Error> {
        match backend {
            None | Some("wgpu") => {
                let mut settings = Settings::from(settings);

                if let Some(backends) = wgpu::Backends::from_env() {
                    settings.backends = backends;
                }

                if let Some(present_mode) = settings::present_mode_from_env() {
                    settings.present_mode = present_mode;
                }

                Ok(new(settings, compatible_window, shell).await?)
            }
            Some(backend) => Err(graphics::Error::GraphicsAdapterNotFound {
                backend: "wgpu",
                reason: error::Reason::DidNotMatch {
                    preferred_backend: backend.to_owned(),
                },
            }),
        }
    }

    fn create_renderer(&self) -> Self::Renderer {
        Renderer::new(
            self.engine.clone(),
            self.settings.default_font,
            self.settings.default_text_size,
        )
    }

    fn create_surface<W: compositor::Window>(
        &mut self,
        window: W,
        width: u32,
        height: u32,
    ) -> Self::Surface {
        let mut surface = self
            .instance
            .create_surface(window)
            .expect("Create surface");

        if width > 0 && height > 0 {
            self.configure_surface(&mut surface, width, height);
        }

        surface
    }

    fn configure_surface(
        &mut self,
        surface: &mut Self::Surface,
        width: u32,
        height: u32,
    ) {
        surface.configure(
            &self.engine.device,
            &wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: self.format,
                color_space: wgpu::SurfaceColorSpace::Auto,
                present_mode: self.settings.present_mode,
                width,
                height,
                alpha_mode: self.alpha_mode,
                view_formats: vec![],
                desired_maximum_frame_latency: 1,
            },
        );
    }

    fn information(&self) -> compositor::Information {
        let information = self.adapter.get_info();

        compositor::Information {
            adapter: information.name,
            backend: format!("{:?}", information.backend),
        }
    }

    fn present(
        &mut self,
        renderer: &mut Self::Renderer,
        surface: &mut Self::Surface,
        viewport: &Viewport,
        background_color: Color,
        on_pre_present: impl FnOnce(),
    ) -> Result<(), compositor::SurfaceError> {
        present(
            renderer,
            surface,
            viewport,
            background_color,
            on_pre_present,
        )
    }

    fn screenshot(
        &mut self,
        renderer: &mut Self::Renderer,
        viewport: &Viewport,
        background_color: Color,
    ) -> Vec<u8> {
        renderer.screenshot(viewport, background_color)
    }
}

mod state;

use state::State;

pub use crate::core::window::{Event, Id, RedrawRequest, Settings};

use crate::conversion;
use crate::core::alignment;
use crate::core::input_method;
use crate::core::mouse;
use crate::core::renderer;
use crate::core::text;
use crate::core::theme;
use crate::core::time::Instant;
use crate::core::{
    Color, InputMethod, Padding, Point, Rectangle, Size, Text, Vector,
};
use crate::graphics::Compositor;
use crate::program::{self, Program};
use crate::runtime::window::raw_window_handle::{self, HasWindowHandle as _};

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::monitor::MonitorHandle;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// A process-wide native query used to suppress presents for fully hidden
/// windows on platforms where winit does not emit an occlusion event.
pub type WindowOcclusionQuery = fn(raw_window_handle::RawWindowHandle) -> bool;

static WINDOW_OCCLUSION_QUERY: OnceLock<WindowOcclusionQuery> = OnceLock::new();

/// One boundary in a successfully started window render cycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowFrameLifecycleEvent {
    /// The render cycle is about to enter widget draw and renderer prepare.
    Begin {
        /// The process-wide serial assigned to this render cycle.
        serial: u64,
    },
    /// The same render cycle completed a successful compositor present.
    Presented {
        /// The serial previously reported by the matching [`Self::Begin`].
        serial: u64,
    },
}

/// A process-wide observer for window frame lifecycle boundaries.
pub type WindowFrameLifecycleHook = fn(Id, WindowFrameLifecycleEvent);

// muxdock patch (ADR-0094): native terminal fallback needs to prove that its
// portable replacement was encoded in the exact window frame whose compositor
// present succeeded. A process-global serial also prevents one window from
// acknowledging another window's frame.
static WINDOW_FRAME_LIFECYCLE_HOOK: OnceLock<WindowFrameLifecycleHook> = OnceLock::new();
static LAST_WINDOW_FRAME_SERIAL: AtomicU64 = AtomicU64::new(0);

/// Install the native full-window occlusion query used by Window::can_redraw.
///
/// The callback is fail-open: callers should return false whenever native
/// visibility cannot be established with confidence.
pub fn set_window_occlusion_query(
    query: WindowOcclusionQuery,
) -> Result<(), WindowOcclusionQuery> {
    WINDOW_OCCLUSION_QUERY.set(query)
}

/// Install the optional process-wide window frame lifecycle observer.
///
/// The callback can be installed once and is invoked synchronously on the
/// render thread. It should therefore remain nonblocking. If the serial space
/// is ever exhausted, lifecycle notifications stop instead of wrapping and
/// reusing an earlier serial; window rendering itself continues normally.
pub fn set_window_frame_lifecycle_hook(
    hook: WindowFrameLifecycleHook,
) -> Result<(), WindowFrameLifecycleHook> {
    WINDOW_FRAME_LIFECYCLE_HOOK.set(hook)
}

fn next_window_frame_serial(counter: &AtomicU64) -> Option<u64> {
    let previous = counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |serial| {
            serial.checked_add(1)
        })
        .ok()?;
    previous.checked_add(1)
}

pub(crate) fn begin_window_frame(id: Id) -> Option<u64> {
    let hook = WINDOW_FRAME_LIFECYCLE_HOOK.get()?;
    let serial = next_window_frame_serial(&LAST_WINDOW_FRAME_SERIAL)?;
    hook(id, WindowFrameLifecycleEvent::Begin { serial });
    Some(serial)
}

pub(crate) fn window_frame_presented(id: Id, serial: u64) {
    if let Some(hook) = WINDOW_FRAME_LIFECYCLE_HOOK.get() {
        hook(id, WindowFrameLifecycleEvent::Presented { serial });
    }
}

// muxdock patch (ADR-0115): a widget deadline is a one-shot wake. The next
// frame may return RedrawRequest::Wait, so expiration must consume it.
pub(crate) fn take_due_redraw(
    redraw_at: &mut Option<Instant>,
    now: Instant,
) -> bool {
    redraw_at.take_if(|at| *at <= now).is_some()
}

#[cfg(test)]
mod redraw_deadline_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn one_shot_redraw_does_not_repeat_while_widgets_wait() {
        let start = Instant::now();
        let mut redraw_at = Some(start + Duration::from_millis(100));
        let mut frames = 0;

        // A tooltip or a stopped caret schedules one frame, then returns
        // Wait. Later event-loop wakes must not replay its expired timer.
        for millis in [20, 80, 100, 116, 132, 164, 500] {
            if take_due_redraw(
                &mut redraw_at,
                start + Duration::from_millis(millis),
            ) {
                frames += 1;
            }
        }

        assert_eq!(frames, 1);
        assert_eq!(redraw_at, None);
    }

    #[test]
    fn another_windows_early_wake_preserves_a_future_deadline() {
        let now = Instant::now();
        let later = now + Duration::from_millis(100);
        let mut redraw_at = Some(later);

        assert!(!take_due_redraw(&mut redraw_at, now));
        assert_eq!(redraw_at, Some(later));
    }

    #[test]
    fn widget_can_rearm_after_each_consumed_deadline() {
        let start = Instant::now();
        let mut redraw_at = None;
        assert!(!take_due_redraw(&mut redraw_at, start));

        for millis in [100, 200, 300] {
            let deadline = start + Duration::from_millis(millis);
            redraw_at = Some(deadline);
            assert!(take_due_redraw(&mut redraw_at, deadline));
            assert!(!take_due_redraw(
                &mut redraw_at,
                deadline + Duration::from_millis(16),
            ));
        }
    }
}

#[cfg(test)]
mod frame_lifecycle_tests {
    use super::*;

    #[test]
    fn frame_serials_are_monotonic_and_never_wrap() {
        let counter = AtomicU64::new(0);
        assert_eq!(next_window_frame_serial(&counter), Some(1));
        assert_eq!(next_window_frame_serial(&counter), Some(2));

        let exhausted = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_window_frame_serial(&exhausted), Some(u64::MAX));
        assert_eq!(next_window_frame_serial(&exhausted), None);
        assert_eq!(exhausted.load(Ordering::Relaxed), u64::MAX);
    }
}

pub struct WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    aliases: BTreeMap<winit::window::WindowId, Id>,
    entries: BTreeMap<Id, Window<P, C>>,
}

impl<P, C> WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub fn new() -> Self {
        Self {
            aliases: BTreeMap::new(),
            entries: BTreeMap::new(),
        }
    }

    pub fn insert(
        &mut self,
        id: Id,
        window: Arc<winit::window::Window>,
        program: &program::Instance<P>,
        compositor: &mut C,
        exit_on_close_request: bool,
        system_theme: theme::Mode,
    ) -> &mut Window<P, C> {
        let state = State::new(program, id, &window, system_theme);
        let surface_size = state.physical_size();
        let surface_version = state.surface_version();
        let surface = compositor.create_surface(
            window.clone(),
            surface_size.width,
            surface_size.height,
        );
        let renderer = compositor.create_renderer();

        let _ = self.aliases.insert(window.id(), id);

        let _ = self.entries.insert(
            id,
            Window {
                raw: window,
                state,
                exit_on_close_request,
                surface,
                surface_version,
                renderer,
                mouse_interaction: mouse::Interaction::None,
                redraw_at: None,
                preedit: None,
                ime_state: None,
            },
        );

        self.entries
            .get_mut(&id)
            .expect("Get window that was just inserted")
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_idle(&self) -> bool {
        self.entries
            .values()
            .all(|window| window.redraw_at.is_none())
    }

    pub fn redraw_at(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|window| window.redraw_at)
            .min()
    }

    pub fn first(&self) -> Option<&Window<P, C>> {
        self.entries.first_key_value().map(|(_id, window)| window)
    }

    pub fn iter_mut(
        &mut self,
    ) -> impl Iterator<Item = (Id, &mut Window<P, C>)> {
        self.entries.iter_mut().map(|(k, v)| (*k, v))
    }

    pub fn get(&self, id: Id) -> Option<&Window<P, C>> {
        self.entries.get(&id)
    }

    pub fn get_mut(&mut self, id: Id) -> Option<&mut Window<P, C>> {
        self.entries.get_mut(&id)
    }

    pub fn get_mut_alias(
        &mut self,
        id: winit::window::WindowId,
    ) -> Option<(Id, &mut Window<P, C>)> {
        let id = self.aliases.get(&id).copied()?;

        Some((id, self.get_mut(id)?))
    }

    pub fn last_monitor(&self) -> Option<MonitorHandle> {
        self.entries.values().last()?.raw.current_monitor()
    }

    pub fn remove(&mut self, id: Id) -> Option<Window<P, C>> {
        let window = self.entries.remove(&id)?;
        let _ = self.aliases.remove(&window.raw.id());

        Some(window)
    }
}

impl<P, C> Default for WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    fn default() -> Self {
        Self::new()
    }
}

pub struct Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub raw: Arc<winit::window::Window>,
    pub state: State<P>,
    pub exit_on_close_request: bool,
    pub mouse_interaction: mouse::Interaction,
    pub surface: C::Surface,
    pub surface_version: u64,
    pub renderer: P::Renderer,
    pub redraw_at: Option<Instant>,
    preedit: Option<Preedit<P::Renderer>>,
    ime_state: Option<(Rectangle, input_method::Purpose)>,
}

impl<P, C> Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub fn position(&self) -> Option<Point> {
        self.raw
            .outer_position()
            .ok()
            .map(|position| position.to_logical(self.raw.scale_factor()))
            .map(|position| Point {
                x: position.x,
                y: position.y,
            })
    }

    pub fn logical_size(&self) -> Size {
        self.state.logical_size()
    }

    pub fn can_redraw(&self) -> bool {
        if self.raw.is_minimized().unwrap_or(false) {
            return false;
        }

        let physical_size = self.state.physical_size();

        if physical_size.width == 0 || physical_size.height == 0 {
            return false;
        }

        let is_occluded = WINDOW_OCCLUSION_QUERY.get().is_some_and(|query| {
            self.raw
                .window_handle()
                .is_ok_and(|handle| query(handle.as_raw()))
        });

        !is_occluded
    }

    pub fn request_redraw_now(&mut self) {
        if self.can_redraw() {
            self.raw.request_redraw();
        } else {
            self.redraw_at = None;
        }
    }

    pub fn request_redraw(&mut self, redraw_request: RedrawRequest) {
        if !self.can_redraw() {
            self.redraw_at = None;
            return;
        }

        match redraw_request {
            RedrawRequest::NextFrame => {
                self.raw.request_redraw();
                self.redraw_at = None;
            }
            RedrawRequest::At(at) => {
                self.redraw_at = Some(at);
            }
            RedrawRequest::Wait => {}
        }
    }

    pub fn request_input_method(&mut self, input_method: InputMethod) {
        match input_method {
            InputMethod::Disabled => {
                self.disable_ime();
            }
            InputMethod::Enabled {
                cursor,
                purpose,
                preedit,
            } => {
                self.enable_ime(cursor, purpose);

                if let Some(preedit) = preedit {
                    if preedit.content.is_empty() {
                        self.preedit = None;
                    } else {
                        let mut overlay =
                            self.preedit.take().unwrap_or_else(Preedit::new);

                        overlay.update(
                            cursor,
                            &preedit,
                            self.state.background_color(),
                            &self.renderer,
                        );

                        self.preedit = Some(overlay);
                    }
                } else {
                    self.preedit = None;
                }
            }
        }
    }

    pub fn update_mouse(&mut self, interaction: mouse::Interaction) {
        if interaction != self.mouse_interaction {
            if let Some(icon) = conversion::mouse_interaction(interaction) {
                self.raw.set_cursor(icon);

                if self.mouse_interaction == mouse::Interaction::Hidden {
                    self.raw.set_cursor_visible(true);
                }
            } else {
                self.raw.set_cursor_visible(false);
            }

            self.mouse_interaction = interaction;
        }
    }

    pub fn draw_preedit(&mut self) {
        if let Some(preedit) = &self.preedit {
            preedit.draw(
                &mut self.renderer,
                self.state.text_color(),
                self.state.background_color(),
                &Rectangle::new(
                    Point::ORIGIN,
                    self.state.viewport().logical_size(),
                ),
            );
        }
    }

    fn enable_ime(
        &mut self,
        cursor: Rectangle,
        purpose: input_method::Purpose,
    ) {
        if self.ime_state.is_none() {
            self.raw.set_ime_allowed(true);
        }

        if self.ime_state != Some((cursor, purpose)) {
            self.raw.set_ime_cursor_area(
                LogicalPosition::new(cursor.x, cursor.y),
                LogicalSize::new(cursor.width, cursor.height),
            );
            // doyen patch (ADR-0281): winit anchors the composition under
            // the caret cell, so a candidate window flipped above it covers
            // the caret row; anchor it at the cell's top instead.
            #[cfg(target_os = "windows")]
            crate::ime_area::align_to_caret_cell(&self.raw, cursor);
            self.raw.set_ime_purpose(conversion::ime_purpose(purpose));

            self.ime_state = Some((cursor, purpose));
        }
    }

    fn disable_ime(&mut self) {
        if self.ime_state.is_some() {
            self.raw.set_ime_allowed(false);
            self.ime_state = None;
        }

        self.preedit = None;
    }
}

impl<P, C> raw_window_handle::HasWindowHandle for Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
{
    fn window_handle(
        &self,
    ) -> Result<
        raw_window_handle::WindowHandle<'_>,
        raw_window_handle::HandleError,
    > {
        self.raw.window_handle()
    }
}

impl<P, C> raw_window_handle::HasDisplayHandle for Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
{
    fn display_handle(
        &self,
    ) -> Result<
        raw_window_handle::DisplayHandle<'_>,
        raw_window_handle::HandleError,
    > {
        self.raw.display_handle()
    }
}

struct Preedit<Renderer>
where
    Renderer: text::Renderer,
{
    position: Point,
    content: Renderer::Paragraph,
    spans: Vec<text::Span<'static, (), Renderer::Font>>,
}

impl<Renderer> Preedit<Renderer>
where
    Renderer: text::Renderer,
{
    fn new() -> Self {
        Self {
            position: Point::ORIGIN,
            spans: Vec::new(),
            content: Renderer::Paragraph::default(),
        }
    }

    fn update(
        &mut self,
        cursor: Rectangle,
        preedit: &input_method::Preedit,
        background: Color,
        renderer: &Renderer,
    ) {
        self.position = cursor.position() + Vector::new(0.0, cursor.height);

        let background = Color {
            a: 1.0,
            ..background
        };

        let spans = match &preedit.selection {
            Some(selection) => {
                vec![
                    text::Span::new(&preedit.content[..selection.start]),
                    text::Span::new(if selection.start == selection.end {
                        "\u{200A}"
                    } else {
                        &preedit.content[selection.start..selection.end]
                    })
                    .color(background),
                    text::Span::new(&preedit.content[selection.end..]),
                ]
            }
            _ => vec![text::Span::new(&preedit.content)],
        };

        if spans != self.spans.as_slice() {
            use text::Paragraph as _;

            self.content = Renderer::Paragraph::with_spans(Text {
                content: &spans,
                bounds: Size::INFINITE,
                size: preedit
                    .text_size
                    .unwrap_or_else(|| renderer.default_size()),
                line_height: text::LineHeight::default(),
                font: renderer.default_font(),
                align_x: text::Alignment::Default,
                align_y: alignment::Vertical::Top,
                shaping: text::Shaping::Advanced,
                wrapping: text::Wrapping::None,
            });

            self.spans.clear();
            self.spans
                .extend(spans.into_iter().map(text::Span::to_static));
        }
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        color: Color,
        background: Color,
        viewport: &Rectangle,
    ) {
        use text::Paragraph as _;

        if self.content.min_width() < 1.0 {
            return;
        }

        let mut bounds = Rectangle::new(
            self.position - Vector::new(0.0, self.content.min_height()),
            self.content.min_bounds(),
        );

        bounds.x = bounds
            .x
            .max(viewport.x)
            .min(viewport.x + viewport.width - bounds.width);

        bounds.y = bounds
            .y
            .max(viewport.y)
            .min(viewport.y + viewport.height - bounds.height);

        renderer.with_layer(bounds, |renderer| {
            let background = Color {
                a: 1.0,
                ..background
            };

            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    ..Default::default()
                },
                background,
            );

            renderer.fill_paragraph(
                &self.content,
                bounds.position(),
                color,
                bounds,
            );

            const UNDERLINE: f32 = 2.0;

            renderer.fill_quad(
                renderer::Quad {
                    bounds: bounds.shrink(Padding {
                        top: bounds.height - UNDERLINE,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                color,
            );

            for span_bounds in self.content.span_bounds(1) {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: span_bounds
                            + (bounds.position() - Point::ORIGIN),
                        ..Default::default()
                    },
                    color,
                );
            }
        });
    }
}

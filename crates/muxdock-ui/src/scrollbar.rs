//! Windows-Terminal-style overlay scrollbar for the terminal pane.
//!
//! The scrollbar reads scrollback depth from the shared `ScreenBuffer` and
//! the current view offset from the shared `TerminalState`. It auto-hides
//! when there is no scrollback. Click-and-drag on the thumb scrolls the
//! view; mutations happen directly on the state handle so no round-trip
//! message is needed (same pattern as the shader widget's selection).

use std::sync::{Arc, Mutex};

use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke};
use iced::{Length, Point, Rectangle, Renderer, Size, Theme, mouse};
use muxdock_core::MutexExt;
use muxdock_core::vt::ScreenBuffer;
use muxdock_theme::ThemeTokens;

use crate::terminal_state::TerminalStateHandle;
use crate::theme_ext::ToIced;

pub type SharedScreen = Arc<Mutex<ScreenBuffer>>;

const SCROLLBAR_WIDTH: f32 = 12.0;
const THUMB_INSET_X: f32 = 2.0;
const THUMB_MIN_HEIGHT: f32 = 24.0;

#[derive(Default)]
pub struct ScrollbarState {
    drag: Option<DragAnchor>,
    hovered: bool,
}

#[derive(Clone, Copy)]
struct DragAnchor {
    cursor_y: f32,
    scroll_back_at_start: u32,
    last_scroll_back: u32,
    max_scroll: u32,
    track_height: f32,
    thumb_height: f32,
}

pub struct Scrollbar {
    screen: SharedScreen,
    state: TerminalStateHandle,
    theme: ThemeTokens,
    ui_scale: f32,
}

impl Scrollbar {
    #[must_use]
    pub fn new(
        screen: SharedScreen,
        state: TerminalStateHandle,
        theme: ThemeTokens,
        ui_scale: f32,
    ) -> Self {
        Self {
            screen,
            state,
            theme,
            ui_scale,
        }
    }

    /// Logical width of the lane the scrollbar occupies.
    #[must_use]
    pub fn lane_width(ui_scale: f32) -> f32 {
        SCROLLBAR_WIDTH * ui_scale
    }

    pub fn view<Message: 'static>(self) -> iced::Element<'static, Message> {
        let lane = Self::lane_width(self.ui_scale);
        canvas::Canvas::new(self)
            .width(Length::Fixed(lane))
            .height(Length::Fill)
            .into()
    }

    fn snapshot(&self) -> Snapshot {
        // Global lock order is terminal state -> screen. Synchronize viewport
        // pinning here too: a mouse event can arrive after PTY output but
        // before the next terminal frame has observed that output.
        let mut st = self.state.lock_or_recover();
        let screen = self.screen.lock_or_recover();
        let viewport = st.sync_viewport(&screen);
        let max_scroll = viewport.max_scroll();
        let visible_rows = u32::from(viewport.visible_rows(screen.size().rows).max(1));
        drop(screen);
        let scroll_back = st.scroll_back.min(max_scroll);
        drop(st);

        Snapshot {
            max_scroll,
            visible_rows,
            scroll_back,
        }
    }
}

#[derive(Copy, Clone)]
struct Snapshot {
    max_scroll: u32,
    visible_rows: u32,
    scroll_back: u32,
}

impl Snapshot {
    /// Compute (thumb_y, thumb_h) in canvas-local pixels.
    ///
    /// `scroll_back == 0` puts the thumb at the bottom of the track
    /// (live screen visible); `scroll_back == max_scroll` puts it at
    /// the top (oldest scrollback visible).
    fn thumb_rect(self, track_height: f32, ui_scale: f32) -> (f32, f32) {
        let total = u64::from(self.max_scroll) + u64::from(self.visible_rows.max(1));
        #[allow(clippy::cast_precision_loss)]
        let total_f = total.max(1) as f32;
        #[allow(clippy::cast_precision_loss)]
        let visible_f = self.visible_rows.max(1) as f32;
        let raw = (visible_f / total_f) * track_height;
        let min_h = THUMB_MIN_HEIGHT * ui_scale;
        let thumb_h = raw.max(min_h).min(track_height);

        let progress = if self.max_scroll == 0 {
            0.0
        } else {
            let p = f64::from(self.scroll_back) / f64::from(self.max_scroll);
            #[allow(clippy::cast_possible_truncation)]
            let p_f32 = p as f32;
            p_f32
        };
        let thumb_y = (1.0 - progress) * (track_height - thumb_h);
        (thumb_y, thumb_h)
    }
}

impl<Message> canvas::Program<Message, Theme, Renderer> for Scrollbar {
    type State = ScrollbarState;

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let snap = self.snapshot();
        let active = state.drag.is_some() || state.hovered;
        // Auto-hide (Warp-style): draw nothing when there's no scrollback, or
        // when the view is pinned to the live bottom and the lane is neither
        // hovered nor being dragged. The thumb appears the moment the user
        // scrolls up (scroll_back > 0) or hovers the lane, so at rest the
        // terminal has a clean right edge with no persistent gray strip.
        if snap.max_scroll == 0 || (snap.scroll_back == 0 && !active) {
            return Vec::new();
        }

        let mut frame = Frame::new(renderer, bounds.size());
        let track_h = bounds.height;
        let (thumb_y, thumb_h) = snap.thumb_rect(track_h, self.ui_scale);

        let inset = THUMB_INSET_X * self.ui_scale;
        let thumb_w = (bounds.width - inset * 2.0).max(2.0);
        let radius = (thumb_w * 0.5).min(thumb_h * 0.5);

        let mut color = self.theme.text_muted.to_iced();
        color.a = if active { 0.85 } else { 0.55 };

        let thumb_path = Path::rounded_rectangle(
            Point::new(inset, thumb_y),
            Size::new(thumb_w, thumb_h),
            radius.into(),
        );
        frame.fill(&thumb_path, color);

        if active {
            let mut outline = self.theme.bg_base.to_iced();
            outline.a = 0.35;
            frame.stroke(
                &thumb_path,
                Stroke::default().with_width(1.0).with_color(outline),
            );
        }

        vec![frame.into_geometry()]
    }

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        use iced::Event;
        use iced::mouse::{Button, Event as MouseEvent};

        let snap = self.snapshot();
        let cursor_in_bounds = cursor.position_in(bounds);

        let was_hovered = state.hovered;
        let now_hovered = cursor_in_bounds.is_some_and(|p| {
            let (thumb_y, thumb_h) = snap.thumb_rect(bounds.height, self.ui_scale);
            snap.max_scroll > 0 && p.y >= thumb_y && p.y <= thumb_y + thumb_h
        });
        state.hovered = now_hovered;

        if snap.max_scroll == 0 {
            if state.drag.take().is_some() {
                return Some(canvas::Action::request_redraw());
            }
            return if was_hovered {
                Some(canvas::Action::request_redraw())
            } else {
                None
            };
        }

        match event {
            Event::Mouse(MouseEvent::ButtonPressed(Button::Left)) => {
                let p = cursor_in_bounds?;
                let (thumb_y, thumb_h) = snap.thumb_rect(bounds.height, self.ui_scale);
                let on_thumb = p.y >= thumb_y && p.y <= thumb_y + thumb_h;

                let target_scroll = if on_thumb {
                    snap.scroll_back
                } else {
                    centre_scroll_for(p.y, thumb_h, bounds.height, snap.max_scroll)
                };

                if target_scroll != snap.scroll_back {
                    let mut st = self.state.lock_or_recover();
                    st.scroll_back = target_scroll;
                }

                let post = Snapshot {
                    scroll_back: target_scroll,
                    ..snap
                };
                let (_post_y, post_h) = post.thumb_rect(bounds.height, self.ui_scale);
                state.drag = Some(DragAnchor {
                    cursor_y: p.y,
                    scroll_back_at_start: target_scroll,
                    last_scroll_back: target_scroll,
                    max_scroll: snap.max_scroll,
                    track_height: bounds.height,
                    thumb_height: post_h,
                });
                Some(canvas::Action::request_redraw().and_capture())
            }
            Event::Mouse(MouseEvent::CursorMoved { .. }) => {
                let mut anchor = state.drag?;
                let p = cursor.position()?;
                let local_y = p.y - bounds.y;
                let (_, current_thumb_h) = snap.thumb_rect(bounds.height, self.ui_scale);
                let (next_anchor, rebased) =
                    rebase_drag_anchor(anchor, snap, bounds.height, current_thumb_h, local_y);
                anchor = next_anchor;
                if rebased {
                    state.drag = Some(anchor);
                }
                let new_scroll_back = drag_scroll_for_cursor(anchor, local_y);
                anchor.last_scroll_back = new_scroll_back;
                state.drag = Some(anchor);

                let mut st = self.state.lock_or_recover();
                let changed = st.scroll_back != new_scroll_back;
                if changed {
                    st.scroll_back = new_scroll_back;
                }
                drop(st);

                if changed || rebased {
                    Some(canvas::Action::request_redraw().and_capture())
                } else {
                    Some(canvas::Action::capture())
                }
            }
            Event::Mouse(MouseEvent::ButtonReleased(Button::Left)) => {
                if state.drag.take().is_some() {
                    Some(canvas::Action::request_redraw().and_capture())
                } else {
                    None
                }
            }
            _ => {
                if now_hovered == was_hovered {
                    None
                } else {
                    Some(canvas::Action::request_redraw())
                }
            }
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let snap = self.snapshot();
        if snap.max_scroll == 0 {
            return mouse::Interaction::default();
        }
        if state.drag.is_some() {
            return mouse::Interaction::Grabbing;
        }
        if let Some(p) = cursor.position_in(bounds) {
            let (thumb_y, thumb_h) = snap.thumb_rect(bounds.height, self.ui_scale);
            if p.y >= thumb_y && p.y <= thumb_y + thumb_h {
                return mouse::Interaction::Grab;
            }
            // Over the bare track: return None so the cursor still belongs
            // to the canvas below — keeps drag-selection working when the
            // pointer passes through this lane.
        }
        mouse::Interaction::default()
    }
}

/// Pick a `scroll_back` so that the thumb's centre lands at `cursor_y`.
fn centre_scroll_for(cursor_y: f32, thumb_h: f32, track_h: f32, max_scroll: u32) -> u32 {
    let travel = (track_h - thumb_h).max(1.0);
    let top = (cursor_y - thumb_h * 0.5).clamp(0.0, travel);
    let progress = 1.0 - top / travel;
    let max_f = f64::from(max_scroll);
    let target = (f64::from(progress) * max_f).round().clamp(0.0, max_f);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let v = target as u32;
    v
}

fn drag_scroll_for_cursor(anchor: DragAnchor, cursor_y: f32) -> u32 {
    let dy = cursor_y - anchor.cursor_y;
    let travel = (anchor.track_height - anchor.thumb_height).max(1.0);
    let max_f = f64::from(anchor.max_scroll);
    // Down -> towards bottom -> less scroll_back.
    let delta_rows = -(f64::from(dy) / f64::from(travel)) * max_f;
    let target = (f64::from(anchor.scroll_back_at_start) + delta_rows).clamp(0.0, max_f);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scroll_back = target.round() as u32;
    scroll_back
}

fn rebase_drag_anchor(
    anchor: DragAnchor,
    snapshot: Snapshot,
    track_height: f32,
    thumb_height: f32,
    cursor_y: f32,
) -> (DragAnchor, bool) {
    let max_scroll_changed = anchor.max_scroll != snapshot.max_scroll;
    let applied_scroll_changed = anchor.last_scroll_back != snapshot.scroll_back;
    let scroll_state_changed = max_scroll_changed || applied_scroll_changed;
    let geometry_changed = anchor.track_height.to_bits() != track_height.to_bits()
        || anchor.thumb_height.to_bits() != thumb_height.to_bits();
    let changed = scroll_state_changed || geometry_changed;
    if !changed {
        return (anchor, false);
    }
    (
        DragAnchor {
            cursor_y,
            scroll_back_at_start: snapshot.scroll_back,
            last_scroll_back: snapshot.scroll_back,
            max_scroll: snapshot.max_scroll,
            track_height,
            thumb_height,
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centre_scroll_at_top_picks_max() {
        assert_eq!(centre_scroll_for(0.0, 20.0, 200.0, 1000), 1000);
    }

    #[test]
    fn centre_scroll_at_bottom_picks_zero() {
        assert_eq!(centre_scroll_for(200.0, 20.0, 200.0, 1000), 0);
    }

    #[test]
    fn centre_scroll_at_middle_picks_half() {
        // travel = 180, top = 90, progress = 0.5 -> 500.
        assert_eq!(centre_scroll_for(100.0, 20.0, 200.0, 1000), 500);
    }

    #[test]
    fn thumb_rect_at_bottom_when_scroll_back_zero() {
        let snap = Snapshot {
            max_scroll: 100,
            visible_rows: 24,
            scroll_back: 0,
        };
        let (y, h) = snap.thumb_rect(200.0, 1.0);
        assert!((y + h - 200.0).abs() < 0.5, "thumb should sit at bottom");
    }

    #[test]
    fn thumb_rect_at_top_when_scroll_back_max() {
        let snap = Snapshot {
            max_scroll: 100,
            visible_rows: 24,
            scroll_back: 100,
        };
        let (y, _) = snap.thumb_rect(200.0, 1.0);
        assert!(y.abs() < 0.5, "thumb should sit at top");
    }

    #[test]
    fn drag_rebases_when_live_output_grows_history() {
        let anchor = DragAnchor {
            cursor_y: 80.0,
            scroll_back_at_start: 40,
            last_scroll_back: 40,
            max_scroll: 100,
            track_height: 200.0,
            thumb_height: 40.0,
        };
        // Output arrived while the pointer stayed still. Viewport pinning has
        // moved the current offset from 40 to 60. At scrollback capacity the
        // maximum can remain unchanged, so the last-applied value is the only
        // reliable evidence that this was not movement from the current drag.
        let snapshot = Snapshot {
            max_scroll: 100,
            visible_rows: 24,
            scroll_back: 60,
        };
        let (rebased, changed) = rebase_drag_anchor(anchor, snapshot, 200.0, 40.0, 80.0);
        assert!(changed);
        assert_eq!(drag_scroll_for_cursor(rebased, 80.0), 60);
    }

    #[test]
    fn drag_rebases_when_dpi_or_window_geometry_changes() {
        let anchor = DragAnchor {
            cursor_y: 80.0,
            scroll_back_at_start: 40,
            last_scroll_back: 40,
            max_scroll: 100,
            track_height: 200.0,
            thumb_height: 40.0,
        };
        let snapshot = Snapshot {
            max_scroll: 100,
            visible_rows: 30,
            scroll_back: 40,
        };
        let (rebased, changed) = rebase_drag_anchor(anchor, snapshot, 260.0, 52.0, 104.0);
        assert!(changed);
        assert_eq!(drag_scroll_for_cursor(rebased, 104.0), 40);
    }

    #[test]
    fn ordinary_drag_keeps_the_press_anchor() {
        let anchor = DragAnchor {
            cursor_y: 80.0,
            scroll_back_at_start: 40,
            last_scroll_back: 40,
            max_scroll: 100,
            track_height: 200.0,
            thumb_height: 40.0,
        };
        let snapshot = Snapshot {
            max_scroll: 100,
            visible_rows: 24,
            scroll_back: 40,
        };
        let (same, changed) = rebase_drag_anchor(anchor, snapshot, 200.0, 40.0, 96.0);
        assert!(!changed);
        assert_eq!(same.cursor_y.to_bits(), 80.0_f32.to_bits());
        assert_eq!(drag_scroll_for_cursor(same, 96.0), 30);
    }
}

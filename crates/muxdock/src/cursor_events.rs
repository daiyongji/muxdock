use std::any::TypeId;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::{StreamExt, future};
use iced::advanced::subscription::{
    Event as SubscriptionEvent, EventStream, Hasher, Recipe, from_recipe,
};
use iced::event::Status;
use iced::{Event, Point, Subscription, mouse, window};

/// Window-local cursor positions updated directly from iced's interaction
/// stream. Updating this cache never publishes an application message.
#[derive(Clone, Debug, Default)]
pub struct CursorCache {
    positions: Arc<Mutex<HashMap<window::Id, Point>>>,
    emit_moves: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorMove {
    pub window_id: window::Id,
    pub position: Point,
}

impl CursorCache {
    pub fn position(&self, window_id: window::Id) -> Option<Point> {
        self.positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&window_id)
            .copied()
    }

    pub fn subscription(&self, emit_moves: bool) -> Subscription<CursorMove> {
        self.emit_moves.store(emit_moves, Ordering::Relaxed);
        from_recipe(CursorEvents {
            positions: Arc::clone(&self.positions),
            emit_moves: Arc::clone(&self.emit_moves),
        })
    }
}

/// Observe the physical end of a left-button gesture even when an overlay or
/// another widget captured the release before the terminal widget saw it.
///
/// This recipe emits exactly one application message per physical release and
/// has no timer or idle wake. Its recipe identity is independent of terminal
/// session state, so iced retains one ordered listener for the whole gesture.
pub fn left_release_subscription(active: bool) -> Subscription<window::Id> {
    if active {
        from_recipe(LeftReleaseEvents)
    } else {
        Subscription::none()
    }
}

struct LeftReleaseEvents;

impl Recipe for LeftReleaseEvents {
    type Output = window::Id;

    fn hash(&self, state: &mut Hasher) {
        TypeId::of::<Self>().hash(state);
    }

    fn stream(
        self: Box<Self>,
        input: EventStream,
    ) -> iced::futures::stream::BoxStream<'static, Self::Output> {
        input
            .filter_map(|event| future::ready(left_release_window(&event)))
            .boxed()
    }
}

fn left_release_window(event: &SubscriptionEvent) -> Option<window::Id> {
    let SubscriptionEvent::Interaction {
        window,
        event: Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ..
    } = event
    else {
        return None;
    };
    Some(*window)
}

struct CursorEvents {
    positions: Arc<Mutex<HashMap<window::Id, Point>>>,
    emit_moves: Arc<AtomicBool>,
}

impl Recipe for CursorEvents {
    type Output = CursorMove;

    fn hash(&self, state: &mut Hasher) {
        TypeId::of::<Self>().hash(state);
        Arc::as_ptr(&self.positions).hash(state);
    }

    fn stream(
        self: Box<Self>,
        input: EventStream,
    ) -> iced::futures::stream::BoxStream<'static, Self::Output> {
        let positions = self.positions;
        let emit_moves = self.emit_moves;

        input
            .filter_map(move |event| {
                future::ready(process_cursor_event(
                    &positions,
                    emit_moves.load(Ordering::Relaxed),
                    &event,
                ))
            })
            .boxed()
    }
}

fn process_cursor_event(
    positions: &Mutex<HashMap<window::Id, Point>>,
    emit_moves: bool,
    event: &SubscriptionEvent,
) -> Option<CursorMove> {
    let SubscriptionEvent::Interaction {
        window,
        event: Event::Mouse(mouse::Event::CursorMoved { position }),
        status,
    } = event
    else {
        return None;
    };

    positions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(*window, *position);

    (emit_moves && *status == Status::Ignored).then_some(CursorMove {
        window_id: *window,
        position: *position,
    })
}

/// Preserve event-listener semantics for every ignored event except cursor
/// motion, which is cached without an application message.
pub fn non_cursor_event(event: Event, status: Status, _window_id: window::Id) -> Option<Event> {
    match (status, event) {
        (Status::Ignored, Event::Mouse(mouse::Event::CursorMoved { .. })) => None,
        (
            Status::Ignored,
            Event::Window(
                window::Event::Opened { .. }
                | window::Event::Moved(_)
                | window::Event::Resized(_)
                | window::Event::Rescaled(_)
                | window::Event::Closed
                | window::Event::CloseRequested
                | window::Event::Focused
                | window::Event::Unfocused
                | window::Event::RedrawRequested(_),
            ),
        ) => None,
        (Status::Ignored, event) => Some(event),
        (Status::Captured, _) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(window_id: window::Id, position: Point, status: Status) -> SubscriptionEvent {
        SubscriptionEvent::Interaction {
            window: window_id,
            event: Event::Mouse(mouse::Event::CursorMoved { position }),
            status,
        }
    }

    fn left_released(window_id: window::Id, status: Status) -> SubscriptionEvent {
        SubscriptionEvent::Interaction {
            window: window_id,
            event: Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            status,
        }
    }

    #[test]
    fn idle_moves_update_cache_without_messages() {
        let cache = CursorCache::default();
        let window_id = window::Id::unique();

        for x in 0_u16..100 {
            let position = Point::new(f32::from(x), 42.0);
            assert_eq!(
                process_cursor_event(
                    &cache.positions,
                    false,
                    &moved(window_id, position, Status::Ignored)
                ),
                None
            );
        }

        assert_eq!(cache.position(window_id), Some(Point::new(99.0, 42.0)));
    }

    #[test]
    fn active_drag_emits_only_ignored_moves_but_caches_captured_moves() {
        let cache = CursorCache::default();
        let window_id = window::Id::unique();
        let ignored = Point::new(12.0, 34.0);
        let captured = Point::new(56.0, 78.0);

        assert_eq!(
            process_cursor_event(
                &cache.positions,
                true,
                &moved(window_id, ignored, Status::Ignored)
            ),
            Some(CursorMove {
                window_id,
                position: ignored,
            })
        );
        assert_eq!(
            process_cursor_event(
                &cache.positions,
                true,
                &moved(window_id, captured, Status::Captured)
            ),
            None
        );
        assert_eq!(cache.position(window_id), Some(captured));
    }

    #[test]
    fn left_release_is_observed_even_when_an_overlay_captures_it() {
        let window_id = window::Id::unique();

        assert_eq!(
            left_release_window(&left_released(window_id, Status::Ignored)),
            Some(window_id)
        );
        assert_eq!(
            left_release_window(&left_released(window_id, Status::Captured)),
            Some(window_id)
        );
        assert!(
            left_release_window(&moved(window_id, Point::new(1.0, 2.0), Status::Captured))
                .is_none()
        );
    }

    fn release_recipe_hash(recipe: &LeftReleaseEvents) -> u64 {
        let mut hasher = Hasher::default();
        recipe.hash(&mut hasher);
        std::hash::Hasher::finish(&hasher)
    }

    #[test]
    fn release_recipe_identity_is_stable_across_rebuilds() {
        let before = release_recipe_hash(&LeftReleaseEvents);
        let after = release_recipe_hash(&LeftReleaseEvents);

        assert_eq!(before, after);
    }

    #[test]
    fn cursor_cache_keeps_independent_positions_per_window() {
        let cache = CursorCache::default();
        let first = window::Id::unique();
        let second = window::Id::unique();
        let first_position = Point::new(10.0, 20.0);
        let second_position = Point::new(30.0, 40.0);

        assert!(
            process_cursor_event(
                &cache.positions,
                false,
                &moved(first, first_position, Status::Ignored)
            )
            .is_none()
        );
        assert!(
            process_cursor_event(
                &cache.positions,
                false,
                &moved(second, second_position, Status::Ignored)
            )
            .is_none()
        );

        assert_eq!(cache.position(first), Some(first_position));
        assert_eq!(cache.position(second), Some(second_position));
    }

    #[test]
    fn drag_end_disables_move_messages_without_stopping_cache_updates() {
        let cache = CursorCache::default();
        let window_id = window::Id::unique();

        assert!(
            process_cursor_event(
                &cache.positions,
                true,
                &moved(window_id, Point::new(1.0, 2.0), Status::Ignored)
            )
            .is_some()
        );
        assert!(
            process_cursor_event(
                &cache.positions,
                false,
                &moved(window_id, Point::new(3.0, 4.0), Status::Ignored)
            )
            .is_none()
        );
        assert_eq!(cache.position(window_id), Some(Point::new(3.0, 4.0)));
    }

    #[test]
    fn generic_listener_drops_cursor_and_captured_events_only() {
        let window_id = window::Id::unique();
        let cursor = Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(1.0, 2.0),
        });
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));

        assert!(non_cursor_event(cursor, Status::Ignored, window_id).is_none());
        assert!(non_cursor_event(press.clone(), Status::Captured, window_id).is_none());
        assert_eq!(
            non_cursor_event(press.clone(), Status::Ignored, window_id),
            Some(press)
        );
    }

    #[test]
    fn generic_listener_deduplicates_window_events_but_keeps_file_drop() {
        let window_id = window::Id::unique();
        assert!(
            non_cursor_event(
                Event::Window(window::Event::Resized(iced::Size::new(800.0, 600.0))),
                Status::Ignored,
                window_id,
            )
            .is_none()
        );
        assert!(
            non_cursor_event(
                Event::Window(window::Event::Focused),
                Status::Ignored,
                window_id,
            )
            .is_none()
        );

        let dropped = Event::Window(window::Event::FileDropped("sample.txt".into()));
        assert_eq!(
            non_cursor_event(dropped.clone(), Status::Ignored, window_id),
            Some(dropped)
        );
    }
}

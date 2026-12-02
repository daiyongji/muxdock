//! Bounded observations of events delivered to the isolated GUI root widget.
//!
//! These are Iced UI events and the final cursor supplied for widget dispatch,
//! not raw WndProc records. The wrapper delegates every operation unchanged.

use std::io::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector, window};
use muxdock_ui::SideViewKind;

const EVENT_LIMIT: u16 = 128;
const ACTION_LIMIT: u16 = 128;

#[derive(Default)]
struct Budget {
    events: u16,
    actions: u16,
    sequence: u16,
}

impl Budget {
    fn event(&mut self) -> Option<u16> {
        if self.events == EVENT_LIMIT {
            return None;
        }
        self.events += 1;
        self.sequence += 1;
        Some(self.sequence)
    }

    fn action(&mut self) -> Option<u16> {
        if self.actions == ACTION_LIMIT {
            return None;
        }
        self.actions += 1;
        self.sequence += 1;
        Some(self.sequence)
    }
}

struct Recorder {
    started: Instant,
    budget: Mutex<Budget>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            budget: Mutex::new(Budget::default()),
        }
    }

    fn event_sequence(&self) -> Option<u16> {
        self.budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .event()
    }

    fn event_line(&self, sequence: u16, observation: EventObservation) {
        let EventObservation {
            window,
            event,
            cursor,
            bounds,
            captured,
            phase,
        } = observation;
        let _ = writeln!(
            std::io::stderr().lock(),
            "[isolated-gui-ui] seq={sequence} elapsed_us={} phase={phase} window={window:?} event={event:?} final_cursor={cursor:?} bounds={bounds:?} captured={captured}",
            self.started.elapsed().as_micros(),
        );
    }

    fn action(&self, action: Action) {
        let Some(sequence) = self
            .budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .action()
        else {
            return;
        };
        let elapsed_us = self.started.elapsed().as_micros();
        match action {
            Action::ToggleSidePanel { window, kind } => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "[isolated-gui-ui] seq={sequence} elapsed_us={elapsed_us} action=ToggleSidePanel window={window:?} kind={kind:?}"
                );
            }
            Action::TitleBarDrag { window } => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "[isolated-gui-ui] seq={sequence} elapsed_us={elapsed_us} action=TitleBarDrag window={window:?}"
                );
            }
            Action::WindowDragResize { window, direction } => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "[isolated-gui-ui] seq={sequence} elapsed_us={elapsed_us} action=WindowDragResize window={window:?} direction={direction:?}"
                );
            }
        }
    }
}

fn recorder() -> &'static Recorder {
    static RECORDER: OnceLock<Recorder> = OnceLock::new();
    RECORDER.get_or_init(Recorder::new)
}

/// Only fixed routing labels and window identities may enter the action log.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    ToggleSidePanel {
        window: Option<window::Id>,
        kind: SideViewKind,
    },
    TitleBarDrag {
        window: window::Id,
    },
    WindowDragResize {
        window: window::Id,
        direction: window::Direction,
    },
}

pub fn record_action(action: Action) {
    if muxdock_platform::app_scope::is_isolated() {
        recorder().action(action);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MouseEvent {
    Move { event_position: Point },
    Enter,
    Leave,
    LeftPressed,
    LeftReleased,
}

fn mouse_event(event: &Event) -> Option<MouseEvent> {
    match event {
        Event::Mouse(mouse::Event::CursorMoved { position }) => Some(MouseEvent::Move {
            event_position: *position,
        }),
        Event::Mouse(mouse::Event::CursorEntered) => Some(MouseEvent::Enter),
        Event::Mouse(mouse::Event::CursorLeft) => Some(MouseEvent::Leave),
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
            Some(MouseEvent::LeftPressed)
        }
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
            Some(MouseEvent::LeftReleased)
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct EventObservation {
    window: window::Id,
    event: MouseEvent,
    cursor: mouse::Cursor,
    bounds: Rectangle,
    captured: bool,
    phase: &'static str,
}

pub fn wrap<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    content: Element<'a, Message, Theme, Renderer>,
    window: window::Id,
) -> Element<'a, Message, Theme, Renderer> {
    if !muxdock_platform::app_scope::is_isolated() {
        return content;
    }
    Element::new(TraceRoot {
        content,
        window,
        recorder: recorder(),
    })
}

struct TraceRoot<'a, Message, Theme, Renderer: renderer::Renderer> {
    content: Element<'a, Message, Theme, Renderer>,
    window: window::Id,
    recorder: &'a Recorder,
}

impl<Message, Theme, Renderer: renderer::Renderer> Widget<Message, Theme, Renderer>
    for TraceRoot<'_, Message, Theme, Renderer>
{
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let observed = mouse_event(event).and_then(|event| {
            self.recorder.event_sequence().map(|sequence| {
                self.recorder.event_line(
                    sequence,
                    EventObservation {
                        window: self.window,
                        event,
                        cursor,
                        bounds: layout.bounds(),
                        captured: shell.is_event_captured(),
                        phase: "before",
                    },
                );
                (sequence, event)
            })
        });
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
        if let Some((sequence, event)) = observed {
            self.recorder.event_line(
                sequence,
                EventObservation {
                    window: self.window,
                    event,
                    cursor,
                    bounds: layout.bounds(),
                    captured: shell.is_event_captured(),
                    phase: "after",
                },
            );
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_gui_trace_budgets_events_and_actions_independently() {
        let mut budget = Budget::default();
        for sequence in 1..=EVENT_LIMIT {
            assert_eq!(budget.event(), Some(sequence));
        }
        assert_eq!(budget.event(), None);
        for offset in 1..=ACTION_LIMIT {
            assert_eq!(budget.action(), Some(EVENT_LIMIT + offset));
        }
        assert_eq!(budget.action(), None);
        assert_eq!(budget.event(), None);
        assert_eq!(budget.sequence, EVENT_LIMIT + ACTION_LIMIT);
    }

    #[test]
    fn isolated_gui_trace_mouse_allowlist_omits_keyboard_text_and_other_buttons() {
        let position = Point::new(39.0, 239.0);
        assert_eq!(
            mouse_event(&Event::Mouse(mouse::Event::CursorMoved { position })),
            Some(MouseEvent::Move {
                event_position: position
            })
        );
        assert_eq!(
            mouse_event(&Event::Mouse(mouse::Event::CursorLeft)),
            Some(MouseEvent::Leave)
        );
        assert_eq!(
            mouse_event(&Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Left
            ))),
            Some(MouseEvent::LeftPressed)
        );
        assert_eq!(
            mouse_event(&Event::Mouse(mouse::Event::ButtonReleased(
                mouse::Button::Left
            ))),
            Some(MouseEvent::LeftReleased)
        );
        assert_eq!(
            mouse_event(&Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Right
            ))),
            None
        );
        assert_eq!(
            mouse_event(&Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::empty()
            ))),
            None
        );
        assert_eq!(
            mouse_event(&Event::InputMethod(
                iced::advanced::input_method::Event::Commit("private text".to_owned())
            )),
            None
        );
    }
}

// Iced's built-in Null renderer `()` is available only with debug assertions.
#[cfg(all(test, debug_assertions))]
mod passthrough_tests {
    use super::*;
    use std::cell::Cell;

    struct Child<'a> {
        calls: &'a Cell<u32>,
        capture: bool,
        expected_event: Event,
        expected_cursor: mouse::Cursor,
    }

    impl Widget<u8, (), ()> for Child<'_> {
        fn tag(&self) -> tree::Tag {
            tree::Tag::of::<u32>()
        }
        fn state(&self) -> tree::State {
            tree::State::new(0_u32)
        }
        fn size(&self) -> Size<Length> {
            Size::new(Length::Fixed(40.0), Length::Fixed(50.0))
        }
        fn layout(
            &mut self,
            _tree: &mut Tree,
            _renderer: &(),
            _limits: &layout::Limits,
        ) -> layout::Node {
            layout::Node::new(Size::new(40.0, 50.0))
        }
        fn draw(
            &self,
            _tree: &Tree,
            _renderer: &mut (),
            _theme: &(),
            _style: &renderer::Style,
            _layout: Layout<'_>,
            _cursor: mouse::Cursor,
            _viewport: &Rectangle,
        ) {
        }
        fn update(
            &mut self,
            tree: &mut Tree,
            event: &Event,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            _renderer: &(),
            _clipboard: &mut dyn Clipboard,
            shell: &mut Shell<'_, u8>,
            viewport: &Rectangle,
        ) {
            self.calls.set(self.calls.get() + 1);
            *tree.state.downcast_mut::<u32>() += 1;
            assert_eq!(event, &self.expected_event);
            assert_eq!(cursor, self.expected_cursor);
            assert_eq!(layout.bounds(), Rectangle::with_size(Size::new(40.0, 50.0)));
            assert_eq!(*viewport, Rectangle::with_size(Size::new(80.0, 100.0)));
            shell.publish(9);
            if self.capture {
                shell.capture_event();
            }
        }
    }

    #[test]
    fn isolated_gui_trace_delegates_once_preserving_tree_message_capture_and_redraw() {
        for capture in [false, true] {
            let calls = Cell::new(0);
            let recorder = Recorder::new();
            let event = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
            let cursor = mouse::Cursor::Available(Point::new(15.0, 25.0));
            let mut element: Element<'_, u8, (), ()> = Element::new(TraceRoot {
                content: Element::new(Child {
                    calls: &calls,
                    capture,
                    expected_event: event.clone(),
                    expected_cursor: cursor,
                }),
                window: window::Id::unique(),
                recorder: &recorder,
            });
            let mut tree = Tree::new(element.as_widget());
            assert_eq!(tree.tag, tree::Tag::of::<u32>());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &(),
                &layout::Limits::new(Size::ZERO, Size::new(80.0, 100.0)),
            );
            let mut messages = vec![7];
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &event,
                Layout::new(&node),
                cursor,
                &(),
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::with_size(Size::new(80.0, 100.0)),
            );
            assert_eq!(calls.get(), 1);
            assert_eq!(*tree.state.downcast_ref::<u32>(), 1);
            assert_eq!(shell.is_event_captured(), capture);
            assert_eq!(shell.redraw_request(), window::RedrawRequest::Wait);
            assert!(!shell.is_layout_invalid());
            assert!(!shell.are_widgets_invalid());
            assert_eq!(messages, [7, 9]);
        }
    }
}

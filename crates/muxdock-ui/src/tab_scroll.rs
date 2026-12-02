//! Horizontal tab scrolling with active-tab visibility and measured drop slots.

use std::sync::{Arc, Mutex};

use iced::advanced::widget::{Operation, Tree, operation, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer, text};
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector};

/// Last rendered tab geometry, shared with the window's drag hit test.
#[derive(Clone, Debug, Default)]
pub struct TabBarViewportHandle(Arc<Mutex<Option<TabBarViewport>>>);

#[derive(Debug)]
struct TabBarViewport {
    bounds: Rectangle,
    offset: f32,
    midpoints: Vec<f32>,
}

impl TabBarViewportHandle {
    /// Insertion slot under a window-relative cursor, including horizontal scroll.
    pub fn insertion_at(&self, cursor: Point) -> Option<usize> {
        let guard = self.0.lock().ok()?;
        let viewport = guard.as_ref()?;
        if !viewport.bounds.contains(cursor) {
            return None;
        }
        let x = cursor.x - viewport.bounds.x + viewport.offset;
        let slot = Some(
            viewport
                .midpoints
                .iter()
                .position(|&mid| x < mid)
                .unwrap_or(viewport.midpoints.len()),
        );
        drop(guard);
        slot
    }
}

pub struct TabScroll<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer> {
    pub content: Element<'a, Message, Theme, Renderer>,
    pub active: Option<usize>,
    /// Row-child indices of real tabs; excludes the drag insertion marker.
    pub tab_children: Vec<usize>,
    pub viewport: Option<TabBarViewportHandle>,
}

#[derive(Default)]
struct State {
    last_selection: Option<(Option<usize>, usize)>,
    width: f32,
}

#[derive(Default)]
struct ScrollOperation {
    reveal: Option<(f32, f32)>,
    delta: f32,
    offset: f32,
    changed: bool,
}

fn reveal_offset(offset: f32, width: f32, content_width: f32, span: Option<(f32, f32)>) -> f32 {
    let max_offset = (content_width - width).max(0.0);
    let offset = offset.clamp(0.0, max_offset);
    let Some((left, right)) = span else {
        return offset;
    };
    let next = if left < offset || right - left > width {
        left
    } else if right > offset + width {
        right - width
    } else {
        offset
    };
    next.clamp(0.0, max_offset)
}

impl Operation for ScrollOperation {
    fn traverse(&mut self, _operate: &mut dyn FnMut(&mut dyn Operation)) {}

    fn scrollable(
        &mut self,
        _id: Option<&iced::advanced::widget::Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        state: &mut dyn operation::Scrollable,
    ) {
        let max_offset = (content_bounds.width - bounds.width).max(0.0);
        let next = reveal_offset(
            translation.x,
            bounds.width,
            content_bounds.width,
            self.reveal,
        );
        self.offset = (next + self.delta).clamp(0.0, max_offset).round();
        self.changed = (self.offset - translation.x).abs() >= 0.5;
        if self.changed {
            state.scroll_to(operation::scrollable::AbsoluteOffset {
                x: Some(self.offset),
                y: None,
            });
        }
    }
}

fn wheel_delta(event: &Event) -> Option<f32> {
    let Event::Mouse(mouse::Event::WheelScrolled { delta }) = event else {
        return None;
    };
    let (x, y, factor) = match *delta {
        mouse::ScrollDelta::Lines { x, y } => (x, y, 60.0),
        mouse::ScrollDelta::Pixels { x, y } => (x, y, 1.0),
    };
    // Native horizontal gestures keep their axis. Ordinary vertical wheels
    // browse the tab strip without needing Shift or a trackpad.
    Some(-if x == 0.0 { y } else { x } * factor)
}

impl<Message, Theme, Renderer> TabScroll<'_, Message, Theme, Renderer>
where
    Renderer: text::Renderer,
{
    fn record_viewport(&self, layout: Layout<'_>, offset: f32) {
        let Some(handle) = &self.viewport else {
            return;
        };
        let Some(row) = layout.children().next() else {
            return;
        };
        let midpoints = row
            .children()
            .enumerate()
            .filter(|(index, _)| self.tab_children.contains(index))
            .map(|(_, tab)| tab.bounds().center_x() - layout.bounds().x)
            .collect();
        if let Ok(mut guard) = handle.0.lock() {
            *guard = Some(TabBarViewport {
                bounds: layout.bounds(),
                offset,
                midpoints,
            });
        }
    }
}

impl<'a, Message: 'a, Theme: 'a, Renderer: text::Renderer + 'a> Widget<Message, Theme, Renderer>
    for TabScroll<'a, Message, Theme, Renderer>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        let state = tree.state.downcast_mut::<State>();
        let selection = (self.active, self.tab_children.len());
        if state.last_selection != Some(selection)
            || (state.width - node.size().width).abs() > f32::EPSILON
        {
            let active_span = self
                .active
                .and_then(|index| self.tab_children.get(index))
                .and_then(|&index| node.children().first()?.children().get(index))
                .map(|tab| (tab.bounds().x, tab.bounds().x + tab.size().width));
            let mut operation = ScrollOperation {
                reveal: active_span,
                ..ScrollOperation::default()
            };
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                Layout::new(&node),
                renderer,
                &mut operation,
            );
            state.last_selection = Some(selection);
            state.width = node.size().width;
        }
        node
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
            .operate(&mut tree.children[0], layout, renderer, operation);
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
        if let Some(delta) = wheel_delta(event)
            .filter(|_| !shell.is_event_captured() && cursor.is_over(layout.bounds()))
        {
            let mut operation = ScrollOperation {
                delta,
                ..ScrollOperation::default()
            };
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                layout,
                renderer,
                &mut operation,
            );
            if operation.changed {
                shell.capture_event();
                shell.request_redraw();
            }
            self.record_viewport(layout, operation.offset);
            return;
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        let mut operation = ScrollOperation::default();
        self.content.as_widget_mut().operate(
            &mut tree.children[0],
            layout,
            renderer,
            &mut operation,
        );
        self.record_viewport(layout, operation.offset);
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use iced::advanced::clipboard;
    use iced::widget::{Space, mouse_area, row, scrollable};

    fn strip(active: usize, count: u8) -> TabScroll<'static, u8, iced::Theme, ()> {
        let content = scrollable(row((0..count).map(|index| {
            mouse_area(Space::new().width(100).height(Length::Fill))
                .on_press(index)
                .into()
        })))
        .width(Length::Fill)
        .height(40)
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new()
                .width(6)
                .scroller_width(6)
                .spacing(1),
        ));
        TabScroll {
            content: content.into(),
            active: Some(active),
            tab_children: (0..usize::from(count)).collect(),
            viewport: Some(TabBarViewportHandle::default()),
        }
    }

    fn layout_strip(
        widget: &mut TabScroll<'_, u8, iced::Theme, ()>,
        tree: &mut Tree,
        width: f32,
    ) -> layout::Node {
        widget
            .layout(
                tree,
                &(),
                &layout::Limits::new(Size::ZERO, Size::new(width, 40.0)),
            )
            .move_to(Point::new(40.0, 20.0))
    }

    fn send(
        widget: &mut TabScroll<'_, u8, iced::Theme, ()>,
        tree: &mut Tree,
        node: &layout::Node,
        event: &Event,
        point: Point,
    ) -> (bool, Vec<u8>) {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        widget.update(
            tree,
            event,
            Layout::new(node),
            mouse::Cursor::Available(point),
            &(),
            &mut clipboard::Null,
            &mut shell,
            &Rectangle::INFINITE,
        );
        (shell.is_event_captured(), messages)
    }

    fn offset(
        widget: &mut TabScroll<'_, u8, iced::Theme, ()>,
        tree: &mut Tree,
        node: &layout::Node,
    ) -> f32 {
        let mut operation = ScrollOperation::default();
        widget.content.as_widget_mut().operate(
            &mut tree.children[0],
            Layout::new(node),
            &(),
            &mut operation,
        );
        operation.offset
    }

    fn wheel(y: f32) -> Event {
        Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y },
        })
    }

    #[test]
    fn last_active_tab_is_revealed_on_first_layout_and_resize() {
        let mut widget = strip(5, 6);
        let mut tree = Tree::new(&widget as &dyn Widget<u8, iced::Theme, ()>);
        let node = layout_strip(&mut widget, &mut tree, 250.0);
        assert!((offset(&mut widget, &mut tree, &node) - 350.0).abs() < f32::EPSILON);
        let node = layout_strip(&mut widget, &mut tree, 150.0);
        assert!((offset(&mut widget, &mut tree, &node) - 450.0).abs() < f32::EPSILON);
        widget.active = Some(0);
        let node = layout_strip(&mut widget, &mut tree, 150.0);
        assert!(offset(&mut widget, &mut tree, &node).abs() < f32::EPSILON);
    }

    #[test]
    fn ordinary_wheel_scrolls_without_revealing_active_again_on_relayout() {
        let mut widget = strip(0, 6);
        let mut tree = Tree::new(&widget as &dyn Widget<u8, iced::Theme, ()>);
        let node = layout_strip(&mut widget, &mut tree, 250.0);
        assert!(
            send(
                &mut widget,
                &mut tree,
                &node,
                &wheel(-2.0),
                Point::new(100.0, 30.0)
            )
            .0
        );
        let node = layout_strip(&mut widget, &mut tree, 250.0);
        assert!((offset(&mut widget, &mut tree, &node) - 120.0).abs() < f32::EPSILON);
        assert!(
            !send(
                &mut widget,
                &mut tree,
                &node,
                &wheel(-2.0),
                Point::new(10.0, 30.0)
            )
            .0
        );
        assert!((offset(&mut widget, &mut tree, &node) - 120.0).abs() < f32::EPSILON);
    }

    #[test]
    fn scrolling_updates_clicks_and_drag_slots_using_rendered_bounds() {
        let mut widget = strip(0, 6);
        let handle = widget.viewport.clone().unwrap_or_default();
        let mut tree = Tree::new(&widget as &dyn Widget<u8, iced::Theme, ()>);
        let node = layout_strip(&mut widget, &mut tree, 250.0);
        let point = Point::new(100.0, 30.0);
        send(&mut widget, &mut tree, &node, &wheel(-2.0), point);
        assert_eq!(handle.insertion_at(point), Some(2));
        let (_, messages) = send(
            &mut widget,
            &mut tree,
            &node,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            point,
        );
        assert_eq!(messages, vec![1]);
        assert_eq!(handle.insertion_at(Point::new(10.0, 30.0)), None);
    }

    #[test]
    fn scrollbar_click_does_not_press_a_tab() {
        let mut widget = strip(0, 6);
        let mut tree = Tree::new(&widget as &dyn Widget<u8, iced::Theme, ()>);
        let node = layout_strip(&mut widget, &mut tree, 250.0);
        let (captured, messages) = send(
            &mut widget,
            &mut tree,
            &node,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Point::new(240.0, 57.0),
        );
        assert!(captured);
        assert!(messages.is_empty());
        assert!(offset(&mut widget, &mut tree, &node) > 0.0);
    }

    #[test]
    fn no_overflow_does_not_capture_wheel_and_tab_closure_resets_scroll() {
        let mut widget = strip(5, 6);
        let mut tree = Tree::new(&widget as &dyn Widget<u8, iced::Theme, ()>);
        layout_strip(&mut widget, &mut tree, 250.0);
        widget = strip(1, 2);
        widget.diff(&mut tree);
        let node = layout_strip(&mut widget, &mut tree, 250.0);
        assert!(offset(&mut widget, &mut tree, &node).abs() < f32::EPSILON);
        assert!(
            !send(
                &mut widget,
                &mut tree,
                &node,
                &wheel(-2.0),
                Point::new(100.0, 30.0)
            )
            .0
        );
    }

    #[test]
    fn wheel_accepts_horizontal_trackpad_and_pixel_vertical_deltas() {
        assert_eq!(
            wheel_delta(&Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: -12.0, y: 80.0 }
            })),
            Some(12.0)
        );
        assert_eq!(
            wheel_delta(&Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0.0, y: -8.0 }
            })),
            Some(8.0)
        );
        assert!(
            (reveal_offset(40.0, 50.0, 300.0, Some((100.0, 200.0))) - 100.0).abs() < f32::EPSILON
        );
    }
}

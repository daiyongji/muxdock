//! Clip content that is narrower than its layout floor instead of reflowing it.
//!
//! The Projects / Agent Dock sidebar can be dragged down to zero width
//! (ADR-0215). Below a floor, reflowing its rows would stack every word of a
//! card on its own line. This wrapper lays the content out at the floor width
//! and shows only the left part that fits, so a narrow sidebar still shows the
//! start of each project name.

use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Size, Vector};

/// Lay `content` out at least `floor` wide and clip it to the space it is
/// given. At or above the floor it is a transparent pass-through.
pub fn wrap<'a, Message: 'a>(content: Element<'a, Message>, floor: f32) -> Element<'a, Message> {
    Element::new(NarrowClip { content, floor })
}

struct NarrowClip<'a, Message> {
    content: Element<'a, Message>,
    floor: f32,
}

/// Width the content is laid out at for a given visible width.
fn layout_width(visible: f32, floor: f32) -> f32 {
    if floor.is_finite() {
        visible.max(floor)
    } else {
        visible
    }
}

/// The cursor the content may see. Over the hidden (clipped) part of the
/// content the pointer is really over whatever lies beside the panel, so the
/// content must not react to it there.
fn visible_cursor(cursor: mouse::Cursor, visible: Rectangle, content: Rectangle) -> mouse::Cursor {
    match cursor.position() {
        Some(point) if content.contains(point) && !visible.contains(point) => {
            mouse::Cursor::Unavailable
        }
        _ => cursor,
    }
}

fn is_clipped(visible: Rectangle, content: Rectangle) -> bool {
    content.width > visible.width + 0.5
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for NarrowClip<'a, Message> {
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
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let max = limits.max();
        let width = layout_width(max.width, self.floor);
        let content_limits = layout::Limits::new(
            Size::new(limits.min().width.min(width), limits.min().height),
            Size::new(width, max.height),
        );
        let node = self
            .content
            .as_widget_mut()
            .layout(tree, renderer, &content_limits);
        let content_size = node.size();
        let size = Size::new(
            content_size.width.min(max.width),
            content_size.height.min(max.height),
        );
        layout::Node::with_children(size, vec![node])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(content) = layout.children().next() {
            self.content
                .as_widget_mut()
                .operate(tree, content, renderer, operation);
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let Some(content) = layout.children().next() else {
            return;
        };
        let cursor = visible_cursor(cursor, layout.bounds(), content.bounds());
        self.content.as_widget_mut().update(
            tree, event, content, cursor, renderer, clipboard, shell, viewport,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let Some(content) = layout.children().next() else {
            return;
        };
        let bounds = layout.bounds();
        if !is_clipped(bounds, content.bounds()) {
            self.content
                .as_widget()
                .draw(tree, renderer, theme, style, content, cursor, viewport);
            return;
        }
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        let cursor = visible_cursor(cursor, bounds, content.bounds());
        renderer.with_layer(clip, |renderer| {
            self.content
                .as_widget()
                .draw(tree, renderer, theme, style, content, cursor, &clip);
        });
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let Some(content) = layout.children().next() else {
            return mouse::Interaction::None;
        };
        let cursor = visible_cursor(cursor, layout.bounds(), content.bounds());
        self.content
            .as_widget()
            .mouse_interaction(tree, content, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let content = layout.children().next()?;
        self.content
            .as_widget_mut()
            .overlay(tree, content, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Point;

    fn rect(x: f32, width: f32) -> Rectangle {
        Rectangle {
            x,
            y: 0.0,
            width,
            height: 100.0,
        }
    }

    #[test]
    fn content_keeps_the_floor_width_when_the_panel_is_narrower() {
        assert!((layout_width(40.0, 180.0) - 180.0).abs() < f32::EPSILON);
        assert!((layout_width(0.0, 180.0) - 180.0).abs() < f32::EPSILON);
    }

    #[test]
    fn content_follows_the_panel_at_or_above_the_floor() {
        assert!((layout_width(180.0, 180.0) - 180.0).abs() < f32::EPSILON);
        assert!((layout_width(300.0, 180.0) - 300.0).abs() < f32::EPSILON);
        assert!((layout_width(300.0, f32::NAN) - 300.0).abs() < f32::EPSILON);
    }

    #[test]
    fn pointer_over_the_hidden_part_is_not_seen_by_the_content() {
        let visible = rect(44.0, 40.0);
        let content = rect(44.0, 180.0);
        let hidden = mouse::Cursor::Available(Point::new(150.0, 10.0));
        assert_eq!(
            visible_cursor(hidden, visible, content),
            mouse::Cursor::Unavailable
        );
    }

    #[test]
    fn pointer_over_the_visible_part_or_elsewhere_passes_through() {
        let visible = rect(44.0, 40.0);
        let content = rect(44.0, 180.0);
        for point in [Point::new(60.0, 10.0), Point::new(400.0, 10.0)] {
            let cursor = mouse::Cursor::Available(point);
            assert_eq!(visible_cursor(cursor, visible, content), cursor);
        }
        assert_eq!(
            visible_cursor(mouse::Cursor::Unavailable, visible, content),
            mouse::Cursor::Unavailable
        );
    }

    #[test]
    fn only_content_wider_than_the_panel_is_clipped() {
        assert!(is_clipped(rect(0.0, 40.0), rect(0.0, 180.0)));
        assert!(!is_clipped(rect(0.0, 180.0), rect(0.0, 180.0)));
    }
}

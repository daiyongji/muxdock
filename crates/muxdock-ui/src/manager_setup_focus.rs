//! Transparent pointer-focus notification for the Manager setup sidebar.
//!
//! Publish before child dispatch so a text input that captures the press still
//! acquires sidebar keyboard ownership. The notification does not capture it.

use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Size, Vector, touch};

pub fn wrap<'a, Message: Clone + 'a>(
    content: Element<'a, Message>,
    on_focus: Message,
) -> Element<'a, Message> {
    Element::new(FocusPanel { content, on_focus })
}

struct FocusPanel<'a, Message> {
    content: Element<'a, Message>,
    on_focus: Message,
}

fn focuses_panel(event: &Event, bounds: Rectangle, cursor: mouse::Cursor) -> bool {
    match event {
        Event::Mouse(mouse::Event::ButtonPressed(_)) => cursor.is_over(bounds),
        Event::Touch(touch::Event::FingerPressed { position, .. }) => bounds.contains(*position),
        _ => false,
    }
}

impl<'a, Message: Clone + 'a> Widget<Message, iced::Theme, iced::Renderer>
    for FocusPanel<'a, Message>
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
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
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
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if !shell.is_event_captured() && focuses_panel(event, layout.bounds(), cursor) {
            shell.publish(self.on_focus.clone());
        }
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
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
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Point;

    #[test]
    fn manager_setup_focus_only_pointer_presses_inside_panel_acquire_ownership() {
        let bounds = Rectangle {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 200.0,
        };
        let inside = mouse::Cursor::Available(Point::new(20.0, 30.0));
        let outside = mouse::Cursor::Available(Point::new(200.0, 30.0));
        let pressed = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        assert!(focuses_panel(&pressed, bounds, inside));
        assert!(!focuses_panel(&pressed, bounds, outside));
        assert!(!focuses_panel(&pressed, bounds, mouse::Cursor::Unavailable));
        assert!(!focuses_panel(
            &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            inside
        ));
        assert!(!focuses_panel(
            &Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::empty()
            )),
            bounds,
            inside
        ));
        let touch = Event::Touch(touch::Event::FingerPressed {
            id: touch::Finger(1),
            position: Point::new(20.0, 30.0),
        });
        assert!(focuses_panel(&touch, bounds, mouse::Cursor::Unavailable));
        let moved = Event::Touch(touch::Event::FingerMoved {
            id: touch::Finger(1),
            position: Point::new(20.0, 30.0),
        });
        assert!(!focuses_panel(&moved, bounds, mouse::Cursor::Unavailable));
    }
}

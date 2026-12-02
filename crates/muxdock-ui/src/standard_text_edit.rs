//! Iced text widgets with Windows-standard editing affordances.
//!
//! MuxDock keeps its cross-platform, GPU-composited iced controls. This wrapper
//! adds native Windows context menus, undo/redo history, and the classic
//! Windows clipboard shortcuts without introducing child windows.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use iced::advanced::widget::{self, Operation, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, clipboard, input_method, layout, mouse};
use iced::keyboard::{self, key};
use iced::widget::{self as iced_widget, text_editor as iced_text_editor};
use iced::{Element, Event, Font, Length, Padding, Pixels, Rectangle, Size, alignment};
use muxdock_platform::text_edit::{
    TextEditCommand, TextEditMenuLabels, TextEditMenuState,
    native_text_edit_context_menu_available, show_text_edit_context_menu,
    windows_text_edit_shortcuts,
};

use crate::i18n::tr;

const HISTORY_LIMIT: usize = 100;
const EDIT_GROUP_WINDOW: Duration = Duration::from_millis(750);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditClass {
    Typing,
    Backspace,
    Delete,
    Other,
}

impl EditClass {
    fn can_coalesce(self) -> bool {
        matches!(self, Self::Typing | Self::Backspace | Self::Delete)
    }
}

#[derive(Debug, Clone)]
struct EditHistory {
    current: String,
    undo: VecDeque<String>,
    redo: Vec<String>,
    last_edit: Option<(EditClass, Instant)>,
}

impl EditHistory {
    fn new(value: &str) -> Self {
        Self {
            current: value.to_owned(),
            undo: VecDeque::new(),
            redo: Vec::new(),
            last_edit: None,
        }
    }

    fn sync_external(&mut self, value: &str) {
        if self.current != value {
            self.current.clear();
            self.current.push_str(value);
            self.undo.clear();
            self.redo.clear();
            self.last_edit = None;
        }
    }

    fn record(&mut self, value: String, class: EditClass, now: Instant) {
        if self.current == value {
            return;
        }

        let coalesces = class.can_coalesce()
            && self.last_edit.is_some_and(|(previous, at)| {
                previous == class && now.saturating_duration_since(at) <= EDIT_GROUP_WINDOW
            });
        if !coalesces {
            if self.undo.len() == HISTORY_LIMIT {
                self.undo.pop_front();
            }
            self.undo.push_back(self.current.clone());
        }

        self.current = value;
        self.redo.clear();
        self.last_edit = Some((class, now));
    }

    fn break_group(&mut self) {
        self.last_edit = None;
    }

    fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn undo(&mut self) -> Option<String> {
        let target = self.undo.pop_back()?;
        self.redo.push(std::mem::replace(&mut self.current, target));
        self.last_edit = None;
        Some(self.current.clone())
    }

    fn redo(&mut self) -> Option<String> {
        let target = self.redo.pop()?;
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.pop_front();
        }
        self.undo
            .push_back(std::mem::replace(&mut self.current, target));
        self.last_edit = None;
        Some(self.current.clone())
    }
}

fn menu_labels() -> TextEditMenuLabels<'static> {
    TextEditMenuLabels {
        undo: tr("Undo"),
        redo: tr("Redo"),
        cut: tr("Cut"),
        copy: tr("Copy"),
        paste: tr("Paste"),
        delete: tr("Delete"),
        select_all: tr("Select All"),
    }
}

fn key_pressed(event: &Event) -> Option<(&keyboard::Key, key::Physical, keyboard::Modifiers)> {
    let Event::Keyboard(keyboard::Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        ..
    }) = event
    else {
        return None;
    };
    Some((key, *physical_key, *modifiers))
}

fn standard_shortcut(event: &Event) -> Option<TextEditCommand> {
    standard_shortcut_for(event, windows_text_edit_shortcuts())
}

fn standard_shortcut_for(event: &Event, windows_aliases: bool) -> Option<TextEditCommand> {
    let (key, physical, modifiers) = key_pressed(event)?;
    if !windows_aliases || modifiers.alt() {
        return None;
    }

    let latin = key.to_latin(physical);
    if modifiers.command() {
        return match latin {
            Some('z') if modifiers.shift() => Some(TextEditCommand::Redo),
            Some('z') => Some(TextEditCommand::Undo),
            Some('y') if !modifiers.shift() => Some(TextEditCommand::Redo),
            Some('x') if !modifiers.shift() => Some(TextEditCommand::Cut),
            _ if !modifiers.shift() && matches!(key, keyboard::Key::Named(key::Named::Insert)) => {
                Some(TextEditCommand::Copy)
            }
            _ => None,
        };
    }

    if modifiers.shift() && !modifiers.control() {
        return match key {
            keyboard::Key::Named(key::Named::Insert) => Some(TextEditCommand::Paste),
            keyboard::Key::Named(key::Named::Delete) => Some(TextEditCommand::Cut),
            _ => None,
        };
    }

    None
}

fn menu_state(
    history: &EditHistory,
    has_selection: bool,
    has_clipboard_text: bool,
    allow_clipboard_export: bool,
) -> TextEditMenuState {
    TextEditMenuState {
        can_undo: history.can_undo(),
        can_redo: history.can_redo(),
        can_cut: has_selection && allow_clipboard_export,
        can_copy: has_selection && allow_clipboard_export,
        can_paste: has_clipboard_text,
        can_delete: has_selection,
        can_select_all: !history.current.is_empty(),
    }
}

fn edit_class(event: &Event) -> EditClass {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed { key, text, .. }) => match key {
            keyboard::Key::Named(key::Named::Backspace) => EditClass::Backspace,
            keyboard::Key::Named(key::Named::Delete) => EditClass::Delete,
            _ if text
                .as_ref()
                .is_some_and(|value| value.chars().any(|character| !character.is_control())) =>
            {
                EditClass::Typing
            }
            _ => EditClass::Other,
        },
        _ => EditClass::Other,
    }
}

fn breaks_edit_group(event: &Event) -> bool {
    match event {
        Event::Mouse(mouse::Event::ButtonPressed(_)) | Event::Touch(_) => true,
        Event::Keyboard(keyboard::Event::KeyPressed { key, text, .. }) => {
            !matches!(
                key,
                keyboard::Key::Named(key::Named::Backspace | key::Named::Delete)
            ) && text
                .as_ref()
                .is_none_or(|value| value.chars().all(char::is_control))
        }
        _ => false,
    }
}

fn propagate_shell<Inner, Outer>(inner: &mut Shell<'_, Inner>, outer: &mut Shell<'_, Outer>) {
    if inner.is_event_captured() {
        outer.capture_event();
    }
    inner.revalidate_layout(|| outer.invalidate_layout());
    if inner.are_widgets_invalid() {
        outer.invalidate_widgets();
    }
    outer.request_redraw_at(inner.redraw_request());
    outer.request_input_method(inner.input_method());
}

fn synthetic_character_event(character: char, code: key::Code) -> Event {
    Event::Keyboard(keyboard::Event::KeyPressed {
        key: keyboard::Key::Character(character.to_string().into()),
        modified_key: keyboard::Key::Character(character.to_string().into()),
        physical_key: key::Physical::Code(code),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::CTRL,
        text: None,
        repeat: false,
    })
}

fn synthetic_character_release(character: char, code: key::Code) -> Event {
    Event::Keyboard(keyboard::Event::KeyReleased {
        key: keyboard::Key::Character(character.to_string().into()),
        modified_key: keyboard::Key::Character(character.to_string().into()),
        physical_key: key::Physical::Code(code),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::CTRL,
    })
}

fn synthetic_delete_event() -> Event {
    Event::Keyboard(keyboard::Event::KeyPressed {
        key: keyboard::Key::Named(key::Named::Delete),
        modified_key: keyboard::Key::Named(key::Named::Delete),
        physical_key: key::Physical::Code(key::Code::Delete),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
        text: None,
        repeat: false,
    })
}

fn synthetic_delete_release() -> Event {
    Event::Keyboard(keyboard::Event::KeyReleased {
        key: keyboard::Key::Named(key::Named::Delete),
        modified_key: keyboard::Key::Named(key::Named::Delete),
        physical_key: key::Physical::Code(key::Code::Delete),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
    })
}

#[derive(Debug, Clone)]
enum InputEvent {
    Input(String),
    Paste(String),
    Submit,
}

#[derive(Debug)]
struct InputState {
    history: EditHistory,
    modifiers: keyboard::Modifiers,
}

impl InputState {
    fn new(value: &str) -> Self {
        Self {
            history: EditHistory::new(value),
            modifiers: keyboard::Modifiers::empty(),
        }
    }
}

type InnerInput<'a> = iced_widget::TextInput<'a, InputEvent>;
type InnerInputState =
    iced_widget::text_input::State<<iced::Renderer as iced::advanced::text::Renderer>::Paragraph>;

/// A single-line iced input with native Windows editing affordances.
#[must_use]
pub struct TextInput<'a, Message> {
    inner: InnerInput<'a>,
    value: String,
    on_input: Option<Box<dyn Fn(String) -> Message + 'a>>,
    on_paste: Option<Box<dyn Fn(String) -> Message + 'a>>,
    on_submit: Option<Message>,
    secure: bool,
}

/// Create a single-line input with Windows-standard editing behavior.
pub fn text_input<'a, Message: Clone + 'a>(
    placeholder: &str,
    value: &str,
) -> TextInput<'a, Message> {
    TextInput {
        inner: iced_widget::text_input(placeholder, value),
        value: value.to_owned(),
        on_input: None,
        on_paste: None,
        on_submit: None,
        secure: false,
    }
}

impl<'a, Message: Clone + 'a> TextInput<'a, Message> {
    pub fn id(mut self, id: impl Into<widget::Id>) -> Self {
        self.inner = self.inner.id(id);
        self
    }

    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self.inner = self.inner.secure(secure);
        self
    }

    pub fn on_input(mut self, on_input: impl Fn(String) -> Message + 'a) -> Self {
        self.inner = self.inner.on_input(InputEvent::Input);
        self.on_input = Some(Box::new(on_input));
        self
    }

    pub fn on_submit(mut self, on_submit: Message) -> Self {
        self.inner = self.inner.on_submit(InputEvent::Submit);
        self.on_submit = Some(on_submit);
        self
    }

    pub fn on_paste(mut self, on_paste: impl Fn(String) -> Message + 'a) -> Self {
        self.inner = self.inner.on_paste(InputEvent::Paste);
        self.on_paste = Some(Box::new(on_paste));
        self
    }

    pub fn font(mut self, font: Font) -> Self {
        self.inner = self.inner.font(font);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.inner = self.inner.width(width);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.inner = self.inner.padding(padding);
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.inner = self.inner.size(size);
        self
    }

    pub fn line_height(mut self, line_height: impl Into<iced::advanced::text::LineHeight>) -> Self {
        self.inner = self.inner.line_height(line_height);
        self
    }

    pub fn align_x(mut self, alignment: impl Into<alignment::Horizontal>) -> Self {
        self.inner = self.inner.align_x(alignment);
        self
    }

    pub fn style(
        mut self,
        style: impl Fn(&iced::Theme, iced_widget::text_input::Status) -> iced_widget::text_input::Style
        + 'a,
    ) -> Self {
        self.inner = self.inner.style(style);
        self
    }

    fn inner_state(tree: &Tree) -> &InnerInputState {
        tree.state.downcast_ref::<InnerInputState>()
    }

    fn inner_state_mut(tree: &mut Tree) -> &mut InnerInputState {
        tree.state.downcast_mut::<InnerInputState>()
    }

    fn is_focused(tree: &Tree) -> bool {
        Self::inner_state(tree).is_focused()
    }

    fn selection(tree: &Tree, value: &str) -> Option<String> {
        let value = iced_widget::text_input::Value::new(value);
        let (start, end) = Self::inner_state(tree).cursor().selection(&value)?;
        Some(value.select(start, end).to_string())
    }

    #[allow(clippy::too_many_arguments)]
    fn forward(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut InputState,
        class: EditClass,
        replaying: bool,
    ) {
        let mut messages = Vec::new();
        {
            let mut inner_shell = Shell::new(&mut messages);
            Widget::update(
                &mut self.inner,
                tree,
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                &mut inner_shell,
                viewport,
            );
            propagate_shell(&mut inner_shell, shell);
        }

        for message in messages {
            match message {
                InputEvent::Input(value) => {
                    if replaying {
                        state.history.current.clone_from(&value);
                        state.history.break_group();
                    } else if windows_text_edit_shortcuts() {
                        state.history.record(value.clone(), class, Instant::now());
                    } else {
                        state.history.current.clone_from(&value);
                    }

                    if let Some(output) = self.on_input.as_ref().map(|handler| handler(value)) {
                        shell.publish(output);
                    }
                }
                InputEvent::Paste(value) => {
                    if replaying {
                        state.history.current.clone_from(&value);
                        state.history.break_group();
                    } else if windows_text_edit_shortcuts() {
                        state.history.record(value.clone(), class, Instant::now());
                    } else {
                        state.history.current.clone_from(&value);
                    }

                    if let Some(output) = self
                        .on_paste
                        .as_ref()
                        .or(self.on_input.as_ref())
                        .map(|handler| handler(value))
                    {
                        shell.publish(output);
                    }
                }
                InputEvent::Submit => {
                    if let Some(on_submit) = &self.on_submit {
                        shell.publish(on_submit.clone());
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_ctrl_character(
        &mut self,
        tree: &mut Tree,
        character: char,
        code: key::Code,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut InputState,
        class: EditClass,
    ) {
        for event in [
            Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL)),
            synthetic_character_event(character, code),
            synthetic_character_release(character, code),
            Event::Keyboard(keyboard::Event::ModifiersChanged(state.modifiers)),
        ] {
            self.forward(
                tree, &event, layout, cursor, renderer, clipboard, shell, viewport, state, class,
                false,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_all(
        &mut self,
        tree: &mut Tree,
        value: String,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut InputState,
    ) {
        Self::inner_state_mut(tree).select_all();
        self.forward(
            tree,
            &Event::InputMethod(input_method::Event::Commit(value)),
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
            state,
            EditClass::Other,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_command(
        &mut self,
        tree: &mut Tree,
        command: TextEditCommand,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut InputState,
    ) {
        let selection = Self::selection(tree, &state.history.current);
        match command {
            TextEditCommand::Undo => {
                if let Some(value) = state.history.undo() {
                    self.replace_all(
                        tree, value, layout, cursor, renderer, clipboard, shell, viewport, state,
                    );
                }
            }
            TextEditCommand::Redo => {
                if let Some(value) = state.history.redo() {
                    self.replace_all(
                        tree, value, layout, cursor, renderer, clipboard, shell, viewport, state,
                    );
                }
            }
            TextEditCommand::Cut if !self.secure => {
                if let Some(selection) = selection {
                    clipboard.write(clipboard::Kind::Standard, selection);
                    self.apply_command(
                        tree,
                        TextEditCommand::Delete,
                        layout,
                        cursor,
                        renderer,
                        clipboard,
                        shell,
                        viewport,
                        state,
                    );
                }
            }
            TextEditCommand::Copy if !self.secure => {
                if let Some(selection) = selection {
                    clipboard.write(clipboard::Kind::Standard, selection);
                }
            }
            TextEditCommand::Paste => self.send_ctrl_character(
                tree,
                'v',
                key::Code::KeyV,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
                state,
                EditClass::Other,
            ),
            TextEditCommand::Delete if selection.is_some() => {
                for event in [
                    Event::Keyboard(keyboard::Event::ModifiersChanged(
                        keyboard::Modifiers::empty(),
                    )),
                    synthetic_delete_event(),
                    synthetic_delete_release(),
                    Event::Keyboard(keyboard::Event::ModifiersChanged(state.modifiers)),
                ] {
                    self.forward(
                        tree,
                        &event,
                        layout,
                        cursor,
                        renderer,
                        clipboard,
                        shell,
                        viewport,
                        state,
                        EditClass::Other,
                        false,
                    );
                }
            }
            TextEditCommand::SelectAll => {
                Self::inner_state_mut(tree).select_all();
                state.history.break_group();
                shell.request_redraw();
            }
            TextEditCommand::Cut | TextEditCommand::Copy | TextEditCommand::Delete => {}
        }
    }
}

impl<'a, Message: Clone + 'a> Widget<Message, iced::Theme, iced::Renderer>
    for TextInput<'a, Message>
{
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<InputState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(InputState::new(&self.value))
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(
            &self.inner as &dyn Widget<InputEvent, iced::Theme, iced::Renderer>,
        )]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state
            .downcast_mut::<InputState>()
            .history
            .sync_external(&self.value);
        self.inner.diff(&mut tree.children[0]);
    }

    fn size(&self) -> Size<Length> {
        Widget::<InputEvent, iced::Theme, iced::Renderer>::size(&self.inner)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        Widget::layout(&mut self.inner, &mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        Widget::operate(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            operation,
        );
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
        let state = tree.state.downcast_mut::<InputState>();
        let inner_tree = &mut tree.children[0];

        if let Event::Keyboard(
            keyboard::Event::ModifiersChanged(modifiers)
            | keyboard::Event::KeyPressed { modifiers, .. }
            | keyboard::Event::KeyReleased { modifiers, .. },
        ) = event
        {
            state.modifiers = *modifiers;
        }

        let native_right_press = native_text_edit_context_menu_available()
            && matches!(
                event,
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
            );
        let cursor_is_over = cursor.is_over(layout.bounds());
        // iced only changes text focus on a left press. Every sibling still
        // receives this right press, so mirror its outside-unfocus behavior.
        if native_right_press && !cursor_is_over && Self::is_focused(inner_tree) {
            Self::inner_state_mut(inner_tree).unfocus();
            shell.request_redraw();
        }

        if Self::is_focused(inner_tree)
            && let Some(command) = standard_shortcut(event)
        {
            self.apply_command(
                inner_tree, command, layout, cursor, renderer, clipboard, shell, viewport, state,
            );
            shell.capture_event();
            return;
        }

        if native_right_press && self.on_input.is_some() && cursor_is_over {
            Self::inner_state_mut(inner_tree).focus();
            let has_selection = Self::selection(inner_tree, &state.history.current).is_some();
            let has_clipboard_text = clipboard
                .read(clipboard::Kind::Standard)
                .is_some_and(|value| !value.is_empty());
            let command = show_text_edit_context_menu(
                menu_state(
                    &state.history,
                    has_selection,
                    has_clipboard_text,
                    !self.secure,
                ),
                menu_labels(),
            );
            if let Some(command) = command {
                self.apply_command(
                    inner_tree, command, layout, cursor, renderer, clipboard, shell, viewport,
                    state,
                );
            }
            state.history.break_group();
            shell.capture_event();
            shell.request_redraw();
            return;
        }

        if breaks_edit_group(event) {
            state.history.break_group();
        }
        self.forward(
            inner_tree,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
            state,
            edit_class(event),
            false,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        Widget::draw(
            &self.inner,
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
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        Widget::mouse_interaction(
            &self.inner,
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }
}

impl<'a, Message: Clone + 'a> From<TextInput<'a, Message>> for Element<'a, Message> {
    fn from(input: TextInput<'a, Message>) -> Self {
        Element::new(input)
    }
}

#[derive(Debug, Clone)]
enum EditorEvent {
    Action(iced_text_editor::Action),
}

#[derive(Debug)]
struct EditorState {
    history: EditHistory,
    pending: Option<(String, EditClass, Instant)>,
}

impl EditorState {
    fn new(value: &str) -> Self {
        Self {
            history: EditHistory::new(value),
            pending: None,
        }
    }

    fn reconcile(&mut self, value: &str) {
        if let Some((before, class, at)) = self.pending.take()
            && before == self.history.current
            && before != value
        {
            self.history.record(value.to_owned(), class, at);
            return;
        }
        self.history.sync_external(value);
    }
}

type InnerEditor<'a> =
    iced_widget::TextEditor<'a, iced::advanced::text::highlighter::PlainText, EditorEvent>;

/// A multi-line iced editor with native Windows editing affordances.
#[must_use]
pub struct TextEditor<'a, Message> {
    inner: InnerEditor<'a>,
    content: &'a iced_text_editor::Content,
    on_action: Option<Box<dyn Fn(iced_text_editor::Action) -> Message + 'a>>,
}

/// Create a multi-line editor with Windows-standard editing behavior.
pub fn text_editor<'a, Message: Clone + 'a>(
    content: &'a iced_text_editor::Content,
) -> TextEditor<'a, Message> {
    TextEditor {
        inner: iced_widget::text_editor(content),
        content,
        on_action: None,
    }
}

impl<'a, Message: Clone + 'a> TextEditor<'a, Message> {
    pub fn id(mut self, id: impl Into<widget::Id>) -> Self {
        self.inner = self.inner.id(id);
        self
    }

    pub fn placeholder(mut self, placeholder: &'a str) -> Self {
        self.inner = self.inner.placeholder(placeholder);
        self
    }

    pub fn on_action(
        mut self,
        on_action: impl Fn(iced_text_editor::Action) -> Message + 'a,
    ) -> Self {
        self.inner = self.inner.on_action(EditorEvent::Action);
        self.on_action = Some(Box::new(on_action));
        self
    }

    pub fn font(mut self, font: impl Into<Font>) -> Self {
        self.inner = self.inner.font(font);
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.inner = self.inner.size(size);
        self
    }

    pub fn width(mut self, width: impl Into<Pixels>) -> Self {
        self.inner = self.inner.width(width);
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.inner = self.inner.height(height);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.inner = self.inner.padding(padding);
        self
    }

    pub fn wrapping(mut self, wrapping: iced::advanced::text::Wrapping) -> Self {
        self.inner = self.inner.wrapping(wrapping);
        self
    }

    pub fn style(
        mut self,
        style: impl Fn(&iced::Theme, iced_text_editor::Status) -> iced_text_editor::Style + 'a,
    ) -> Self {
        self.inner = self.inner.style(style);
        self
    }

    #[allow(clippy::too_many_arguments)]
    fn forward(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut EditorState,
        class: EditClass,
        replaying: bool,
    ) {
        let mut messages = Vec::new();
        {
            let mut inner_shell = Shell::new(&mut messages);
            Widget::update(
                &mut self.inner,
                tree,
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                &mut inner_shell,
                viewport,
            );
            propagate_shell(&mut inner_shell, shell);
        }

        for EditorEvent::Action(action) in messages {
            if action.is_edit() && !replaying && windows_text_edit_shortcuts() {
                state.pending = Some((state.history.current.clone(), class, Instant::now()));
            }
            if let Some(on_action) = &self.on_action {
                shell.publish(on_action(action));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_ctrl_character(
        &mut self,
        tree: &mut Tree,
        character: char,
        code: key::Code,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut EditorState,
        class: EditClass,
    ) {
        for event in [
            synthetic_character_event(character, code),
            synthetic_character_release(character, code),
        ] {
            self.forward(
                tree, &event, layout, cursor, renderer, clipboard, shell, viewport, state, class,
                false,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_all(
        &mut self,
        tree: &mut Tree,
        value: String,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut EditorState,
    ) {
        for event in [
            synthetic_character_event('a', key::Code::KeyA),
            synthetic_character_release('a', key::Code::KeyA),
            Event::InputMethod(input_method::Event::Commit(value)),
        ] {
            self.forward(
                tree,
                &event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
                state,
                EditClass::Other,
                true,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_command(
        &mut self,
        tree: &mut Tree,
        command: TextEditCommand,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
        state: &mut EditorState,
    ) {
        let selection = self.content.selection();
        match command {
            TextEditCommand::Undo => {
                if let Some(value) = state.history.undo() {
                    self.replace_all(
                        tree, value, layout, cursor, renderer, clipboard, shell, viewport, state,
                    );
                }
            }
            TextEditCommand::Redo => {
                if let Some(value) = state.history.redo() {
                    self.replace_all(
                        tree, value, layout, cursor, renderer, clipboard, shell, viewport, state,
                    );
                }
            }
            TextEditCommand::Cut => {
                if let Some(selection) = selection {
                    clipboard.write(clipboard::Kind::Standard, selection);
                    self.apply_command(
                        tree,
                        TextEditCommand::Delete,
                        layout,
                        cursor,
                        renderer,
                        clipboard,
                        shell,
                        viewport,
                        state,
                    );
                }
            }
            TextEditCommand::Copy => {
                if let Some(selection) = selection {
                    clipboard.write(clipboard::Kind::Standard, selection);
                }
            }
            TextEditCommand::Paste => self.send_ctrl_character(
                tree,
                'v',
                key::Code::KeyV,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
                state,
                EditClass::Other,
            ),
            TextEditCommand::Delete if selection.is_some() => self.forward(
                tree,
                &synthetic_delete_event(),
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
                state,
                EditClass::Other,
                false,
            ),
            TextEditCommand::SelectAll => self.send_ctrl_character(
                tree,
                'a',
                key::Code::KeyA,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
                state,
                EditClass::Other,
            ),
            TextEditCommand::Delete => {}
        }
    }
}

struct FocusOperation {
    focused: bool,
    request_focus: bool,
    request_unfocus: bool,
}

impl Operation for FocusOperation {
    fn traverse(&mut self, _operate: &mut dyn FnMut(&mut dyn Operation)) {}

    fn focusable(
        &mut self,
        _id: Option<&widget::Id>,
        _bounds: Rectangle,
        state: &mut dyn widget::operation::Focusable,
    ) {
        if self.request_focus {
            state.focus();
        } else if self.request_unfocus {
            state.unfocus();
        }
        self.focused = state.is_focused();
    }
}

impl<'a, Message: Clone + 'a> Widget<Message, iced::Theme, iced::Renderer>
    for TextEditor<'a, Message>
{
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<EditorState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(EditorState::new(&self.content.text()))
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(
            &self.inner as &dyn Widget<EditorEvent, iced::Theme, iced::Renderer>,
        )]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state
            .downcast_mut::<EditorState>()
            .reconcile(&self.content.text());
        self.inner.diff(&mut tree.children[0]);
    }

    fn size(&self) -> Size<Length> {
        Widget::<EditorEvent, iced::Theme, iced::Renderer>::size(&self.inner)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        Widget::layout(&mut self.inner, &mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        Widget::operate(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            operation,
        );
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
        let state = tree.state.downcast_mut::<EditorState>();
        let inner_tree = &mut tree.children[0];
        let mut focus = FocusOperation {
            focused: false,
            request_focus: false,
            request_unfocus: false,
        };
        Widget::operate(&mut self.inner, inner_tree, layout, renderer, &mut focus);

        let native_right_press = native_text_edit_context_menu_available()
            && matches!(
                event,
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
            );
        let cursor_is_over = cursor.is_over(layout.bounds());
        // Keep right-click focus exclusive among sibling editors even though
        // the underlying iced widget only performs this bookkeeping on left click.
        if native_right_press && !cursor_is_over && focus.focused {
            let mut unfocus = FocusOperation {
                focused: false,
                request_focus: false,
                request_unfocus: true,
            };
            Widget::operate(&mut self.inner, inner_tree, layout, renderer, &mut unfocus);
            focus.focused = false;
            shell.request_redraw();
        }

        if focus.focused
            && let Some(command) = standard_shortcut(event)
        {
            self.apply_command(
                inner_tree, command, layout, cursor, renderer, clipboard, shell, viewport, state,
            );
            shell.capture_event();
            return;
        }

        if native_right_press && self.on_action.is_some() && cursor_is_over {
            let mut focus = FocusOperation {
                focused: false,
                request_focus: true,
                request_unfocus: false,
            };
            Widget::operate(&mut self.inner, inner_tree, layout, renderer, &mut focus);
            let has_selection = self.content.selection().is_some();
            let has_clipboard_text = clipboard
                .read(clipboard::Kind::Standard)
                .is_some_and(|value| !value.is_empty());
            let command = show_text_edit_context_menu(
                menu_state(&state.history, has_selection, has_clipboard_text, true),
                menu_labels(),
            );
            if let Some(command) = command {
                self.apply_command(
                    inner_tree, command, layout, cursor, renderer, clipboard, shell, viewport,
                    state,
                );
            }
            state.history.break_group();
            shell.capture_event();
            shell.request_redraw();
            return;
        }

        if breaks_edit_group(event) {
            state.history.break_group();
        }
        self.forward(
            inner_tree,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
            state,
            edit_class(event),
            false,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        Widget::draw(
            &self.inner,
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
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        Widget::mouse_interaction(
            &self.inner,
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }
}

impl<'a, Message: Clone + 'a> From<TextEditor<'a, Message>> for Element<'a, Message> {
    fn from(editor: TextEditor<'a, Message>) -> Self {
        Element::new(editor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(
        key: keyboard::Key,
        physical_key: key::Code,
        modifiers: keyboard::Modifiers,
    ) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: key::Physical::Code(physical_key),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    }

    #[test]
    fn typing_is_one_undo_group_until_navigation_breaks_it() {
        let start = Instant::now();
        let mut history = EditHistory::new("");
        history.record("a".into(), EditClass::Typing, start);
        history.record(
            "ab".into(),
            EditClass::Typing,
            start + Duration::from_millis(10),
        );

        assert_eq!(history.undo(), Some(String::new()));
        assert_eq!(history.redo(), Some("ab".into()));

        history.break_group();
        history.record("abc".into(), EditClass::Typing, start);
        assert_eq!(history.undo(), Some("ab".into()));
    }

    #[test]
    fn external_value_change_resets_stale_history() {
        let mut history = EditHistory::new("a");
        history.record("ab".into(), EditClass::Typing, Instant::now());
        history.sync_external("server value");

        assert!(!history.can_undo());
        assert!(!history.can_redo());
        assert_eq!(history.current, "server value");
    }

    #[test]
    fn redo_is_discarded_by_a_new_edit() {
        let mut history = EditHistory::new("a");
        history.record("ab".into(), EditClass::Other, Instant::now());
        assert_eq!(history.undo(), Some("a".into()));
        history.record("ax".into(), EditClass::Other, Instant::now());

        assert!(!history.can_redo());
    }

    #[test]
    fn history_is_bounded() {
        let mut history = EditHistory::new("0");
        for index in 1..=(HISTORY_LIMIT + 10) {
            history.record(index.to_string(), EditClass::Other, Instant::now());
        }

        assert_eq!(history.undo.len(), HISTORY_LIMIT);
    }

    #[test]
    fn undo_and_redo_shortcuts_use_physical_latin_keys() {
        // Ctrl is not the command key on macOS, where the aliases are off.
        if !windows_text_edit_shortcuts() {
            return;
        }
        let ctrl_z = synthetic_character_event('z', key::Code::KeyZ);
        assert_eq!(
            standard_shortcut_for(&ctrl_z, true),
            Some(TextEditCommand::Undo)
        );
        assert_eq!(standard_shortcut_for(&ctrl_z, false), None);

        let ctrl_shift_z = key_event(
            keyboard::Key::Character("z".into()),
            key::Code::KeyZ,
            keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT,
        );
        assert_eq!(
            standard_shortcut_for(&ctrl_shift_z, true),
            Some(TextEditCommand::Redo)
        );

        let ctrl_y = synthetic_character_event('y', key::Code::KeyY);
        assert_eq!(
            standard_shortcut_for(&ctrl_y, true),
            Some(TextEditCommand::Redo)
        );
        assert_eq!(standard_shortcut_for(&ctrl_y, false), None);

        let ctrl_x = synthetic_character_event('x', key::Code::KeyX);
        assert_eq!(standard_shortcut_for(&ctrl_x, false), None);
    }

    #[test]
    fn windows_clipboard_aliases_are_supported() {
        if !windows_text_edit_shortcuts() {
            return;
        }
        let ctrl_insert = key_event(
            keyboard::Key::Named(key::Named::Insert),
            key::Code::Insert,
            keyboard::Modifiers::CTRL,
        );
        let shift_insert = key_event(
            keyboard::Key::Named(key::Named::Insert),
            key::Code::Insert,
            keyboard::Modifiers::SHIFT,
        );
        let shift_delete = key_event(
            keyboard::Key::Named(key::Named::Delete),
            key::Code::Delete,
            keyboard::Modifiers::SHIFT,
        );

        assert_eq!(
            standard_shortcut_for(&ctrl_insert, true),
            Some(TextEditCommand::Copy)
        );
        assert_eq!(
            standard_shortcut_for(&shift_insert, true),
            Some(TextEditCommand::Paste)
        );
        assert_eq!(
            standard_shortcut_for(&shift_delete, true),
            Some(TextEditCommand::Cut)
        );
    }

    #[test]
    fn secure_fields_do_not_offer_clipboard_export() {
        let history = EditHistory::new("secret");
        let state = menu_state(&history, true, true, false);

        assert!(!state.can_cut);
        assert!(!state.can_copy);
        assert!(state.can_paste);
        assert!(state.can_delete);
        assert!(state.can_select_all);
    }

    #[test]
    fn repeated_backspace_stays_in_one_edit_group() {
        let backspace = key_event(
            keyboard::Key::Named(key::Named::Backspace),
            key::Code::Backspace,
            keyboard::Modifiers::empty(),
        );
        assert!(!breaks_edit_group(&backspace));
    }
}

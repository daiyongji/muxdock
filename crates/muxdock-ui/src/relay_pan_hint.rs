//! Hint shown over a Live Share relay pane while its view is panned away
//! from host column 0 (ADR-0228).
//!
//! Typing past the right edge of a zoomed relay pane pans the view so the
//! caret stays visible (ADR-0216, ADR-0220). Without a cue the pane looked as
//! if the window had shifted and the start of every line had vanished. The
//! hint reads the pan the terminal widget laid out for this frame, so it
//! appears and disappears with the pan itself, with no app message.

use iced::advanced::text::{self as core_text, Paragraph as _};
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke};
use iced::{
    Font, Length, Pixels, Point, Rectangle, Renderer, Size, Theme, alignment, mouse, widget,
};
use muxdock_core::MutexExt;
use muxdock_core::settings::UiLanguage;
use muxdock_theme::ThemeTokens;

use crate::i18n::{language, translate};
use crate::terminal_state::TerminalStateHandle;
use crate::theme_ext::ToIced;

const TEXT_SIZE: f32 = 12.0;
const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 4.0;
const MARGIN: f32 = 6.0;

pub struct RelayPanHint {
    state: TerminalStateHandle,
    theme: ThemeTokens,
    label: String,
}

impl RelayPanHint {
    /// `reset_keys` is the current "reset zoom" shortcut (normally `Ctrl+0`),
    /// or empty when the user unbound it.
    #[must_use]
    pub fn new(state: TerminalStateHandle, theme: ThemeTokens, reset_keys: &str) -> Self {
        Self {
            state,
            theme,
            label: hint_label(reset_keys),
        }
    }

    /// A full-width strip along the top of the pane. It draws nothing while
    /// the view starts at host column 0, and never takes mouse input.
    pub fn view<Message: 'static>(self) -> iced::Element<'static, Message> {
        let height = TEXT_SIZE * 1.3 + PAD_Y * 2.0 + MARGIN * 2.0;
        canvas::Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fixed(height))
            .into()
    }
}

/// The hint text for the current UI language.
#[must_use]
pub fn hint_label(reset_keys: &str) -> String {
    hint_label_in(language(), reset_keys)
}

fn hint_label_in(lang: UiLanguage, reset_keys: &str) -> String {
    let panned = translate(lang, "← Panned right");
    if reset_keys.is_empty() {
        panned.to_string()
    } else {
        format!(
            "{panned} · {}",
            translate(lang, "{keys} shows the full width").replace("{keys}", reset_keys)
        )
    }
}

impl<Message> canvas::Program<Message, Theme, Renderer> for RelayPanHint {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        if self.state.lock_or_recover().relay_hidden_cols() == 0 {
            return Vec::new();
        }
        let line_height = core_text::LineHeight::Relative(1.3);
        let measured = <Renderer as core_text::Renderer>::Paragraph::with_text(core_text::Text {
            content: self.label.as_str(),
            bounds: Size::new(f32::INFINITY, f32::INFINITY),
            size: Pixels(TEXT_SIZE),
            line_height,
            font: Font::DEFAULT,
            align_x: core_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: core_text::Shaping::Advanced,
            wrapping: core_text::Wrapping::None,
        })
        .min_bounds();
        let pill = Size::new(
            (measured.width + PAD_X * 2.0).min((bounds.width - MARGIN * 2.0).max(0.0)),
            measured.height + PAD_Y * 2.0,
        );

        let mut frame = Frame::new(renderer, bounds.size());
        let path =
            Path::rounded_rectangle(Point::new(MARGIN, MARGIN), pill, (pill.height / 2.0).into());
        let mut background = self.theme.bg_overlay.to_iced();
        background.a = 0.94;
        frame.fill(&path, background);
        frame.stroke(
            &path,
            Stroke::default()
                .with_width(1.0)
                .with_color(self.theme.border.to_iced()),
        );
        frame.fill_text(canvas::Text {
            content: self.label.clone(),
            position: Point::new(MARGIN + PAD_X, MARGIN + PAD_Y),
            color: self.theme.text_primary.to_iced(),
            size: Pixels(TEXT_SIZE),
            line_height,
            font: Font::DEFAULT,
            align_x: core_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: core_text::Shaping::Advanced,
            max_width: f32::INFINITY,
        });
        vec![frame.into_geometry()]
    }
}

/// Lay the hint over a relay pane's terminal area, top-left.
pub fn relay_pan_hint_overlay<'a, Message: 'static>(
    state: TerminalStateHandle,
    theme: ThemeTokens,
    reset_keys: &str,
) -> iced::Element<'a, Message> {
    widget::container(RelayPanHint::new(state, theme, reset_keys).view())
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(alignment::Vertical::Top)
        .into()
}

#[cfg(test)]
mod tests {
    use muxdock_core::settings::UiLanguage;

    use super::hint_label_in;

    #[test]
    fn hint_names_the_reset_shortcut_in_both_languages() {
        assert_eq!(
            hint_label_in(UiLanguage::English, "Ctrl+0"),
            "← Panned right · Ctrl+0 shows the full width"
        );
        assert_eq!(
            hint_label_in(UiLanguage::SimplifiedChinese, "Ctrl+0"),
            "← 已向右移动 · Ctrl+0 看全宽"
        );
        assert_eq!(hint_label_in(UiLanguage::English, ""), "← Panned right");
    }
}

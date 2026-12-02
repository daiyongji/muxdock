//! Main-shell chrome: title bar, status bar, and shortcut overlay.
//!
//! The pure helpers (`status_segments`, `control_order`, `caption_action`,
//! `controls_leading`) are unit-tested here; the element builders are visual
//! and exercised by `examples/gallery.rs`. Platform differences arrive as a
//! [`muxdock_platform::PlatformUiHints`] value — this module never branches on
//! `#[cfg]`.

use iced::widget::{button, container, mouse_area, row, svg, text, tooltip};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use muxdock_core::agent_dock::AgentStatus;
use muxdock_platform::{PlatformUiHints, WindowControlPlacement};
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::style::{SemanticTone, tone_color, truncate_end, with_alpha, workbench_chrome_style};
use crate::theme_ext::ToIced;

// Windows caption marks are small, fixed vector shapes instead of font
// characters. This matches the native minimize/maximize/restore/close
// geometry, remains crisp under UI scaling, and avoids system-font metric and
// fallback differences. The SVG colour filter supplies the active theme's
// foreground at render time.
const WINDOW_MINIMIZE: &[u8] = include_bytes!("../../../assets/icons/window-minimize.svg");
const WINDOW_MAXIMIZE: &[u8] = include_bytes!("../../../assets/icons/window-maximize.svg");
const WINDOW_RESTORE: &[u8] = include_bytes!("../../../assets/icons/window-restore.svg");
const WINDOW_CLOSE: &[u8] = include_bytes!("../../../assets/icons/window-close.svg");

/// Window-level agent counts shown in the status bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentStatusCounts {
    pub running: usize,
    pub idle: usize,
    pub error: usize,
}

impl AgentStatusCounts {
    /// Record one exact live state. Waiting/exited states deliberately do not
    /// masquerade as one of the three summary buckets.
    pub fn record(&mut self, status: AgentStatus) {
        match status {
            AgentStatus::Running => self.running += 1,
            AgentStatus::Idle => self.idle += 1,
            AgentStatus::Error { .. } => self.error += 1,
            AgentStatus::WaitingForInput
            | AgentStatus::WaitingForShell
            | AgentStatus::Completed
            | AgentStatus::Canceled => {}
        }
    }
}

/// Inputs for the status bar, all resolved to plain values by the caller so
/// the formatting stays pure and testable.
#[derive(Debug, Clone)]
pub struct StatusInput<'a> {
    pub tab_count: usize,
    /// Exact live-state counts for agent tabs in this window. Shell tabs and
    /// states outside these three buckets are not included.
    pub agent_counts: AgentStatusCounts,
    /// Transient message slot (copy/find/reconnect/refresh/errors).
    pub transient: Option<&'a str>,
    /// Number of in-flight Test Loop requests, when any. Renders a persistent
    /// "testing N" indicator (Running tone) so long GUI tests show progress.
    pub test_in_progress: Option<usize>,
}

/// One rendered status segment: text plus the tone that colors it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSegment {
    pub text: String,
    pub tone: SemanticTone,
}

/// One persistent, optional action on the trailing side of the status bar.
/// Update availability uses this instead of a modal interruption, keeping the
/// signal visible without taking focus from a terminal.
#[derive(Debug, Clone)]
pub struct StatusBarAction<Message> {
    pub label: String,
    pub tooltip: String,
    pub tone: SemanticTone,
    pub on_press: Option<Message>,
}

/// Click actions for the persistent interface-scale control in the status bar.
/// `None` disables an action at its supported bound (or when already reset).
#[derive(Debug, Clone)]
pub struct InterfaceScaleActions<Message> {
    pub level: f32,
    pub on_decrease: Option<Message>,
    pub on_reset: Option<Message>,
    pub on_increase: Option<Message>,
}

/// Human-readable percentage for an iced interface-scale level.
///
/// MuxDock uses the VS Code-compatible `1.2^level` curve. Keeping the
/// percentage formatting here makes the status bar communicate the actual
/// scale instead of exposing the implementation-level numeric level.
#[must_use]
pub fn interface_scale_label(level: f32) -> String {
    format!("{:.0}%", 100.0 * 1.2_f32.powf(level))
}

/// Build the ordered status segments from `input`. Pure: no theme, no iced.
///
/// Order: tab count, window-level running/idle/error counts, Test Loop progress,
/// transient message (when set). Interface scale is rendered as its own
/// interactive control by [`status_bar`].
#[must_use]
pub fn status_segments(input: &StatusInput) -> Vec<StatusSegment> {
    let mut out = Vec::new();

    out.push(StatusSegment {
        text: tr_owned(pluralize(input.tab_count, "tab", "tabs")),
        tone: SemanticTone::Neutral,
    });

    out.extend([
        StatusSegment {
            text: tr_owned(format!("{} running", input.agent_counts.running)),
            tone: SemanticTone::Running,
        },
        StatusSegment {
            text: tr_owned(format!("{} idle", input.agent_counts.idle)),
            tone: SemanticTone::Muted,
        },
        StatusSegment {
            text: tr_owned(format!("{} error", input.agent_counts.error)),
            tone: if input.agent_counts.error > 0 {
                SemanticTone::Error
            } else {
                SemanticTone::Muted
            },
        },
    ]);

    if let Some(n) = input.test_in_progress.filter(|n| *n > 0) {
        out.push(StatusSegment {
            text: tr_owned(format!("\u{25CF} testing {n}")),
            tone: SemanticTone::Running,
        });
    }

    if let Some(msg) = input.transient {
        out.push(StatusSegment {
            // Flash messages mix first-party templates with arbitrary external
            // details. `tr_owned` translates only known templates and returns
            // unknown content unchanged.
            text: tr_owned(msg.to_string()),
            tone: SemanticTone::Neutral,
        });
    }

    out
}

fn pluralize(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A window caption control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleControl {
    Minimize,
    Maximize,
    Close,
}

/// Left-to-right caption control order for a placement.
///
/// Windows reads minimize, maximize, close; macOS reads close, minimize,
/// zoom (the green button; see [`caption_action`]).
#[must_use]
pub fn control_order(placement: WindowControlPlacement) -> [TitleControl; 3] {
    match placement {
        WindowControlPlacement::TrailingWindowsLike => [
            TitleControl::Minimize,
            TitleControl::Maximize,
            TitleControl::Close,
        ],
        WindowControlPlacement::LeadingMacLike => [
            TitleControl::Close,
            TitleControl::Minimize,
            TitleControl::Maximize,
        ],
    }
}

/// What pressing a caption control does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionAction {
    Minimize,
    ToggleMaximize,
    ToggleFullscreen,
    Close,
}

/// The action behind a caption control for a placement.
///
/// AppKit's green button enters a native fullscreen Space; zooming to fill
/// the screen's visible frame is its Option-click and title double-click
/// behaviour, which the title bar keeps on double-click. The Windows
/// maximize button maximizes.
#[must_use]
pub fn caption_action(placement: WindowControlPlacement, control: TitleControl) -> CaptionAction {
    match (control, placement) {
        (TitleControl::Minimize, _) => CaptionAction::Minimize,
        (TitleControl::Close, _) => CaptionAction::Close,
        (TitleControl::Maximize, WindowControlPlacement::TrailingWindowsLike) => {
            CaptionAction::ToggleMaximize
        }
        (TitleControl::Maximize, WindowControlPlacement::LeadingMacLike) => {
            CaptionAction::ToggleFullscreen
        }
    }
}

/// Whether the caption cluster sits on the leading (left) edge.
#[must_use]
pub fn controls_leading(placement: WindowControlPlacement) -> bool {
    matches!(placement, WindowControlPlacement::LeadingMacLike)
}

/// Build the custom title bar.
///
/// `product` is the app name; `subtitle` is the active project/profile;
/// `target_suffix` is a muted trailing target hint. Caption controls are
/// ordered and placed per `hints.window_controls`. The drag area excludes
/// the control cluster. `is_maximized` selects the native-style restore mark
/// in place of the maximize mark when appropriate. A title double-click sends
/// `on_toggle_maximize`; the maximize/zoom button sends the message for its
/// [`caption_action`].
///
/// `on_drag` starts the native window drag immediately on press. Windows
/// requires that timing for custom, decoration-less title bars; deferring it
/// until a move event can leave the window immovable on high-DPI displays.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn title_bar<'a, Message: Clone + 'a>(
    product: &str,
    subtitle: Option<&str>,
    target_suffix: Option<&str>,
    hints: PlatformUiHints,
    is_maximized: bool,
    on_drag: Message,
    on_toggle_maximize: Message,
    on_toggle_fullscreen: Message,
    on_minimize: Message,
    on_close: Message,
    on_redock: Option<Message>,
    on_search: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mac_controls = controls_leading(hints.window_controls);
    let mut controls = row![].align_y(Alignment::Center);
    // Detached windows get a leading "return to main window" control before
    // the standard caption cluster. An embedded SVG (not a font glyph) — the
    // UI uses system fonts with no reliable dock/arrow glyph (CLAUDE.md
    // font-coverage gotcha).
    if let Some(redock) = on_redock {
        let icon = crate::tool_icon::redock_icon(theme.text_muted.to_iced(), layout.text_size_md());
        controls = controls.push(title_icon_button(icon, redock, theme, layout));
    }
    for ctrl in control_order(hints.window_controls) {
        let msg = match caption_action(hints.window_controls, ctrl) {
            CaptionAction::Minimize => on_minimize.clone(),
            CaptionAction::ToggleMaximize => on_toggle_maximize.clone(),
            CaptionAction::ToggleFullscreen => on_toggle_fullscreen.clone(),
            CaptionAction::Close => on_close.clone(),
        };
        controls = if mac_controls {
            controls.push(mac_traffic_light(ctrl, msg, layout))
        } else {
            controls.push(windows_caption_button(
                ctrl,
                is_maximized,
                msg,
                theme,
                layout,
            ))
        };
    }

    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let mut label_row = row![
        crate::tool_icon::app_icon(layout.title_control_icon_size()),
        text(product.to_string())
            .size(layout.text_size_lg())
            .color(primary)
    ]
    .spacing(layout.padding_md())
    .align_y(Alignment::Center);
    if let Some(sub) = subtitle.filter(|s| !s.is_empty()) {
        label_row = label_row.push(
            text(truncate_end(sub, 48))
                .size(layout.text_size_md())
                .color(theme.text_secondary.to_iced()),
        );
    }
    if let Some(suffix) = target_suffix.filter(|s| !s.is_empty()) {
        label_row = label_row.push(
            text(truncate_end(suffix, 24))
                .size(layout.text_size_sm())
                .color(muted),
        );
    }

    // The label sits at the leading edge in a draggable area; a click-to-search
    // pill is centered between two draggable filler regions (so the whole bar
    // except the pill and the window controls remains a drag handle); the
    // controls keep their platform side. Clicking the pill opens the command
    // palette, whose full-text cache searches terminal and dialogue content.
    // The label fills the bar as the drag handle; the click-to-search pill is
    // overlaid (a stack layer) centered across the FULL window width, so its
    // position is independent of the label and window-control widths — truly
    // centered, not merely centered in the leftover space. The pill is the only
    // interactive part of the overlay, so clicks anywhere else fall through to
    // the drag handle (and the controls) beneath it.
    let drag_area = mouse_area(
        container(label_row)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: layout.padding_md(),
            })
            .center_y(Length::Fill),
    )
    .on_press(on_drag)
    .on_double_click(on_toggle_maximize);

    let base = if mac_controls {
        let inset = layout.title_control_icon_size() * 0.8;
        let controls = container(controls.spacing(inset * 0.65)).padding(Padding {
            top: 0.0,
            right: inset,
            bottom: 0.0,
            left: inset,
        });
        row![controls, drag_area]
    } else {
        row![drag_area, controls]
    }
    .width(Length::Fill)
    .height(Length::Fill)
    .align_y(Alignment::Center);

    let pill_overlay = container(
        row![
            container(iced::widget::Space::new()).width(Length::Fill),
            container(search_pill(on_search, theme, layout))
                .width(Length::Fill)
                .max_width(600.0),
            container(iced::widget::Space::new()).width(Length::Fill),
        ]
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill);

    let bar = iced::widget::stack![base, pill_overlay];

    let bg = workbench_chrome_style(theme, layout).background.to_iced();
    container(bar)
        .width(Length::Fill)
        .height(Length::Fixed(layout.title_bar_height()))
        .style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            ..Default::default()
        })
        .into()
}

/// macOS traffic-light caption control. The circles match AppKit's standard
/// close/minimize/zoom colours and reveal their action mark on hover.
fn mac_traffic_light<'a, Message: Clone + 'a>(
    control: TitleControl,
    on_press: Message,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let (fill, glyph) = match control {
        TitleControl::Close => (Color::from_rgb8(0xFF, 0x5F, 0x57), "×"),
        TitleControl::Minimize => (Color::from_rgb8(0xFE, 0xBC, 0x2E), "−"),
        TitleControl::Maximize => (Color::from_rgb8(0x28, 0xC8, 0x40), "+"),
    };
    let size = layout.title_control_icon_size() * 0.8;
    let hidden_mark = fill;
    let visible_mark = Color::from_rgb8(0x55, 0x22, 0x20);
    button(
        container(text(glyph).size(size * 0.82))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
    .padding(0.0)
    .style(move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: if hovered { visible_mark } else { hidden_mark },
            border: Border {
                color: Color::from_rgba8(0, 0, 0, 0.18),
                width: 0.5,
                radius: (size / 2.0).into(),
            },
            ..Default::default()
        }
    })
    .on_press(on_press)
    .into()
}

/// The click-to-search pill shown centered in the title bar; clicking it opens
/// the command palette, including full-text terminal/dialogue cache results.
/// Styled as a search field — input background, themed border, muted
/// placeholder — so it reads as "click to search" and brightens its border on
/// hover.
fn search_pill<'a, Message: Clone + 'a>(
    on_search: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let muted = theme.text_muted.to_iced();
    let border = theme.border.to_iced();
    let border_focus = theme.border_focus.to_iced();
    let hover = theme.hover.to_iced();
    let radius = layout.modal_radius();
    let border_w = layout.border_thin();
    button(
        row![
            text(crate::icons::Icon::Search.glyph())
                .size(layout.text_size_md())
                .color(muted),
            text(tr("Search…")).size(layout.text_size_sm()).color(muted),
        ]
        .spacing(layout.padding_sm())
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
    .style(move |_t, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            // Blend with the title bar (bg_base) — no gray input fill; only a
            // subtle border, with a faint highlight on hover, marks it as a
            // clickable search field.
            background: hovered.then_some(Background::Color(hover)),
            border: Border {
                color: if hovered { border_focus } else { border },
                width: border_w,
                radius: radius.into(),
            },
            text_color: muted,
            ..Default::default()
        }
    })
    .on_press(on_search)
    .into()
}

/// A caption-cluster button whose content is an icon `Element` (e.g. an SVG).
/// The icon carries its own colour (set by the caller), so there is no hover
/// foreground transition.
fn title_icon_button<'a, Message: Clone + 'a>(
    icon: Element<'a, Message>,
    on_press: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let hover_normal = theme.hover.to_iced();
    button(
        container(icon)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fixed(layout.title_control_width()))
    .height(Length::Fill)
    .padding(0.0)
    .style(move |_t, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: hovered.then_some(Background::Color(hover_normal)),
            border: Border::default(),
            ..Default::default()
        }
    })
    .on_press(on_press)
    .into()
}

fn window_caption_icon_bytes(control: TitleControl, is_maximized: bool) -> &'static [u8] {
    match control {
        TitleControl::Minimize => WINDOW_MINIMIZE,
        TitleControl::Maximize if is_maximized => WINDOW_RESTORE,
        TitleControl::Maximize => WINDOW_MAXIMIZE,
        TitleControl::Close => WINDOW_CLOSE,
    }
}

/// Windows-style caption control using the same simple line geometry as the
/// system buttons. The SVG fills the complete hit target so its hover-aware
/// colour switches to white everywhere over the close button, not only when
/// the pointer happens to be directly over the mark.
fn windows_caption_button<'a, Message: Clone + 'a>(
    control: TitleControl,
    is_maximized: bool,
    on_press: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let foreground = theme.text_primary.to_iced();
    let hover_normal = theme.hover.to_iced();
    let is_close = control == TitleControl::Close;
    // Windows 11's native destructive caption hover. Keeping this platform
    // colour stable (instead of the theme's semantic error colour) preserves
    // the familiar OS affordance in both light and dark themes.
    let close_hover = Color::from_rgb8(0xC4, 0x2B, 0x1C);
    let close_pressed = Color::from_rgb8(0x9C, 0x22, 0x17);
    let handle = svg::Handle::from_memory(window_caption_icon_bytes(control, is_maximized));
    let icon = svg(handle)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_theme, status| svg::Style {
            color: Some(if is_close && status == svg::Status::Hovered {
                Color::WHITE
            } else {
                foreground
            }),
        });
    button(icon)
        .width(Length::Fixed(layout.title_control_width()))
        .height(Length::Fill)
        .padding(0.0)
        .style(move |_t, status| {
            let background = match status {
                button::Status::Hovered if is_close => Some(Background::Color(close_hover)),
                button::Status::Pressed if is_close => Some(Background::Color(close_pressed)),
                button::Status::Hovered | button::Status::Pressed => {
                    Some(Background::Color(hover_normal))
                }
                button::Status::Active | button::Status::Disabled => None,
            };
            button::Style {
                background,
                text_color: foreground,
                border: Border::default(),
                ..Default::default()
            }
        })
        .on_press(on_press)
        .into()
}

/// Render the structured status bar from pre-built segments.
///
/// A trailing `?` affordance toggles the shortcut overlay. Segments are
/// joined by muted separators; each segment is colored by its tone.
pub fn status_bar<'a, Message: Clone + 'a>(
    segments: &[StatusSegment],
    interface_scale: InterfaceScaleActions<Message>,
    action: Option<StatusBarAction<Message>>,
    version: &str,
    on_shortcuts: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let sep_color = theme.text_muted.to_iced();
    let mut bar = row![]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm());

    for (i, seg) in segments.iter().enumerate() {
        if i > 0 {
            bar = bar.push(
                text("\u{00B7}")
                    .size(layout.text_size_sm())
                    .color(sep_color),
            );
        }
        bar = bar.push(
            text(seg.text.clone())
                .size(layout.text_size_sm())
                .color(tone_color(theme, seg.tone).to_iced()),
        );
    }

    if !segments.is_empty() {
        bar = bar.push(
            text("\u{00B7}")
                .size(layout.text_size_sm())
                .color(sep_color),
        );
    }
    bar = bar.push(interface_scale_control(interface_scale, theme, layout));
    let spacer: Element<'a, Message> = container(text("")).width(Length::Fill).into();
    bar = bar.push(spacer);
    bar = push_status_bar_action(bar, action, theme, layout);
    // Build stamp (version + git hash) on the trailing edge, before the help
    // button — VS Code-style build metadata, muted so it never competes with
    // session state.
    if !version.is_empty() {
        bar = bar.push(
            text(version.to_string())
                .size(layout.text_size_sm())
                .color(theme.text_muted.to_iced()),
        );
    }

    let q_muted = theme.text_muted.to_iced();
    let q_hover = theme.hover.to_iced();
    let help_btn = button(crate::tool_icon::help_icon(q_muted, layout.text_size_md()))
        .padding(Padding::from([0.0, layout.padding_sm()]))
        .style(move |_t, status| button::Style {
            background: match status {
                button::Status::Hovered | button::Status::Pressed => {
                    Some(Background::Color(q_hover))
                }
                button::Status::Active | button::Status::Disabled => None,
            },
            text_color: q_muted,
            border: Border {
                radius: layout.icon_button_radius().into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .on_press(on_shortcuts);
    let bubble_bg = theme.bg_overlay.to_iced();
    let label_fg = theme.text_primary.to_iced();
    let help = tooltip(
        help_btn,
        container(
            text(tr("Keyboard shortcuts"))
                .size(layout.text_size_sm())
                .color(label_fg),
        )
        .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
        .style(move |_t| container::Style {
            background: Some(Background::Color(bubble_bg)),
            border: Border {
                radius: layout.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tooltip::Position::Top,
    );
    bar = bar.push(help);

    let chrome = workbench_chrome_style(theme, layout);
    let bg = chrome.background.to_iced();
    let border = chrome.separator.to_iced();
    let border_w = chrome.structural_border_width;
    container(bar)
        .width(Length::Fill)
        .height(Length::Fixed(layout.status_bar_height()))
        .padding(Padding {
            top: 0.0,
            right: layout.padding_md(),
            bottom: 0.0,
            left: layout.padding_md(),
        })
        .style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: border,
                width: border_w,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn push_status_bar_action<'a, Message: Clone + 'a>(
    bar: iced::widget::Row<'a, Message>,
    action: Option<StatusBarAction<Message>>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> iced::widget::Row<'a, Message> {
    match action {
        Some(action) => bar.push(status_bar_action(action, theme, layout)),
        None => bar,
    }
}

fn status_bar_action<'a, Message: Clone + 'a>(
    action: StatusBarAction<Message>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let foreground = tone_color(theme, action.tone).to_iced();
    let hover = theme.hover.to_iced();
    let label = text(tr_owned(action.label))
        .size(layout.text_size_sm())
        .color(foreground);
    let mut action_button = button(label)
        .padding(Padding::from([0.0, layout.padding_sm()]))
        .style(move |_theme, status| button::Style {
            background: matches!(status, button::Status::Hovered | button::Status::Pressed)
                .then_some(Background::Color(hover)),
            text_color: foreground,
            border: Border {
                radius: layout.icon_button_radius().into(),
                ..Default::default()
            },
            ..Default::default()
        });
    if let Some(message) = action.on_press {
        action_button = action_button.on_press(message);
    }

    let bubble_bg = theme.bg_overlay.to_iced();
    let label_fg = theme.text_primary.to_iced();
    tooltip(
        action_button,
        container(
            text(tr_owned(action.tooltip))
                .size(layout.text_size_sm())
                .color(label_fg),
        )
        .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
        .style(move |_theme| container::Style {
            background: Some(Background::Color(bubble_bg)),
            border: Border {
                radius: layout.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tooltip::Position::Top,
    )
    .into()
}

fn interface_scale_control<'a, Message: Clone + 'a>(
    actions: InterfaceScaleActions<Message>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let label = interface_scale_label(actions.level);
    let muted = theme.text_muted.to_iced();
    let border = workbench_chrome_style(theme, layout)
        .control_border
        .to_iced();
    let bg = theme.bg_surface.to_iced();

    let controls = row![
        status_scale_button(
            "\u{2212}".to_string(),
            "Decrease interface scale",
            actions.on_decrease,
            18.0,
            theme,
            layout,
        ),
        status_scale_button(
            label,
            "Reset interface scale to 100%",
            actions.on_reset,
            36.0,
            theme,
            layout,
        ),
        status_scale_button(
            "+".to_string(),
            "Increase interface scale",
            actions.on_increase,
            18.0,
            theme,
            layout,
        ),
    ]
    .spacing(0)
    .align_y(Alignment::Center);

    row![
        text("UI").size(layout.text_size_sm()).color(muted),
        container(controls).style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: border,
                width: layout.border_thin(),
                radius: layout.border_radius_sm().into(),
            },
            ..Default::default()
        })
    ]
    .spacing(layout.padding_xs())
    .align_y(Alignment::Center)
    .into()
}

fn status_scale_button<'a, Message: Clone + 'a>(
    label: String,
    tooltip_text: &'static str,
    on_press: Option<Message>,
    width: f32,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover = theme.hover.to_iced();
    let bubble_bg = theme.bg_overlay.to_iced();

    let control = button(
        container(text(label).size(layout.text_size_sm()))
            .width(Length::Fixed(layout.scale(width)))
            .center_x(Length::Fixed(layout.scale(width))),
    )
    .padding(0)
    .style(move |_t, status| button::Style {
        background: match status {
            button::Status::Hovered | button::Status::Pressed => Some(Background::Color(hover)),
            button::Status::Active | button::Status::Disabled => None,
        },
        text_color: if status == button::Status::Disabled {
            muted
        } else {
            primary
        },
        border: Border::default(),
        ..Default::default()
    })
    .on_press_maybe(on_press);

    tooltip(
        control,
        container(
            text(tr(tooltip_text))
                .size(layout.text_size_sm())
                .color(primary),
        )
        .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
        .style(move |_t| container::Style {
            background: Some(Background::Color(bubble_bg)),
            border: Border {
                radius: layout.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tooltip::Position::Top,
    )
    .into()
}

/// A non-modal, read-only shortcut reference overlay.
///
/// Lists the existing shortcut actions with platform-aware modifier labels
/// from `hints`. `on_dismiss` fires on scrim click; the caller also wires
/// Escape. A full command palette is out of scope.
pub fn shortcut_overlay<'a, Message: Clone + 'a>(
    hints: PlatformUiHints,
    on_dismiss: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let primary = hints.primary_modifier_label;
    let alt = hints.alternate_modifier_label;
    let rows: [(String, &str); 8] = [
        (format!("{primary}+Shift+B"), "Toggle sidebar"),
        (format!("{primary}+Shift+T"), "New tab"),
        (format!("{primary}+Shift+W"), "Close pane"),
        (format!("{primary}+Shift+A"), "Select all"),
        (format!("{primary}+\\"), "Split horizontal"),
        (format!("{primary}+Shift+\\"), "Split vertical"),
        (format!("{alt}+Arrows"), "Move focus"),
        (
            format!("{primary}+= / {primary}+- / {primary}+0"),
            "Zoom in / out / reset",
        ),
    ];

    let title = text(tr("Keyboard shortcuts"))
        .size(layout.text_size_header())
        .color(theme.text_primary.to_iced());
    let mut col = iced::widget::column![title].spacing(layout.padding_sm());
    for (combo, desc) in rows {
        let line = row![
            container(
                text(combo)
                    .size(layout.text_size_sm())
                    .color(theme.accent.to_iced()),
            )
            .width(Length::Fixed(layout.scale(150.0))),
            text(tr(desc))
                .size(layout.text_size_sm())
                .color(theme.text_secondary.to_iced()),
        ]
        .spacing(layout.padding_md());
        col = col.push(line);
    }

    let card_bg = theme.bg_overlay.to_iced();
    let card_border = theme.border.to_iced();
    let card = container(col)
        .padding(layout.padding_xl())
        .style(move |_t| container::Style {
            background: Some(Background::Color(card_bg)),
            border: Border {
                color: card_border,
                width: layout.border_thin(),
                radius: layout.border_radius_sm().into(),
            },
            ..Default::default()
        });

    let scrim_color = with_alpha(theme.bg_base, 0.55).to_iced();
    mouse_area(
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(Background::Color(scrim_color)),
                ..Default::default()
            }),
    )
    .on_press(on_dismiss)
    .into()
}

/// VS Code-style "letterpress" hint for an empty pane (no tabs).
///
/// A short, heavily dimmed, centered list of the most useful shortcuts with
/// platform-aware key labels from `hints`. Unlike [`shortcut_overlay`] this
/// is not modal and has no scrim — it sits *inside* the empty leaf as a
/// quiet affordance, matching VS Code's empty-editor-group hint. Purely
/// decorative: no interaction, so it is generic over the caller's `Message`.
#[must_use]
pub fn empty_pane_hint<'a, Message: 'a>(
    hints: PlatformUiHints,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let primary = hints.primary_modifier_label;
    let rows: [(String, &str); 4] = [
        (format!("{primary}+Shift+T"), "New tab"),
        (format!("{primary}+\\"), "Split pane"),
        (format!("{primary}+Shift+W"), "Close pane"),
        (format!("{primary}+Shift+B"), "Toggle sidebar"),
    ];

    // Letterpress: dim both columns. The key combo gets the muted-secondary
    // tone, the description the most-disabled tone, so the whole block reads
    // as a hint and never competes with terminal content.
    let combo_color = theme.text_secondary.to_iced();
    let desc_color = theme.text_disabled.to_iced();

    let mut col = iced::widget::column![].spacing(layout.padding_sm());
    for (combo, desc) in rows {
        let line = row![
            container(text(combo).size(layout.text_size_sm()).color(combo_color),)
                .width(Length::Fixed(layout.scale(110.0)))
                .align_x(Alignment::End),
            text(tr(desc)).size(layout.text_size_sm()).color(desc_color),
        ]
        .spacing(layout.padding_md());
        col = col.push(line);
    }

    container(col)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> StatusInput<'static> {
        StatusInput {
            tab_count: 1,
            agent_counts: AgentStatusCounts::default(),
            transient: None,
            test_in_progress: None,
        }
    }

    #[test]
    fn test_in_progress_renders_running_segment() {
        let mut input = base();
        input.test_in_progress = Some(2);
        let segs = status_segments(&input);
        assert!(
            segs.iter()
                .any(|s| s.text.contains("testing 2") && s.tone == SemanticTone::Running)
        );
    }

    #[test]
    fn test_in_progress_zero_is_omitted() {
        let mut input = base();
        input.test_in_progress = Some(0);
        let segs = status_segments(&input);
        assert!(segs.iter().all(|s| !s.text.contains("testing")));
    }

    #[test]
    fn base_shows_tabs_and_zero_agent_counts() {
        let segs = status_segments(&base());
        assert_eq!(segs[0].text, "1 tab");
        assert_eq!(segs[1].text, "0 running");
        assert_eq!(segs[2].text, "0 idle");
        assert_eq!(segs[3].text, "0 error");
        assert_eq!(segs[3].tone, SemanticTone::Muted);
    }

    #[test]
    fn error_count_is_red_only_when_nonzero() {
        let mut input = base();
        input.agent_counts.error = 1;
        let segs = status_segments(&input);
        assert_eq!(segs[3].text, "1 error");
        assert_eq!(segs[3].tone, SemanticTone::Error);
    }

    #[test]
    fn agent_counts_record_only_exact_summary_states() {
        let mut counts = AgentStatusCounts::default();
        counts.record(AgentStatus::Running);
        counts.record(AgentStatus::Idle);
        counts.record(AgentStatus::Error {
            class: muxdock_core::agent_dock::ErrorClass::Server,
            code: Some(500),
        });
        counts.record(AgentStatus::WaitingForInput);
        counts.record(AgentStatus::WaitingForShell);
        counts.record(AgentStatus::Completed);
        counts.record(AgentStatus::Canceled);
        assert_eq!(
            counts,
            AgentStatusCounts {
                running: 1,
                idle: 1,
                error: 1,
            }
        );
    }

    #[test]
    fn interface_scale_level_formats_as_percentage() {
        assert_eq!(interface_scale_label(0.0), "100%");
        assert_eq!(interface_scale_label(0.5), "110%");
        assert_eq!(interface_scale_label(1.0), "120%");
        assert_eq!(interface_scale_label(2.0), "144%");
        assert_eq!(interface_scale_label(-1.0), "83%");
    }

    #[test]
    fn transient_appended_last_when_set() {
        let mut input = base();
        input.transient = Some("Copied");
        let segs = status_segments(&input);
        assert_eq!(segs[segs.len() - 1].text, "Copied");
    }

    #[test]
    fn windows_controls_trail_in_mmc_order() {
        let order = control_order(WindowControlPlacement::TrailingWindowsLike);
        assert_eq!(
            order,
            [
                TitleControl::Minimize,
                TitleControl::Maximize,
                TitleControl::Close
            ]
        );
        assert!(!controls_leading(
            WindowControlPlacement::TrailingWindowsLike
        ));
    }

    #[test]
    fn macos_controls_lead_in_cmz_order() {
        let order = control_order(WindowControlPlacement::LeadingMacLike);
        assert_eq!(
            order,
            [
                TitleControl::Close,
                TitleControl::Minimize,
                TitleControl::Maximize
            ]
        );
        assert!(controls_leading(WindowControlPlacement::LeadingMacLike));
    }

    #[test]
    fn macos_green_button_toggles_fullscreen_windows_button_maximizes() {
        assert_eq!(
            caption_action(
                WindowControlPlacement::LeadingMacLike,
                TitleControl::Maximize
            ),
            CaptionAction::ToggleFullscreen
        );
        assert_eq!(
            caption_action(
                WindowControlPlacement::TrailingWindowsLike,
                TitleControl::Maximize
            ),
            CaptionAction::ToggleMaximize
        );
        for placement in [
            WindowControlPlacement::LeadingMacLike,
            WindowControlPlacement::TrailingWindowsLike,
        ] {
            assert_eq!(
                caption_action(placement, TitleControl::Minimize),
                CaptionAction::Minimize
            );
            assert_eq!(
                caption_action(placement, TitleControl::Close),
                CaptionAction::Close
            );
        }
    }

    #[test]
    fn windows_caption_svgs_parse_and_are_nonempty() {
        for (label, bytes) in [
            ("minimize", WINDOW_MINIMIZE),
            ("maximize", WINDOW_MAXIMIZE),
            ("restore", WINDOW_RESTORE),
            ("close", WINDOW_CLOSE),
        ] {
            assert!(!bytes.is_empty(), "{label} caption SVG empty");
            let options = resvg::usvg::Options::default();
            let parsed = resvg::usvg::Tree::from_data(bytes, &options);
            assert!(
                parsed.is_ok(),
                "{label} caption SVG failed to parse: {:?}",
                parsed.err()
            );
        }
    }

    #[test]
    fn maximized_window_uses_restore_mark() {
        assert_eq!(
            window_caption_icon_bytes(TitleControl::Maximize, false),
            WINDOW_MAXIMIZE
        );
        assert_eq!(
            window_caption_icon_bytes(TitleControl::Maximize, true),
            WINDOW_RESTORE
        );
    }
}

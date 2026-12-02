//! Persistent, pane-scoped feedback for SSH attachment uploads.
//!
//! The card is deliberately non-interactive: it sits above the terminal
//! canvas, does not consume pointer events, and disappears when the owning
//! upload completes. Progress represents bytes acknowledged by the remote
//! helper, not merely bytes written into the local SSH pipe.

use iced::widget::{Space, column, container, progress_bar, row, text};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::style::{truncate_middle, with_alpha};
use crate::theme_ext::ToIced;

/// Snapshot of all active SSH uploads for one terminal session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadOverlayInput {
    /// File name when there is one file; ignored for a multi-file aggregate.
    pub file_label: String,
    pub file_count: usize,
    /// Bytes acknowledged by the remote helper.
    pub accepted_bytes: u64,
    /// `None` only when at least one local source could not be stat-ed.
    pub total_bytes: Option<u64>,
    /// Optional transport-specific phase text, used by Live Share.
    pub detail: Option<String>,
}

/// Paint a compact upload card over the bottom-left of a terminal canvas.
///
/// Keeping it pane-scoped makes the destination unambiguous in a split or
/// multi-window workbench. The right edge stays clear of the scrollbar lane.
pub fn upload_overlay<'a, Message: 'a>(
    input: &UploadOverlayInput,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let basis_points = progress_basis_points(input.accepted_bytes, input.total_bytes);
    let progress = f32::from(basis_points) / 10_000.0;
    let title_color = theme.accent.to_iced();
    let primary = theme.text_primary.to_iced();
    let secondary = theme.text_secondary.to_iced();
    let card_bg = theme.bg_overlay.to_iced();
    let card_border = theme.border.to_iced();
    let track = with_alpha(theme.text_muted, 0.24).to_iced();
    let bar = theme.accent.to_iced();
    let radius = layout.border_radius_sm();

    let percentage = input
        .total_bytes
        .filter(|total| *total > 0)
        .map(|_| format!("{}%", u32::from(basis_points) / 100));

    let mut heading = row![text(tr("Uploading")).size(13).color(title_color)]
        .align_y(iced::alignment::Vertical::Center)
        .width(Length::Fill);
    if let Some(percentage) = percentage {
        heading = heading
            .push(Space::new().width(Length::Fill))
            .push(text(percentage).size(12).color(secondary));
    }

    let label = if input.file_count > 1 {
        format!("{} {}", input.file_count, tr("files"))
    } else {
        truncate_middle(&input.file_label, 52)
    };
    let detail = progress_detail(input);

    let meter = progress_bar(0.0..=1.0, progress)
        .girth(Length::Fixed(3.0))
        .style(move |_theme| iced::widget::progress_bar::Style {
            background: Background::Color(track),
            bar: Background::Color(bar),
            border: Border {
                radius: radius.into(),
                ..Default::default()
            },
        });

    let card = container(
        column![
            heading,
            text(label).size(14).color(primary),
            meter,
            text(detail).size(11).color(secondary),
        ]
        .spacing(layout.padding_xs()),
    )
    .width(Length::Fill)
    .max_width(360.0)
    .padding(Padding {
        top: layout.padding_sm(),
        right: layout.padding_md(),
        bottom: layout.padding_sm(),
        left: layout.padding_md(),
    })
    .style(move |_theme| iced::widget::container::Style {
        background: Some(Background::Color(card_bg)),
        border: Border {
            color: card_border,
            width: 1.0,
            radius: radius.into(),
        },
        ..Default::default()
    });

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(iced::alignment::Horizontal::Left)
        .align_y(iced::alignment::Vertical::Bottom)
        .padding(Padding {
            top: 0.0,
            right: layout.padding_lg(),
            bottom: layout.padding_md(),
            left: layout.padding_md(),
        })
        .into()
}

pub(crate) fn progress_basis_points(accepted: u64, total: Option<u64>) -> u16 {
    let Some(total) = total.filter(|total| *total > 0) else {
        return 0;
    };
    let scaled = u128::from(accepted.min(total)) * 10_000 / u128::from(total);
    u16::try_from(scaled).unwrap_or(10_000)
}

fn progress_detail(input: &UploadOverlayInput) -> String {
    if let Some(detail) = input.detail.as_deref() {
        return detail.to_owned();
    }
    match input.total_bytes {
        Some(0) => tr("Verifying on remote…").to_string(),
        Some(_) if input.accepted_bytes == 0 => tr("Connecting to SSH host…").to_string(),
        Some(total) if input.accepted_bytes >= total => tr("Verifying on remote…").to_string(),
        Some(total) => format!(
            "{} / {}",
            format_bytes(input.accepted_bytes),
            format_bytes(total)
        ),
        None => tr("Preparing secure upload…").to_string(),
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format_scaled_bytes(bytes, GIB, "GiB")
    } else if bytes >= MIB {
        format_scaled_bytes(bytes, MIB, "MiB")
    } else if bytes >= KIB {
        format_scaled_bytes(bytes, KIB, "KiB")
    } else {
        format!("{bytes} B")
    }
}

fn format_scaled_bytes(bytes: u64, unit: u64, suffix: &str) -> String {
    let tenths = (u128::from(bytes) * 10 + u128::from(unit / 2)) / u128::from(unit);
    format!("{}.{} {suffix}", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_real_and_clamped() {
        assert_eq!(progress_basis_points(0, Some(100)), 0);
        assert_eq!(progress_basis_points(25, Some(100)), 2500);
        assert_eq!(progress_basis_points(150, Some(100)), 10_000);
        assert_eq!(progress_basis_points(50, None), 0);
    }

    #[test]
    fn upload_stage_copy_tracks_connection_transfer_and_verification() {
        let mut input = UploadOverlayInput {
            file_label: "report.docx".into(),
            file_count: 1,
            accepted_bytes: 0,
            total_bytes: Some(2048),
            detail: None,
        };
        assert_eq!(progress_detail(&input), "Connecting to SSH host…");
        input.accepted_bytes = 1024;
        assert_eq!(progress_detail(&input), "1.0 KiB / 2.0 KiB");
        input.accepted_bytes = 2048;
        assert_eq!(progress_detail(&input), "Verifying on remote…");
    }

    #[test]
    fn byte_labels_are_compact() {
        assert_eq!(format_bytes(42), "42 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
    }

    #[test]
    fn overlay_builds_for_a_realistic_word_upload() {
        let input = UploadOverlayInput {
            file_label: "quarterly-review.docx".into(),
            file_count: 1,
            accepted_bytes: 3 * 1024 * 1024,
            total_bytes: Some(8 * 1024 * 1024),
            detail: None,
        };
        let theme = muxdock_theme::dark_plus();
        let _: Element<'_, ()> = upload_overlay(&input, &theme, LayoutScale::identity());
    }
}

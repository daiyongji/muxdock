//! `dock_view` — renders a `DockTree` region into nested iced splits.
//!
//! N-ary analogue of the old `pane_grid::view`: each `Split` becomes a
//! `row!` (Row axis) or `column!` (Col axis) of its children sized by
//! `FillPortion(weight)`, with a draggable divider handle between each
//! adjacent pair. The per-leaf body is supplied by `leaf`, exactly like
//! the old API; pressing a divider fires `on_divider_press(split, gap)`,
//! which the caller wires to the engine's `set_divider` (N14 Slice 3).

use iced::mouse::Interaction;
use iced::widget::{Space, column, container, mouse_area, row};
use iced::{Element, Length};
use muxdock_core::dock::{Axis, DockNode, DockTree, NodeId};
use muxdock_theme::ThemeTokens;

use crate::layout::LayoutScale;

/// Render `tree` into a nested split layout.
///
/// `leaf(id, focused)` produces the body for each tab-group leaf — same
/// contract as `pane_grid::view`. `on_divider_press(split, gap)` fires
/// when the divider between child `gap` and `gap+1` of `split` is
/// pressed. `_theme` is accepted for signature parity with
/// `pane_grid::view` (the caller already holds it and the leaf closure
/// does the theming).
pub fn view<'a, Message, F, D>(
    tree: &'a DockTree,
    leaf: F,
    on_divider_press: D,
    _theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message>
where
    Message: Clone + 'a,
    F: Fn(NodeId, bool) -> Element<'a, Message> + Copy,
    D: Fn(NodeId, usize) -> Message + Copy,
{
    let focused = tree.focused();
    render(
        tree,
        tree.root(),
        focused,
        leaf,
        on_divider_press,
        layout_scale,
    )
}

fn render<'a, Message, F, D>(
    tree: &'a DockTree,
    id: NodeId,
    focused: Option<NodeId>,
    leaf: F,
    on_divider_press: D,
    layout_scale: LayoutScale,
) -> Element<'a, Message>
where
    Message: Clone + 'a,
    F: Fn(NodeId, bool) -> Element<'a, Message> + Copy,
    D: Fn(NodeId, usize) -> Message + Copy,
{
    match tree.node(id) {
        DockNode::TabGroup { .. } => leaf(id, focused == Some(id)),
        DockNode::Split {
            axis,
            children,
            weights,
        } => {
            let scaled = scale_weights(weights);
            let n = children.len();
            match axis {
                Axis::Row => {
                    let mut r = row![]; // dividers ARE the gap — no .spacing
                    for (i, (&child, &w)) in children.iter().zip(scaled.iter()).enumerate() {
                        let el = render(tree, child, focused, leaf, on_divider_press, layout_scale);
                        r = r.push(
                            container(el)
                                .width(Length::FillPortion(w))
                                .height(Length::Fill),
                        );
                        if i + 1 < n {
                            r = r.push(divider_handle(
                                Axis::Row,
                                on_divider_press(id, i),
                                layout_scale,
                            ));
                        }
                    }
                    r.width(Length::Fill).height(Length::Fill).into()
                }
                Axis::Col => {
                    let mut c = column![];
                    for (i, (&child, &w)) in children.iter().zip(scaled.iter()).enumerate() {
                        let el = render(tree, child, focused, leaf, on_divider_press, layout_scale);
                        c = c.push(
                            container(el)
                                .width(Length::Fill)
                                .height(Length::FillPortion(w)),
                        );
                        if i + 1 < n {
                            c = c.push(divider_handle(
                                Axis::Col,
                                on_divider_press(id, i),
                                layout_scale,
                            ));
                        }
                    }
                    c.width(Length::Fill).height(Length::Fill).into()
                }
            }
        }
    }
}

/// A draggable handle filling one split gap. `Row` splits get a vertical
/// line resized left-right; `Col` splits a horizontal line resized
/// up-down. The whole `divider_gap()`-wide strip is the hit area.
fn divider_handle<'a, Message: Clone + 'a>(
    axis: Axis,
    on_press: Message,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let thickness = layout_scale.divider_gap();
    let (w, h, interaction) = match axis {
        Axis::Row => (
            Length::Fixed(thickness),
            Length::Fill,
            Interaction::ResizingHorizontally,
        ),
        Axis::Col => (
            Length::Fill,
            Length::Fixed(thickness),
            Interaction::ResizingVertically,
        ),
    };
    mouse_area(container(Space::new()).width(w).height(h))
        .interaction(interaction)
        .on_press(on_press)
        .into()
}

/// Map f32 weights → u16 `FillPortion` values, preserving ratios with a
/// fixed denominator (clamped to keep each portion >= 1).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scale_weights(weights: &[f32]) -> Vec<u16> {
    let sum: f32 = weights
        .iter()
        .copied()
        .map(|w| w.max(0.0))
        .sum::<f32>()
        .max(f32::EPSILON);
    weights
        .iter()
        .map(|&w| (((w.max(0.0) / sum) * 1000.0).round() as u16).max(1))
        .collect()
}

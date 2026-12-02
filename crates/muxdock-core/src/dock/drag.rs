//! `muxdock-core::dock::drag` — pure drop-zone hit-test for the dock tree.
//!
//! Classifies a cursor position inside a leaf rect into a [`DropZone`]:
//! either the tab bar (with an insert index) or a split on one of four
//! sides. Takes only primitives, so it is fully unit-testable without
//! any UI runtime. Ported from `pane::drag` (N10), adapted to emit
//! `dock::Side` so results feed directly into `DockTree::move_view`.

use super::tree::{Rect, Side};

/// A point in the same i32-pixel space as `Rect`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// Result of a hit-test inside a leaf rect.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DropZone {
    /// Insert as a tab at `insert_at` (clamped to `0..=tab_count`).
    Tab { insert_at: usize },
    /// Split the leaf on `side`.
    Split { side: Side },
}

/// Fraction of the body (below the tab bar) that each edge strip and the
/// center square occupy. Matches N10's `EDGE_FRACTION`.
const EDGE_FRACTION: f32 = 0.3;

/// Classify `cursor` within `leaf_rect`. Returns `None` if outside.
///
/// `tab_widths` holds the cumulative right edges of each tab relative to
/// the tab bar's left edge (used to compute the tab insert index). Pass
/// an empty slice when the leaf has no tab bar. `tab_bar_height` is the
/// tab strip height in the same units as `leaf_rect`.
///
/// Precedence near corners: tab bar > center > top > bottom > left > right.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn hit_test_within_leaf(
    leaf_rect: Rect,
    tab_widths: &[i32],
    tab_bar_height: i32,
    cursor: Point,
) -> Option<DropZone> {
    if cursor.x < leaf_rect.left
        || cursor.x >= leaf_rect.right
        || cursor.y < leaf_rect.top
        || cursor.y >= leaf_rect.bottom
    {
        return None;
    }

    if cursor.y < leaf_rect.top + tab_bar_height {
        let insert_at = tab_insert_index(tab_widths, cursor.x - leaf_rect.left);
        return Some(DropZone::Tab { insert_at });
    }

    let body_left = leaf_rect.left;
    let body_right = leaf_rect.right;
    let body_top = leaf_rect.top + tab_bar_height;
    let body_bottom = leaf_rect.bottom;
    let body_w = (body_right - body_left).max(1);
    let body_h = (body_bottom - body_top).max(1);

    let edge_w = ((body_w as f32) * EDGE_FRACTION).round() as i32;
    let edge_h = ((body_h as f32) * EDGE_FRACTION).round() as i32;

    let dx = cursor.x - body_left;
    let dy = cursor.y - body_top;

    let center_margin_x = (body_w - edge_w) / 2;
    let center_margin_y = (body_h - edge_h) / 2;
    let in_center = dx >= center_margin_x
        && dx < center_margin_x + edge_w
        && dy >= center_margin_y
        && dy < center_margin_y + edge_h;
    if in_center {
        return Some(DropZone::Tab {
            insert_at: tab_widths.len(),
        });
    }

    if dy < edge_h {
        return Some(DropZone::Split { side: Side::Top });
    }
    if dy >= body_h - edge_h {
        return Some(DropZone::Split { side: Side::Bottom });
    }
    if dx < edge_w {
        return Some(DropZone::Split { side: Side::Left });
    }
    if dx >= body_w - edge_w {
        return Some(DropZone::Split { side: Side::Right });
    }
    Some(DropZone::Tab {
        insert_at: tab_widths.len(),
    })
}

/// Insert index for a cursor at horizontal offset `x_in_bar`, given each
/// tab's cumulative right edge.
fn tab_insert_index(tab_widths: &[i32], x_in_bar: i32) -> usize {
    for (i, &edge) in tab_widths.iter().enumerate() {
        let prev = if i == 0 { 0 } else { tab_widths[i - 1] };
        let mid = i32::midpoint(prev, edge);
        if x_in_bar < mid {
            return i;
        }
    }
    tab_widths.len()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn r(l: i32, t: i32, w: i32, h: i32) -> Rect {
        Rect {
            left: l,
            top: t,
            right: l + w,
            bottom: t + h,
        }
    }
    fn p(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    #[test]
    fn outside_returns_none() {
        let rect = r(0, 0, 100, 100);
        assert_eq!(hit_test_within_leaf(rect, &[], 20, p(-1, 50)), None);
        assert_eq!(hit_test_within_leaf(rect, &[], 20, p(100, 50)), None);
        assert_eq!(hit_test_within_leaf(rect, &[], 20, p(50, -1)), None);
        assert_eq!(hit_test_within_leaf(rect, &[], 20, p(50, 100)), None);
    }

    #[test]
    fn tab_bar_yields_insert_index() {
        let rect = r(0, 0, 100, 100);
        let widths = [40, 80];
        assert_eq!(
            hit_test_within_leaf(rect, &widths, 20, p(10, 5)),
            Some(DropZone::Tab { insert_at: 0 })
        );
        assert_eq!(
            hit_test_within_leaf(rect, &widths, 20, p(30, 5)),
            Some(DropZone::Tab { insert_at: 1 })
        );
        assert_eq!(
            hit_test_within_leaf(rect, &widths, 20, p(90, 5)),
            Some(DropZone::Tab { insert_at: 2 })
        );
    }

    #[test]
    fn center_yields_tab_at_end() {
        let rect = r(0, 0, 100, 120);
        let widths = [40, 80];
        assert_eq!(
            hit_test_within_leaf(rect, &widths, 20, p(50, 70)),
            Some(DropZone::Tab { insert_at: 2 })
        );
    }

    #[test]
    fn edge_strips_yield_split_sides() {
        let rect = r(0, 0, 100, 120);
        assert_eq!(
            hit_test_within_leaf(rect, &[], 20, p(10, 30)),
            Some(DropZone::Split { side: Side::Top })
        );
        assert_eq!(
            hit_test_within_leaf(r(0, 0, 100, 100), &[], 20, p(50, 95)),
            Some(DropZone::Split { side: Side::Bottom })
        );
        assert_eq!(
            hit_test_within_leaf(r(0, 0, 100, 100), &[], 20, p(10, 50)),
            Some(DropZone::Split { side: Side::Left })
        );
        assert_eq!(
            hit_test_within_leaf(r(0, 0, 100, 100), &[], 20, p(95, 50)),
            Some(DropZone::Split { side: Side::Right })
        );
    }

    #[test]
    fn corner_precedence_top_beats_left() {
        let rect = r(0, 0, 100, 100);
        assert_eq!(
            hit_test_within_leaf(rect, &[], 20, p(5, 25)),
            Some(DropZone::Split { side: Side::Top })
        );
    }

    #[test]
    fn no_tab_bar_classifies_full_body() {
        let rect = r(0, 0, 100, 100);
        assert_eq!(
            hit_test_within_leaf(rect, &[], 0, p(50, 5)),
            Some(DropZone::Split { side: Side::Top })
        );
    }
}

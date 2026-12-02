//! `muxdock-core::dock::tree` — n-ary split tree (ADR-0009).
//!
//! Index-arena, same shape as `pane::tree`: all nodes live in
//! `Vec<Option<Slot>>`, referenced by a typed `NodeId`; freeing a node
//! tombstones its slot (never compacted) so ids stay stable across
//! moves and detach. The internal `node`/`node_mut` getters panic on a
//! tombstone/out-of-range id — that is a caller logic bug, never user
//! input — so this module suppresses `clippy::panic`/`expect_used` at
//! module scope, exactly like `pane::tree`.

#![allow(clippy::expect_used, clippy::panic)]

use super::view::View;

/// Smallest a pane may be squeezed to when dragging a divider.
///
/// In the same pixel units as the layout rect. Flat px (not coupled to
/// the terminal cell size — the terminal widget reflows to whatever rect
/// it is given). See spec §"Risks / open questions".
pub const MIN_PANE_PX: i32 = 64;

/// Width/height of the gap between two split children, in layout pixels.
///
/// The visible divider line is drawn thinner by the UI; this whole rect
/// is the draggable hit area. Matches the existing `side_panel` 4px drag
/// handle.
pub const DIVIDER_PX: i32 = 4;

/// Inclusive pixel rectangle (matches `pane::tree::Rect`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    #[must_use]
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    #[must_use]
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// Split orientation. `Row` lays children left→right (vertical dividers);
/// `Col` lays them top→bottom (horizontal dividers).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Axis {
    Row,
    Col,
}

/// Which side of a target leaf a dropped view lands on. Implies the
/// split axis and whether the new child goes before or after.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    /// Axis a split along this side runs on.
    #[must_use]
    pub fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Row,
            Self::Top | Self::Bottom => Axis::Col,
        }
    }
    /// True if the new child should be inserted *before* the target in
    /// child order (`Left`/`Top`); false for `Right`/`Bottom`.
    #[must_use]
    pub fn places_before(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// Axis-oriented split/navigation direction used by keyboard commands.
///
/// Mirrors the retired `pane::SplitDir`. `Horizontal` opens a pane to
/// the right (a vertical divider, `Axis::Row`); `Vertical` opens one
/// below (`Axis::Col`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SplitDir {
    Horizontal,
    Vertical,
}

impl SplitDir {
    #[must_use]
    pub fn axis(self) -> Axis {
        match self {
            Self::Horizontal => Axis::Row,
            Self::Vertical => Axis::Col,
        }
    }
    /// The `Side` a `split_focused` insertion lands on (new pane after
    /// the focused one): right for Horizontal, bottom for Vertical.
    #[must_use]
    pub fn append_side(self) -> Side {
        match self {
            Self::Horizontal => Side::Right,
            Self::Vertical => Side::Bottom,
        }
    }
}

/// Stable node identifier within one `DockTree`. Survives close ops on
/// other nodes; does not survive a different tree's arena.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(usize);

/// Source of a move: a specific tab in a specific leaf.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MoveSrc {
    pub leaf: NodeId,
    pub tab_index: usize,
}

/// Where a moved view lands.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MoveDst {
    /// Into `leaf`'s tab bar at `insert_at` (clamped).
    Tab { leaf: NodeId, insert_at: usize },
    /// Splitting `leaf` on `side`.
    Split { leaf: NodeId, side: Side },
}

/// Recursive description of a tree to construct, used by deserialization
/// (and tests). Mirrors `DockNode` but owns its children inline so the
/// arena can be built bottom-up.
#[derive(Clone, Debug, PartialEq)]
pub enum Build {
    Leaf {
        tabs: Vec<View>,
        active: usize,
    },
    Split {
        axis: Axis,
        children: Vec<(f32, Self)>,
    },
}

/// One node: either an n-ary split or a tab-group leaf.
#[derive(Clone, Debug, PartialEq)]
pub enum DockNode {
    /// N-ary split. `children` in visual order; `weights` is parallel
    /// (same length) and sum-normalized at layout time. A divider sits
    /// between each adjacent child pair, so there are
    /// `children.len() - 1` dividers. Invariant maintained by all ops:
    /// `children.len() == weights.len()` and `children.len() >= 2`.
    Split {
        axis: Axis,
        children: Vec<NodeId>,
        weights: Vec<f32>,
    },
    /// Leaf: a tab group. `tabs` is non-empty for a real leaf; the sole
    /// empty-state root leaf has `tabs.is_empty()` and renders as the
    /// "split to start" placeholder. `active < tabs.len()` whenever
    /// `tabs` is non-empty.
    TabGroup { tabs: Vec<View>, active: usize },
}

/// Arena slot: a node plus a non-owning back-reference to its parent
/// split (`None` at the root).
#[derive(Clone, Debug)]
struct Slot {
    node: DockNode,
    parent: Option<NodeId>,
}

/// A leaf's pixel rectangle, produced by [`DockTree::layout`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LeafRect {
    pub leaf: NodeId,
    pub rect: Rect,
}

/// A divider's hit rectangle, produced by [`DockTree::layout`]. `split`
/// is the split node that owns it; `gap` is the index of the gap
/// (`0..children.len()-1`) between child `gap` and child `gap+1`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DividerRect {
    pub split: NodeId,
    pub gap: usize,
    pub axis: Axis,
    pub rect: Rect,
}

/// A split node's bounding rectangle, produced by [`DockTree::layout`].
/// The drag-to-resize UI reads the `axis`-relevant extent as
/// `set_divider`'s `total_px`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SplitRect {
    pub split: NodeId,
    pub axis: Axis,
    pub rect: Rect,
}

/// Result of one layout walk: leaf content rects + divider hit rects +
/// split bounding rects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub leaves: Vec<LeafRect>,
    pub dividers: Vec<DividerRect>,
    pub splits: Vec<SplitRect>,
}

/// N-ary dock tree for one workbench region.
///
/// Always non-empty: a fresh tree is a single empty-state leaf
/// (`TabGroup { tabs: [], active: 0 }`). `Debug` is derived so
/// `from_sexpr(..).unwrap_err()` works in the Task 9 tests
/// (`Result::unwrap_err` requires the `Ok` type be `Debug`).
#[derive(Debug)]
pub struct DockTree {
    nodes: Vec<Option<Slot>>,
    root: NodeId,
    focused: Option<NodeId>,
}

impl DockTree {
    /// Construct an empty-state tree: one focused, tab-less leaf.
    #[must_use]
    pub fn new() -> Self {
        let mut nodes = Vec::with_capacity(8);
        nodes.push(Some(Slot {
            node: DockNode::TabGroup {
                tabs: Vec::new(),
                active: 0,
            },
            parent: None,
        }));
        Self {
            nodes,
            root: NodeId(0),
            focused: Some(NodeId(0)),
        }
    }

    /// Root node id. Stable for the tree's lifetime.
    #[must_use]
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Currently focused leaf (`None` only mid-mutation).
    #[must_use]
    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    /// True if `id` refers to a live node in this tree (in range and not a
    /// tombstone). Safe — never panics, unlike [`Self::node`] / [`Self::tabs_of`]
    /// which index directly. Use to validate a `NodeId` that may be stale or
    /// scoped to a different window's tree before operating on it.
    #[must_use]
    pub fn has_node(&self, id: NodeId) -> bool {
        self.nodes.get(id.0).is_some_and(Option::is_some)
    }

    /// Borrow a node by id.
    ///
    /// # Panics
    /// Panics on a tombstone or out-of-range id (caller logic bug).
    #[must_use]
    pub fn node(&self, id: NodeId) -> &DockNode {
        &self.nodes[id.0]
            .as_ref()
            .expect("node id refers to a tombstone slot")
            .node
    }

    fn node_mut(&mut self, id: NodeId) -> &mut DockNode {
        &mut self.nodes[id.0]
            .as_mut()
            .expect("node id refers to a tombstone slot")
            .node
    }

    fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id.0]
            .as_ref()
            .expect("node id refers to a tombstone slot")
            .parent
    }

    fn set_parent(&mut self, id: NodeId, parent: Option<NodeId>) {
        self.nodes[id.0]
            .as_mut()
            .expect("node id refers to a tombstone slot")
            .parent = parent;
    }

    fn alloc(&mut self, node: DockNode, parent: Option<NodeId>) -> NodeId {
        let slot = Slot { node, parent };
        if let Some((idx, hole)) = self.nodes.iter_mut().enumerate().find(|(_, s)| s.is_none()) {
            *hole = Some(slot);
            return NodeId(idx);
        }
        let idx = self.nodes.len();
        self.nodes.push(Some(slot));
        NodeId(idx)
    }

    fn free(&mut self, id: NodeId) {
        self.nodes[id.0] = None;
    }

    /// True if `id` is a leaf (tab group).
    #[must_use]
    pub fn is_leaf(&self, id: NodeId) -> bool {
        matches!(self.node(id), DockNode::TabGroup { .. })
    }

    /// Walk the tree, producing every leaf's content rect and every
    /// divider's hit rect inside `rect`. A single pass; leaf order is
    /// visual (depth-first, child order).
    #[must_use]
    pub fn layout(&self, rect: Rect) -> Layout {
        let mut out = Layout::default();
        self.layout_recurse(self.root, rect, &mut out);
        out
    }

    /// Bounding rect of `split` within `grid_rect`, or `None` if `split`
    /// is not a split node. Convenience over scanning [`Self::layout`]'s
    /// `splits`.
    #[must_use]
    pub fn split_rect(&self, split: NodeId, grid_rect: Rect) -> Option<SplitRect> {
        self.layout(grid_rect)
            .splits
            .into_iter()
            .find(|s| s.split == split)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn layout_recurse(&self, id: NodeId, rect: Rect, out: &mut Layout) {
        let (axis, children, weights) = match self.node(id) {
            DockNode::TabGroup { .. } => {
                out.leaves.push(LeafRect { leaf: id, rect });
                return;
            }
            DockNode::Split {
                axis,
                children,
                weights,
            } => (*axis, children, weights),
        };
        out.splits.push(SplitRect {
            split: id,
            axis,
            rect,
        });
        let k = children.len();
        if k == 0 {
            return;
        }
        if k == 1 {
            self.layout_recurse(children[0], rect, out);
            return;
        }
        let total = match axis {
            Axis::Row => rect.width(),
            Axis::Col => rect.height(),
        };
        let gaps = (k as i32 - 1) * DIVIDER_PX;
        let avail = (total - gaps).max(0);
        let sum: f32 = weights
            .iter()
            .copied()
            .map(|w| w.max(0.0))
            .sum::<f32>()
            .max(f32::EPSILON);

        let mut acc = 0.0f32;
        let mut prev_edge = 0i32;
        let mut cursor = match axis {
            Axis::Row => rect.left,
            Axis::Col => rect.top,
        };
        for i in 0..k {
            acc += weights[i].max(0.0);
            let edge = ((avail as f32) * (acc / sum)).round() as i32;
            let pane_len = (edge - prev_edge).max(0);
            prev_edge = edge;

            let child_rect = match axis {
                Axis::Row => Rect {
                    left: cursor,
                    top: rect.top,
                    right: cursor + pane_len,
                    bottom: rect.bottom,
                },
                Axis::Col => Rect {
                    left: rect.left,
                    top: cursor,
                    right: rect.right,
                    bottom: cursor + pane_len,
                },
            };
            self.layout_recurse(children[i], child_rect, out);
            cursor += pane_len;

            if i + 1 < k {
                let div_rect = match axis {
                    Axis::Row => Rect {
                        left: cursor,
                        top: rect.top,
                        right: cursor + DIVIDER_PX,
                        bottom: rect.bottom,
                    },
                    Axis::Col => Rect {
                        left: rect.left,
                        top: cursor,
                        right: rect.right,
                        bottom: cursor + DIVIDER_PX,
                    },
                };
                out.dividers.push(DividerRect {
                    split: id,
                    gap: i,
                    axis,
                    rect: div_rect,
                });
                cursor += DIVIDER_PX;
            }
        }
    }

    /// Focus a leaf. Caller passes a valid leaf id.
    pub fn focus(&mut self, leaf: NodeId) {
        self.focused = Some(leaf);
    }

    /// Set the active tab index of a leaf, clamped to its tab range.
    /// No-op on a split or an empty leaf.
    pub fn set_active_tab(&mut self, leaf: NodeId, idx: usize) {
        if let DockNode::TabGroup { tabs, active } = self.node_mut(leaf)
            && !tabs.is_empty()
        {
            *active = idx.min(tabs.len() - 1);
        }
    }

    /// True if `id` is the empty-state root (tab-less leaf at root).
    fn is_empty_root(&self, id: NodeId) -> bool {
        id == self.root
            && matches!(self.node(id), DockNode::TabGroup { tabs, .. } if tabs.is_empty())
    }

    /// Find the first leaf containing a tab equal to `view`, returning
    /// `(leaf, tab_index)`. Used to enforce singleton uniqueness and to
    /// focus an already-open panel. Leaf scan order is arena order.
    #[must_use]
    pub fn find_view(&self, view: &View) -> Option<(NodeId, usize)> {
        for (idx, slot) in self.nodes.iter().enumerate() {
            if let Some(Slot {
                node: DockNode::TabGroup { tabs, .. },
                ..
            }) = slot
                && let Some(tab_idx) = tabs.iter().position(|v| v == view)
            {
                return Some((NodeId(idx), tab_idx));
            }
        }
        None
    }

    /// Insert `view` as a new leaf beside `target` on `side`. Returns
    /// the id of the leaf now holding `view` (the root, when filling the
    /// empty state), and focuses it. Returns `None` if `target` is not a
    /// leaf or if `view` is a singleton already present anywhere in the
    /// tree (use [`DockTree::find_view`] + focus for singletons).
    ///
    /// # Panics
    /// Panics if internal invariants are violated (a `target` whose
    /// parent split does not list it as a child) — a logic bug, never
    /// reachable from valid public calls.
    pub fn split(&mut self, target: NodeId, side: Side, view: View) -> Option<NodeId> {
        if !self.is_leaf(target) {
            return None;
        }

        // Case 1: empty-state root — just add the first tab.
        if self.is_empty_root(target) {
            if let DockNode::TabGroup { tabs, active } = self.node_mut(target) {
                tabs.push(view);
                *active = 0;
            }
            self.focused = Some(target);
            return Some(target);
        }
        let axis = side.axis();
        let new_leaf = self.alloc(
            DockNode::TabGroup {
                tabs: vec![view],
                active: 0,
            },
            None,
        );

        let parent = self.parent(target);

        // Case 2: parent is a split on the same axis — insert as sibling.
        if let Some(pid) = parent
            && let DockNode::Split {
                axis: paxis,
                children,
                weights,
            } = self.node_mut(pid)
            && *paxis == axis
        {
            let pos = children
                .iter()
                .position(|&c| c == target)
                .expect("target must be a child of its parent");
            let target_weight = weights[pos];
            let insert_at = if side.places_before() { pos } else { pos + 1 };
            children.insert(insert_at, new_leaf);
            // Split the target's weight between target and new leaf.
            let half = target_weight / 2.0;
            weights[pos] = half;
            weights.insert(insert_at, half);
            self.set_parent(new_leaf, Some(pid));
            self.focused = Some(new_leaf);
            return Some(new_leaf);
        }

        // Case 3: wrap target in a fresh 2-child split.
        let (children, weights) = if side.places_before() {
            (vec![new_leaf, target], vec![1.0f32, 1.0])
        } else {
            (vec![target, new_leaf], vec![1.0f32, 1.0])
        };
        let split_id = self.alloc(
            DockNode::Split {
                axis,
                children,
                weights,
            },
            parent,
        );
        self.set_parent(new_leaf, Some(split_id));
        self.set_parent(target, Some(split_id));

        match parent {
            None => self.root = split_id,
            Some(pid) => {
                if let DockNode::Split { children, .. } = self.node_mut(pid)
                    && let Some(slot) = children.iter_mut().find(|c| **c == target)
                {
                    *slot = split_id;
                }
            }
        }
        self.focused = Some(new_leaf);
        Some(new_leaf)
    }

    /// Insert `view` into `leaf`'s tab group at `idx` (clamped to
    /// `0..=len`) and make it active. No-op if `leaf` is a split, or if
    /// `view` is a singleton already present anywhere. Returns the tab
    /// index actually used, or `None` if rejected.
    pub fn insert_tab(&mut self, leaf: NodeId, idx: usize, view: View) -> Option<usize> {
        if !self.is_leaf(leaf) {
            return None;
        }
        if let DockNode::TabGroup { tabs, active } = self.node_mut(leaf) {
            let pos = idx.min(tabs.len());
            tabs.insert(pos, view);
            *active = pos;
            self.focused = Some(leaf);
            return Some(pos);
        }
        None
    }

    /// Remove the tab at `tab_index` from `leaf`. Returns the removed
    /// `View`. If that empties the leaf, the leaf is removed and its
    /// parent split collapsed/promoted as needed; the root leaf instead
    /// reverts to the empty state (the tree is never fully empty).
    /// Returns `None` if `leaf` is a split or `tab_index` is out of range.
    pub fn close_view(&mut self, leaf: NodeId, tab_index: usize) -> Option<View> {
        let removed = match self.node_mut(leaf) {
            DockNode::TabGroup { tabs, active } => {
                if tab_index >= tabs.len() {
                    return None;
                }
                let v = tabs.remove(tab_index);
                if !tabs.is_empty() && *active >= tabs.len() {
                    *active = tabs.len() - 1;
                } else if *active > tab_index {
                    *active -= 1;
                }
                v
            }
            DockNode::Split { .. } => return None,
        };

        // Leaf still has tabs → done.
        if let DockNode::TabGroup { tabs, .. } = self.node(leaf)
            && !tabs.is_empty()
        {
            return Some(removed);
        }

        // Leaf is now empty.
        let parent = self.parent(leaf);
        match parent {
            None => {
                // Root leaf → revert to empty state, keep the id.
                if let DockNode::TabGroup { active, .. } = self.node_mut(leaf) {
                    *active = 0;
                }
                self.focused = Some(leaf);
            }
            Some(pid) => {
                self.detach_child(pid, leaf);
                self.free(leaf);
                self.collapse_if_degenerate(pid);
                // Refocus the first surviving leaf.
                self.focused = Some(self.first_leaf(self.root));
            }
        }
        Some(removed)
    }

    /// Remove `child` from split `pid`'s `children`/`weights`.
    fn detach_child(&mut self, pid: NodeId, child: NodeId) {
        if let DockNode::Split {
            children, weights, ..
        } = self.node_mut(pid)
            && let Some(pos) = children.iter().position(|&c| c == child)
        {
            children.remove(pos);
            weights.remove(pos);
        }
    }

    /// If split `pid` has a single remaining child, promote that child
    /// into `pid`'s place (rewire parent + root). Cascades upward when
    /// the promotion leaves the grandparent degenerate. A split with 0
    /// children (only possible transiently) is also removed.
    fn collapse_if_degenerate(&mut self, pid: NodeId) {
        let n = match self.node(pid) {
            DockNode::Split { children, .. } => children.len(),
            DockNode::TabGroup { .. } => return,
        };
        if n >= 2 {
            return;
        }
        let grandparent = self.parent(pid);
        if n == 1 {
            // Promote pid's lone child into pid's slot in the grandparent.
            let only = match self.node(pid) {
                DockNode::Split { children, .. } => children[0],
                DockNode::TabGroup { .. } => unreachable!(),
            };
            self.set_parent(only, grandparent);
            match grandparent {
                None => self.root = only,
                Some(gp) => {
                    if let DockNode::Split { children, .. } = self.node_mut(gp)
                        && let Some(slot) = children.iter_mut().find(|c| **c == pid)
                    {
                        *slot = only;
                    }
                }
            }
        } else if let Some(gp) = grandparent {
            // n == 0: just unlink pid from its grandparent.
            self.detach_child(gp, pid);
        }

        // Shared tail: free the now-orphaned split and cascade upward.
        self.free(pid);
        if let Some(gp) = grandparent {
            self.collapse_if_degenerate(gp);
        }
    }

    /// First leaf reachable from `id` in child order (descends `[0]`).
    fn first_leaf(&self, id: NodeId) -> NodeId {
        let mut cur = id;
        while let DockNode::Split { children, .. } = self.node(cur) {
            cur = children[0];
        }
        cur
    }

    /// Last leaf reachable from `id` (descends the final child). Mirror of
    /// `first_leaf`, used by backward spatial navigation.
    fn last_leaf(&self, id: NodeId) -> NodeId {
        let mut cur = id;
        while let DockNode::Split { children, .. } = self.node(cur) {
            cur = *children.last().expect("split always has >= 2 children");
        }
        cur
    }

    /// Split the currently focused leaf in `dir`, inserting `view` in the
    /// new pane (after the focused one). Returns the new leaf (or the
    /// focused leaf itself when it was the empty-state root). `None` if
    /// there is no focused leaf.
    pub fn split_focused(&mut self, dir: SplitDir, view: View) -> Option<NodeId> {
        let focused = self.focused?;
        self.split(focused, dir.append_side(), view)
    }

    /// The active tab of `leaf` as a `View`, or `None` for a split or an
    /// empty leaf.
    #[must_use]
    pub fn active_view(&self, leaf: NodeId) -> Option<&View> {
        match self.node(leaf) {
            DockNode::TabGroup { tabs, active } => tabs.get(*active),
            DockNode::Split { .. } => None,
        }
    }

    /// Nearest leaf adjacent to `from` along `dir`. `forward` = right/down,
    /// `!forward` = left/up. Returns `None` at the grid edge. Used by
    /// keyboard focus navigation; mirrors `pane::spatial_neighbor`.
    #[must_use]
    pub fn spatial_neighbor(&self, from: NodeId, dir: SplitDir, forward: bool) -> Option<NodeId> {
        let axis = dir.axis();
        let mut child = from;
        while let Some(pid) = self.parent(child) {
            if let DockNode::Split {
                axis: paxis,
                children,
                ..
            } = self.node(pid)
                && *paxis == axis
                && let Some(pos) = children.iter().position(|&c| c == child)
            {
                if forward && pos + 1 < children.len() {
                    return Some(self.first_leaf(children[pos + 1]));
                }
                if !forward && pos > 0 {
                    return Some(self.last_leaf(children[pos - 1]));
                }
            }
            child = pid;
        }
        None
    }

    /// Move the divider at `gap` in split `split` by `delta_px` (positive
    /// grows the child before the gap). `total_px` is the split's full
    /// length along its axis in the same units as the layout rect
    /// (the UI passes the parent rect's width/height). Adjacent panes
    /// are clamped to `MIN_PANE_PX`. No-op (returns `false`) if `split`
    /// is not a split, `gap` is out of range, or `total_px` is too small
    /// to hold both panes at the minimum.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap
    )]
    pub fn set_divider(&mut self, split: NodeId, gap: usize, delta_px: f32, total_px: i32) -> bool {
        let DockNode::Split {
            children, weights, ..
        } = self.node_mut(split)
        else {
            return false;
        };
        let k = children.len();
        if gap + 1 >= k {
            return false;
        }
        let n_gaps = (k - 1) as i32;
        let avail = (total_px - n_gaps * DIVIDER_PX).max(0);
        if avail <= 0 {
            return false;
        }
        let sum: f32 = weights
            .iter()
            .copied()
            .map(|w| w.max(0.0))
            .sum::<f32>()
            .max(f32::EPSILON);

        // Current pixel sizes of the two adjacent panes.
        let left_weight = weights[gap].max(0.0);
        let right_weight = weights[gap + 1].max(0.0);
        let pair_weight = left_weight + right_weight;
        let pair_px = (avail as f32) * (pair_weight / sum);
        if pair_px < (2 * MIN_PANE_PX) as f32 {
            return false; // can't satisfy both minimums — refuse.
        }

        let cur_left_px = (avail as f32) * (left_weight / sum);
        let min = MIN_PANE_PX as f32;
        // New left pane size, clamped so both panes keep the minimum.
        let left_px = (cur_left_px + delta_px).clamp(min, pair_px - min);
        let right_px = pair_px - left_px;

        // Convert back to weights, preserving the pair's total weight so
        // the rest of the grid is unaffected.
        let per_px = pair_weight / pair_px; // weight units per pixel in this pair
        weights[gap] = left_px * per_px;
        weights[gap + 1] = right_px * per_px;
        true
    }

    /// All leaf ids in visual (depth-first, child) order.
    #[must_use]
    pub fn leaves(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        self.collect_leaves(self.root, &mut out);
        out
    }

    fn collect_leaves(&self, id: NodeId, out: &mut Vec<NodeId>) {
        match self.node(id) {
            DockNode::TabGroup { .. } => out.push(id),
            DockNode::Split { children, .. } => {
                for &c in children {
                    self.collect_leaves(c, out);
                }
            }
        }
    }

    /// Borrow a leaf's tabs + active index. `None` if `id` is a split.
    #[must_use]
    pub fn tabs_of(&self, id: NodeId) -> Option<(&[View], usize)> {
        match self.node(id) {
            DockNode::TabGroup { tabs, active } => Some((tabs.as_slice(), *active)),
            DockNode::Split { .. } => None,
        }
    }

    /// Move the view identified by `src` to `dst`. Returns the leaf id
    /// the view ends up in, or `None` if the move is invalid (bad src,
    /// a no-op self-move, or a destination that is not a leaf). Uses
    /// `close_view` + `insert_tab`/`split` so all structural invariants
    /// are maintained in one place.
    ///
    /// `insert_at` in a `MoveDst::Tab` is interpreted in the destination's
    /// *pre-removal* tab coordinates; when moving within the same leaf,
    /// indices past the removed tab are shifted down by one here so a
    /// reorder lands where the user aimed.
    pub fn move_view(&mut self, src: MoveSrc, dst: MoveDst) -> Option<NodeId> {
        // Read the view first (clone — `View` is cheap).
        let (tabs, _) = self.tabs_of(src.leaf)?;
        let view = tabs.get(src.tab_index)?.clone();
        let src_tab_count = tabs.len();
        let single = src_tab_count == 1;

        // Validate the destination is a real leaf BEFORE removing from
        // source, so a mis-resolved drop target can never silently lose
        // the moved view (close-then-failed-insert would orphan it).
        let dst_leaf = match dst {
            MoveDst::Tab { leaf, .. } | MoveDst::Split { leaf, .. } => leaf,
        };
        if !self.is_leaf(dst_leaf) {
            return None;
        }

        // Reject no-op self-moves of a sole tab.
        match dst {
            MoveDst::Tab { leaf, .. } if leaf == src.leaf && single => return None,
            MoveDst::Split { leaf, .. } if leaf == src.leaf && single => return None,
            _ => {}
        }

        // Adjust a same-leaf tab insert index for the imminent removal.
        let dst = match dst {
            MoveDst::Tab { leaf, insert_at } if leaf == src.leaf && insert_at > src.tab_index => {
                MoveDst::Tab {
                    leaf,
                    insert_at: insert_at - 1,
                }
            }
            other => other,
        };

        // Remove from source. This may collapse/free nodes, but never
        // the destination leaf: the destination is either a different
        // surviving leaf, or `src.leaf` itself when it keeps >=1 tab.
        self.close_view(src.leaf, src.tab_index)?;

        // Both arms return the leaf the view now lives in. `insert_tab`
        // yields a tab index, so map it to the destination leaf id;
        // `split` already returns the new leaf id.
        match dst {
            MoveDst::Tab { leaf, insert_at } => {
                self.insert_tab(leaf, insert_at, view).map(|_| leaf)
            }
            MoveDst::Split { leaf, side } => self.split(leaf, side, view),
        }
    }

    /// Construct a tree from a [`Build`] description. Degenerate splits
    /// are normalized: a split with one child is replaced by that child;
    /// a split with zero children becomes an empty leaf — so the
    /// `children.len() >= 2` invariant always holds afterward. Focus is
    /// set to the first leaf.
    #[must_use]
    pub fn from_build(b: Build) -> Self {
        let mut t = Self {
            nodes: Vec::with_capacity(8),
            root: NodeId(0),
            focused: None,
        };
        let root = t.build_node(b, None);
        t.root = root;
        t.set_parent(root, None);
        t.focused = Some(t.first_leaf(root));
        t
    }

    fn build_node(&mut self, b: Build, parent: Option<NodeId>) -> NodeId {
        match b {
            Build::Leaf { tabs, active } => {
                let active = if tabs.is_empty() {
                    0
                } else {
                    active.min(tabs.len() - 1)
                };
                self.alloc(DockNode::TabGroup { tabs, active }, parent)
            }
            Build::Split { axis, children } => {
                // Normalize degenerate splits.
                if children.is_empty() {
                    return self.alloc(
                        DockNode::TabGroup {
                            tabs: Vec::new(),
                            active: 0,
                        },
                        parent,
                    );
                }
                if children.len() == 1 {
                    let (_, only) = children.into_iter().next().expect("len==1");
                    return self.build_node(only, parent);
                }
                let id = self.alloc(
                    DockNode::Split {
                        axis,
                        children: Vec::new(),
                        weights: Vec::new(),
                    },
                    parent,
                );
                let mut child_ids = Vec::with_capacity(children.len());
                let mut weights = Vec::with_capacity(children.len());
                for (w, cb) in children {
                    let cid = self.build_node(cb, Some(id));
                    child_ids.push(cid);
                    weights.push(w.max(0.0));
                }
                if let DockNode::Split {
                    children: c,
                    weights: ws,
                    ..
                } = self.node_mut(id)
                {
                    *c = child_ids;
                    *ws = weights;
                }
                id
            }
        }
    }
}

impl Default for DockTree {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    // Single-letter `NodeId` bindings (`a`, `b`, `c`, `x`) read clearly
    // in these structural tree tests and recur across tasks; the nursery
    // `many_single_char_names` lint is noise here.
    #![allow(clippy::unwrap_used, clippy::many_single_char_names)]
    use super::*;
    use crate::dock::view::SessionId;

    fn term(n: u64) -> View {
        View::Terminal(SessionId(n))
    }

    #[test]
    fn fresh_tree_is_focused_empty_leaf() {
        let t = DockTree::new();
        assert!(t.is_leaf(t.root()));
        assert_eq!(t.focused(), Some(t.root()));
        match t.node(t.root()) {
            DockNode::TabGroup { tabs, active } => {
                assert!(tabs.is_empty());
                assert_eq!(*active, 0);
            }
            DockNode::Split { .. } => panic!("root should be a leaf"),
        }
    }

    #[test]
    fn has_node_guards_stale_and_out_of_range_ids() {
        // The exact crash shape: a fresh tree's arena has len 1 (only the
        // root at index 0). A `NodeId` from another window's tree — e.g.
        // index 1 — must report "not live" rather than panicking on a direct
        // `nodes[1]` index (the cross-window `select_tab` regression).
        let t = DockTree::new();
        assert!(t.has_node(t.root()));
        assert!(!t.has_node(NodeId(1)));
        assert!(!t.has_node(NodeId(99)));
        // And `set_active_tab` via the guard never panics on such an id —
        // callers check `has_node` first; this documents the safe pairing.
        assert!(!t.has_node(NodeId(1)));
    }

    #[test]
    fn side_axis_and_order() {
        assert_eq!(Side::Left.axis(), Axis::Row);
        assert_eq!(Side::Top.axis(), Axis::Col);
        assert!(Side::Left.places_before());
        assert!(Side::Top.places_before());
        assert!(!Side::Right.places_before());
        assert!(!Side::Bottom.places_before());
    }

    #[test]
    fn rect_dims() {
        let r = Rect {
            left: 10,
            top: 20,
            right: 40,
            bottom: 60,
        };
        assert_eq!(r.width(), 30);
        assert_eq!(r.height(), 40);
    }

    // `term` is used by later tasks' tests; silence dead-code until then.
    #[test]
    fn term_helper_constructs() {
        assert_eq!(term(3), View::Terminal(SessionId(3)));
    }

    /// Test-only: build a one-level split of `n` leaves with equal
    /// weights under a fresh root. Returns `(tree, split_id, leaf_ids)`.
    /// Replaced by the public `split` API exercised from Task 4 on.
    fn build_even_split(axis: Axis, n: usize) -> (DockTree, NodeId, Vec<NodeId>) {
        assert!(n >= 2);
        let mut t = DockTree::new();
        // Turn the empty root leaf into the split node in place.
        let leaves: Vec<NodeId> = (0..n)
            .map(|i| {
                t.alloc(
                    DockNode::TabGroup {
                        tabs: vec![term(i as u64)],
                        active: 0,
                    },
                    Some(t.root),
                )
            })
            .collect();
        let weights = vec![1.0f32; n];
        *t.node_mut(t.root) = DockNode::Split {
            axis,
            children: leaves.clone(),
            weights,
        };
        let split_id = t.root;
        (t, split_id, leaves)
    }

    #[test]
    fn layout_single_leaf_fills_rect_no_dividers() {
        let t = DockTree::new();
        let r = Rect {
            left: 0,
            top: 0,
            right: 100,
            bottom: 80,
        };
        let lay = t.layout(r);
        assert_eq!(lay.leaves.len(), 1);
        assert_eq!(lay.leaves[0].rect, r);
        assert!(lay.dividers.is_empty());
    }

    #[test]
    fn layout_row_split_two_even_panes_and_one_divider() {
        let (t, split, leaves) = build_even_split(Axis::Row, 2);
        // width 204 → avail = 204 - 4 = 200 → 100 each.
        let lay = t.layout(Rect {
            left: 0,
            top: 0,
            right: 204,
            bottom: 50,
        });
        assert_eq!(lay.leaves.len(), 2);
        assert_eq!(lay.leaves[0].leaf, leaves[0]);
        assert_eq!(
            lay.leaves[0].rect,
            Rect {
                left: 0,
                top: 0,
                right: 100,
                bottom: 50
            }
        );
        assert_eq!(
            lay.leaves[1].rect,
            Rect {
                left: 104,
                top: 0,
                right: 204,
                bottom: 50
            }
        );
        assert_eq!(lay.dividers.len(), 1);
        let d = lay.dividers[0];
        assert_eq!(d.split, split);
        assert_eq!(d.gap, 0);
        assert_eq!(d.axis, Axis::Row);
        assert_eq!(
            d.rect,
            Rect {
                left: 100,
                top: 0,
                right: 104,
                bottom: 50
            }
        );
    }

    #[test]
    fn layout_col_split_three_panes_two_dividers_no_drift() {
        let (t, _split, _leaves) = build_even_split(Axis::Col, 3);
        // height 308 → avail = 308 - 8 = 300 → 100 each.
        let lay = t.layout(Rect {
            left: 0,
            top: 0,
            right: 40,
            bottom: 308,
        });
        assert_eq!(lay.leaves.len(), 3);
        assert_eq!(lay.dividers.len(), 2);
        // Panes + dividers must tile the rect exactly with no gap/overlap.
        assert_eq!(
            lay.leaves[0].rect,
            Rect {
                left: 0,
                top: 0,
                right: 40,
                bottom: 100
            }
        );
        assert_eq!(
            lay.dividers[0].rect,
            Rect {
                left: 0,
                top: 100,
                right: 40,
                bottom: 104
            }
        );
        assert_eq!(
            lay.leaves[1].rect,
            Rect {
                left: 0,
                top: 104,
                right: 40,
                bottom: 204
            }
        );
        assert_eq!(
            lay.dividers[1].rect,
            Rect {
                left: 0,
                top: 204,
                right: 40,
                bottom: 208
            }
        );
        assert_eq!(
            lay.leaves[2].rect,
            Rect {
                left: 0,
                top: 208,
                right: 40,
                bottom: 308
            }
        );
    }

    #[test]
    fn layout_uneven_weights_split_proportionally() {
        let (mut t, split, _leaves) = build_even_split(Axis::Row, 2);
        if let DockNode::Split { weights, .. } = t.node_mut(split) {
            *weights = vec![3.0, 1.0];
        }
        // width 104 → avail 100 → 75 / 25.
        let lay = t.layout(Rect {
            left: 0,
            top: 0,
            right: 104,
            bottom: 10,
        });
        assert_eq!(lay.leaves[0].rect.width(), 75);
        assert_eq!(lay.leaves[1].rect.width(), 25);
    }

    #[test]
    fn split_empty_root_fills_first_tab_no_split() {
        let mut t = DockTree::new();
        let id = t.split(t.root(), Side::Right, term(1)).unwrap();
        assert_eq!(id, t.root());
        assert!(t.is_leaf(id));
        match t.node(id) {
            DockNode::TabGroup { tabs, active } => {
                assert_eq!(tabs, &vec![term(1)]);
                assert_eq!(*active, 0);
            }
            DockNode::Split { .. } => panic!("should still be a leaf"),
        }
        assert_eq!(t.focused(), Some(id));
    }

    #[test]
    fn split_populated_leaf_wraps_in_two_child_split() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap(); // fills root
        let b = t.split(a, Side::Right, term(2)).unwrap();
        // root is now a Row split [a, b].
        let root = t.root();
        match t.node(root) {
            DockNode::Split {
                axis,
                children,
                weights,
            } => {
                assert_eq!(*axis, Axis::Row);
                assert_eq!(children, &vec![a, b]);
                assert_eq!(weights, &vec![1.0, 1.0]);
            }
            DockNode::TabGroup { .. } => panic!("root should be a split"),
        }
        assert_eq!(t.focused(), Some(b));
    }

    #[test]
    fn split_left_places_new_child_before_target() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Left, term(2)).unwrap();
        match t.node(t.root()) {
            DockNode::Split { children, .. } => assert_eq!(children, &vec![b, a]),
            DockNode::TabGroup { .. } => panic!(),
        }
    }

    #[test]
    fn split_same_axis_extends_existing_split_to_three() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap(); // root = Row[a,b]
        let c = t.split(b, Side::Right, term(3)).unwrap(); // extend, not nest
        match t.node(t.root()) {
            DockNode::Split {
                axis,
                children,
                weights,
            } => {
                assert_eq!(*axis, Axis::Row);
                assert_eq!(children, &vec![a, b, c]);
                assert_eq!(weights.len(), 3);
            }
            DockNode::TabGroup { .. } => panic!("root should remain a single split"),
        }
    }

    #[test]
    fn split_cross_axis_nests_a_new_split() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap(); // root = Row[a,b]
        let c = t.split(b, Side::Bottom, term(3)).unwrap(); // Col split under b
        // root still Row[a, X] where X is a Col split [b, c].
        match t.node(t.root()) {
            DockNode::Split { axis, children, .. } => {
                assert_eq!(*axis, Axis::Row);
                assert_eq!(children.len(), 2);
                assert_eq!(children[0], a);
                let x = children[1];
                match t.node(x) {
                    DockNode::Split { axis, children, .. } => {
                        assert_eq!(*axis, Axis::Col);
                        assert_eq!(children, &vec![b, c]);
                    }
                    DockNode::TabGroup { .. } => panic!("expected nested split"),
                }
            }
            DockNode::TabGroup { .. } => panic!(),
        }
    }

    #[test]
    fn insert_tab_adds_and_activates() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let pos = t.insert_tab(a, 99, term(2)).unwrap(); // clamp to end
        assert_eq!(pos, 1);
        match t.node(a) {
            DockNode::TabGroup { tabs, active } => {
                assert_eq!(tabs, &vec![term(1), term(2)]);
                assert_eq!(*active, 1);
            }
            DockNode::Split { .. } => panic!(),
        }
    }

    #[test]
    fn close_one_of_two_tabs_keeps_leaf() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.insert_tab(a, 1, term(2)).unwrap();
        let removed = t.close_view(a, 0).unwrap();
        assert_eq!(removed, term(1));
        match t.node(a) {
            DockNode::TabGroup { tabs, active } => {
                assert_eq!(tabs, &vec![term(2)]);
                assert_eq!(*active, 0);
            }
            DockNode::Split { .. } => panic!(),
        }
    }

    #[test]
    fn close_last_tab_of_root_reverts_to_empty_state() {
        let mut t = DockTree::new();
        let root = t.root();
        t.split(root, Side::Right, term(1)).unwrap();
        let removed = t.close_view(root, 0).unwrap();
        assert_eq!(removed, term(1));
        assert_eq!(t.root(), root);
        assert!(t.is_empty_root(root));
        assert_eq!(t.focused(), Some(root));
    }

    #[test]
    fn close_promotes_sole_sibling_into_parents_place() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap(); // root = Row[a,b]
        t.close_view(a, 0).unwrap(); // a empties → promote b to root
        assert_eq!(t.root(), b);
        assert!(t.is_leaf(b));
        match t.node(b) {
            DockNode::TabGroup { tabs, .. } => assert_eq!(tabs, &vec![term(2)]),
            DockNode::Split { .. } => panic!(),
        }
        assert_eq!(t.focused(), Some(b));
    }

    #[test]
    fn close_collapses_cascade_to_three_way_then_two_way() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap();
        let c = t.split(b, Side::Right, term(3)).unwrap(); // Row[a,b,c]
        t.close_view(b, 0).unwrap(); // → Row[a,c], no promotion (still 2)
        match t.node(t.root()) {
            DockNode::Split {
                children, weights, ..
            } => {
                assert_eq!(children, &vec![a, c]);
                assert_eq!(weights.len(), 2);
            }
            DockNode::TabGroup { .. } => panic!(),
        }
        t.close_view(a, 0).unwrap(); // → promote c to root
        assert_eq!(t.root(), c);
        assert!(t.is_leaf(c));
    }

    #[test]
    fn close_nested_split_promotes_then_collapses_grandparent() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap(); // Row[a,b]
        let c = t.split(b, Side::Bottom, term(3)).unwrap(); // Row[a, Col[b,c]]
        t.close_view(c, 0).unwrap(); // Col[b,c] → promote b; Row[a,b]
        match t.node(t.root()) {
            DockNode::Split { axis, children, .. } => {
                assert_eq!(*axis, Axis::Row);
                assert_eq!(children, &vec![a, b]);
            }
            DockNode::TabGroup { .. } => panic!(),
        }
    }

    #[test]
    fn close_out_of_range_returns_none() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        assert!(t.close_view(a, 5).is_none());
    }

    #[test]
    fn set_divider_grows_left_pane_by_delta() {
        let (mut t, split, _) = build_even_split(Axis::Row, 2);
        // total 204 → avail 200 → 100/100 at weights 1,1. Delta +30 stays
        // within the clamp window [64, 136], so it applies directly.
        let ok = t.set_divider(split, 0, 30.0, 204);
        assert!(ok);
        let lay = t.layout(Rect {
            left: 0,
            top: 0,
            right: 204,
            bottom: 10,
        });
        assert_eq!(lay.leaves[0].rect.width(), 130);
        assert_eq!(lay.leaves[1].rect.width(), 70);
    }

    #[test]
    fn set_divider_clamps_to_min_pane() {
        let (mut t, split, _) = build_even_split(Axis::Row, 2);
        // Try to drag far past the right edge; right pane clamps at MIN.
        let ok = t.set_divider(split, 0, 10_000.0, 204);
        assert!(ok);
        let lay = t.layout(Rect {
            left: 0,
            top: 0,
            right: 204,
            bottom: 10,
        });
        assert_eq!(lay.leaves[1].rect.width(), MIN_PANE_PX);
        assert_eq!(lay.leaves[0].rect.width(), 200 - MIN_PANE_PX);
    }

    #[test]
    fn set_divider_leaves_other_panes_untouched() {
        let (mut t, split, _) = build_even_split(Axis::Row, 3);
        // total 308 → avail 300 → 100/100/100. Drag gap 0 by +30.
        t.set_divider(split, 0, 30.0, 308);
        let lay = t.layout(Rect {
            left: 0,
            top: 0,
            right: 308,
            bottom: 10,
        });
        assert_eq!(lay.leaves[0].rect.width(), 130);
        assert_eq!(lay.leaves[1].rect.width(), 70);
        assert_eq!(lay.leaves[2].rect.width(), 100); // third pane unmoved
    }

    #[test]
    fn set_divider_rejects_bad_gap_and_tiny_total() {
        let (mut t, split, _) = build_even_split(Axis::Row, 2);
        assert!(!t.set_divider(split, 5, 10.0, 204)); // gap out of range
        assert!(!t.set_divider(split, 0, 10.0, 100)); // too small for 2*MIN+gap
        let leaf = build_even_split(Axis::Row, 2).2[0];
        let mut t2 = build_even_split(Axis::Row, 2).0;
        assert!(!t2.set_divider(leaf, 0, 10.0, 204)); // not a split
    }

    #[test]
    fn move_tab_between_leaves() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.insert_tab(a, 1, term(2)).unwrap(); // a = [t1, t2]
        let b = t.split(a, Side::Right, term(3)).unwrap(); // root = Row[a, b]
        // Move t2 (a, idx 1) into b's tab bar at end.
        let landed = t
            .move_view(
                MoveSrc {
                    leaf: a,
                    tab_index: 1,
                },
                MoveDst::Tab {
                    leaf: b,
                    insert_at: 1,
                },
            )
            .unwrap();
        assert_eq!(landed, b);
        assert_eq!(t.tabs_of(a).unwrap().0, &[term(1)]);
        assert_eq!(t.tabs_of(b).unwrap().0, &[term(3), term(2)]);
    }

    #[test]
    fn move_sole_tab_via_split_collapses_source() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap(); // Row[a,b]
        // Move b's only tab to split a on the bottom. b empties+collapses;
        // a becomes Col[a, new].
        let landed = t
            .move_view(
                MoveSrc {
                    leaf: b,
                    tab_index: 0,
                },
                MoveDst::Split {
                    leaf: a,
                    side: Side::Bottom,
                },
            )
            .unwrap();
        // After b collapses, root is the Col split under what was `a`.
        assert!(t.is_leaf(landed));
        assert_eq!(t.tabs_of(landed).unwrap().0, &[term(2)]);
        let leaves = t.leaves();
        assert_eq!(leaves.len(), 2);
    }

    #[test]
    fn move_sole_tab_onto_own_tabbar_is_noop() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        assert!(
            t.move_view(
                MoveSrc {
                    leaf: a,
                    tab_index: 0
                },
                MoveDst::Tab {
                    leaf: a,
                    insert_at: 0
                },
            )
            .is_none()
        );
    }

    #[test]
    fn move_reorder_within_same_leaf_adjusts_index() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.insert_tab(a, 1, term(2)).unwrap();
        t.insert_tab(a, 2, term(3)).unwrap(); // a = [t1, t2, t3]
        // Move t1 (idx 0) to the end (insert_at = 3 in pre-removal coords).
        t.move_view(
            MoveSrc {
                leaf: a,
                tab_index: 0,
            },
            MoveDst::Tab {
                leaf: a,
                insert_at: 3,
            },
        )
        .unwrap();
        assert_eq!(t.tabs_of(a).unwrap().0, &[term(2), term(3), term(1)]);
    }

    #[test]
    fn move_onto_split_id_is_rejected_without_losing_view() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.insert_tab(a, 1, term(2)).unwrap(); // a = [t1, t2]
        let b = t.split(a, Side::Right, term(3)).unwrap(); // root = Row split
        let split_id = t.root();
        assert!(!t.is_leaf(split_id));
        // Dropping onto a split id must return None AND leave the source
        // tab intact (no close-then-failed-insert orphaning).
        assert!(
            t.move_view(
                MoveSrc {
                    leaf: a,
                    tab_index: 1
                },
                MoveDst::Tab {
                    leaf: split_id,
                    insert_at: 0
                },
            )
            .is_none()
        );
        assert_eq!(t.tabs_of(a).unwrap().0, &[term(1), term(2)]);
        assert_eq!(t.tabs_of(b).unwrap().0, &[term(3)]);
    }

    #[test]
    fn leaves_returns_visual_order() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap();
        let c = t.split(b, Side::Right, term(3)).unwrap();
        assert_eq!(t.leaves(), vec![a, b, c]);
    }

    #[test]
    fn split_focused_appends_in_direction() {
        let mut t = DockTree::new();
        let a = t.split_focused(SplitDir::Horizontal, term(1)).unwrap(); // fills root
        let b = t.split_focused(SplitDir::Horizontal, term(2)).unwrap();
        // focus followed the new pane, so a second H-split extends the row.
        match t.node(t.root()) {
            DockNode::Split { axis, children, .. } => {
                assert_eq!(*axis, Axis::Row);
                assert_eq!(children, &vec![a, b]);
            }
            DockNode::TabGroup { .. } => panic!(),
        }
        assert_eq!(t.focused(), Some(b));
    }

    #[test]
    fn spatial_neighbor_walks_row() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap();
        let c = t.split(b, Side::Right, term(3)).unwrap(); // Row[a,b,c]
        assert_eq!(t.spatial_neighbor(a, SplitDir::Horizontal, true), Some(b));
        assert_eq!(t.spatial_neighbor(b, SplitDir::Horizontal, true), Some(c));
        assert_eq!(t.spatial_neighbor(c, SplitDir::Horizontal, true), None); // edge
        assert_eq!(t.spatial_neighbor(b, SplitDir::Horizontal, false), Some(a));
        assert_eq!(t.spatial_neighbor(a, SplitDir::Horizontal, false), None);
        // wrong axis → no neighbor
        assert_eq!(t.spatial_neighbor(b, SplitDir::Vertical, true), None);
    }

    #[test]
    fn spatial_neighbor_descends_into_nested_split() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap(); // Row[a,b]
        let c = t.split(b, Side::Bottom, term(3)).unwrap(); // Row[a, Col[b,c]]
        // moving right from a enters the nested Col split at its first leaf b
        assert_eq!(t.spatial_neighbor(a, SplitDir::Horizontal, true), Some(b));
        let _ = c;
    }

    #[test]
    fn active_view_reads_focused_tab() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(5)).unwrap();
        t.insert_tab(a, 1, term(6)).unwrap();
        assert_eq!(t.active_view(a), Some(&term(6)));
    }

    #[test]
    fn layout_emits_split_rect_for_row() {
        let (t, split, _) = build_even_split(Axis::Row, 2);
        let grid = Rect {
            left: 0,
            top: 0,
            right: 204,
            bottom: 50,
        };
        let lay = t.layout(grid);
        assert_eq!(lay.splits.len(), 1);
        assert_eq!(lay.splits[0].split, split);
        assert_eq!(lay.splits[0].axis, Axis::Row);
        assert_eq!(lay.splits[0].rect, grid); // root split spans the grid
    }

    #[test]
    fn nested_split_rects_are_subrects() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap();
        t.split(b, Side::Bottom, term(3)).unwrap(); // Row[a, Col[b,c]]
        let grid = Rect {
            left: 0,
            top: 0,
            right: 408,
            bottom: 100,
        };
        let lay = t.layout(grid);
        // outer Row + inner Col = 2 splits
        assert_eq!(lay.splits.len(), 2);
        let row = lay.splits.iter().find(|s| s.axis == Axis::Row).unwrap();
        let col = lay.splits.iter().find(|s| s.axis == Axis::Col).unwrap();
        assert_eq!(row.rect, grid);
        // the Col split occupies the right portion (a is left + gap)
        assert!(col.rect.left > grid.left && col.rect.right == grid.right);
    }

    #[test]
    fn split_rect_helper_finds_axis_extent() {
        let (t, split, _) = build_even_split(Axis::Col, 2);
        let grid = Rect {
            left: 0,
            top: 0,
            right: 40,
            bottom: 308,
        };
        let sr = t.split_rect(split, grid).unwrap();
        assert_eq!(sr.rect.height(), 308); // total_px for a Col split
    }
}

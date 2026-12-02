//! `muxdock-core::dock` — n-ary dock-tree layout engine (ADR-0009).
//!
//! Replaces the binary `pane` tree (ADR-0008) for the N14 workbench.
//! A region is one `DockTree`: an n-ary split tree whose leaves are
//! tab groups of [`View`]s. Pure logic — no iced, no PTY, no I/O.
//!
//! Submodules:
//! - [`view`] — the `View` tab payload + `SessionId`.
//! - [`tree`] — the `DockTree` engine.
//! - [`drag`] — drop-zone hit-testing.
//! - [`layout_io`] — version-3 serialization.

pub mod drag;
pub mod layout_io;
pub mod tree;
pub mod view;

pub use drag::{DropZone, Point, hit_test_within_leaf};
pub use layout_io::{ParseError, from_sexpr, from_sexpr_with, to_sexpr, to_sexpr_with};
pub use tree::{
    Axis, Build, DIVIDER_PX, DividerRect, DockNode, DockTree, Layout, LeafRect, MIN_PANE_PX,
    MoveDst, MoveSrc, NodeId, Rect, Side, SplitDir, SplitRect,
};
pub use view::{SessionId, View};

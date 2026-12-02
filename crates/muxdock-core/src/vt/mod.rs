//! Terminal pipeline: VT parser + screen buffer + Unicode width.

pub mod input;
pub mod mouse;
mod osc;
pub mod parser;
pub mod paste;
mod reflow;
pub mod screen;
pub mod sgr;
pub mod shared_screen;
mod snapshot;
pub mod unicode_width;

pub use parser::{VtParser, VtSink};
pub use screen::{
    ActiveScreen, Attr, Cell, Color, CursorStyle, ModeState, PromptMark, PromptMarkKind,
    ScreenBuffer, ScreenSize, ScrollDamage, ScrollDamageSnapshot, ScrollbackViewportAnchor,
    TerminalColorPalette,
};
pub use sgr::{attr_flag, palette_256};
pub use unicode_width::cell_width;

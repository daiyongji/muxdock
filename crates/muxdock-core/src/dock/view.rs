//! `muxdock-core::dock::view` — what a dock tab displays.
//!
//! Tabs hold terminal sessions only; the side-tool panels (Projects /
//! Agent Dock) are no longer dock tabs — they render from
//! `active_side_panel` in the bin.

/// Stable, opaque handle to a terminal session. Unlike a raw vector
/// index it survives session-vector compaction, so it is safe to store
/// in a serialized layout and to move between windows on detach.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u64);

/// The content of a single tab. Tabs hold terminal sessions only; the
/// side-tool panels (Projects / Agent Dock) are no longer dock tabs — they
/// render from `active_side_panel` in the bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// A terminal/agent session, by stable id.
    Terminal(SessionId),
}

impl View {
    /// Tab label. Terminals use their session's profile name in the UI, so
    /// this is a placeholder only.
    #[must_use]
    pub fn title(&self) -> &'static str {
        match self {
            Self::Terminal(_) => "Terminal",
        }
    }

    /// Stable token for the layout serializer.
    #[must_use]
    pub fn kind_token(&self) -> String {
        match self {
            Self::Terminal(SessionId(n)) => format!("t:{n}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_token_round_trip_shape() {
        assert_eq!(View::Terminal(SessionId(42)).kind_token(), "t:42");
    }
}

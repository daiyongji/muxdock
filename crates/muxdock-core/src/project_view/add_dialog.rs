//! Shared remote-browser state used by the ad-hoc location picker.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshMode {
    Alias,
    Manual,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BrowserStatus {
    #[default]
    Idle,
    Loading,
    Error(String),
    NeedsPassword(String),
}

/// Wrapper so `Default` picks `Alias` for `SshMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshModeOpt(pub SshMode);

impl Default for SshModeOpt {
    fn default() -> Self {
        Self(SshMode::Alias)
    }
}

#[derive(Debug, Clone, Default)]
pub struct BrowserState {
    pub path: String,
    pub entries: Vec<String>,
    pub status: BrowserStatus,
    pub request_id: u64,
}

/// Last segment of a Unix or Windows path.
#[must_use]
pub fn last_path_segment(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rfind(['/', '\\'])
        .map_or(trimmed, |index| &trimmed[index + 1..])
}

#[cfg(test)]
mod tests {
    use super::last_path_segment;

    #[test]
    fn last_segment_handles_unix_windows_and_trailing_separators() {
        assert_eq!(last_path_segment("/home/u/code/"), "code");
        assert_eq!(last_path_segment("D:\\git\\muxdock\\"), "muxdock");
        assert_eq!(last_path_segment("muxdock"), "muxdock");
    }
}

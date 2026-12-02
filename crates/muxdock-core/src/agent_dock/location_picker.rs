//! Pure state for the redesigned ad-hoc location picker (Local / WSL / SSH).
//!
//! VS Code `simpleFileDialog` model: the path bar *is* the value. Navigation
//! follows the target platform. No I/O here; the app issues browse Tasks
//! against `fs_browse` and feeds results back via `set_entries`.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::project_view::{
    AgentTool, BrowserState, BrowserStatus, ProjectTarget, SshMode, SshModeOpt,
};
use crate::ssh_config::HostAlias;

static NEXT_BROWSE_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn fresh_browse_request_id() -> u64 {
    loop {
        let id = NEXT_BROWSE_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Which target kind the picker is browsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Local,
    Wsl,
    Ssh,
}

/// Two-step flow: pick a host/distro, then browse it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerStep {
    Select,
    Browse,
}

/// WSL distro selection sub-state.
#[derive(Debug, Clone, Default)]
pub struct WslSelect {
    pub distros: Vec<String>,
    pub selected_idx: Option<usize>,
    /// Whether asynchronous distribution discovery has completed.
    pub loaded: bool,
}

/// SSH host selection sub-state (alias from ~/.ssh/config or manual entry).
#[derive(Debug, Clone, Default)]
pub struct SshSelect {
    pub mode: SshModeOpt,
    pub aliases: Vec<HostAlias>,
    /// Whether the asynchronous `~/.ssh/config` read has completed.
    pub aliases_loaded: bool,
    /// Quick-pick input. It filters aliases and also accepts a new destination.
    pub destination: String,
    /// Inline parse/validation feedback from the last submit attempt.
    pub error: Option<String>,
    pub alias_idx: Option<usize>,
    pub host: String,
    pub user: String,
    pub port: String,
    pub password: String,
}

#[derive(Debug, Clone)]
pub struct LocationPickerState {
    pub kind: PickerKind,
    pub step: PickerStep,
    /// Agent selected for the transient session created from this location.
    pub agent: AgentTool,
    pub wsl: WslSelect,
    pub ssh: SshSelect,
    pub browser: BrowserState,
    pub show_hidden: bool,
    /// A failed launch leaves the picker and its validated folder available
    /// for retry. This is independent of directory-listing errors.
    pub launch_error: Option<String>,
    /// Live local listings must not rewrite an input while it is being typed.
    preserve_path_input: bool,
    /// Path for which `browser.entries` was last loaded successfully.
    /// Keeping this separate from the editable path prevents an unsubmitted
    /// value from being accepted while an older listing is still visible.
    validated_path: Option<String>,
    /// Directory whose children are currently stored in `browser.entries`.
    ///
    /// For a local type-to-filter input such as `D:\\work\\ixt`, this is
    /// `D:\\work` while `browser.path` deliberately keeps the user's full
    /// text. Navigation must join rows against this directory, not against
    /// the incomplete path in the input.
    listed_path: Option<String>,
    /// Optional local basename fragment applied to the current listing.
    entry_filter: Option<String>,
}

impl LocationPickerState {
    #[must_use]
    pub fn new(kind: PickerKind) -> Self {
        Self {
            kind,
            step: if kind == PickerKind::Local {
                PickerStep::Browse
            } else {
                PickerStep::Select
            },
            agent: AgentTool::ClaudeCode,
            wsl: WslSelect::default(),
            ssh: SshSelect::default(),
            browser: BrowserState::default(),
            show_hidden: false,
            launch_error: None,
            preserve_path_input: false,
            validated_path: None,
            listed_path: None,
            entry_filter: None,
        }
    }

    /// Allocate a process-unique browse request id (stale-response guard).
    /// Global allocation prevents a late response from a closed picker from
    /// colliding with the first request made by a newly-opened picker.
    pub fn next_request_id(&mut self) -> u64 {
        self.browser.request_id = fresh_browse_request_id();
        self.browser.request_id
    }

    /// True iff `id` is the most recently issued browse id.
    #[must_use]
    pub fn accept_response(&self, id: u64) -> bool {
        id == self.browser.request_id
    }

    /// True when the `Browse →` button should be enabled: the host/distro
    /// selection is complete enough to connect. WSL needs a distro; SSH from a
    /// config alias needs a selected alias; SSH manual needs a valid parsed
    /// destination. An omitted user deliberately falls back to SSH's default.
    #[must_use]
    pub fn can_browse(&self) -> bool {
        match self.kind {
            PickerKind::Local => true,
            PickerKind::Wsl => self.wsl.selected_idx.is_some(),
            PickerKind::Ssh => self.can_submit_ssh(),
        }
    }

    /// Install the asynchronously-loaded aliases and select the first row.
    pub fn set_ssh_aliases(&mut self, aliases: Vec<HostAlias>) {
        self.ssh.aliases = aliases;
        self.ssh.aliases_loaded = true;
        self.reset_ssh_alias_cursor();
        self.refresh_ssh_destination_error();
    }

    /// Install asynchronously discovered WSL distributions.
    pub fn set_wsl_distros(&mut self, distros: Vec<String>) {
        self.wsl.distros = distros;
        self.wsl.loaded = true;
        if self
            .wsl
            .selected_idx
            .is_some_and(|idx| idx >= self.wsl.distros.len())
        {
            self.wsl.selected_idx = None;
        }
    }

    /// Update the quick-pick input and move the keyboard cursor to the first
    /// matching SSH-config row. The same value can be submitted as a new
    /// destination when no alias matches it.
    pub fn set_ssh_destination(&mut self, value: String) {
        self.ssh.destination = value;
        self.ssh.mode = SshModeOpt(SshMode::Alias);
        self.reset_ssh_alias_cursor();
        self.refresh_ssh_destination_error();
    }

    /// Raw indices of aliases matching the quick-pick input. Matching covers
    /// alias, resolved hostname, and user so the list remains useful with large
    /// SSH configs.
    #[must_use]
    pub fn visible_ssh_alias_indices(&self) -> Vec<usize> {
        let query = self.ssh.destination.trim().to_lowercase();
        let mut matches: Vec<(u8, usize)> = self
            .ssh
            .aliases
            .iter()
            .enumerate()
            .filter_map(|(idx, alias)| {
                if query.is_empty() {
                    return Some((0, idx));
                }
                let alias_name = alias.alias.to_lowercase();
                let host = alias.host.as_deref().unwrap_or_default().to_lowercase();
                let user = alias.user.as_deref().unwrap_or_default().to_lowercase();
                let rank = if alias_name == query {
                    0
                } else if alias_name.starts_with(&query)
                    || host.starts_with(&query)
                    || user.starts_with(&query)
                {
                    1
                } else if alias_name.contains(&query)
                    || host.contains(&query)
                    || user.contains(&query)
                {
                    2
                } else {
                    return None;
                };
                Some((rank, idx))
            })
            .collect();
        matches.sort_by_key(|(rank, idx)| (*rank, *idx));
        matches.into_iter().map(|(_, idx)| idx).collect()
    }

    /// Move the highlighted SSH-config row. The cursor clamps at the ends,
    /// matching the command palette.
    pub fn move_ssh_alias_cursor(&mut self, forward: bool) {
        let visible = self.visible_ssh_alias_indices();
        if visible.is_empty() {
            self.ssh.alias_idx = None;
            return;
        }
        let current = self
            .ssh
            .alias_idx
            .and_then(|idx| visible.iter().position(|candidate| *candidate == idx));
        let pos = match (current, forward) {
            (Some(pos), true) => (pos + 1).min(visible.len() - 1),
            (Some(pos), false) => pos.saturating_sub(1),
            (None, true) => 0,
            (None, false) => visible.len() - 1,
        };
        self.ssh.alias_idx = Some(visible[pos]);
    }

    /// Select an alias clicked in the quick pick.
    pub fn select_ssh_alias(&mut self, name: &str) -> bool {
        let Some(idx) = self.ssh.aliases.iter().position(|a| a.alias == name) else {
            return false;
        };
        self.ssh.mode = SshModeOpt(SshMode::Alias);
        self.ssh.alias_idx = Some(idx);
        self.ssh.error = None;
        true
    }

    /// Resolve the quick-pick selection into the existing alias/manual state
    /// consumed by `to_target` and the SSH browse task.
    ///
    /// A highlighted SSH-config row wins. Otherwise the input accepts the
    /// common VS Code/Zed forms `user@host[:port]` and
    /// `ssh [user@]host [-p port]`. Advanced flags are rejected because the
    /// existing folder-browser transport cannot represent or honor them.
    ///
    /// # Errors
    /// Returns actionable validation text when the destination is empty,
    /// malformed, or contains SSH options that require a config alias.
    pub fn prepare_ssh_destination(&mut self) -> Result<(), String> {
        if !self.ssh.aliases_loaded {
            return Err("SSH hosts are still loading".into());
        }
        let visible = self.visible_ssh_alias_indices();
        if let Some(idx) = self.ssh.alias_idx
            && visible.contains(&idx)
        {
            self.ssh.mode = SshModeOpt(SshMode::Alias);
            self.ssh.error = None;
            return Ok(());
        }

        let parsed = match parse_ssh_destination(&self.ssh.destination) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.ssh.error = Some(error.clone());
                return Err(error);
            }
        };
        self.ssh.mode = SshModeOpt(SshMode::Manual);
        self.ssh.host = parsed.host;
        self.ssh.user = parsed.user;
        self.ssh.port = parsed.port.map_or_else(String::new, |p| p.to_string());
        self.ssh.error = None;
        Ok(())
    }

    /// Whether Enter/the primary button can submit the SSH quick pick.
    #[must_use]
    pub fn can_submit_ssh(&self) -> bool {
        if !self.ssh.aliases_loaded {
            return false;
        }
        let visible = self.visible_ssh_alias_indices();
        self.ssh.alias_idx.is_some_and(|idx| visible.contains(&idx))
            || parse_ssh_destination(&self.ssh.destination).is_ok()
    }

    fn reset_ssh_alias_cursor(&mut self) {
        self.ssh.alias_idx = self.visible_ssh_alias_indices().first().copied();
    }

    fn refresh_ssh_destination_error(&mut self) {
        self.ssh.error = if self.ssh.alias_idx.is_none() && !self.ssh.destination.trim().is_empty()
        {
            parse_ssh_destination(&self.ssh.destination).err()
        } else {
            None
        };
    }

    /// Move to the Browse step seeded at `~`. Caller then issues a browse Task
    /// for `browser.path`.
    pub fn begin_browse(&mut self) {
        self.launch_error = None;
        self.preserve_path_input = false;
        self.step = PickerStep::Browse;
        self.browser.path = "~".to_string();
        self.browser.status = BrowserStatus::Loading;
        self.validated_path = None;
        self.listed_path = None;
        self.entry_filter = None;
    }

    /// Start the one-step local picker at an absolute host path.
    pub fn begin_local_browse(&mut self, path: String) {
        self.launch_error = None;
        self.preserve_path_input = false;
        self.step = PickerStep::Browse;
        self.browser.path = path;
        self.browser.status = BrowserStatus::Loading;
        self.validated_path = None;
        self.listed_path = None;
        self.entry_filter = None;
    }

    /// Navigate: `..` pops one segment; any other name is appended. Returns the
    /// new path using the target's path syntax. Sets status to Loading.
    pub fn navigate(&mut self, name: &str) -> String {
        self.launch_error = None;
        self.preserve_path_input = false;
        let new_path = match self.kind {
            PickerKind::Local => join_local(
                self.listed_path
                    .as_deref()
                    .unwrap_or(self.browser.path.as_str()),
                name,
            ),
            PickerKind::Wsl | PickerKind::Ssh => join_unix(&self.browser.path, name),
        };
        self.browser.path.clone_from(&new_path);
        self.browser.status = BrowserStatus::Loading;
        self.validated_path = None;
        self.listed_path = None;
        self.entry_filter = None;
        new_path
    }

    /// Replace the path (user typed/submitted it). Sets status to Loading.
    pub fn set_path(&mut self, value: String) {
        self.launch_error = None;
        self.preserve_path_input = false;
        self.browser.path = value;
        self.browser.status = BrowserStatus::Loading;
        self.validated_path = None;
        self.listed_path = None;
        self.entry_filter = None;
    }

    /// Reflect an in-progress path-bar edit without treating it as a loaded
    /// directory. Any outstanding response is invalidated so it cannot replace
    /// text the user entered while the previous listing was in flight.
    pub fn edit_path(&mut self, value: String) {
        self.launch_error = None;
        self.browser.path = value;
        self.browser.status = BrowserStatus::Idle;
        self.validated_path = None;
        self.listed_path = None;
        self.entry_filter = None;
        self.next_request_id();
    }

    /// Update the path bar and prepare an immediate local validation request.
    ///
    /// Remote pickers intentionally retain submit-to-browse behavior so normal
    /// typing does not start a network request for every intermediate path.
    pub fn edit_path_for_live_local_browse(&mut self, value: String) -> Option<(String, u64)> {
        self.edit_path(value);
        if self.kind != PickerKind::Local || self.browser.path.trim().is_empty() {
            return None;
        }

        let path = self.browser.path.clone();
        self.set_path(path.clone());
        self.preserve_path_input = true;
        let request_id = self.next_request_id();
        Some((path, request_id))
    }

    /// Apply a successful directory listing (folders only; backends already
    /// filter to dirs). Hidden entries are filtered here unless `show_hidden`.
    pub fn set_entries(&mut self, entries: Vec<String>) {
        self.browser.entries = entries;
        self.browser.status = BrowserStatus::Idle;
        self.listed_path = Some(self.browser.path.clone());
        self.entry_filter = None;
        self.validated_path = Some(self.browser.path.clone());
    }

    /// Apply a successful listing AND reflect the backend-resolved path into
    /// the path bar. The remote backend expands a leading `~` to the absolute
    /// home (SFTP/`ls` don't tilde-expand), so a typed `~/install` becomes
    /// `/home/<user>/install` here — matching VS Code's remote file dialog and
    /// making the launched/stored project path absolute and unambiguous.
    pub fn apply_listing(
        &mut self,
        resolved_path: String,
        entry_filter: Option<String>,
        entries: Vec<String>,
    ) {
        if entry_filter.is_none() && !self.preserve_path_input {
            self.browser.path.clone_from(&resolved_path);
        }
        self.browser.entries = entries;
        self.browser.status = BrowserStatus::Idle;
        self.listed_path = Some(resolved_path);
        self.entry_filter = entry_filter;
        self.validated_path = self
            .entry_filter
            .is_none()
            .then(|| self.browser.path.clone());
    }

    /// Entries to display, applying the dotfile filter.
    #[must_use]
    pub fn visible_entries(&self) -> Vec<&String> {
        let query = self.entry_filter.as_deref().map(str::to_lowercase);
        self.browser
            .entries
            .iter()
            .filter(|entry| self.show_hidden || !entry.starts_with('.'))
            .filter(|entry| {
                query
                    .as_ref()
                    .is_none_or(|query| entry.to_lowercase().contains(query))
            })
            .collect()
    }

    /// Whether the local path input is currently filtering a parent listing.
    #[must_use]
    pub fn is_filtering_entries(&self) -> bool {
        self.entry_filter.is_some()
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
    }

    /// Return from folder browsing to target selection while invalidating any
    /// in-flight directory response. Host input/selection is intentionally
    /// preserved so Escape/Back never makes the user retype it.
    pub fn back_to_select(&mut self) {
        self.launch_error = None;
        self.preserve_path_input = false;
        let next_request_id = fresh_browse_request_id();
        self.step = PickerStep::Select;
        self.browser = BrowserState::default();
        self.browser.request_id = next_request_id;
        self.validated_path = None;
        self.listed_path = None;
        self.entry_filter = None;
    }

    /// True when `Open` should be enabled: on the Browse step, idle, non-empty path.
    #[must_use]
    pub fn can_accept(&self) -> bool {
        self.step == PickerStep::Browse
            && matches!(self.browser.status, BrowserStatus::Idle)
            && !self.browser.path.trim().is_empty()
            && self.validated_path.as_deref() == Some(self.browser.path.as_str())
    }

    /// True when SSH auth failed and the Browse step must show a password field
    /// so the user can retry. Set only after `begin_browse()` (the failing SSH
    /// listing always runs in the Browse step), so the field lives there, not in
    /// the Select step.
    #[must_use]
    pub fn needs_password(&self) -> bool {
        matches!(self.browser.status, BrowserStatus::NeedsPassword(_))
    }

    /// The `(target, path)` to launch. `Err` when required selection is missing.
    ///
    /// # Errors
    /// Returns a human-readable message when no distro/host is selected or an
    /// SSH port is invalid.
    pub fn to_target(&self) -> Result<(ProjectTarget, String), String> {
        let target = match self.kind {
            PickerKind::Local => ProjectTarget::Local,
            PickerKind::Wsl => {
                let idx = self.wsl.selected_idx.ok_or("No WSL distro selected")?;
                let distro = self
                    .wsl
                    .distros
                    .get(idx)
                    .cloned()
                    .ok_or("Selected WSL distro is out of range")?;
                ProjectTarget::Wsl { distro }
            }
            PickerKind::Ssh => {
                let (host, user, port) = match self.ssh.mode.0 {
                    SshMode::Alias => {
                        let idx = self.ssh.alias_idx.ok_or("No SSH host selected")?;
                        let a = self
                            .ssh
                            .aliases
                            .get(idx)
                            .ok_or("Selected host out of range")?;
                        (a.alias.clone(), a.user.clone().unwrap_or_default(), a.port)
                    }
                    SshMode::Manual => {
                        if self.ssh.host.trim().is_empty() {
                            return Err("Host is required".into());
                        }
                        let port = if self.ssh.port.trim().is_empty() {
                            None
                        } else {
                            Some(
                                self.ssh
                                    .port
                                    .trim()
                                    .parse::<u16>()
                                    .ok()
                                    .filter(|p| *p > 0)
                                    .ok_or("Port must be 1..=65535")?,
                            )
                        };
                        (
                            self.ssh.host.trim().to_string(),
                            self.ssh.user.trim().to_string(),
                            port,
                        )
                    }
                };
                ProjectTarget::Ssh { host, user, port }
            }
        };
        Ok((target, self.browser.path.clone()))
    }

    /// The target, folder, and explicitly selected agent for the transient
    /// session created when the user accepts the picker.
    ///
    /// # Errors
    /// Returns the same target-validation errors as [`Self::to_target`].
    pub fn to_launch(&self) -> Result<(ProjectTarget, String, AgentTool), String> {
        if !self.can_accept() {
            return Err("Choose an existing folder before starting.".into());
        }
        let (target, path) = self.to_target()?;
        // The editable spelling can be relative or use non-native separators;
        // launch the exact absolute directory returned by the validated listing.
        let path = self.listed_path.clone().unwrap_or(path);
        Ok((target, path, self.agent.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSshDestination {
    host: String,
    user: String,
    port: Option<u16>,
}

/// Parse the deliberately small SSH-command subset muxdock can represent in a
/// `ProjectTarget::Ssh`. More complex flags are rejected instead of being
/// silently discarded by the existing folder-browser transport.
fn parse_ssh_destination(input: &str) -> Result<ParsedSshDestination, String> {
    if input.contains("://") {
        return Err("Enter an SSH host, not a URL".into());
    }
    if input.chars().any(|ch| {
        matches!(
            ch,
            ';' | '|'
                | '&'
                | '>'
                | '<'
                | '`'
                | '\''
                | '"'
                | '$'
                | '('
                | ')'
                | '{'
                | '}'
                | '='
                | '\\'
                | '\n'
                | '\r'
        )
    }) {
        return Err("Shell syntax and quoting are not supported; use an SSH config alias".into());
    }
    let mut tokens = input.split_whitespace().peekable();
    if tokens.peek().is_some_and(|token| *token == "ssh") {
        tokens.next();
    }

    let mut destination: Option<&str> = None;
    let mut option_user: Option<String> = None;
    let mut option_port: Option<u16> = None;
    while let Some(token) = tokens.next() {
        match token {
            "-p" => {
                let value = tokens.next().ok_or("Port is required after -p")?;
                if option_port.is_some() {
                    return Err("Port was provided more than once".into());
                }
                option_port = Some(parse_port(value)?);
            }
            "-l" => {
                let value = tokens.next().ok_or("Username is required after -l")?;
                if option_user.is_some() {
                    return Err("Username was provided more than once".into());
                }
                validate_username(value)?;
                option_user = Some(value.to_string());
            }
            _ if token.starts_with("-p") && token.len() > 2 => {
                if option_port.is_some() {
                    return Err("Port was provided more than once".into());
                }
                option_port = Some(parse_port(&token[2..])?);
            }
            _ if token.starts_with("-l") && token.len() > 2 => {
                if option_user.is_some() {
                    return Err("Username was provided more than once".into());
                }
                let value = &token[2..];
                validate_username(value)?;
                option_user = Some(value.to_string());
            }
            _ if token.starts_with('-') => {
                return Err(format!(
                    "{token} is not supported by the folder browser; enter only a host, user, and port"
                ));
            }
            _ if destination.is_none() => destination = Some(token),
            _ => return Err("Enter one SSH destination".into()),
        }
    }

    let destination = destination.ok_or("Enter a hostname or SSH destination")?;
    let (inline_user, host_and_port) = destination
        .rsplit_once('@')
        .map_or(("", destination), |(user, host)| (user, host));
    if destination.contains('@') {
        validate_username(inline_user)?;
    }
    let (host, inline_port) = split_host_port(host_and_port)?;
    if host.starts_with('-') {
        return Err("Host cannot begin with '-'".into());
    }
    let user = option_user.unwrap_or_else(|| inline_user.to_string());
    let port = match (option_port, inline_port) {
        (Some(_), Some(_)) => return Err("Port was provided more than once".into()),
        (Some(port), None) | (None, Some(port)) => Some(port),
        (None, None) => None,
    };

    Ok(ParsedSshDestination {
        host: host.to_string(),
        user,
        port,
    })
}

fn split_host_port(value: &str) -> Result<(&str, Option<u16>), String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("Host is required".into());
    }
    if value.starts_with('[') {
        let end = value.find(']').ok_or("IPv6 addresses must end with ]")?;
        let host = &value[..=end];
        let suffix = &value[end + 1..];
        return if suffix.is_empty() {
            Ok((host, None))
        } else if let Some(port) = suffix.strip_prefix(':') {
            Ok((host, Some(parse_port(port)?)))
        } else {
            Err("Unexpected text after IPv6 address".into())
        };
    }
    if value.matches(':').count() == 1 {
        let Some((host, port)) = value.rsplit_once(':') else {
            return Err("Invalid SSH destination".into());
        };
        if host.is_empty() {
            return Err("Host is required".into());
        }
        return Ok((host, Some(parse_port(port)?)));
    }
    if value.contains(':') {
        return Err("IPv6 addresses must be enclosed in [brackets]".into());
    }
    Ok((value, None))
}

fn parse_port(value: &str) -> Result<u16, String> {
    value
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| "Port must be between 1 and 65535".to_string())
}

fn validate_username(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("Username cannot be empty".into());
    }
    if value.starts_with('-') {
        return Err("Username cannot begin with '-'".into());
    }
    if value.contains('@') {
        return Err("Username cannot contain '@'".into());
    }
    Ok(())
}

/// Join a Unix path with a child, handling `..` (pop) and absolute roots.
fn join_unix(base: &str, name: &str) -> String {
    if name == ".." {
        let trimmed = base.trim_end_matches('/');
        return match trimmed.rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(idx) => trimmed[..idx].to_string(),
        };
    }
    if base.is_empty() || base == "/" {
        format!("/{name}")
    } else {
        format!("{}/{name}", base.trim_end_matches('/'))
    }
}

/// Join a local path using `std::path` so Windows drive roots and either slash
/// spelling work without duplicating platform path rules in the UI.
fn join_local(base: &str, name: &str) -> String {
    let mut path = std::path::PathBuf::from(base);
    if name == ".." {
        path.pop();
    } else {
        path.push(name);
    }
    if path.as_os_str().is_empty() {
        base.to_string()
    } else {
        path.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn wsl_discovery_distinguishes_loading_from_an_empty_result() {
        let mut state = LocationPickerState::new(PickerKind::Wsl);
        assert!(!state.wsl.loaded);
        state.set_wsl_distros(Vec::new());
        assert!(state.wsl.loaded);
        assert!(state.wsl.distros.is_empty());
    }

    #[test]
    fn begin_browse_seeds_tilde_and_browse_step() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.begin_browse();
        assert_eq!(s.step, PickerStep::Browse);
        assert_eq!(s.browser.path, "~");
    }

    #[test]
    fn local_picker_starts_in_browse_and_returns_local_target() {
        let mut s = LocationPickerState::new(PickerKind::Local);
        assert_eq!(s.step, PickerStep::Browse);
        s.begin_local_browse(std::env::temp_dir().to_string_lossy().into_owned());
        s.set_entries(Vec::new());
        let (target, path) = s.to_target().unwrap();
        assert_eq!(target, ProjectTarget::Local);
        assert!(!path.is_empty());
        assert!(s.can_accept());
    }

    #[test]
    fn local_navigation_uses_host_path_semantics() {
        let base = std::env::temp_dir().join("muxdock-local-picker");
        let mut s = LocationPickerState::new(PickerKind::Local);
        s.begin_local_browse(base.to_string_lossy().into_owned());
        assert_eq!(s.navigate("child"), base.join("child").to_string_lossy());
        assert_eq!(s.navigate(".."), base.to_string_lossy());
    }

    #[test]
    fn can_browse_requires_complete_selection() {
        // WSL: needs a distro.
        let mut w = LocationPickerState::new(PickerKind::Wsl);
        w.wsl.distros = vec!["Ubuntu".into()];
        assert!(!w.can_browse());
        w.wsl.selected_idx = Some(0);
        assert!(w.can_browse());

        // SSH alias: needs a selected alias.
        let mut a = LocationPickerState::new(PickerKind::Ssh); // defaults to Alias mode
        assert!(!a.can_browse());
        a.set_ssh_aliases(vec![HostAlias {
            alias: "prod".into(),
            host: Some("prod.example.com".into()),
            user: Some("deploy".into()),
            port: None,
        }]);
        assert!(a.can_browse());

        // A new destination follows VS Code/Zed and may use the local username.
        let mut m = LocationPickerState::new(PickerKind::Ssh);
        m.set_ssh_aliases(Vec::new());
        m.set_ssh_destination("server.example.com".into());
        assert!(m.can_browse());
        m.set_ssh_destination("ssh deploy@server.example.com -p 2222".into());
        assert!(m.can_browse());
        m.set_ssh_destination("ssh deploy@server.example.com -i key".into());
        assert!(!m.can_browse());
    }

    #[test]
    fn ssh_alias_filter_matches_alias_host_and_user() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(vec![
            HostAlias {
                alias: "prod".into(),
                host: Some("api.example.com".into()),
                user: Some("deploy".into()),
                port: Some(2222),
            },
            HostAlias {
                alias: "dev".into(),
                host: Some("devbox.lan".into()),
                user: Some("me".into()),
                port: None,
            },
        ]);
        assert_eq!(s.visible_ssh_alias_indices(), vec![0, 1]);
        s.set_ssh_destination("API".into());
        assert_eq!(s.visible_ssh_alias_indices(), vec![0]);
        s.set_ssh_destination("me".into());
        assert_eq!(s.visible_ssh_alias_indices(), vec![1]);
    }

    #[test]
    fn ssh_alias_filter_ranks_exact_then_prefix_then_substring() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(vec![
            HostAlias {
                alias: "my-prod-copy".into(),
                host: None,
                user: None,
                port: None,
            },
            HostAlias {
                alias: "prod-east".into(),
                host: None,
                user: None,
                port: None,
            },
            HostAlias {
                alias: "prod".into(),
                host: None,
                user: None,
                port: None,
            },
        ]);
        s.set_ssh_destination("prod".into());
        assert_eq!(s.visible_ssh_alias_indices(), vec![2, 1, 0]);
        assert_eq!(s.ssh.alias_idx, Some(2));
    }

    #[test]
    fn ssh_alias_cursor_clamps_and_resets_with_filter() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(vec![
            HostAlias {
                alias: "alpha".into(),
                host: None,
                user: None,
                port: None,
            },
            HostAlias {
                alias: "beta".into(),
                host: None,
                user: None,
                port: None,
            },
        ]);
        assert_eq!(s.ssh.alias_idx, Some(0));
        s.move_ssh_alias_cursor(true);
        assert_eq!(s.ssh.alias_idx, Some(1));
        s.move_ssh_alias_cursor(true);
        assert_eq!(s.ssh.alias_idx, Some(1));
        s.set_ssh_destination("alp".into());
        assert_eq!(s.ssh.alias_idx, Some(0));
    }

    #[test]
    fn prepare_ssh_destination_prefers_visible_alias() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(vec![HostAlias {
            alias: "prod".into(),
            host: Some("prod.example.com".into()),
            user: Some("deploy".into()),
            port: Some(2222),
        }]);
        s.set_ssh_destination("pro".into());
        s.prepare_ssh_destination().unwrap();
        assert_eq!(s.ssh.mode.0, SshMode::Alias);
        assert_eq!(s.ssh.alias_idx, Some(0));
    }

    #[test]
    fn ssh_submit_waits_for_aliases_to_avoid_treating_an_alias_as_a_bare_host() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_destination("prod".into());
        assert!(!s.can_submit_ssh());
        assert!(s.prepare_ssh_destination().is_err());

        s.set_ssh_aliases(vec![HostAlias {
            alias: "prod".into(),
            host: Some("prod.example.com".into()),
            user: Some("deploy".into()),
            port: Some(2222),
        }]);
        assert!(s.can_submit_ssh());
        s.prepare_ssh_destination().unwrap();
        assert_eq!(s.ssh.mode.0, SshMode::Alias);
        assert_eq!(s.ssh.alias_idx, Some(0));
    }

    #[test]
    fn alias_load_clears_a_stale_manual_parse_error_when_the_input_matches() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_destination("-prod".into());
        assert!(s.ssh.error.is_some());

        s.set_ssh_aliases(vec![HostAlias {
            alias: "-prod".into(),
            host: Some("prod.example.com".into()),
            user: None,
            port: None,
        }]);
        assert_eq!(s.ssh.alias_idx, Some(0));
        assert!(s.ssh.error.is_none());
        assert!(s.can_submit_ssh());
    }

    #[test]
    fn prepare_ssh_destination_parses_manual_command() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(Vec::new());
        s.set_ssh_destination("ssh -p 2222 deploy@example.com".into());
        s.prepare_ssh_destination().unwrap();
        assert_eq!(s.ssh.mode.0, SshMode::Manual);
        assert_eq!(s.ssh.host, "example.com");
        assert_eq!(s.ssh.user, "deploy");
        assert_eq!(s.ssh.port, "2222");
    }

    #[test]
    fn ssh_destination_parser_accepts_common_forms() {
        assert_eq!(
            parse_ssh_destination("deploy@example.com:2200").unwrap(),
            ParsedSshDestination {
                host: "example.com".into(),
                user: "deploy".into(),
                port: Some(2200),
            }
        );
        assert_eq!(
            parse_ssh_destination("ssh example.com -l deploy -p 2200").unwrap(),
            ParsedSshDestination {
                host: "example.com".into(),
                user: "deploy".into(),
                port: Some(2200),
            }
        );
        assert_eq!(
            parse_ssh_destination("example.com").unwrap(),
            ParsedSshDestination {
                host: "example.com".into(),
                user: String::new(),
                port: None,
            }
        );
        assert_eq!(
            parse_ssh_destination("deploy@[2001:db8::19]:2222").unwrap(),
            ParsedSshDestination {
                host: "[2001:db8::19]".into(),
                user: "deploy".into(),
                port: Some(2222),
            }
        );
        assert_eq!(
            parse_ssh_destination("ssh -luser [2001:db8::19] -p2222").unwrap(),
            ParsedSshDestination {
                host: "[2001:db8::19]".into(),
                user: "user".into(),
                port: Some(2222),
            }
        );
    }

    #[test]
    fn ssh_destination_parser_rejects_unsupported_or_invalid_options() {
        assert!(parse_ssh_destination("").is_err());
        assert!(parse_ssh_destination("ssh me@box -p 0").is_err());
        assert!(parse_ssh_destination("ssh me@box -p 65536").is_err());
        assert!(parse_ssh_destination("ssh me@box -p nope").is_err());
        assert!(parse_ssh_destination("ssh me@box -i ~/.ssh/key").is_err());
        assert!(parse_ssh_destination("ssh me@box -p 22 -p 23").is_err());
        assert!(parse_ssh_destination("ssh me@box -l one -l two").is_err());
        assert!(parse_ssh_destination("ssh -l-oProxyCommand=x box").is_err());
        assert!(parse_ssh_destination("ssh -l -oProxyCommand=x box").is_err());
        assert!(parse_ssh_destination("user@-box").is_err());
        assert!(parse_ssh_destination("@box").is_err());
        assert!(parse_ssh_destination("one@two@box").is_err());
        assert!(parse_ssh_destination("ssh://me@box").is_err());
        assert!(parse_ssh_destination("ssh $(whoami)").is_err());
        assert!(parse_ssh_destination("FOO=bar").is_err());
        assert!(parse_ssh_destination("me@box; rm -rf /tmp/nope").is_err());
        assert!(parse_ssh_destination("'me@box'").is_err());
    }

    #[test]
    fn invalid_manual_destination_is_explained_live_and_cannot_submit() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(Vec::new());
        s.set_ssh_destination("ssh me@box -i ~/.ssh/key".into());
        assert!(s.ssh.error.as_deref().is_some_and(|e| e.contains("-i")));
        assert!(!s.can_submit_ssh());
        s.set_ssh_destination("ssh me@box -p 2222".into());
        assert!(s.ssh.error.is_none());
        assert!(s.can_submit_ssh());
    }

    #[test]
    fn navigate_pushes_and_pops() {
        let mut s = LocationPickerState::new(PickerKind::Wsl);
        s.browser.path = "/home/me".to_string();
        assert_eq!(s.navigate("code"), "/home/me/code");
        assert_eq!(s.navigate(".."), "/home/me");
        assert_eq!(s.navigate(".."), "/home");
        assert_eq!(s.navigate(".."), "/");
        assert_eq!(s.navigate(".."), "/"); // root stays root
    }

    #[test]
    fn apply_listing_reflects_resolved_path_and_entries() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.begin_browse();
        assert_eq!(s.browser.path, "~");
        // Backend resolved `~` to the absolute remote home.
        s.apply_listing(
            "/home/carol".into(),
            None,
            vec!["install".into(), ".cfg".into()],
        );
        assert_eq!(s.browser.path, "/home/carol");
        assert!(matches!(s.browser.status, BrowserStatus::Idle));
        assert!(s.can_accept());
        // Dotfile filter still applies to the reflected entries.
        assert_eq!(s.visible_entries(), vec![&"install".to_string()]);
    }

    #[test]
    fn visible_entries_filter_dotfiles() {
        let mut s = LocationPickerState::new(PickerKind::Wsl);
        s.set_entries(vec![".git".into(), "src".into(), ".cache".into()]);
        assert_eq!(s.visible_entries(), vec![&"src".to_string()]);
        s.toggle_hidden();
        assert_eq!(s.visible_entries().len(), 3);
    }

    #[test]
    fn can_accept_requires_browse_idle_nonempty() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        assert!(!s.can_accept()); // Select step
        s.begin_browse(); // Loading
        assert!(!s.can_accept());
        s.set_entries(vec![]); // Idle, path "~"
        assert!(s.can_accept());
        s.browser.path.clear();
        assert!(!s.can_accept());
    }

    #[test]
    fn editing_path_invalidates_old_response_and_requires_a_new_listing() {
        let mut s = LocationPickerState::new(PickerKind::Local);
        s.begin_local_browse("C:\\old".into());
        let stale = s.next_request_id();

        s.edit_path("D:/new".into());
        assert!(!s.accept_response(stale));
        assert!(!s.can_accept());
        assert_eq!(s.browser.path, "D:/new");

        s.set_path(s.browser.path.clone());
        s.apply_listing("D:\\new".into(), None, vec!["child".into()]);
        assert!(s.can_accept());
        assert_eq!(s.browser.path, "D:\\new");
    }

    #[test]
    fn local_path_edit_prepares_live_validation_but_remote_edit_does_not() {
        let mut local = LocationPickerState::new(PickerKind::Local);
        local.begin_local_browse("C:\\old".into());
        let stale = local.next_request_id();

        let prepared = local.edit_path_for_live_local_browse("D:/pasted".into());
        assert!(prepared.is_some());
        let (path, request_id) = prepared.unwrap_or_default();
        assert_eq!(path, "D:/pasted");
        assert!(matches!(local.browser.status, BrowserStatus::Loading));
        assert!(!local.accept_response(stale));
        assert!(local.accept_response(request_id));
        assert!(!local.can_accept());
        local.apply_listing("D:\\pasted".into(), None, vec![]);
        assert!(local.can_accept());
        assert_eq!(local.browser.path, "D:/pasted");
        assert_eq!(local.to_launch().unwrap().1, "D:\\pasted");

        let mut ssh = LocationPickerState::new(PickerKind::Ssh);
        ssh.begin_browse();
        ssh.set_entries(vec![]);
        assert!(
            ssh.edit_path_for_live_local_browse("/remote/path".into())
                .is_none()
        );
        assert!(matches!(ssh.browser.status, BrowserStatus::Idle));
        assert!(!ssh.can_accept());
    }

    #[test]
    fn typing_a_drive_prefix_keeps_the_input_and_discards_stale_listings() {
        let mut picker = LocationPickerState::new(PickerKind::Local);
        picker.begin_local_browse("D:\\MuxDock".into());
        let (_, drive_request) = picker.edit_path_for_live_local_browse("d:".into()).unwrap();
        picker.apply_listing("D:\\".into(), None, vec!["Download".into()]);
        assert_eq!(picker.browser.path, "d:");
        assert_eq!(picker.to_launch().unwrap().1, "D:\\");

        picker.edit_path_for_live_local_browse("d:\\".into());
        assert!(!picker.accept_response(drive_request));
        assert!(picker.to_launch().is_err());
        picker.apply_listing("D:\\".into(), None, vec!["Download".into()]);
        assert_eq!(picker.browser.path, "d:\\");
        assert!(picker.can_accept());
        picker.edit_path_for_live_local_browse("d:\\Down".into());
        picker.apply_listing("D:\\".into(), Some("Down".into()), vec!["Download".into()]);
        assert_eq!(picker.browser.path, "d:\\Down");
        assert!(picker.to_launch().is_err());
    }

    #[test]
    fn launch_error_preserves_the_validated_folder_for_retry() {
        let mut picker = LocationPickerState::new(PickerKind::Local);
        picker.begin_local_browse("D:\\Download".into());
        picker.set_entries(vec![]);
        picker.launch_error = Some("agent executable missing".into());
        assert!(picker.can_accept());
        assert_eq!(picker.to_launch().unwrap().1, "D:\\Download");
        picker.edit_path_for_live_local_browse("D:\\work".into());
        assert!(picker.launch_error.is_none());
    }

    #[test]
    fn local_missing_basename_filters_parent_and_navigation_uses_that_parent() {
        let listed = std::env::temp_dir().join("muxdock-local-filter");
        let typed = listed.join("XTOP").to_string_lossy().into_owned();
        let mut local = LocationPickerState::new(PickerKind::Local);
        local.begin_local_browse(typed.clone());

        local.apply_listing(
            listed.to_string_lossy().into_owned(),
            Some("XTOP".into()),
            vec![
                "ixtop等11个文件".into(),
                "misc_scripts".into(),
                ".ixtop-hidden".into(),
            ],
        );

        assert_eq!(local.browser.path, typed);
        assert!(local.is_filtering_entries());
        assert_eq!(
            local.visible_entries(),
            vec![&"ixtop等11个文件".to_string()]
        );
        assert!(!local.can_accept());
        assert_eq!(
            local.navigate("ixtop等11个文件"),
            listed.join("ixtop等11个文件").to_string_lossy()
        );
    }

    #[test]
    fn back_to_select_preserves_host_and_invalidates_browse_response() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.set_ssh_aliases(Vec::new());
        s.set_ssh_destination("deploy@example.com".into());
        s.prepare_ssh_destination().unwrap();
        s.begin_browse();
        let old = s.next_request_id();
        s.back_to_select();
        assert_eq!(s.step, PickerStep::Select);
        assert_eq!(s.ssh.destination, "deploy@example.com");
        assert!(!s.accept_response(old));
        assert!(s.browser.path.is_empty());
    }

    #[test]
    fn request_ids_do_not_collide_across_picker_instances() {
        let mut first = LocationPickerState::new(PickerKind::Ssh);
        let stale = first.next_request_id();
        let mut reopened = LocationPickerState::new(PickerKind::Ssh);
        let current = reopened.next_request_id();

        assert_ne!(stale, current);
        assert!(!reopened.accept_response(stale));
        assert!(reopened.accept_response(current));
    }

    #[test]
    fn new_picker_defaults_to_claude_but_agent_can_be_changed() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        assert_eq!(s.agent, AgentTool::ClaudeCode);
        s.agent = AgentTool::Codex;
        assert_eq!(s.agent, AgentTool::Codex);
        s.agent = AgentTool::OpenCode;
        assert_eq!(s.agent, AgentTool::OpenCode);
    }

    #[test]
    fn launch_result_carries_each_selected_agent() {
        let mut s = LocationPickerState::new(PickerKind::Wsl);
        s.wsl.distros = vec!["Ubuntu".into()];
        s.wsl.selected_idx = Some(0);
        s.begin_browse();
        s.set_path("/home/me/project".into());
        s.set_entries(vec![]);

        for agent in [AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode] {
            s.agent = agent.clone();
            let (_, path, launch_agent) = s.to_launch().unwrap();
            assert_eq!(path, "/home/me/project");
            assert_eq!(launch_agent, agent);
        }
    }

    #[test]
    fn needs_password_tracks_auth_failure_status() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.begin_browse(); // Loading
        assert!(!s.needs_password());
        s.browser.status =
            BrowserStatus::NeedsPassword("Authentication failed — enter password to retry".into());
        assert!(s.needs_password());
        s.set_entries(vec![]); // Idle clears it
        assert!(!s.needs_password());
    }

    #[test]
    fn to_target_wsl_uses_selected_distro() {
        let mut s = LocationPickerState::new(PickerKind::Wsl);
        s.wsl.distros = vec!["Ubuntu".into(), "Debian".into()];
        s.wsl.selected_idx = Some(1);
        s.browser.path = "/home/me/code".into();
        let (t, p) = s.to_target().unwrap();
        assert_eq!(
            t,
            ProjectTarget::Wsl {
                distro: "Debian".into()
            }
        );
        assert_eq!(p, "/home/me/code");
    }

    #[test]
    fn to_target_manual_ssh_parses_port() {
        let mut s = LocationPickerState::new(PickerKind::Ssh);
        s.ssh.mode = SshModeOpt(SshMode::Manual);
        s.ssh.host = "box".into();
        s.ssh.user = "me".into();
        s.ssh.port = "2222".into();
        s.browser.path = "/srv".into();
        let (t, _p) = s.to_target().unwrap();
        assert_eq!(
            t,
            ProjectTarget::Ssh {
                host: "box".into(),
                user: "me".into(),
                port: Some(2222)
            }
        );
    }

    #[test]
    fn to_target_ssh_requires_selection() {
        let s = LocationPickerState::new(PickerKind::Ssh); // alias mode, no alias
        assert!(s.to_target().is_err());
    }
}

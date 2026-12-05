//! Session Connect: pure logic for connecting running Agent sessions
//! (ADR-0267, `docs/superpowers/specs/2026-12-03-session-connect-design.md`).
//!
//! Everything here is pure except [`read_local_delta`]: the send-block parser
//! (spec section 4), assistant-text extraction from Claude Code transcript
//! lines and Codex rollout lines (5.2), the texts `MuxDock` types into
//! sessions (2.3–2.5), the connection graph with its fixed names (3.1, 3.4),
//! the per-session queues (6.2), the loop guard (6.6) and the readiness rule
//! (6.1, 6.4). The desktop binary owns the state and does the typing.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use crate::agent_dock::StatusHint;
use crate::tool::ToolKind;

// ---------------------------------------------------------------------------
// Send blocks (spec section 4)
// ---------------------------------------------------------------------------

/// Largest body a send block may carry, in bytes (spec 2.5, 4).
pub const MAX_BODY_BYTES: usize = 16 * 1024;

/// The info-string keyword that marks a fenced block as a send block.
const SEND_KEYWORD: &str = "muxdock-send";

/// One ```` ```muxdock-send to=<name> ```` block found in an Agent's reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendBlock {
    /// The peer name after `to=`, without quotes and trimmed.
    pub to: String,
    /// The lines between the fences joined with `\n`, unchanged. Empty when
    /// [`problem`](Self::problem) is [`BlockProblem::TooLong`]: an oversized
    /// body is never sent, so it is not carried around either.
    pub body: String,
    /// Why the block must not be sent, if it must not.
    pub problem: Option<BlockProblem>,
}

/// Why a well-formed send block is not sent (the sender gets a note).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockProblem {
    /// The body is empty or only whitespace.
    Empty,
    /// The body is over [`MAX_BODY_BYTES`].
    TooLong,
}

/// Find the send blocks in one assistant reply text, in order.
///
/// Grammar (spec section 4):
/// - The opening line starts at column 0 with three or more backticks,
///   immediately followed by `muxdock-send`, at least one space or tab, and
///   `to=<name>`. The name is either `"..."` (no inner quotes) or a run of
///   non-whitespace characters. Only spaces and tabs may follow.
/// - The closing line is exactly as many backticks as the opening one, at
///   column 0, followed only by spaces and tabs. A fence of another length
///   inside the body is body text, so a four-backtick block may carry a
///   three-backtick code block.
/// - The body is every line in between, joined with `\n`, unchanged. A `\r`
///   ending a line (CRLF input) is dropped.
/// - An opening line without a closing line is ignored. Indented fences,
///   fences after a list marker and inline mentions are not blocks.
///
/// One rule beyond the spec's list: a send fence inside another closed
/// fenced code block (for example an example inside a four-backtick
/// `markdown` fence) is code, not a block, as Markdown renders it. An unclosed ordinary
/// fence hides nothing, so a stray fence line cannot swallow later blocks.
#[must_use]
pub fn parse_send_blocks(text: &str) -> Vec<SendBlock> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    // Remembers, per closing-fence shape, a line after which no closing fence
    // exists, so many unclosed openers cannot make the scan quadratic.
    let mut no_closer_after: BTreeMap<Closer, usize> = BTreeMap::new();
    let mut closing_line = |start: usize, closer: Closer| -> Option<usize> {
        if no_closer_after
            .get(&closer)
            .is_some_and(|&from| from <= start)
        {
            return None;
        }
        let found = lines[start + 1..]
            .iter()
            .position(|line| closer.closes(line))
            .map(|offset| start + 1 + offset);
        if found.is_none() {
            no_closer_after.insert(closer, start);
        }
        found
    };

    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some((fence, to)) = send_opener(lines[i]) {
            if let Some(close) = closing_line(i, Closer::Exact(fence)) {
                blocks.push(SendBlock::new(to, &lines[i + 1..close]));
                i = close + 1;
                continue;
            }
        } else if let Some(closer) = ordinary_opener(lines[i])
            && let Some(close) = closing_line(i, closer)
        {
            i = close + 1;
            continue;
        }
        i += 1;
    }
    blocks
}

impl SendBlock {
    fn new(to: String, body_lines: &[&str]) -> Self {
        let body = body_lines.join("\n");
        if body.trim().is_empty() {
            Self {
                to,
                body,
                problem: Some(BlockProblem::Empty),
            }
        } else if body.len() > MAX_BODY_BYTES {
            Self {
                to,
                body: String::new(),
                problem: Some(BlockProblem::TooLong),
            }
        } else {
            Self {
                to,
                body,
                problem: None,
            }
        }
    }
}

/// The shape of a closing fence line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Closer {
    /// A send block: exactly this many backticks at column 0.
    Exact(usize),
    /// An ordinary fenced code block (Markdown rules): up to three spaces,
    /// then at least `len` of `ch`.
    AtLeast { ch: char, len: usize },
}

impl Closer {
    fn closes(self, line: &str) -> bool {
        match self {
            Self::Exact(fence) => {
                let run = run_len(line, '`');
                run == fence && is_blank(&line[run..])
            }
            Self::AtLeast { ch, len } => {
                let Some(rest) = strip_fence_indent(line) else {
                    return false;
                };
                let run = run_len(rest, ch);
                run >= len && is_blank(&rest[run * ch.len_utf8()..])
            }
        }
    }
}

/// `(fence length, peer name)` when `line` opens a send block.
fn send_opener(line: &str) -> Option<(usize, String)> {
    let fence = run_len(line, '`');
    if fence < 3 {
        return None;
    }
    let rest = line[fence..].strip_prefix(SEND_KEYWORD)?;
    let arg = rest.trim_start_matches([' ', '\t']);
    if arg.len() == rest.len() {
        return None;
    }
    let arg = arg.strip_prefix("to=")?;
    let (name, tail) = if let Some(quoted) = arg.strip_prefix('"') {
        let end = quoted.find('"')?;
        (&quoted[..end], &quoted[end + 1..])
    } else {
        let end = arg.find(char::is_whitespace).unwrap_or(arg.len());
        arg.split_at(end)
    };
    let name = name.trim();
    (!name.is_empty() && is_blank(tail)).then(|| (fence, name.to_owned()))
}

/// The closing shape when `line` opens an ordinary fenced code block.
fn ordinary_opener(line: &str) -> Option<Closer> {
    let rest = strip_fence_indent(line)?;
    let ch = rest.chars().next().filter(|&c| c == '`' || c == '~')?;
    let len = run_len(rest, ch);
    if len < 3 {
        return None;
    }
    // Markdown: a backtick fence's info string cannot contain a backtick
    // (that line is inline code, not a fence).
    if ch == '`' && rest[len..].contains('`') {
        return None;
    }
    Some(Closer::AtLeast { ch, len })
}

/// `line` without up to three leading spaces, or `None` when it is indented
/// further (an indented code line, not a fence).
fn strip_fence_indent(line: &str) -> Option<&str> {
    let spaces = run_len(line, ' ');
    (spaces <= 3).then(|| &line[spaces..])
}

/// How many times `ch` repeats at the start of `s`.
fn run_len(s: &str, ch: char) -> usize {
    s.chars().take_while(|&c| c == ch).count()
}

fn is_blank(s: &str) -> bool {
    s.chars().all(|c| c == ' ' || c == '\t')
}

// ---------------------------------------------------------------------------
// Transcript reading (spec 4, 5.2)
// ---------------------------------------------------------------------------

/// The assistant reply texts in a chunk of transcript, one per entry, in order.
///
/// Only complete lines are read (up to [`complete_prefix`]): a last line
/// without `\n` may still be being written. Each line is parsed as JSON on its
/// own; malformed lines are skipped.
///
/// - Claude Code: `{"type":"assistant","message":{"content":...}}` entries.
///   `content` is a string, or an array whose `"type":"text"` parts are joined
///   with `\n` (so a fence opening a later part stays at column 0). Tool
///   calls, thinking, user entries (including tool results and everything
///   `MuxDock` typed) and sidechain (`"isSidechain":true`) entries are skipped.
/// - Codex: `response_item` lines whose payload is a `message` with role
///   `assistant`; the `text` of its `output_text` (or `text`) parts, joined
///   with `\n`. `event_msg` copies, user messages, reasoning and tool calls are
///   skipped.
/// - Other tools have no supported transcript: always empty.
///
/// Entries with no text are left out.
#[must_use]
pub fn assistant_texts(tool: ToolKind, bytes: &[u8]) -> Vec<String> {
    let reply_text: fn(&Value) -> Option<String> = match tool {
        ToolKind::ClaudeCode => claude_reply_text,
        ToolKind::Codex => codex_reply_text,
        ToolKind::OpenCode | ToolKind::Shell => return Vec::new(),
    };
    bytes[..complete_prefix(bytes)]
        .split(|&b| b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|record| reply_text(&record))
        .collect()
}

fn claude_reply_text(record: &Value) -> Option<String> {
    if record.get("type")?.as_str()? != "assistant"
        || record.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let text = match record.get("message")?.get("content")? {
        Value::String(text) => text.clone(),
        Value::Array(parts) => join_text_parts(parts, &["text"]),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn codex_reply_text(record: &Value) -> Option<String> {
    if record.get("type")?.as_str()? != "response_item" {
        return None;
    }
    let payload = record.get("payload")?;
    if payload.get("type")?.as_str()? != "message" || payload.get("role")?.as_str()? != "assistant"
    {
        return None;
    }
    let parts = payload.get("content")?.as_array()?;
    let text = join_text_parts(parts, &["output_text", "text"]);
    (!text.is_empty()).then_some(text)
}

/// The `text` of every part whose `type` is one of `kinds`, joined with `\n`.
fn join_text_parts(parts: &[Value], kinds: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| {
            part.get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kinds.contains(&kind))
        })
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Length of `bytes` up to and including the last `\n`; 0 when there is none.
///
/// A reader advances its offset by this much, leaving a partial last line for
/// the next read.
#[must_use]
pub fn complete_prefix(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |last| last + 1)
}

/// Bytes read from a local transcript by [`read_local_delta`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delta {
    /// The bytes from the requested offset, at most `cap` of them.
    pub bytes: Vec<u8>,
    /// The file's length when it was read.
    pub file_len: u64,
}

/// Read at most `cap` bytes of `path` from `offset` (spec 5.2, local).
///
/// An offset at or beyond the end gives no bytes and the real `file_len`, so
/// the caller can tell a truncated or replaced file (`file_len < offset`) from
/// one with nothing new. The bytes may end mid-line; advance by
/// [`complete_prefix`].
///
/// # Errors
///
/// Opening, measuring, seeking or reading the file failed.
pub fn read_local_delta(path: &Path, offset: u64, cap: usize) -> io::Result<Delta> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if offset >= file_len {
        return Ok(Delta {
            bytes: Vec::new(),
            file_len,
        });
    }
    let want = u64::try_from(cap)
        .unwrap_or(u64::MAX)
        .min(file_len - offset);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(usize::try_from(want).unwrap_or(cap));
    file.take(want).read_to_end(&mut bytes)?;
    Ok(Delta { bytes, file_len })
}

// ---------------------------------------------------------------------------
// Texts typed into sessions (spec 2.3–2.5)
// ---------------------------------------------------------------------------

/// Language of the texts `MuxDock` types (the app's UI language).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    ZhHans,
}

/// How an introduction describes the peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerLabel {
    /// The peer's name inside this connection (what goes after `to=`).
    pub name: String,
    /// The Agent's display name, for example "Codex".
    pub agent: String,
    /// Where it runs, for example "project orchard on vega" or
    /// "orchard (local)". May be empty.
    pub location: String,
}

/// The introduction typed into a session when it is connected to `peer`
/// (spec 2.3). The example block is on its own lines at column 0 and parses
/// as a send block to the peer.
#[must_use]
pub fn intro_text(lang: Lang, peer: &PeerLabel) -> String {
    let name = one_line(&peer.name);
    let to = to_arg(&name);
    let agent = one_line(&peer.agent);
    let location = one_line(&peer.location);
    match lang {
        Lang::En => {
            let about = if location.is_empty() {
                agent
            } else {
                format!("{agent}, {location}")
            };
            format!(
                "[MuxDock] You are connected to session \"{name}\" ({about}).\n\
                 To send {to} a message, write a fenced block on its own lines:\n\
                 ```{SEND_KEYWORD} to={to}\n\
                 your message\n\
                 ```\n\
                 MuxDock types the block's content into {to}'s input after your turn ends.\n\
                 If the message itself contains three backticks, open and close the block \
                 with four.\n\
                 Replies from {to} arrive here starting with [MuxDock].\n\
                 Write such a block only when you mean to send it. \
                 Reply \"OK\" and nothing else."
            )
        }
        Lang::ZhHans => {
            let about = if location.is_empty() {
                agent
            } else {
                format!("{agent}，{location}")
            };
            format!(
                "[MuxDock] 你已连接到会话 \"{name}\"（{about}）。\n\
                 要给 {to} 发消息，请写一个单独成行的代码块：\n\
                 ```{SEND_KEYWORD} to={to}\n\
                 你的消息\n\
                 ```\n\
                 你这一轮结束后，MuxDock 会把代码块里的内容输入到 {to} 的输入框。\n\
                 如果消息本身包含三个反引号，请改用四个反引号开始和结束这个代码块。\n\
                 {to} 的回复会以 [MuxDock] 开头出现在这里。\n\
                 只有确实要发送时才写这种代码块。请只回复 \"OK\"，不要回复其他内容。"
            )
        }
    }
}

/// A message typed into a peer (spec 2.4): a header naming the sender, the
/// body unchanged, and a footer repeating the reply format.
#[must_use]
pub fn message_text(lang: Lang, from_name: &str, body: &str) -> String {
    let name = one_line(from_name);
    let to = to_arg(&name);
    match lang {
        Lang::En => format!(
            "[MuxDock] Message from session \"{name}\":\n{body}\n\
             [MuxDock] To reply, write a ```{SEND_KEYWORD} to={to} block."
        ),
        Lang::ZhHans => format!(
            "[MuxDock] 来自会话 \"{name}\" 的消息：\n{body}\n\
             [MuxDock] 如需回复，请写一个 ```{SEND_KEYWORD} to={to} 代码块。"
        ),
    }
}

/// Why `MuxDock` did not send a block (or dropped a queued message).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteKind {
    /// No connected session has this name; `connected` lists the names that
    /// would work.
    UnknownName {
        name: String,
        connected: Vec<String>,
    },
    /// The block's body was empty.
    Empty,
    /// The block's body was over [`MAX_BODY_BYTES`].
    TooLong,
    /// The peer was disconnected or closed before the message was typed.
    Disconnected { name: String },
    /// The peer already has [`MAX_QUEUED`] items waiting.
    QueueFull { name: String },
    /// The connection is paused by the loop guard.
    Paused { name: String },
}

/// The one-line note typed back into a sender (spec 2.5). It starts with
/// `[MuxDock]` and contains no line break.
#[must_use]
pub fn note_text(lang: Lang, note: &NoteKind) -> String {
    let kib = MAX_BODY_BYTES / 1024;
    match (lang, note) {
        (Lang::En, NoteKind::UnknownName { name, connected }) => {
            let name = one_line(name);
            if connected.is_empty() {
                format!(
                    "[MuxDock] Not sent: no connected session is named \"{name}\". \
                     No sessions are connected."
                )
            } else {
                let list = name_list(connected, ", ");
                format!(
                    "[MuxDock] Not sent: no connected session is named \"{name}\". \
                     Connected: {list}."
                )
            }
        }
        (Lang::ZhHans, NoteKind::UnknownName { name, connected }) => {
            let name = one_line(name);
            if connected.is_empty() {
                format!(
                    "[MuxDock] 未发送：没有名为 \"{name}\" 的已连接会话。当前没有已连接的会话。"
                )
            } else {
                let list = name_list(connected, "、");
                format!("[MuxDock] 未发送：没有名为 \"{name}\" 的已连接会话。已连接：{list}。")
            }
        }
        (Lang::En, NoteKind::Empty) => {
            format!("[MuxDock] Not sent: the {SEND_KEYWORD} block is empty.")
        }
        (Lang::ZhHans, NoteKind::Empty) => {
            format!("[MuxDock] 未发送：{SEND_KEYWORD} 代码块是空的。")
        }
        (Lang::En, NoteKind::TooLong) => {
            format!("[MuxDock] Not sent: the message is longer than {kib} KiB.")
        }
        (Lang::ZhHans, NoteKind::TooLong) => {
            format!("[MuxDock] 未发送：消息超过 {kib} KiB。")
        }
        (Lang::En, NoteKind::Disconnected { name }) => format!(
            "[MuxDock] Not delivered: session \"{}\" was disconnected or closed.",
            one_line(name)
        ),
        (Lang::ZhHans, NoteKind::Disconnected { name }) => {
            format!(
                "[MuxDock] 未送达：会话 \"{}\" 已断开连接或已关闭。",
                one_line(name)
            )
        }
        (Lang::En, NoteKind::QueueFull { name }) => format!(
            "[MuxDock] Not sent: session \"{}\" already has {MAX_QUEUED} messages waiting. \
             Try again after it replies.",
            one_line(name)
        ),
        (Lang::ZhHans, NoteKind::QueueFull { name }) => format!(
            "[MuxDock] 未发送：会话 \"{}\" 已有 {MAX_QUEUED} 条消息在等待，请等它回复后再发。",
            one_line(name)
        ),
        (Lang::En, NoteKind::Paused { name }) => format!(
            "[MuxDock] Not sent: the connection with session \"{}\" is paused after \
             {LOOP_LIMIT} messages without human input. The user can resume it in MuxDock.",
            one_line(name)
        ),
        (Lang::ZhHans, NoteKind::Paused { name }) => format!(
            "[MuxDock] 未发送：与会话 \"{}\" 的连接在无人参与的情况下已传递 {LOOP_LIMIT} 条消息，\
             已暂停。用户可以在 MuxDock 中恢复。",
            one_line(name)
        ),
    }
}

/// `name` as written after `to=`: quoted when it contains whitespace (or is
/// empty), bare otherwise.
fn to_arg(name: &str) -> String {
    if name.is_empty() || name.contains(char::is_whitespace) {
        format!("\"{name}\"")
    } else {
        name.to_owned()
    }
}

fn name_list(names: &[String], separator: &str) -> String {
    names
        .iter()
        .map(|name| to_arg(&one_line(name)))
        .collect::<Vec<_>>()
        .join(separator)
}

/// `s` with control characters (line breaks, tabs) replaced by spaces.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

// ---------------------------------------------------------------------------
// Connection graph (spec 3.1, 3.4)
// ---------------------------------------------------------------------------

/// Most connections one session may have (spec 3.1).
pub const MAX_CONNECTIONS_PER_SESSION: usize = 8;

/// Name used for a session whose card title is empty.
const FALLBACK_NAME: &str = "session";

/// Identifies one connection for its lifetime; never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(u64);

/// Why [`ConnectionGraph::connect`] refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// Both ends are the same session.
    SelfConnection,
    /// The two sessions are already connected.
    AlreadyConnected,
    /// One of the sessions already has [`MAX_CONNECTIONS_PER_SESSION`].
    LimitReached,
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SelfConnection => "a session cannot be connected to itself",
            Self::AlreadyConnected => "the sessions are already connected",
            Self::LimitReached => "a session already has the maximum number of connections",
        })
    }
}

impl std::error::Error for ConnectError {}

#[derive(Clone, Debug)]
struct Connection {
    id: ConnectionId,
    a: usize,
    b: usize,
    /// The name of `a` as `b` sees it.
    name_of_a: String,
    /// The name of `b` as `a` sees it.
    name_of_b: String,
}

impl Connection {
    fn joins(&self, x: usize, y: usize) -> bool {
        (self.a == x && self.b == y) || (self.a == y && self.b == x)
    }

    fn touches(&self, idx: usize) -> bool {
        self.a == idx || self.b == idx
    }

    /// `(peer, name of peer as idx sees it)` when the connection touches `idx`.
    fn peer_of(&self, idx: usize) -> Option<(usize, &str)> {
        if self.a == idx {
            Some((self.b, &self.name_of_b))
        } else if self.b == idx {
            Some((self.a, &self.name_of_a))
        } else {
            None
        }
    }
}

/// The symmetric connections between sessions, keyed by session slot index.
///
/// Each end has a name for the other, fixed when they connect: the other's
/// card title, made unique (ignoring case) among the names of the same
/// session's other peers by appending ` #2`, ` #3`, …. Titles are cleaned to
/// one line without double quotes, so a name always fits `to="..."`.
#[derive(Clone, Debug, Default)]
pub struct ConnectionGraph {
    /// In connect order, which is the order [`peers_of`](Self::peers_of) keeps.
    connections: Vec<Connection>,
    next_id: u64,
}

impl ConnectionGraph {
    /// Connect sessions `a` and `b`, whose card titles are `a_title` and
    /// `b_title`.
    ///
    /// # Errors
    ///
    /// [`ConnectError::SelfConnection`] when `a == b`,
    /// [`ConnectError::AlreadyConnected`] when they are connected, and
    /// [`ConnectError::LimitReached`] when either already has
    /// [`MAX_CONNECTIONS_PER_SESSION`] connections.
    pub fn connect(
        &mut self,
        a: usize,
        b: usize,
        a_title: &str,
        b_title: &str,
    ) -> Result<ConnectionId, ConnectError> {
        if a == b {
            return Err(ConnectError::SelfConnection);
        }
        if self.is_connected(a, b) {
            return Err(ConnectError::AlreadyConnected);
        }
        if self.degree(a) >= MAX_CONNECTIONS_PER_SESSION
            || self.degree(b) >= MAX_CONNECTIONS_PER_SESSION
        {
            return Err(ConnectError::LimitReached);
        }
        let name_of_b = unique_name(b_title, self.peer_names(a).map(|(_, name)| name));
        let name_of_a = unique_name(a_title, self.peer_names(b).map(|(_, name)| name));
        let id = ConnectionId(self.next_id);
        self.next_id += 1;
        self.connections.push(Connection {
            id,
            a,
            b,
            name_of_a,
            name_of_b,
        });
        Ok(id)
    }

    /// End the connection between `a` and `b`; `false` when there was none.
    pub fn disconnect(&mut self, a: usize, b: usize) -> bool {
        let before = self.connections.len();
        self.connections.retain(|c| !c.joins(a, b));
        self.connections.len() != before
    }

    /// End every connection of `idx` (closed, exited or relaunched).
    ///
    /// Returns, per former peer, the peer and the name `idx` had for it, so
    /// the caller can note the peer's queued senders.
    pub fn remove_session(&mut self, idx: usize) -> Vec<(usize, String)> {
        let mut removed = Vec::new();
        self.connections.retain(|c| {
            if c.a == idx {
                removed.push((c.b, c.name_of_a.clone()));
                false
            } else if c.b == idx {
                removed.push((c.a, c.name_of_b.clone()));
                false
            } else {
                true
            }
        });
        removed
    }

    /// The peers of `idx` with the names `idx` knows them by, in connect order.
    #[must_use]
    pub fn peers_of(&self, idx: usize) -> Vec<(usize, String)> {
        self.peer_names(idx)
            .map(|(peer, name)| (peer, name.to_owned()))
            .collect()
    }

    /// The name `viewer` knows `peer` by, when they are connected.
    #[must_use]
    pub fn name_of(&self, viewer: usize, peer: usize) -> Option<&str> {
        self.peer_names(viewer)
            .find(|&(idx, _)| idx == peer)
            .map(|(_, name)| name)
    }

    /// The peer of `sender` called `name` (trimmed): an exact match first,
    /// then one ignoring case.
    #[must_use]
    pub fn resolve(&self, sender: usize, name: &str) -> Option<usize> {
        let wanted = name.trim();
        if wanted.is_empty() {
            return None;
        }
        self.peer_names(sender)
            .find(|&(_, known)| known == wanted)
            .or_else(|| {
                let wanted = wanted.to_lowercase();
                self.peer_names(sender)
                    .find(|&(_, known)| known.to_lowercase() == wanted)
            })
            .map(|(peer, _)| peer)
    }

    /// Whether `a` and `b` are connected.
    #[must_use]
    pub fn is_connected(&self, a: usize, b: usize) -> bool {
        self.connections.iter().any(|c| c.joins(a, b))
    }

    /// Whether any connection exists.
    #[must_use]
    pub fn has_any(&self) -> bool {
        !self.connections.is_empty()
    }

    /// The id of the connection between `a` and `b`.
    #[must_use]
    pub fn connection_id(&self, a: usize, b: usize) -> Option<ConnectionId> {
        self.connections
            .iter()
            .find(|c| c.joins(a, b))
            .map(|c| c.id)
    }

    fn degree(&self, idx: usize) -> usize {
        self.connections.iter().filter(|c| c.touches(idx)).count()
    }

    fn peer_names(&self, idx: usize) -> impl Iterator<Item = (usize, &str)> {
        self.connections.iter().filter_map(move |c| c.peer_of(idx))
    }
}

/// `title` cleaned (one line, no double quotes, trimmed, never empty) and
/// made unique among `taken`, ignoring case, with a ` #n` suffix.
fn unique_name<'a>(title: &str, taken: impl Iterator<Item = &'a str>) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let base = match cleaned.trim() {
        "" => FALLBACK_NAME.to_owned(),
        trimmed => trimmed.to_owned(),
    };
    let taken: Vec<String> = taken.map(str::to_lowercase).collect();
    let is_free = |candidate: &str| !taken.contains(&candidate.to_lowercase());
    if is_free(&base) {
        return base;
    }
    // At most MAX_CONNECTIONS_PER_SESSION - 1 names are taken, so one of these
    // candidates is always free.
    (2..=MAX_CONNECTIONS_PER_SESSION + 1)
        .map(|n| format!("{base} #{n}"))
        .find(|candidate| is_free(candidate))
        .unwrap_or(base)
}

// ---------------------------------------------------------------------------
// Queues (spec 6.2)
// ---------------------------------------------------------------------------

/// Most items waiting for one session (spec 6.2).
pub const MAX_QUEUED: usize = 20;

/// One thing waiting to be typed into a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutItem {
    /// The introduction of `peer` (spec 2.3).
    Intro { peer: usize },
    /// A message from session `from`, which the target knows as `from_name`.
    Message {
        from: usize,
        from_name: String,
        body: String,
    },
    /// A note to the target about one of its own blocks (spec 2.5).
    Note { text: String },
}

impl OutItem {
    /// Whether the item exists only because of `sender`: a message from it or
    /// its introduction.
    fn concerns(&self, sender: usize) -> bool {
        match self {
            Self::Intro { peer } => *peer == sender,
            Self::Message { from, .. } => *from == sender,
            Self::Note { .. } => false,
        }
    }
}

/// A FIFO queue of [`OutItem`]s per target session, at most [`MAX_QUEUED`]
/// each.
#[derive(Clone, Debug, Default)]
pub struct Outboxes {
    queues: BTreeMap<usize, VecDeque<OutItem>>,
}

impl Outboxes {
    /// Queue `item` for `target`.
    ///
    /// # Errors
    ///
    /// Gives `item` back when `target` already has [`MAX_QUEUED`] items.
    pub fn push(&mut self, target: usize, item: OutItem) -> Result<(), OutItem> {
        let queue = self.queues.entry(target).or_default();
        if queue.len() >= MAX_QUEUED {
            return Err(item);
        }
        queue.push_back(item);
        Ok(())
    }

    /// Take the oldest item for `target`.
    pub fn pop(&mut self, target: usize) -> Option<OutItem> {
        let queue = self.queues.get_mut(&target)?;
        let item = queue.pop_front();
        if queue.is_empty() {
            self.queues.remove(&target);
        }
        item
    }

    /// How many items wait for `target`.
    #[must_use]
    pub fn len(&self, target: usize) -> usize {
        self.queues.get(&target).map_or(0, VecDeque::len)
    }

    /// The items waiting for `target`, oldest first.
    pub fn queued(&self, target: usize) -> impl Iterator<Item = &OutItem> {
        self.queues.get(&target).into_iter().flatten()
    }

    /// Drop everything queued for `target` (it closed), oldest first, so the
    /// caller can note the senders.
    pub fn drop_for(&mut self, target: usize) -> Vec<OutItem> {
        self.queues.remove(&target).map_or_default(Vec::from)
    }

    /// Drop what `target` holds because of `sender` (they disconnected):
    /// messages from `sender` and its introduction. Notes stay. Returns the
    /// dropped items, oldest first.
    pub fn drop_from(&mut self, sender: usize, target: usize) -> Vec<OutItem> {
        let Some(queue) = self.queues.get_mut(&target) else {
            return Vec::new();
        };
        let (dropped, kept): (Vec<OutItem>, Vec<OutItem>) =
            queue.drain(..).partition(|item| item.concerns(sender));
        if kept.is_empty() {
            self.queues.remove(&target);
        } else {
            *queue = kept.into();
        }
        dropped
    }
}

// ---------------------------------------------------------------------------
// Loop guard (spec 6.6)
// ---------------------------------------------------------------------------

/// Deliveries over one connection without human input before it pauses.
pub const LOOP_LIMIT: u32 = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PairState {
    count: u32,
    paused: bool,
}

/// Pauses a connection after [`LOOP_LIMIT`] deliveries without human input.
///
/// Counts deliveries per connection (an unordered pair of sessions) since the
/// last human input in either session. Human input resets the count but does
/// not unpause; only [`resume`](Self::resume) does.
#[derive(Clone, Debug, Default)]
pub struct LoopGuard {
    pairs: BTreeMap<(usize, usize), PairState>,
}

const fn pair_key(a: usize, b: usize) -> (usize, usize) {
    if a <= b { (a, b) } else { (b, a) }
}

impl LoopGuard {
    /// Count one item typed over the connection of `a` and `b`; pauses it
    /// when the count reaches [`LOOP_LIMIT`].
    pub fn record_delivery(&mut self, a: usize, b: usize) {
        let state = self.pairs.entry(pair_key(a, b)).or_default();
        state.count = state.count.saturating_add(1);
        if state.count >= LOOP_LIMIT {
            state.paused = true;
        }
    }

    /// A person typed into `idx`: reset the count of every connection of
    /// `idx`. A paused connection stays paused.
    pub fn note_human_input(&mut self, idx: usize) {
        for (&(a, b), state) in &mut self.pairs {
            if a == idx || b == idx {
                state.count = 0;
            }
        }
    }

    /// Whether the connection of `a` and `b` is paused.
    #[must_use]
    pub fn is_paused(&self, a: usize, b: usize) -> bool {
        self.pairs
            .get(&pair_key(a, b))
            .is_some_and(|state| state.paused)
    }

    /// Deliveries counted on the connection of `a` and `b`.
    #[must_use]
    pub fn count(&self, a: usize, b: usize) -> u32 {
        self.pairs
            .get(&pair_key(a, b))
            .map_or(0, |state| state.count)
    }

    /// Unpause the connection of `a` and `b` and reset its count (the user
    /// pressed 确定 in the dialog).
    pub fn resume(&mut self, a: usize, b: usize) {
        self.pairs.remove(&pair_key(a, b));
    }

    /// Forget the connection of `a` and `b` (it ended).
    pub fn remove_pair(&mut self, a: usize, b: usize) {
        self.pairs.remove(&pair_key(a, b));
    }

    /// Forget every connection of `idx` (it closed).
    pub fn remove_session(&mut self, idx: usize) {
        self.pairs.retain(|&(a, b), _| a != idx && b != idx);
    }
}

// ---------------------------------------------------------------------------
// Readiness (spec 6.1, 6.4)
// ---------------------------------------------------------------------------

/// How long after a person's last input to a session nothing is typed into it.
pub const HUMAN_QUIET_MS: u64 = 3_000;

/// Whether a session may receive an item now (spec 6.1, 6.4).
///
/// Ready means: its pane is live, its status hint is known to be idle (an
/// unknown hint waits), a Codex session has no turn in progress, and nobody
/// typed into it in the last [`HUMAN_QUIET_MS`].
#[must_use]
pub fn is_ready(
    tool: ToolKind,
    hint: Option<StatusHint>,
    codex_turn_in_progress: bool,
    ms_since_human_input: Option<u64>,
    live: bool,
) -> bool {
    live && hint == Some(StatusHint::Idle)
        && (tool != ToolKind::Codex || !codex_turn_in_progress)
        && ms_since_human_input.is_none_or(|ms| ms >= HUMAN_QUIET_MS)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn block(to: &str, body: &str) -> SendBlock {
        SendBlock {
            to: to.to_owned(),
            body: body.to_owned(),
            problem: None,
        }
    }

    // --- send blocks -------------------------------------------------------

    #[test]
    fn three_backtick_block_is_found() {
        let text = "Asking B now.\n```muxdock-send to=B\nhello\nworld\n```\nDone.";
        assert_eq!(parse_send_blocks(text), vec![block("B", "hello\nworld")]);
    }

    #[test]
    fn block_at_start_and_end_of_text_is_found() {
        assert_eq!(
            parse_send_blocks("```muxdock-send to=B\nhi\n```"),
            vec![block("B", "hi")]
        );
    }

    #[test]
    fn four_backtick_block_carries_a_three_backtick_code_block() {
        let text = "````muxdock-send to=B\nsee:\n```rust\nfn main() {}\n```\nthanks\n````";
        assert_eq!(
            parse_send_blocks(text),
            vec![block("B", "see:\n```rust\nfn main() {}\n```\nthanks")]
        );
    }

    #[test]
    fn fences_of_other_lengths_inside_the_body_are_body_text() {
        let text = "```muxdock-send to=B\n````\nx\n`````\n```";
        assert_eq!(parse_send_blocks(text), vec![block("B", "````\nx\n`````")]);
    }

    #[test]
    fn three_backtick_block_closes_at_the_first_bare_three_backtick_line() {
        // Without four backticks, an inner code block ends the message early.
        let text = "```muxdock-send to=B\nlook:\n```rust\nfn x() {}\n```\n```";
        assert_eq!(
            parse_send_blocks(text),
            vec![block("B", "look:\n```rust\nfn x() {}")]
        );
    }

    #[test]
    fn quoted_name_may_contain_spaces() {
        let text = "```muxdock-send to=\"build bot\"\nhi\n```";
        assert_eq!(parse_send_blocks(text), vec![block("build bot", "hi")]);
    }

    #[test]
    fn quoted_name_is_trimmed_and_may_be_a_suffixed_name() {
        let text = "```muxdock-send to=\" orchard #2 \"\nhi\n```";
        assert_eq!(parse_send_blocks(text), vec![block("orchard #2", "hi")]);
    }

    #[test]
    fn trailing_spaces_and_tabs_are_allowed_on_both_fences() {
        let text = "```muxdock-send to=B \t \nhi\n```\t  ";
        assert_eq!(parse_send_blocks(text), vec![block("B", "hi")]);
        let quoted = "```muxdock-send\t to=\"build bot\"  \nhi\n``` ";
        assert_eq!(parse_send_blocks(quoted), vec![block("build bot", "hi")]);
    }

    #[test]
    fn malformed_opening_lines_are_not_blocks() {
        for opener in [
            "``muxdock-send to=B",
            "```muxdock-sendto=B",
            "```muxdock-send",
            "```muxdock-send B",
            "```muxdock-send to=",
            "```muxdock-send to=\"\"",
            "```muxdock-send to=\"  \"",
            "```muxdock-send to=\"build bot",
            "```muxdock-send to=B please",
            "```muxdock-send to=\"build bot\" now",
            "``` muxdock-send to=B",
            "```Muxdock-send to=B",
            "~~~muxdock-send to=B",
        ] {
            let text = format!("{opener}\nhi\n```");
            assert_eq!(parse_send_blocks(&text), vec![], "{opener}");
        }
    }

    #[test]
    fn crlf_input_gives_lf_body() {
        let text = "intro\r\n```muxdock-send to=B\r\nline one\r\nline two\r\n```\r\nafter\r\n";
        assert_eq!(
            parse_send_blocks(text),
            vec![block("B", "line one\nline two")]
        );
    }

    #[test]
    fn indented_fences_are_not_blocks() {
        assert_eq!(parse_send_blocks(" ```muxdock-send to=B\nhi\n ```"), vec![]);
        assert_eq!(
            parse_send_blocks("    ```muxdock-send to=B\nhi\n    ```"),
            vec![]
        );
        assert_eq!(
            parse_send_blocks("\t```muxdock-send to=B\nhi\n\t```"),
            vec![]
        );
        // An indented closing fence does not close a column-0 block.
        assert_eq!(parse_send_blocks("```muxdock-send to=B\nhi\n  ```"), vec![]);
    }

    #[test]
    fn fences_after_list_markers_are_not_blocks() {
        assert_eq!(parse_send_blocks("- ```muxdock-send to=B\nhi\n```"), vec![]);
        assert_eq!(
            parse_send_blocks("1. ```muxdock-send to=B\nhi\n```"),
            vec![]
        );
        assert_eq!(
            parse_send_blocks("> ```muxdock-send to=B\n> hi\n> ```"),
            vec![]
        );
    }

    #[test]
    fn inline_mentions_are_not_blocks() {
        assert_eq!(
            parse_send_blocks("第一行写 ```muxdock-send to=B\n然后写内容\n```"),
            vec![]
        );
        assert_eq!(
            parse_send_blocks("Use ```muxdock-send to=B``` to message B."),
            vec![]
        );
    }

    #[test]
    fn unclosed_block_is_ignored() {
        assert_eq!(parse_send_blocks("```muxdock-send to=B\nhello"), vec![]);
        assert_eq!(parse_send_blocks("```muxdock-send to=B\nhello\n"), vec![]);
    }

    #[test]
    fn closing_fence_with_the_wrong_count_leaves_the_block_unclosed() {
        assert_eq!(
            parse_send_blocks("```muxdock-send to=B\nhello\n````"),
            vec![]
        );
        assert_eq!(
            parse_send_blocks("````muxdock-send to=B\nhello\n```"),
            vec![]
        );
        assert_eq!(
            parse_send_blocks("```muxdock-send to=B\nhello\n``` x"),
            vec![]
        );
    }

    #[test]
    fn unclosed_block_does_not_hide_a_later_block() {
        let text = "````muxdock-send to=B\nnever closed\n```muxdock-send to=C\nreal\n```";
        assert_eq!(parse_send_blocks(text), vec![block("C", "real")]);
    }

    #[test]
    fn several_blocks_are_returned_in_order() {
        let text = "First:\n```muxdock-send to=B\none\n```\nthen\n````muxdock-send to=C\ntwo\n````\n```muxdock-send to=B\nthree\n```\n";
        assert_eq!(
            parse_send_blocks(text),
            vec![block("B", "one"), block("C", "two"), block("B", "three")]
        );
    }

    #[test]
    fn empty_body_is_flagged() {
        let empty = parse_send_blocks("```muxdock-send to=B\n```");
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].to, "B");
        assert_eq!(empty[0].problem, Some(BlockProblem::Empty));
        let blank = parse_send_blocks("```muxdock-send to=B\n  \n\t\n```");
        assert_eq!(blank[0].problem, Some(BlockProblem::Empty));
    }

    #[test]
    fn oversized_body_is_flagged_and_not_carried() {
        let at_limit = "x".repeat(MAX_BODY_BYTES);
        let blocks = parse_send_blocks(&format!("```muxdock-send to=B\n{at_limit}\n```"));
        assert_eq!(blocks, vec![block("B", &at_limit)]);

        // Two lines whose joined length is one byte over the limit.
        let half = "y".repeat(MAX_BODY_BYTES / 2);
        let blocks = parse_send_blocks(&format!("```muxdock-send to=B\n{half}\n{half}\n```"));
        assert_eq!(
            blocks,
            vec![SendBlock {
                to: "B".to_owned(),
                body: String::new(),
                problem: Some(BlockProblem::TooLong)
            }]
        );
    }

    #[test]
    fn body_bytes_are_preserved_exactly() {
        let body = "请看 **粗体** 和 `code`，路径 C:\\Users\\carol\\orchard\\a.txt\n\
                    链接 https://example.com/?a=1&b=2 \"引号\" 'single' \\n 不是换行\n\
                    \ttab and trailing spaces   ";
        let text = format!("说明：\n```muxdock-send to=vega\n{body}\n```\n");
        let blocks = parse_send_blocks(&text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].body.as_bytes(), body.as_bytes());
        assert_eq!(blocks[0].problem, None);
    }

    #[test]
    fn chinese_name_is_accepted() {
        let text = "```muxdock-send to=构建机器人\n你好\n```";
        assert_eq!(parse_send_blocks(text), vec![block("构建机器人", "你好")]);
    }

    #[test]
    fn send_fence_inside_another_code_block_is_an_example_not_a_block() {
        let markdown =
            "Format:\n````markdown\n```muxdock-send to=B\nyour message\n```\n````\nDone.";
        assert_eq!(parse_send_blocks(markdown), vec![]);
        let tilde = "~~~\n```muxdock-send to=B\nx\n```\n~~~";
        assert_eq!(parse_send_blocks(tilde), vec![]);
        let text_fence = "```text\n```muxdock-send to=B\nx\n```";
        assert_eq!(parse_send_blocks(text_fence), vec![]);
    }

    #[test]
    fn a_closed_code_block_before_a_send_block_does_not_hide_it() {
        let text = "```rust\nfn main() {}\n```\n```muxdock-send to=B\nbuilt\n```";
        assert_eq!(parse_send_blocks(text), vec![block("B", "built")]);
    }

    #[test]
    fn a_stray_unclosed_fence_hides_nothing() {
        let text = "~~~~\nstray\n```muxdock-send to=B\nhi\n```";
        assert_eq!(parse_send_blocks(text), vec![block("B", "hi")]);
    }

    #[test]
    fn many_unclosed_openers_parse_quickly() {
        let text = "```muxdock-send to=B\nx\n".repeat(20_000);
        assert_eq!(parse_send_blocks(&text), vec![]);
    }

    // --- transcripts -------------------------------------------------------

    fn lines(records: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            out.extend_from_slice(record.as_bytes());
            out.push(b'\n');
        }
        out
    }

    #[test]
    fn claude_assistant_text_parts_are_read() {
        let bytes = lines(&[
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"one"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}},{"type":"text","text":"```muxdock-send to=B\nhi\n```"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":"plain string reply"}}"#,
        ]);
        assert_eq!(
            assistant_texts(ToolKind::ClaudeCode, &bytes),
            vec![
                "one\n```muxdock-send to=B\nhi\n```".to_owned(),
                "plain string reply".to_owned()
            ]
        );
    }

    #[test]
    fn claude_non_reply_entries_are_skipped() {
        let bytes = lines(&[
            r#"{"type":"user","message":{"role":"user","content":"```muxdock-send to=B\nfrom user\n```"}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"out"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Read","input":{}}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"subagent"}]}}"#,
            r#"{"type":"summary","summary":"text"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"#,
            "not json at all",
            "",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"kept"}]}}"#,
        ]);
        assert_eq!(
            assistant_texts(ToolKind::ClaudeCode, &bytes),
            vec!["kept".to_owned()]
        );
    }

    #[test]
    fn partial_last_line_is_left_for_the_next_read() {
        let mut bytes = lines(&[r#"{"type":"assistant","message":{"content":"first"}}"#]);
        // Valid JSON, but no newline yet: it may still be being written.
        bytes.extend_from_slice(br#"{"type":"assistant","message":{"content":"second"}}"#);
        assert_eq!(
            assistant_texts(ToolKind::ClaudeCode, &bytes),
            vec!["first".to_owned()]
        );
        bytes.push(b'\n');
        assert_eq!(
            assistant_texts(ToolKind::ClaudeCode, &bytes),
            vec!["first".to_owned(), "second".to_owned()]
        );
    }

    #[test]
    fn crlf_transcript_lines_are_read() {
        let bytes = b"{\"type\":\"assistant\",\"message\":{\"content\":\"crlf\"}}\r\n";
        assert_eq!(
            assistant_texts(ToolKind::ClaudeCode, bytes),
            vec!["crlf".to_owned()]
        );
    }

    #[test]
    fn codex_assistant_messages_are_read() {
        let bytes = lines(&[
            r#"{"timestamp":"2026-12-03T09:00:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"part one"},{"type":"output_text","text":"```muxdock-send to=B\n中文 C:\\x\n```"}]}}"#,
        ]);
        let texts = assistant_texts(ToolKind::Codex, &bytes);
        assert_eq!(
            texts,
            vec!["part one\n```muxdock-send to=B\n中文 C:\\x\n```".to_owned()]
        );
        assert_eq!(parse_send_blocks(&texts[0]), vec![block("B", "中文 C:\\x")]);
    }

    #[test]
    fn codex_non_reply_lines_are_skipped() {
        let bytes = lines(&[
            r#"{"type":"session_meta","payload":{"id":"x","cwd":"/git/orchard"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"```muxdock-send to=B\nx\n```"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"rules"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}"}}"#,
            r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"tools.exec_command({cmd:'ls'})"}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"duplicate of the reply"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"prompt"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#,
            "{broken",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"reply"}]}}"#,
        ]);
        assert_eq!(
            assistant_texts(ToolKind::Codex, &bytes),
            vec!["reply".to_owned()]
        );
    }

    #[test]
    fn transcript_shapes_are_read_only_for_their_own_tool() {
        let claude = lines(&[r#"{"type":"assistant","message":{"content":"claude"}}"#]);
        let codex = lines(&[
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"codex"}]}}"#,
        ]);
        assert_eq!(
            assistant_texts(ToolKind::Codex, &claude),
            Vec::<String>::new()
        );
        assert_eq!(
            assistant_texts(ToolKind::ClaudeCode, &codex),
            Vec::<String>::new()
        );
        assert_eq!(
            assistant_texts(ToolKind::OpenCode, &claude),
            Vec::<String>::new()
        );
        assert_eq!(
            assistant_texts(ToolKind::Shell, &codex),
            Vec::<String>::new()
        );
    }

    #[test]
    fn complete_prefix_stops_after_the_last_newline() {
        assert_eq!(complete_prefix(b""), 0);
        assert_eq!(complete_prefix(b"partial"), 0);
        assert_eq!(complete_prefix(b"\n"), 1);
        assert_eq!(complete_prefix(b"a\nb"), 2);
        assert_eq!(complete_prefix(b"a\nb\n"), 4);
        assert_eq!(complete_prefix(b"a\r\nbc"), 3);
    }

    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(tag: &str, contents: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!(
                "muxdock_session_connect_{tag}_{}.jsonl",
                std::process::id()
            ));
            std::fs::write(&path, contents).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn read_local_delta_reads_from_the_offset_within_the_cap() {
        let file = TempFile::new("delta", b"line1\nline2\npartial");
        let all = read_local_delta(&file.0, 0, 1024).unwrap();
        assert_eq!(
            all,
            Delta {
                bytes: b"line1\nline2\npartial".to_vec(),
                file_len: 19
            }
        );

        let mid = read_local_delta(&file.0, 6, 6).unwrap();
        assert_eq!(
            mid,
            Delta {
                bytes: b"line2\n".to_vec(),
                file_len: 19
            }
        );

        let capped = read_local_delta(&file.0, 6, 3).unwrap();
        assert_eq!(capped.bytes, b"lin");
        assert_eq!(complete_prefix(&capped.bytes), 0);
    }

    #[test]
    fn read_local_delta_at_or_beyond_the_end_gives_the_real_length() {
        let file = TempFile::new("eof", b"abc\n");
        assert_eq!(
            read_local_delta(&file.0, 4, 1024).unwrap(),
            Delta {
                bytes: Vec::new(),
                file_len: 4
            }
        );
        // Truncated or replaced: the offset is past the end.
        assert_eq!(
            read_local_delta(&file.0, 100, 1024).unwrap(),
            Delta {
                bytes: Vec::new(),
                file_len: 4
            }
        );
    }

    #[test]
    fn read_local_delta_follows_appends_across_reads() {
        let file = TempFile::new("append", b"{\"a\":1}\n{\"b\":");
        let first = read_local_delta(&file.0, 0, 1024).unwrap();
        let offset = complete_prefix(&first.bytes) as u64;
        assert_eq!(offset, 8);
        std::fs::write(&file.0, b"{\"a\":1}\n{\"b\":2}\n").unwrap();
        let second = read_local_delta(&file.0, offset, 1024).unwrap();
        assert_eq!(second.bytes, b"{\"b\":2}\n");
        assert_eq!(second.file_len, 16);
    }

    #[test]
    fn read_local_delta_of_a_missing_file_is_an_error() {
        let path = std::env::temp_dir().join(format!(
            "muxdock_session_connect_missing_{}.jsonl",
            std::process::id()
        ));
        assert!(read_local_delta(&path, 0, 16).is_err());
    }

    // --- texts -------------------------------------------------------------

    fn codex_peer(name: &str) -> PeerLabel {
        PeerLabel {
            name: name.to_owned(),
            agent: "Codex".to_owned(),
            location: "project orchard on vega".to_owned(),
        }
    }

    #[test]
    fn english_intro_matches_the_spec() {
        let text = intro_text(Lang::En, &codex_peer("B"));
        assert_eq!(
            text,
            "[MuxDock] You are connected to session \"B\" (Codex, project orchard on vega).\n\
             To send B a message, write a fenced block on its own lines:\n\
             ```muxdock-send to=B\n\
             your message\n\
             ```\n\
             MuxDock types the block's content into B's input after your turn ends.\n\
             If the message itself contains three backticks, open and close the block with four.\n\
             Replies from B arrive here starting with [MuxDock].\n\
             Write such a block only when you mean to send it. Reply \"OK\" and nothing else."
        );
    }

    #[test]
    fn intro_example_is_a_valid_block_to_the_peer() {
        for lang in [Lang::En, Lang::ZhHans] {
            let blocks = parse_send_blocks(&intro_text(lang, &codex_peer("build bot #2")));
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].to, "build bot #2");
            assert_eq!(blocks[0].problem, None);
        }
    }

    #[test]
    fn chinese_intro_has_the_same_structure() {
        let text = intro_text(Lang::ZhHans, &codex_peer("B"));
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), 9);
        assert_eq!(
            rows[0],
            "[MuxDock] 你已连接到会话 \"B\"（Codex，project orchard on vega）。"
        );
        assert_eq!(rows[2], "```muxdock-send to=B");
        assert_eq!(rows[4], "```");
        assert!(rows[6].contains("四个反引号"));
        assert!(rows[8].contains("\"OK\""));
    }

    #[test]
    fn intro_quotes_names_with_spaces_and_handles_an_empty_location() {
        let peer = PeerLabel {
            name: "build bot".to_owned(),
            agent: "Claude Code".to_owned(),
            location: String::new(),
        };
        let text = intro_text(Lang::En, &peer);
        assert!(text.starts_with(
            "[MuxDock] You are connected to session \"build bot\" (Claude Code).\n\
             To send \"build bot\" a message"
        ));
        assert!(text.contains("\n```muxdock-send to=\"build bot\"\n"));
    }

    #[test]
    fn message_text_wraps_the_body_unchanged() {
        let body = "第一行\n```rust\nfn main() {}\n```\nC:\\Users\\bob";
        assert_eq!(
            message_text(Lang::En, "A", body),
            format!(
                "[MuxDock] Message from session \"A\":\n{body}\n\
                 [MuxDock] To reply, write a ```muxdock-send to=A block."
            )
        );
        assert_eq!(
            message_text(Lang::ZhHans, "A", body),
            format!(
                "[MuxDock] 来自会话 \"A\" 的消息：\n{body}\n\
                 [MuxDock] 如需回复，请写一个 ```muxdock-send to=A 代码块。"
            )
        );
    }

    #[test]
    fn message_footer_quotes_names_with_whitespace() {
        let text = message_text(Lang::En, "orchard #2", "hi");
        assert!(text.ends_with("write a ```muxdock-send to=\"orchard #2\" block."));
        // The footer mentions the format inline, so it is not a block itself.
        assert_eq!(parse_send_blocks(&text), vec![]);
    }

    #[test]
    fn notes_are_one_line_and_start_with_the_marker() {
        let notes = [
            NoteKind::UnknownName {
                name: "C".to_owned(),
                connected: vec!["B".to_owned()],
            },
            NoteKind::UnknownName {
                name: "C\nD".to_owned(),
                connected: vec![],
            },
            NoteKind::Empty,
            NoteKind::TooLong,
            NoteKind::Disconnected {
                name: "B".to_owned(),
            },
            NoteKind::QueueFull {
                name: "B".to_owned(),
            },
            NoteKind::Paused {
                name: "B".to_owned(),
            },
        ];
        for lang in [Lang::En, Lang::ZhHans] {
            for note in &notes {
                let text = note_text(lang, note);
                assert!(text.starts_with("[MuxDock] "), "{text}");
                assert!(!text.contains('\n') && !text.contains('\r'), "{text}");
            }
        }
    }

    #[test]
    fn unknown_name_note_lists_the_connected_names() {
        let note = NoteKind::UnknownName {
            name: "C".to_owned(),
            connected: vec!["B".to_owned(), "build bot".to_owned()],
        };
        assert_eq!(
            note_text(Lang::En, &note),
            "[MuxDock] Not sent: no connected session is named \"C\". Connected: B, \"build bot\"."
        );
        assert_eq!(
            note_text(Lang::ZhHans, &note),
            "[MuxDock] 未发送：没有名为 \"C\" 的已连接会话。已连接：B、\"build bot\"。"
        );
        let no_peers = NoteKind::UnknownName {
            name: "C".to_owned(),
            connected: vec![],
        };
        assert!(note_text(Lang::En, &no_peers).ends_with("No sessions are connected."));
    }

    #[test]
    fn notes_name_the_limits() {
        assert!(note_text(Lang::En, &NoteKind::TooLong).contains("16 KiB"));
        assert!(
            note_text(
                Lang::En,
                &NoteKind::QueueFull {
                    name: "B".to_owned()
                }
            )
            .contains("20")
        );
        assert!(
            note_text(
                Lang::ZhHans,
                &NoteKind::Paused {
                    name: "B".to_owned()
                }
            )
            .contains("20")
        );
        assert!(
            note_text(
                Lang::En,
                &NoteKind::Disconnected {
                    name: "B".to_owned()
                }
            )
            .contains("session \"B\"")
        );
    }

    // --- connection graph --------------------------------------------------

    #[test]
    fn connect_names_each_end_by_the_other_title() {
        let mut graph = ConnectionGraph::default();
        assert!(!graph.has_any());
        let id = graph.connect(0, 1, "orchard", "sparrow").unwrap();
        assert!(graph.has_any());
        assert!(graph.is_connected(0, 1) && graph.is_connected(1, 0));
        assert_eq!(graph.connection_id(1, 0), Some(id));
        assert_eq!(graph.peers_of(0), vec![(1, "sparrow".to_owned())]);
        assert_eq!(graph.peers_of(1), vec![(0, "orchard".to_owned())]);
        assert_eq!(graph.name_of(0, 1), Some("sparrow"));
        assert_eq!(graph.name_of(1, 0), Some("orchard"));
        assert_eq!(graph.name_of(0, 2), None);
    }

    #[test]
    fn duplicate_titles_get_numbered_per_partner() {
        let mut graph = ConnectionGraph::default();
        graph.connect(0, 1, "hub", "worker").unwrap();
        graph.connect(0, 2, "hub", "worker").unwrap();
        graph.connect(0, 3, "hub", "Worker").unwrap();
        assert_eq!(
            graph.peers_of(0),
            vec![
                (1, "worker".to_owned()),
                (2, "worker #2".to_owned()),
                (3, "Worker #3".to_owned()),
            ]
        );
        // Session 1 sees one "hub", so no suffix there.
        assert_eq!(graph.name_of(1, 0), Some("hub"));

        // Symmetric: a second "hub" connected to session 1 is numbered from 1's view.
        graph.connect(4, 1, "hub", "worker").unwrap();
        assert_eq!(graph.name_of(1, 4), Some("hub #2"));
        assert_eq!(graph.name_of(4, 1), Some("worker"));
    }

    #[test]
    fn names_stay_fixed_and_free_up_on_disconnect() {
        let mut graph = ConnectionGraph::default();
        graph.connect(0, 1, "hub", "worker").unwrap();
        graph.connect(0, 2, "hub", "worker").unwrap();
        assert!(graph.disconnect(1, 0));
        assert!(!graph.disconnect(1, 0));
        // The survivor keeps its suffix.
        assert_eq!(graph.peers_of(0), vec![(2, "worker #2".to_owned())]);
        // The freed base name is reused.
        graph.connect(0, 3, "hub", "worker").unwrap();
        assert_eq!(graph.name_of(0, 3), Some("worker"));
        assert_eq!(graph.connection_id(0, 1), None);
    }

    #[test]
    fn empty_and_messy_titles_are_cleaned() {
        let mut graph = ConnectionGraph::default();
        graph.connect(0, 1, "  ", "").unwrap();
        graph.connect(0, 2, "x", "say \"hi\"\nnow ").unwrap();
        graph.connect(0, 3, "x", "\t").unwrap();
        assert_eq!(
            graph.peers_of(0),
            vec![
                (1, "session".to_owned()),
                (2, "say 'hi' now".to_owned()),
                (3, "session #2".to_owned()),
            ]
        );
        assert_eq!(graph.name_of(1, 0), Some("session"));
    }

    #[test]
    fn connect_refuses_self_duplicates_and_the_limit() {
        let mut graph = ConnectionGraph::default();
        assert_eq!(
            graph.connect(0, 0, "a", "a"),
            Err(ConnectError::SelfConnection)
        );
        let first = graph.connect(0, 1, "a", "b").unwrap();
        assert_eq!(
            graph.connect(0, 1, "a", "b"),
            Err(ConnectError::AlreadyConnected)
        );
        assert_eq!(
            graph.connect(1, 0, "b", "a"),
            Err(ConnectError::AlreadyConnected)
        );
        for peer in 2..=MAX_CONNECTIONS_PER_SESSION {
            graph.connect(0, peer, "a", "peer").unwrap();
        }
        assert_eq!(graph.peers_of(0).len(), MAX_CONNECTIONS_PER_SESSION);
        // Every one of the eight names is distinct.
        let names: std::collections::BTreeSet<String> = graph
            .peers_of(0)
            .into_iter()
            .map(|(_, name)| name.to_lowercase())
            .collect();
        assert_eq!(names.len(), MAX_CONNECTIONS_PER_SESSION);
        assert_eq!(
            graph.connect(0, 50, "a", "z"),
            Err(ConnectError::LimitReached)
        );
        assert_eq!(
            graph.connect(50, 0, "z", "a"),
            Err(ConnectError::LimitReached)
        );
        // The limit of the far end counts too.
        for other in 60..60 + MAX_CONNECTIONS_PER_SESSION {
            graph.connect(other, 70, "o", "full").unwrap();
        }
        assert_eq!(
            graph.connect(1, 70, "b", "full"),
            Err(ConnectError::LimitReached)
        );
        let second = graph.connect(1, 2, "b", "c").unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn remove_session_reports_each_peer_and_its_name_for_the_removed_one() {
        let mut graph = ConnectionGraph::default();
        graph.connect(0, 1, "orchard", "sparrow").unwrap();
        graph.connect(2, 0, "kestrel", "orchard").unwrap();
        graph.connect(1, 2, "sparrow", "kestrel").unwrap();
        let removed = graph.remove_session(0);
        assert_eq!(
            removed,
            vec![(1, "orchard".to_owned()), (2, "orchard".to_owned())]
        );
        assert!(!graph.is_connected(0, 1) && !graph.is_connected(0, 2));
        assert!(graph.is_connected(1, 2));
        assert_eq!(graph.remove_session(0), vec![]);
        graph.remove_session(1);
        assert!(!graph.has_any());
    }

    #[test]
    fn resolve_matches_exact_then_case_insensitive() {
        let mut graph = ConnectionGraph::default();
        graph.connect(0, 1, "hub", "Build Bot").unwrap();
        graph.connect(0, 2, "hub", "vega").unwrap();
        graph.connect(3, 4, "x", "elsewhere").unwrap();
        assert_eq!(graph.resolve(0, "Build Bot"), Some(1));
        assert_eq!(graph.resolve(0, "  vega "), Some(2));
        assert_eq!(graph.resolve(0, "build bot"), Some(1));
        assert_eq!(graph.resolve(0, "VEGA"), Some(2));
        assert_eq!(graph.resolve(0, "nova"), None);
        assert_eq!(graph.resolve(0, ""), None);
        // Only the sender's own peers resolve.
        assert_eq!(graph.resolve(0, "elsewhere"), None);
        assert_eq!(graph.resolve(1, "hub"), Some(0));
    }

    #[test]
    fn a_suffixed_name_round_trips_through_the_reply_footer() {
        let mut graph = ConnectionGraph::default();
        graph.connect(0, 1, "hub", "worker").unwrap();
        graph.connect(0, 2, "hub", "worker").unwrap();
        // Session 2 messages 0; 0 sees it as "worker #2" and replies to that name.
        let from_name = graph.name_of(0, 2).unwrap().to_owned();
        let footer = message_text(Lang::En, &from_name, "hi");
        assert!(footer.contains("to=\"worker #2\""));
        let reply = parse_send_blocks("```muxdock-send to=\"worker #2\"\nok\n```");
        assert_eq!(graph.resolve(0, &reply[0].to), Some(2));
    }

    // --- queues ------------------------------------------------------------

    fn message(from: usize, body: &str) -> OutItem {
        OutItem::Message {
            from,
            from_name: format!("s{from}"),
            body: body.to_owned(),
        }
    }

    #[test]
    fn outbox_is_fifo_per_target() {
        let mut outboxes = Outboxes::default();
        outboxes.push(1, OutItem::Intro { peer: 0 }).unwrap();
        outboxes.push(1, message(0, "a")).unwrap();
        outboxes.push(2, message(0, "b")).unwrap();
        assert_eq!(outboxes.len(1), 2);
        assert_eq!(outboxes.len(2), 1);
        assert_eq!(outboxes.len(3), 0);
        assert_eq!(outboxes.queued(1).count(), 2);
        assert_eq!(outboxes.pop(1), Some(OutItem::Intro { peer: 0 }));
        assert_eq!(outboxes.pop(1), Some(message(0, "a")));
        assert_eq!(outboxes.pop(1), None);
        assert_eq!(outboxes.pop(2), Some(message(0, "b")));
        assert_eq!(outboxes.queued(2).count(), 0);
    }

    #[test]
    fn outbox_refuses_past_the_limit_and_returns_the_item() {
        let mut outboxes = Outboxes::default();
        for n in 0..MAX_QUEUED {
            outboxes.push(1, message(0, &n.to_string())).unwrap();
        }
        let extra = message(0, "extra");
        assert_eq!(outboxes.push(1, extra.clone()), Err(extra));
        assert_eq!(outboxes.len(1), MAX_QUEUED);
        // Other targets are unaffected, and popping one frees a slot.
        outboxes.push(2, message(0, "other")).unwrap();
        assert_eq!(outboxes.pop(1), Some(message(0, "0")));
        outboxes.push(1, message(0, "late")).unwrap();
        assert_eq!(outboxes.queued(1).last(), Some(&message(0, "late")));
    }

    #[test]
    fn drop_for_empties_the_target_queue() {
        let mut outboxes = Outboxes::default();
        outboxes.push(1, message(0, "a")).unwrap();
        outboxes
            .push(
                1,
                OutItem::Note {
                    text: "n".to_owned(),
                },
            )
            .unwrap();
        outboxes.push(2, message(0, "b")).unwrap();
        assert_eq!(
            outboxes.drop_for(1),
            vec![
                message(0, "a"),
                OutItem::Note {
                    text: "n".to_owned()
                }
            ]
        );
        assert_eq!(outboxes.len(1), 0);
        assert_eq!(outboxes.drop_for(1), vec![]);
        assert_eq!(outboxes.len(2), 1);
    }

    #[test]
    fn drop_from_removes_only_what_the_sender_caused() {
        let mut outboxes = Outboxes::default();
        outboxes.push(1, OutItem::Intro { peer: 0 }).unwrap();
        outboxes.push(1, message(2, "keep 1")).unwrap();
        outboxes.push(1, message(0, "drop 1")).unwrap();
        outboxes
            .push(
                1,
                OutItem::Note {
                    text: "note".to_owned(),
                },
            )
            .unwrap();
        outboxes.push(1, OutItem::Intro { peer: 2 }).unwrap();
        outboxes.push(1, message(0, "drop 2")).unwrap();
        outboxes.push(0, message(1, "other direction")).unwrap();
        assert_eq!(
            outboxes.drop_from(0, 1),
            vec![
                OutItem::Intro { peer: 0 },
                message(0, "drop 1"),
                message(0, "drop 2")
            ]
        );
        assert_eq!(
            outboxes.queued(1).cloned().collect::<Vec<_>>(),
            vec![
                message(2, "keep 1"),
                OutItem::Note {
                    text: "note".to_owned()
                },
                OutItem::Intro { peer: 2 },
            ]
        );
        assert_eq!(outboxes.len(0), 1);
        assert_eq!(outboxes.drop_from(0, 9), vec![]);
        assert_eq!(
            outboxes.drop_from(1, 0),
            vec![message(1, "other direction")]
        );
        assert_eq!(outboxes.len(0), 0);
    }

    // --- loop guard --------------------------------------------------------

    #[test]
    fn loop_guard_pauses_at_the_limit() {
        let mut guard = LoopGuard::default();
        for n in 1..LOOP_LIMIT {
            guard.record_delivery(0, 1);
            assert_eq!(guard.count(1, 0), n);
            assert!(!guard.is_paused(0, 1));
        }
        guard.record_delivery(1, 0);
        assert!(guard.is_paused(0, 1) && guard.is_paused(1, 0));
        assert!(!guard.is_paused(0, 2));
    }

    #[test]
    fn human_input_resets_the_count_but_does_not_unpause() {
        let mut guard = LoopGuard::default();
        for _ in 0..5 {
            guard.record_delivery(0, 1);
            guard.record_delivery(1, 2);
            guard.record_delivery(3, 4);
        }
        guard.note_human_input(1);
        assert_eq!(guard.count(0, 1), 0);
        assert_eq!(guard.count(1, 2), 0);
        assert_eq!(guard.count(3, 4), 5);

        for _ in 0..LOOP_LIMIT {
            guard.record_delivery(0, 1);
        }
        assert!(guard.is_paused(0, 1));
        guard.note_human_input(0);
        assert_eq!(guard.count(0, 1), 0);
        assert!(guard.is_paused(0, 1));
    }

    #[test]
    fn resume_unpauses_and_resets() {
        let mut guard = LoopGuard::default();
        for _ in 0..LOOP_LIMIT + 3 {
            guard.record_delivery(0, 1);
        }
        assert!(guard.is_paused(0, 1));
        guard.resume(1, 0);
        assert!(!guard.is_paused(0, 1));
        assert_eq!(guard.count(0, 1), 0);
        guard.record_delivery(0, 1);
        assert!(!guard.is_paused(0, 1));
    }

    #[test]
    fn loop_guard_forgets_removed_pairs_and_sessions() {
        let mut guard = LoopGuard::default();
        for _ in 0..LOOP_LIMIT {
            guard.record_delivery(0, 1);
            guard.record_delivery(0, 2);
            guard.record_delivery(3, 4);
        }
        guard.remove_session(0);
        assert!(!guard.is_paused(0, 1) && !guard.is_paused(0, 2));
        assert!(guard.is_paused(3, 4));
        guard.remove_pair(4, 3);
        assert!(!guard.is_paused(3, 4));
        assert_eq!(guard.count(3, 4), 0);
    }

    // --- readiness ---------------------------------------------------------

    #[test]
    fn ready_only_when_live_idle_and_quiet() {
        use StatusHint::{Idle, Running, Waiting};
        for tool in [ToolKind::ClaudeCode, ToolKind::Codex] {
            assert!(is_ready(tool, Some(Idle), false, None, true));
            assert!(is_ready(
                tool,
                Some(Idle),
                false,
                Some(HUMAN_QUIET_MS),
                true
            ));
            assert!(is_ready(tool, Some(Idle), false, Some(60_000), true));
            assert!(!is_ready(
                tool,
                Some(Idle),
                false,
                Some(HUMAN_QUIET_MS - 1),
                true
            ));
            assert!(!is_ready(tool, Some(Idle), false, Some(0), true));
            assert!(!is_ready(tool, Some(Running), false, None, true));
            assert!(!is_ready(tool, Some(Waiting), false, None, true));
            assert!(!is_ready(tool, None, false, None, true));
            assert!(!is_ready(tool, Some(Idle), false, None, false));
        }
    }

    #[test]
    fn codex_turn_in_progress_blocks_only_codex() {
        use StatusHint::Idle;
        assert!(!is_ready(ToolKind::Codex, Some(Idle), true, None, true));
        assert!(is_ready(ToolKind::ClaudeCode, Some(Idle), true, None, true));
    }
}

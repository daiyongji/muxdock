//! Application composition for owned native Manager execution sessions.
//!
//! The native lifecycle is real; readiness/consumption remain trusted host evidence
//! ports until a tool-specific observer passes acceptance. Post-submit/Stop hooks
//! are separately collected facts; they never grant those permits. Independent
//! Manager startup configures only its fixed-scope MCP; no input or GUI route is
//! granted by its process binding.

use iced::keyboard::{Key, Location, Modifiers, key::Named};
use muxdock_core::manager_dispatch::{ControlStamp, InputPhase};
use muxdock_platform::manager_dispatcher::DispatchError;
use muxdock_platform::manager_native_session::LocalClaudeSession;
use muxdock_platform::manager_receipts::messages::{MessageCollection, MessageIntakeError};
use muxdock_platform::manager_receipts::notifications::{
    NotificationCollection, NotificationError,
};
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;
use std::io;

/// Host composition uses this executable for the scoped stdio service.
///
/// Run on a worker thread: native spawn and PTY setup remain synchronous.
/// This opens a new independent Manager session; it cannot resume an old Run,
/// send a first prompt, or mount a terminal automatically.
pub fn open_manager(
    store: &FileManagerWorkspaces,
    target: &muxdock_platform::manager_native_manager::ManagerSessionTarget,
    size: muxdock_platform::pty::PtySize,
) -> Result<muxdock_platform::manager_native_manager::LocalManagerClaude, DispatchError> {
    let executable = std::env::current_exe().map_err(DispatchError::Encoding)?;
    muxdock_platform::manager_native_manager::LocalManagerClaude::open(
        store,
        target,
        &executable,
        size,
    )
}

/// The held native lifetime and the renderer share one transferred parser.
///
/// This host composition grants no terminal input or automatic UI launch.
/// The main App's session arena and input-handoff routing remain separate work.
pub struct ManagerTerminal {
    pub owner: muxdock_platform::manager_native_manager::LocalManagerClaude,
    pub runtime: std::sync::Arc<crate::session::TerminalRuntime>,
}

pub fn open_manager_terminal(
    store: &FileManagerWorkspaces,
    target: &muxdock_platform::manager_native_manager::ManagerSessionTarget,
    size: muxdock_platform::pty::PtySize,
) -> Result<ManagerTerminal, DispatchError> {
    let owner = open_manager(store, target, size)?;
    let runtime = owner.mount_terminal(manager_terminal_runtime)?;
    Ok(ManagerTerminal { owner, runtime })
}

fn manager_terminal_runtime(
    parser: muxdock_core::vt::VtParser<muxdock_core::vt::shared_screen::SharedScreen>,
) -> std::sync::Arc<crate::session::TerminalRuntime> {
    let runtime = crate::session::TerminalRuntime::from_native_parser(parser);
    runtime.set_screen_semantic_tool(muxdock_core::tool::ToolKind::ClaudeCode);
    if let Ok(mut screen) = runtime.screen().lock() {
        screen.set_bell_notifier(crate::redraw_signal::notify);
    }
    runtime
}

impl muxdock_platform::manager_native_terminal::NativeTerminalOutput
    for crate::session::TerminalRuntime
{
    fn feed_output(&self, bytes: &[u8]) {
        self.feed_native_terminal(bytes);
    }

    fn resize(
        &self,
        size: muxdock_core::vt::ScreenSize,
        resize_pty: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<bool> {
        self.resize_native_terminal(size, resize_pty)
    }
}

/// Save the complete Worker task/reporting packet before any native launch.
/// This returns saved intent only; historical receipts never authorize I/O.
pub fn prepare_worker(
    store: &FileManagerWorkspaces,
    catalog: &muxdock_core::project_catalog::ProjectCatalog,
    request: muxdock_platform::manager_intents::PrepareLocalClaudeIntent,
    receipt_root: &std::path::Path,
) -> Result<
    muxdock_platform::manager_intents::IntentPreparation,
    muxdock_platform::manager_store::ManagerStoreError,
> {
    muxdock_platform::manager_intents::prepare_local_claude_with_receipts(
        store,
        catalog,
        request,
        receipt_root,
    )
}

pub struct NativeCollection {
    pub observations: Result<usize, DispatchError>,
    pub receipts: Result<usize, muxdock_platform::manager_store::ManagerStoreError>,
    pub messages: Result<MessageCollection, MessageIntakeError>,
    pub receipt_notifications: Result<NotificationCollection, NotificationError>,
}

/// Collect every independent lane; one failure cannot discard other valid results.
#[must_use]
pub fn collect(session: &LocalClaudeSession, store: &FileManagerWorkspaces) -> NativeCollection {
    NativeCollection {
        observations: session.collect_observations(store),
        receipts: session.inbox().collect(store),
        messages: session.collect_messages(store),
        receipt_notifications: session.collect_receipt_notifications(store),
    }
}

/// Collect the original Run without rebuilding a native session. Each lane
/// reopens independently so a directory failure never suppresses journal notices.
#[must_use]
pub fn collect_registered(
    store: &FileManagerWorkspaces,
    manager_id: &muxdock_core::manager_workspace::ManagerId,
    run: &muxdock_core::manager::RunRef,
) -> NativeCollection {
    use muxdock_platform::manager_receipts::{NativeReceiptInbox, notifications};
    NativeCollection {
        observations: Err(DispatchError::Blocked(
            "native observations unavailable without the original owned runtime",
        )),
        receipts: NativeReceiptInbox::reopen_registered(store, manager_id, run)
            .and_then(|inbox| inbox.collect(store)),
        messages: NativeReceiptInbox::reopen_registered(store, manager_id, run)
            .map_err(|cause| MessageIntakeError {
                progress: MessageCollection::default(),
                cause,
            })
            .and_then(|inbox| inbox.message_collector().collect(store)),
        receipt_notifications: notifications::collect(store, manager_id, run),
    }
}

pub fn paste(
    session: &LocalClaudeSession,
    store: &FileManagerWorkspaces,
    stamp: &ControlStamp,
    readiness_evidence: &str,
) -> Result<InputPhase, DispatchError> {
    session.paste(store, stamp, readiness_evidence, |text, modes| {
        Ok(crate::terminal_handler::terminal_paste_bytes(
            text,
            modes.bracketed_paste,
            modes.win32_input_mode,
            true,
        ))
    })
}

pub fn submit(
    session: &LocalClaudeSession,
    store: &FileManagerWorkspaces,
    stamp: &ControlStamp,
) -> Result<InputPhase, DispatchError> {
    session.submit(store, stamp, |_| {
        crate::input::key_to_bytes(
            &Key::Named(Named::Enter),
            Modifiers::empty(),
            None,
            false,
            Location::Standard,
        )
        .ok_or_else(|| io::Error::other("Enter has no production encoding"))
    })
}

#[cfg(test)]
#[path = "manager_native_recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
#[path = "manager_native_terminal_tests.rs"]
mod terminal_tests;

//! Browser-target compatibility probe for the existing Live Share core.
//!
//! The build script produces terminal snapshots and one sealed host frame with
//! native Rust code. The same fixtures are then decoded, restored, advanced,
//! and authenticated by tests compiled for both the native host and
//! `wasm32-unknown-unknown`. A small WASM wrapper also drives the real broker
//! control, encrypted bootstrap, terminal continuation, viewer-input, and
//! attachment paths for the local browser lab. This remains a technical
//! validation surface, not a production web client.

use std::{error::Error as StdError, fmt};

use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
use muxdock_share_proto::{
    ids::{ClientId, RoomKey, SessionId},
    output_codec::OutputDecoderV1,
    payload::{RouteMetadataV1, SealedPayloadV1, SenderId, TerminalSeq},
    sealed::{self, Recipient, SequenceTracker},
    snapshot_codec::{SnapshotDescriptorV1, decode_snapshot},
};

const INITIAL_TERMINAL_SEQ: TerminalSeq = TerminalSeq::new(41);
const FINAL_TERMINAL_SEQ: TerminalSeq = TerminalSeq::new(99);
const BROWSER_VIEWER_INPUT: &[u8] = b"browser-viewer-input";

struct EncodedFixture {
    compressed: &'static [u8],
    descriptor: SnapshotDescriptorV1,
}

struct NativeFixture {
    name: &'static str,
    initial: EncodedFixture,
    expected: EncodedFixture,
    suffix: &'static [u8],
    resize: Option<ScreenSize>,
}

include!(concat!(env!("OUT_DIR"), "/native_fixtures.rs"));

#[cfg(target_arch = "wasm32")]
mod browser_joiner;

/// Result of running the compatibility probe in one compilation target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompatibilityReport {
    /// Native terminal fixtures restored and advanced in this target.
    pub snapshot_cases: usize,
    /// A native-produced v7 sealed frame authenticated in this target.
    pub opened_native_frame: bool,
    /// A fresh joiner frame sealed and opened in this target.
    pub sealed_outbound_frame: bool,
}

/// Failure while exercising a native/WASM Live Share compatibility path.
#[derive(Debug)]
pub struct CompatibilityError {
    stage: &'static str,
    detail: String,
}

impl CompatibilityError {
    fn new(stage: &'static str, error: impl fmt::Display) -> Self {
        Self {
            stage,
            detail: error.to_string(),
        }
    }

    fn mismatch(stage: &'static str, detail: impl Into<String>) -> Self {
        Self {
            stage,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for CompatibilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.stage, self.detail)
    }
}

impl StdError for CompatibilityError {}

/// Run the native-fixture terminal and E2EE checks in the current target.
///
/// On `wasm32-unknown-unknown`, the outbound-frame check also proves that the
/// JS/Web Crypto random source required for fresh AEAD nonces is available.
///
/// # Errors
///
/// Returns [`CompatibilityError`] if snapshot decode/import/continuation,
/// native-frame authentication, or fresh outbound-frame encryption diverges.
pub fn verify_compatibility() -> Result<CompatibilityReport, CompatibilityError> {
    verify_native_snapshot_fixtures()?;
    verify_native_sealed_frame()?;
    verify_outbound_sealed_frame()?;
    Ok(CompatibilityReport {
        snapshot_cases: NATIVE_FIXTURES.len(),
        opened_native_frame: true,
        sealed_outbound_frame: true,
    })
}

fn verify_native_snapshot_fixtures() -> Result<(), CompatibilityError> {
    for fixture in NATIVE_FIXTURES {
        let initial = decode_snapshot(fixture.initial.compressed, fixture.initial.descriptor)
            .map_err(|error| CompatibilityError::new("decode native initial snapshot", error))?;
        let (base_terminal_seq, mut restored) =
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(initial).map_err(|error| {
                CompatibilityError::new("import native terminal snapshot", error)
            })?;
        if base_terminal_seq != INITIAL_TERMINAL_SEQ {
            return Err(CompatibilityError::mismatch(
                "import native terminal snapshot",
                format!(
                    "fixture {} restored terminal_seq {}, expected {}",
                    fixture.name,
                    base_terminal_seq.get(),
                    INITIAL_TERMINAL_SEQ.get()
                ),
            ));
        }

        if let Some(size) = fixture.resize {
            restored.sink_mut().resize(size);
        }
        restored.feed(fixture.suffix);
        let actual = restored
            .export_terminal_bootstrap(FINAL_TERMINAL_SEQ)
            .map_err(|error| CompatibilityError::new("export continued terminal", error))?;
        let expected = decode_snapshot(fixture.expected.compressed, fixture.expected.descriptor)
            .map_err(|error| CompatibilityError::new("decode native expected snapshot", error))?;
        if actual != expected {
            return Err(CompatibilityError::mismatch(
                "continue native terminal snapshot",
                format!("fixture {} diverged after resize/output", fixture.name),
            ));
        }
    }
    Ok(())
}

fn verify_native_sealed_frame() -> Result<(), CompatibilityError> {
    let sid = SessionId::from_bytes(NATIVE_SESSION_ID);
    let client_id = ClientId::from_bytes(NATIVE_CLIENT_ID);
    let room_key = RoomKey::from_bytes(NATIVE_ROOM_KEY);
    let envelope = sealed::decode(NATIVE_SEALED_FRAME)
        .map_err(|error| CompatibilityError::new("decode native sealed frame", error))?;
    let mut tracker = SequenceTracker::default();
    let payload = sealed::open(
        &room_key,
        sid,
        Recipient::Joiner(client_id),
        &mut tracker,
        &envelope,
    )
    .map_err(|error| CompatibilityError::new("open native sealed frame", error))?;
    let SealedPayloadV1::HostOutput {
        terminal_seq,
        reset,
        decoded_len,
        bytes,
    } = payload
    else {
        return Err(CompatibilityError::mismatch(
            "open native sealed frame",
            "authenticated payload is not host output",
        ));
    };
    // The native host compresses output (ADR-0257); a fresh decoder must read
    // its first frame.
    let decoded = OutputDecoderV1::awaiting_reset()
        .decode(reset, decoded_len, &bytes)
        .map_err(|error| CompatibilityError::new("decode native host output", error))?;
    if terminal_seq != TerminalSeq::new(77) || decoded != NATIVE_HOST_OUTPUT {
        return Err(CompatibilityError::mismatch(
            "open native sealed frame",
            "authenticated payload did not match the native producer",
        ));
    }
    Ok(())
}

fn verify_outbound_sealed_frame() -> Result<(), CompatibilityError> {
    let sid = SessionId::from_bytes(NATIVE_SESSION_ID);
    let client_id = ClientId::from_bytes(NATIVE_CLIENT_ID);
    let room_key = RoomKey::from_bytes(NATIVE_ROOM_KEY);
    let plaintext_len = u32::try_from(BROWSER_VIEWER_INPUT.len())
        .map_err(|error| CompatibilityError::new("size outbound viewer input", error))?;
    let payload = SealedPayloadV1::ViewerInput {
        bytes: BROWSER_VIEWER_INPUT.to_vec(),
    };
    let envelope = sealed::seal(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::ViewerInput { plaintext_len },
        &payload,
    )
    .map_err(|error| CompatibilityError::new("seal outbound viewer input", error))?;
    let frame = sealed::encode(&envelope)
        .map_err(|error| CompatibilityError::new("encode outbound sealed frame", error))?;
    let decoded = sealed::decode(&frame)
        .map_err(|error| CompatibilityError::new("decode outbound sealed frame", error))?;
    let mut tracker = SequenceTracker::default();
    let opened = sealed::open(&room_key, sid, Recipient::Host, &mut tracker, &decoded)
        .map_err(|error| CompatibilityError::new("open outbound sealed frame", error))?;
    if opened != payload {
        return Err(CompatibilityError::mismatch(
            "open outbound sealed frame",
            "round-tripped joiner payload changed",
        ));
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod native_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn native_producer_and_consumer_are_compatible() {
        let report = verify_compatibility().unwrap();
        assert_eq!(report.snapshot_cases, 4);
        assert!(report.opened_native_frame);
        assert!(report.sealed_outbound_frame);
    }

    #[test]
    fn production_csp_allows_same_origin_wasm_fetch() {
        const SECURITY_HEADERS: &str = include_str!("../web/security-headers.conf");

        assert!(
            SECURITY_HEADERS.contains("connect-src 'self' wss:"),
            "production CSP must allow wasm-bindgen to fetch the same-origin WASM module"
        );
    }

    #[test]
    fn voice_permission_policy_allows_only_this_origin_and_matches_lab() {
        const HEADERS: &str = include_str!("../web/security-headers.conf");
        const LAB: &str = include_str!("bin/web_lab.rs");
        let policy = HEADERS
            .lines()
            .find_map(|line| line.strip_prefix("Permissions-Policy: "))
            .unwrap();
        assert_eq!(
            policy,
            "camera=(), microphone=(self), geolocation=(), payment=(), usb=()"
        );
        assert!(
            LAB.contains(policy),
            "the test server must exercise the production microphone policy"
        );
    }

    #[test]
    fn public_preview_is_full_width_without_lab_evidence() {
        const PREVIEW_HTML: &str = include_str!("../web/index.html");
        const LAB_HTML: &str = include_str!("../web/lab.html");
        const STYLE_CSS: &str = include_str!("../web/style.css");

        assert!(PREVIEW_HTML.contains("class=\"shell preview-shell\""));
        assert!(!PREVIEW_HTML.contains("<aside class=\"evidence\""));
        assert!(LAB_HTML.contains("<aside class=\"evidence\""));
        assert!(STYLE_CSS.contains(".shell.preview-shell"));
        assert!(STYLE_CSS.contains("grid-template-columns: minmax(0, 1fr)"));
    }

    #[test]
    fn public_preview_keeps_status_chrome_compact() {
        const PREVIEW_HTML: &str = include_str!("../web/index.html");
        const STYLE_CSS: &str = include_str!("../web/style.css");

        assert!(PREVIEW_HTML.contains("class=\"topbar preview-topbar\""));
        assert!(PREVIEW_HTML.contains("class=\"preview-session-summary\""));
        assert!(!PREVIEW_HTML.contains("class=\"session-heading\""));
        assert!(STYLE_CSS.contains(".preview-shell .preview-topbar"));
        assert!(STYLE_CSS.contains("grid-template-areas: \"identity metrics git\""));
        assert!(STYLE_CSS.contains("gap: 8px"));
    }

    #[test]
    fn browser_preview_surfaces_live_encrypted_agent_telemetry() {
        const APP_JS: &str = include_str!("../web/app.js");
        const BROWSER_JOINER_RS: &str = include_str!("browser_joiner.rs");
        const PREVIEW_HTML: &str = include_str!("../web/index.html");
        const LAB_HTML: &str = include_str!("../web/lab.html");
        const STYLE_CSS: &str = include_str!("../web/style.css");

        for html in [PREVIEW_HTML, LAB_HTML] {
            assert!(html.contains("id=\"agent-telemetry\""));
            assert!(html.contains("id=\"agent-model\""));
            assert!(html.contains("id=\"agent-effort\""));
            assert!(html.contains("id=\"agent-context-meter\""));
            assert!(html.contains("id=\"agent-quota-five-meter\""));
            assert!(html.contains("id=\"agent-quota-week-meter\""));
        }
        assert!(BROWSER_JOINER_RS.contains("metadata: Option<SessionMetadataV1>"));
        assert!(BROWSER_JOINER_RS.contains("\"metadata\": self.metadata.as_ref()"));
        assert!(
            APP_JS.contains("renderAgentTelemetry(state.metadata ?? null, state.tool ?? \"\")")
        );
        assert!(APP_JS.contains("nonEmptyText(tool).toLowerCase() === \"codex\" ? 12_000 : 0"));
        assert!(APP_JS.contains("subscription?.five_hour_pct"));
        assert!(APP_JS.contains("subscription?.week_pct"));
        assert!(STYLE_CSS.contains(".agent-telemetry"));
        assert!(STYLE_CSS.contains(".context-metric,"));
        assert!(STYLE_CSS.contains("grid-column: 1 / -1"));
    }

    #[test]
    fn browser_terminal_uses_semantic_cells_for_grid_and_color() {
        const APP_JS: &str = include_str!("../web/app.js");
        const BROWSER_JOINER_RS: &str = include_str!("browser_joiner.rs");
        const STYLE_CSS: &str = include_str!("../web/style.css");

        assert!(BROWSER_JOINER_RS.contains("cellRows"));
        assert!(BROWSER_JOINER_RS.contains("terminal_view_cell_rows"));
        assert!(BROWSER_JOINER_RS.contains("cell.width.max(1)"));
        assert!(BROWSER_JOINER_RS.contains("browser_terminal_color(cell.attr.fg)"));
        assert!(APP_JS.contains("function renderTerminalCells(state)"));
        assert!(APP_JS.contains("glyph.style.left"));
        assert!(APP_JS.contains("glyph.style.width"));
        assert!(APP_JS.contains("glyph.textContent ="));
        assert!(!APP_JS.contains("terminal.innerHTML"));
        assert!(APP_JS.contains("#cd3131"));
        assert!(APP_JS.contains("#0dbc79"));
        assert!(APP_JS.contains("#e5e510"));
        assert!(STYLE_CSS.contains("position: absolute"));
        assert!(STYLE_CSS.contains("background: var(--terminal-bg)"));
    }

    #[test]
    fn narrow_terminal_fit_uses_rendered_padding_and_readable_floor() {
        const APP_JS: &str = include_str!("../web/app.js");

        assert!(APP_JS.contains("window.getComputedStyle(terminalViewport)"));
        assert!(APP_JS.contains("NARROW_TERMINAL_MIN_FONT_SIZE = 11"));
        assert!(APP_JS.contains("terminalViewport.clientWidth - horizontalPadding"));
    }

    #[test]
    fn browser_preview_exposes_bounded_scrollback_navigation() {
        const APP_JS: &str = include_str!("../web/app.js");
        const PREVIEW_HTML: &str = include_str!("../web/index.html");
        const LAB_HTML: &str = include_str!("../web/lab.html");

        assert!(APP_JS.contains("joiner.scrollHistoryToLive()"));
        assert!(APP_JS.contains("addEventListener(\"scroll\""));
        assert!(APP_JS.contains("PageUp: () => scrollTerminalHistory"));
        for html in [PREVIEW_HTML, LAB_HTML] {
            assert!(html.contains("id=\"terminal-history-before\""));
            assert!(html.contains("id=\"terminal-history-after\""));
            assert!(html.contains("data-history=\"older\""));
            assert!(html.contains("data-history=\"newer\""));
            assert!(html.contains("data-history=\"live\""));
        }
    }

    /// ADR-0163: one Host output frame per PTY read must not cost one full
    /// grid render; renders coalesce per animation frame and only changed
    /// rows are rebuilt. Behaviour is covered by `tests/terminal_render.test.mjs`.
    #[test]
    fn browser_terminal_coalesces_output_renders_and_rebuilds_only_changed_rows() {
        const APP_JS: &str = include_str!("../web/app.js");

        assert!(APP_JS.contains("function scheduleRender()"));
        assert!(APP_JS.contains("renderFrame = requestAnimationFrame("));
        assert!(APP_JS.contains("case \"render\":\n      scheduleRender();"));
        assert!(APP_JS.contains("case \"session\":\n      scheduleRender();"));
        assert!(APP_JS.contains("cancelAnimationFrame(renderFrame)"));
        assert!(APP_JS.contains("function buildTerminalRow(rowIndex, cells, cols)"));
        assert!(APP_JS.contains("renderedRowKeys[rowIndex] === rowKey"));
        assert!(!APP_JS.contains("case \"render\":\n      renderTerminal();"));
    }
}

#[cfg(all(test, target_arch = "wasm32"))]
mod wasm_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    fn wasm_consumer_matches_native_live_share_core() {
        let report = verify_compatibility().unwrap();
        assert_eq!(report.snapshot_cases, 4);
        assert!(report.opened_native_frame);
        assert!(report.sealed_outbound_frame);
    }
}

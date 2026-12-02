//! xterm conformance integration tests for `muxdock-core::vt`.
//!
//! These exercise only the public API. The point isn't to test any one
//! CSI — the unit tests in `screen.rs` already cover that — it's to catch
//! integration bugs where two spec-correct handlers interact wrong.
//!
//! Translated from `tests/test_conformance.cpp` at commit 0ae5368.

use muxdock_core::vt::{
    Color, CursorStyle, PromptMarkKind, ScreenBuffer, ScreenSize, VtParser, attr_flag,
};

fn driver(cols: u16, rows: u16) -> VtParser<ScreenBuffer> {
    VtParser::new(ScreenBuffer::new(ScreenSize { cols, rows }))
}

fn feed(p: &mut VtParser<ScreenBuffer>, s: &str) {
    p.feed(s.as_bytes());
}

// ---------------------------------------------------------------------------
// vim opens on a file, writes a status line, quits cleanly.
// Captures the alt-screen enter/leave + DECSTBM scroll region + status bar.
// ---------------------------------------------------------------------------
#[test]
fn vim_alt_screen_scroll_region_restores_on_quit() {
    let mut p = driver(20, 5);

    // Simulate some prior shell output so we can verify primary preservation.
    feed(&mut p, "$ vim hello.txt\r\n");
    assert!(!p.sink().on_alt_screen());

    // vim boots: save cursor, switch to alt, hide cursor, set mouse + focus,
    // set scroll region excluding the statusline, move cursor, write "~" markers.
    feed(
        &mut p,
        "\x1b[?1049h\
         \x1b[?25l\
         \x1b[?1000h\x1b[?1006h\
         \x1b[?1004h\
         \x1b[1;4r\
         \x1b[H\
         ~\r\n~\r\n~\r\n~\
         \x1b[5;1H\
         \x1b[7m-- INSERT --\x1b[0m",
    );
    {
        let sb = p.sink();
        assert!(sb.on_alt_screen());
        assert_eq!(sb.scroll_top(), 0);
        assert_eq!(sb.scroll_bottom(), 3);
        assert!(sb.modes().mouse_normal);
        assert!(sb.modes().mouse_sgr_encoding);
        assert!(sb.modes().focus_events);
        assert!(!sb.cursor_visible());
        assert_eq!(sb.row_text(0), "~");
        let r4 = sb.row_text(4);
        assert!(r4.starts_with("-- INSERT --"), "row 4 = {r4:?}");
    }

    // vim quits: reset modes, leave alt, show cursor, reset scroll region.
    feed(
        &mut p,
        "\x1b[?1004l\x1b[?1000l\x1b[?1006l\
         \x1b[r\
         \x1b[?25h\
         \x1b[?1049l",
    );
    let sb = p.sink();
    assert!(!sb.on_alt_screen());
    assert!(!sb.modes().mouse_normal);
    assert!(!sb.modes().focus_events);
    assert!(sb.cursor_visible());
    // Primary content preserved.
    assert_eq!(sb.row_text(0), "$ vim hello.txt");
}

// ---------------------------------------------------------------------------
// htop sets scroll region + uses absolute positioning. Without DECOM
// being honoured this used to paint rows off-by-one.
// ---------------------------------------------------------------------------
#[test]
fn htop_decstbm_absolute_cup() {
    let mut p = driver(20, 6);

    feed(
        &mut p,
        "\x1b[?1049h\
         \x1b[?25l\
         \x1b[2;5r\
         \x1b[1;1H== HTOP ==\
         \x1b[6;1H[F1]Help\
         \x1b[2;1Hinit    pid=1\
         \x1b[3;1Hsystemd pid=456\
         \x1b[4;1Hagentty pid=999\
         \x1b[5;1Hidle    pid=0",
    );

    let sb = p.sink();
    assert_eq!(sb.row_text(0), "== HTOP ==");
    assert_eq!(sb.row_text(1), "init    pid=1");
    assert_eq!(sb.row_text(2), "systemd pid=456");
    assert_eq!(sb.row_text(3), "agentty pid=999");
    assert_eq!(sb.row_text(4), "idle    pid=0");
    assert_eq!(sb.row_text(5), "[F1]Help");
}

// ---------------------------------------------------------------------------
// A real bash prompt with OSC 133 semantic marks + OSC 0 title.
// Exercises the whole "agent boots a shell" path we actually care about.
// ---------------------------------------------------------------------------
#[test]
fn bash_osc133_cluster_title_dsr_reply() {
    use std::sync::{Arc, Mutex};

    let mut p = driver(30, 3);
    let replies: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let r2 = replies.clone();
    #[allow(clippy::unwrap_used)]
    p.sink_mut().set_reply_writer(move |s| {
        r2.lock().unwrap().push_str(s);
    });

    feed(
        &mut p,
        "\x1b]0;user@host: ~\x07\
         \x1b]133;A\x07\
         \x1b[32muser@host\x1b[0m:\
         \x1b[34m~\x1b[0m$ \
         \x1b]133;B\x07\
         echo hi\
         \x1b]133;C\x07\r\n\
         hi\r\n\
         \x1b]133;D;0\x07",
    );
    {
        let sb = p.sink();
        assert_eq!(sb.title(), "user@host: ~");
        let marks = sb.prompt_marks();
        assert_eq!(marks.len(), 4);
        assert_eq!(marks[0].kind, PromptMarkKind::PromptStart);
        assert_eq!(marks[1].kind, PromptMarkKind::CommandStart);
        assert_eq!(marks[2].kind, PromptMarkKind::OutputStart);
        assert_eq!(marks[3].kind, PromptMarkKind::CommandEnd);
        assert_eq!(marks[3].exit_code, Some(0));
        // SGR green on "user".
        assert_eq!(sb.cell(0, 0).attr.fg, Color::Palette(2));
        // After SGR 0 reset.
        assert_eq!(sb.cell(0, 14).attr.fg, Color::default());
    }

    // Probe DSR; verify the reply shape the shell would receive.
    feed(&mut p, "\x1b[6n");
    #[allow(clippy::unwrap_used)]
    let reply = replies.lock().unwrap().clone();
    assert!(reply.starts_with("\x1b["), "reply = {reply:?}");
    assert!(reply.ends_with('R'), "reply = {reply:?}");
}

// ---------------------------------------------------------------------------
// tmux border drawing with DEC Special Graphics + truecolor.
// ---------------------------------------------------------------------------
#[test]
fn tmux_border_dec_graphics_truecolor() {
    let mut p = driver(6, 3);

    feed(
        &mut p,
        "\x1b[38;2;100;200;250m\
         \x1b(0\
         lqqqqk\r\n\
         x\x1b(B hi \x1b(0x\r\n\
         mqqqqj\
         \x1b(B\x1b[0m",
    );

    let sb = p.sink();
    assert_eq!(sb.row_text(0), "┌────┐");
    assert_eq!(sb.row_text(1), "│ hi │");
    assert_eq!(sb.row_text(2), "└────┘");
    assert_eq!(sb.cell(0, 0).attr.fg, Color::Rgb(100, 200, 250));
}

// ---------------------------------------------------------------------------
// Agent output style: wide CJK mixed with ANSI color and OSC 8 hyperlinks.
// This is basically what Claude Code emits when it references a file path.
// ---------------------------------------------------------------------------
#[test]
fn agent_cjk_osc8_link_sgr() {
    let mut p = driver(40, 2);

    feed(
        &mut p,
        "读取文件: \
         \x1b]8;id=f1;file:///c/app/main.cpp\x07\
         \x1b[4mmain.cpp\x1b[24m\
         \x1b]8;;\x07\
          完成",
    );

    let sb = p.sink();
    // Each CJK glyph is 2 cells wide.
    assert_eq!(sb.cell(0, 0).ch, '读');
    assert_eq!(sb.cell(0, 0).width, 2);
    assert_eq!(sb.cell(0, 1).width, 0);
    assert_eq!(sb.cell(0, 2).ch, '取');

    // Hyperlink id applied to "main.cpp" region, not surrounding text.
    assert_eq!(sb.cell(0, 0).link_id, 0);
    let link = sb.cell(0, 10).link_id;
    assert_ne!(link, 0);
    assert!(sb.cell(0, 10).attr.flags & attr_flag::UNDERLINE != 0);
    assert_eq!(sb.hyperlink_uri(link), "file:///c/app/main.cpp");

    // After OSC 8;;\a the link closes; "完成" should carry no link_id.
    let mut trailing_col = 0u16;
    for c in 0..40u16 {
        if sb.cell(0, c).ch == '完' {
            trailing_col = c;
            break;
        }
    }
    assert!(trailing_col > 0);
    assert_eq!(sb.cell(0, trailing_col).link_id, 0);
}

// ---------------------------------------------------------------------------
// Smoke test: every public type listed in the spec re-export is reachable
// from the integration crate. Catches accidental visibility regressions.
// ---------------------------------------------------------------------------
#[test]
fn public_surface_smoke() {
    let _ = ScreenSize { cols: 1, rows: 1 };
    let _ = CursorStyle::default();
    let _ = Color::default();
    let _: u16 = attr_flag::BOLD;
    let _ = PromptMarkKind::PromptStart;
}

# Native terminal fixtures

`codex-inline-0.163-conpty.ansi` is real Windows ConPTY output captured on
2026-10-18 from an isolated Codex 0.163.0 `--no-alt-screen` process at 140 × 40.
The only draft was an `@` reference to `mention-probe.txt` in an owned temporary
workspace. No Enter/model request was sent, and no user session was attached.

The sequence opens Mentions, navigates left, uses Ctrl+B/Ctrl+F, then Ctrl+U.
The native cursor moves from zero-based row 24 to row 7 when the popup closes.
The final footer is row 9. The presentation tests replay these original bytes
through MuxDock's VT parser and verify both states show the caret on row 37
and the footer on row 39, while DSR still returns the original PTY coordinate.

`codex-inline-0.163-conpty-80.ansi` repeats the same isolated experiment at
80 × 40. The path wraps over two composer rows; the caret moves from row 25
to row 7 and the footer is visibly truncated. Both frames still map the caret
to row 37 and preserve the original cursor and full text in the VT buffer.

Set `MUXDOCK_VIEWPORT_ARTIFACT_DIR` for the actual-ConPTY replay test to export
a side-by-side SVG cell-layout preview. This checks the production row map;
it does not replace native GPU, display scaling, or IME acceptance.

//! `muxdock-preview`: file preview (MD / HTML / PDF) — not implemented in v1.
//!
//! Planned: MD via `pulldown-cmark` to iced text; HTML via `wry` (system
//! `WebView2` / `WKWebView`); PDF via `pdfium-render`. v1 leaves this stub
//! so the workspace shape is fixed and adding the feature later requires
//! no structural change.
//! See `docs/superpowers/specs/2026-05-15-rust-iced-rewrite-design.md` §4.5.

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(2 + 2, 4);
    }
}

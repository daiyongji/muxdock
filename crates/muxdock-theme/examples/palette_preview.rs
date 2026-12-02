//! Render the actual built-in tokens for visual review without opening sessions.
use muxdock_theme::{Color, ThemeTokens};

fn css(color: Color) -> String {
    let [red, green, blue] = color.to_rgb8();
    format!("#{red:02x}{green:02x}{blue:02x}")
}

fn card(name: &str, theme: &ThemeTokens) -> String {
    format!(
        r#"<article style="--base:{};--surface:{};--raised:{};--text:{};--secondary:{};--muted:{};--accent:{};--selected:{};--border:{};--input:{};--input-border:{};--green:{};--cyan:{}">
<header><b>MuxDock</b><span>{name}</span><small>● Ready</small></header>
<div class="workspace"><aside><b>项目</b><div class="selected">● muxdock</div><div>Recent</div><div>Settings</div></aside>
<main><div class="output"><small>Codex · gpt-6.1-sol · xhigh</small><p>› 检查输入区和输出区的边界</p><p>已完成检查，工作区状态正常。</p><p class="success">✓ 24 tests passed</p><p class="muted">Finished in 2.1s</p></div>
<div class="input"><b>›</b> 输入下一条消息…<small>Enter 提交 · Shift+Enter 换行</small></div></main></div></article>"#,
        css(theme.bg_base),
        css(theme.bg_surface),
        css(theme.bg_elevated),
        css(theme.text_primary),
        css(theme.text_secondary),
        css(theme.text_muted),
        css(theme.accent),
        css(theme.accent_muted),
        css(theme.border_subtle),
        css(theme.terminal_input_surface()),
        css(theme.terminal_input_border()),
        css(theme.ansi.green),
        css(theme.ansi.cyan),
    )
}

fn main() -> std::io::Result<()> {
    let destination = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "theme-preview.html".into());
    let themes = [
        ("Slate · 蓝灰", muxdock_theme::presets::slate()),
        ("Paper · 纸白", muxdock_theme::presets::paper()),
        ("Dark Plus", muxdock_theme::dark_plus()),
        ("Light Plus", muxdock_theme::light_plus()),
        ("One Dark", muxdock_theme::one_dark()),
        ("Nord", muxdock_theme::nord()),
        ("Dracula", muxdock_theme::dracula()),
        ("Solarized Dark", muxdock_theme::solarized_dark()),
        ("Solarized Light", muxdock_theme::solarized_light()),
        ("Gruvbox", muxdock_theme::gruvbox_dark()),
        ("Monokai", muxdock_theme::monokai()),
    ];
    let mut html = String::from(
        r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>主题与输入边界预览</title><style>
*{box-sizing:border-box}body{margin:0;padding:22px;background:#e7eaf0;color:#253044;font:13px/1.5 system-ui}h1{font-size:18px;margin:0 0 4px}body>p{margin:0 0 18px;color:#59657a}.grid{display:grid;grid-template-columns:repeat(3,1fr);gap:16px}article{overflow:hidden;border:1px solid #aab3c2;border-radius:10px;background:var(--base);color:var(--text);box-shadow:0 5px 16px #24304712}header{display:flex;gap:12px;align-items:center;padding:9px 12px;border-bottom:1px solid var(--border);background:var(--surface);color:var(--secondary)}header b{color:var(--text)}header small{margin-left:auto;color:var(--muted)}.workspace{display:flex;height:252px}aside{flex:0 0 82px;padding:12px 7px;border-right:1px solid var(--border);background:var(--surface);color:var(--secondary);font-size:11px}aside b{font-size:10px;color:var(--muted)}aside div{margin-top:9px;padding:5px;border-radius:5px}.selected{background:var(--selected);color:var(--text)}main{display:flex;flex:1;min-width:0;flex-direction:column;font:11px/1.6 Consolas,monospace}.output{flex:1;padding:15px 12px}.output small,.muted{color:var(--muted)}.output p{margin:10px 0}.success{color:var(--green)}.input{padding:11px 12px;background:var(--input);border-top:1px solid var(--input-border)}.input b{color:var(--accent);margin-right:7px}.input small{display:block;margin-top:8px;color:var(--muted);font-size:9px}</style><h1>主题与输入边界预览</h1><p>基于实际主题 token；输入区保持同色系，通过明暗层次和细分隔线区分。</p><div class="grid">"#,
    );
    for (name, theme) in themes {
        html.push_str(&card(name, &theme));
    }
    html.push_str("</div></html>");
    std::fs::write(destination, html)
}

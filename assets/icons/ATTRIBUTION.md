# Tool icon attribution

The agent-tool icons bundled in this directory are third-party brand
marks, embedded to identify which tool a session/tab is running
(nominative use). The SVG source files are MIT-licensed where noted; the
trademarks and logos themselves remain the property of their respective
owners and are not covered by this project's licence.

| File | Mark | Source | SVG licence |
|------|------|--------|-------------|
| `claude-code.svg` | Claude / Anthropic | [simple-icons](https://github.com/simple-icons/simple-icons) (`claude`) | MIT |
| `codex.svg` | OpenAI Codex | [lobehub/lobe-icons](https://github.com/lobehub/lobe-icons) (`codex`) | MIT |
| `opencode.svg` | OpenCode | [opencode.ai](https://opencode.ai) favicon (background square removed) | — |
| `terminal.svg` | Generic shell (no third-party mark) | this project | project licence |

Notes:
- `claude-code.svg` and `opencode.svg` carry intrinsic brand colours and
  are rendered without recolouring (see `is_brand_coloured` in
  `crates/muxdock-ui/src/tool_icon.rs`). `codex.svg` and `terminal.svg` are
  monochrome and tint to the theme.
- If a brand owner's usage guidelines require a change, replace the SVG
  here; no code change is needed unless the colour policy changes.

## Interface icons

`search.svg`, `folder.svg`, `folder-plus.svg`, `users.svg`, `history.svg`,
`ellipsis.svg`, `plus.svg` and `chevron-right.svg` follow the shapes of the
same-named [Lucide](https://github.com/lucide-icons/lucide) icons (ISC licence,
Copyright (c) Lucide Contributors). `server-plus.svg` is this project's
composition of `host.svg` with a plus mark.

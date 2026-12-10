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

## Brand icons

The marks in `brands/` are the built-in choices for an Agent's session icon
(Settings → Appearance → Session icons, ADR-0294; nominative use). They are
unmodified copies from [lobehub/lobe-icons](https://github.com/lobehub/lobe-icons)
(`@lobehub/icons-static-svg` 1.107.0, MIT licence, Copyright (c) LobeHub).
The trademarks remain the property of their owners.

| File | lobe-icons source |
|------|-------------------|
| `anthropic.svg` | `anthropic` |
| `claude.svg` | `claude-color` |
| `openai.svg` | `openai` |
| `gemini.svg` | `gemini-color` |
| `deepseek.svg` | `deepseek-color` |
| `kimi.svg` | `kimi` |
| `zhipu.svg` | `zhipu-color` |
| `zai.svg` | `zai` |
| `qwen.svg` | `qwen-color` |
| `minimax.svg` | `minimax-color` |
| `doubao.svg` | `doubao-color` |
| `volcengine.svg` | `volcengine-color` |
| `siliconflow.svg` | `siliconcloud-color` |
| `openrouter.svg` | `openrouter` |
| `github-copilot.svg` | `githubcopilot` |
| `bedrock.svg` | `bedrock-color` |
| `vertex-ai.svg` | `vertexai-color` |
| `xai.svg` | `xai` |
| `mistral.svg` | `mistral-color` |
| `ollama.svg` | `ollama` |
| `stepfun.svg` | `stepfun-color` |
| `hunyuan.svg` | `hunyuan-color` |

Monochrome marks (drawn in `currentColor`) tint to the theme; the `-color`
marks keep their colours. `kimi` and `openrouter` use the monochrome variant:
the coloured Kimi mark mixes `currentColor` with a fixed blue, and the
coloured OpenRouter mark is a pale yellow that disappears on light themes.


## Interface icons

`search.svg`, `folder.svg`, `folder-plus.svg`, `users.svg`, `history.svg`,
`ellipsis.svg`, `plus.svg` and `chevron-right.svg` follow the shapes of the
same-named [Lucide](https://github.com/lucide-icons/lucide) icons (ISC licence,
Copyright (c) Lucide Contributors). `server-plus.svg` is this project's
composition of `host.svg` with a plus mark.

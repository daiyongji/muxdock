# MuxDock

An agent-native terminal for Windows and macOS.

MuxDock runs coding agents such as Claude Code, Codex and OpenCode next to
ordinary shells. It knows which agent is working, which project it belongs to,
how much context is left, and whether remote sessions are healthy.

![MuxDock on Windows: the Agent Dock on the left; Claude Code, Codex and a test run in split panes](.github/screenshot.png)

## Features

- **Agent Dock**: one card per session. Running, waiting, errors, context,
  model, Git changes and quota stay up to date on that card.
- **SSH**: reuses your OpenSSH configuration and system credentials. Project,
  agent, Git, usage and live status come back over SSH into the same Dock.
- **Live Share**: share a live local or SSH terminal with end-to-end
  encryption. Collaborators can type, send attachments and open files you
  allow, without receiving host credentials.
- **Layout**: splits, drag and drop, multiple windows, and workspaces that come
  back when you reopen MuxDock.
- **Native rendering**: a GPU terminal built with iced and wgpu, not an
  Electron shell.

## Platforms

| Platform | Support |
|---|---|
| Windows 11 and later, macOS 14 and later | Tier 1 |
| Windows 10 21H2 and later | Tier 2 |
| Linux | Builds and runs for development; no release packages |

## Status

MuxDock is in preview (0.1.x). Installers and release notes are published at
<https://www.muxdock.com>.

## Build

Install Rust stable with [rustup](https://rustup.rs) (edition 2024, MSRV 1.100),
then:

```sh
cargo build --workspace
cargo run -p muxdock
```

- **Windows** needs the MSVC toolchain (Visual Studio Build Tools with the
  Windows SDK). The build links with the bundled `rust-lld` and a static CRT
  (`.cargo/config.toml`).
- **macOS** needs the Xcode Command Line Tools.

SSH features run a small helper on the remote host. A plain `cargo build` does
not produce it, so the build prints a warning and SSH cards lose most of their
stats until you package the helper. See [`CONTRIBUTING.md`](CONTRIBUTING.md#remote-helper).

## Test

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

All three must pass before a change is merged. CI runs them on Windows and
macOS (`.github/workflows/ci.yml`).

## Contributing

Bug reports and design feedback are welcome. See
[`CONTRIBUTING.md`](CONTRIBUTING.md). Please report security problems
privately, as described in [`SECURITY.md`](SECURITY.md).

## License

MuxDock is released under the [MIT License](LICENSE). Notices for the bundled
Rust crates are in
[`packaging/licenses/ThirdPartyNotices.txt`](packaging/licenses/ThirdPartyNotices.txt).
The MuxDock name and icon are covered by [`TRADEMARKS.md`](TRADEMARKS.md).

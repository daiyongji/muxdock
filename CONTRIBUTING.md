# Contributing

Thanks for looking at MuxDock. One person maintains it for now, so bug reports
and design feedback help the most. For a larger code change, open an issue
first so we can agree on the approach. MuxDock is MIT-licensed
([`LICENSE`](LICENSE)), and code contributions are accepted under the same
license.

## Reporting a bug

Please include:

- the MuxDock version and your OS version;
- for rendering problems, your GPU;
- the agent CLI and its version (Claude Code, Codex, OpenCode, ...);
- whether the session was local or over SSH.

## Pull requests

MuxDock is developed in a private repository and published here once per
release. An accepted pull request is applied there and comes back here with
the next release, whose commit credits you with a `Co-authored-by` trailer.
The pull request is then closed with a link to that commit, rather than
merged.

## Toolchain

- Rust stable via [rustup](https://rustup.rs): edition 2024, MSRV 1.100.
- Windows: the MSVC toolchain (Visual Studio Build Tools with the Windows SDK).
- macOS: the Xcode Command Line Tools.
- Linux builds and runs for development; there are no Linux release packages.

```sh
cargo build --workspace
cargo run -p muxdock
```

## Remote helper

SSH features run `muxdock-helper` on the remote host. The `muxdock` binary
embeds one gzipped helper per remote platform from
`target/helpers/<triple>/muxdock-helper.gz`. `cargo build` does not create
these files. When one is missing, the build prints a warning and embeds an
empty placeholder: local features work, but SSH cards for that platform lose
most of their stats.

To package all four helpers (Linux and macOS, x86_64 and aarch64) with
[`cross`](https://github.com/cross-rs/cross) and Docker:

```sh
cargo xtask package
```

Without Docker you can build the x86_64 Linux helper with
[`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild):

```sh
cargo zigbuild --release -p muxdock-helper --target x86_64-unknown-linux-musl
cargo xtask package-helper x86_64-unknown-linux-musl
```

Package the helpers again after you change `PROTOCOL_VERSION` in
`muxdock-helper-proto`. The build refuses a packaged helper that carries a
different protocol version.

## Release builds

Release packages are built by `.github/workflows/release.yml` when a version
tag is pushed. The update packages are signed afterwards, off CI, with a key
that never enters this repository; the public half is
`packaging/updater/public-key.txt`. To check that a download came from this
workflow:

```sh
gh attestation verify MuxDock-<version>-windows-x86_64.msi --repo daiyongji/muxdock
```

## Checks

Run these before you open a pull request. CI runs the same checks on Windows
and macOS for every pull request.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

`cargo nextest run --workspace` is a faster equivalent of `cargo test`. The
repository has no doctests, so it covers the whole suite.

A few tests start real terminals (PTYs) and can fail when the machine is busy.
If one of them fails, run it again on its own before you investigate.

### Third-party notices

If your change adds, removes or updates a third-party crate in `Cargo.lock`,
the test `committed_notices_match_cargo_lock` fails until you regenerate the
notices and commit the result:

```sh
cargo xtask third-party-notices
```

This needs [cargo-about](https://github.com/EmbarkStudios/cargo-about) 0.9.3.
On Windows, install its release binary: `cargo install cargo-about` needs a C
compiler.

## Code conventions

These are checked in review:

- Crate boundaries are module boundaries. Don't add `pub use` shortcuts that
  flatten them.
- `#[cfg(windows)]` and `#[cfg(target_os = "macos")]` belong only in
  `muxdock-platform` and in `muxdock-render::glyph_rasterizer`.
- The lint policy is in the root `Cargo.toml`. Don't override it in a crate
  without a comment that says why.
- Every `TODO` names what it waits for: a milestone (`TODO(N8)`), an open
  question (`TODO(Q6)`) or a GitHub issue (`TODO(#123)`).
- Comments cite design records as `ADR-NNNN`. The maintainer keeps
  those records privately; ask in an issue if one matters for your change.

## Vendored crates

`vendor/` holds patched copies of `iced_winit`, `iced_wgpu`, `cryoglyph` and
`wgpu-hal`, wired in through `[patch.crates-io]` in the root `Cargo.toml`. Each
keeps its upstream license files.

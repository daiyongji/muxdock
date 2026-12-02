# MuxDock browser Live Remote technical lab

This crate is an executable compatibility and browser-integration probe. It is
not a production web client.

The page uses the real protocol-v7 path end to end:

1. a native fixture Host opens a room on an in-process `muxdock-broker`;
2. the browser sends the strict Join control frame over a real WebSocket;
3. Rust/WASM parses the invite, authenticates sealed frames, restores the
   semantic terminal snapshot, and emits the encrypted snapshot ACK;
4. browser text and shortcut keys are sealed as `ViewerInput`;
5. selected, dropped, or pasted files are chunked under Host credit and sealed
   through the existing attachment routes; and
6. the native Host verifies the attachment digest and returns a staged test
   reference while echoing terminal input as ordered encrypted `HostOutput`.

The broker remains content-blind. The room key stays in the page URL fragment.

## Run locally

From the workspace root:

```text
cargo build -p muxdock-web-core --lib --target wasm32-unknown-unknown
wasm-bindgen target/wasm32-unknown-unknown/debug/muxdock_web_core.wasm \
  --target web \
  --out-dir crates/muxdock-web-core/web/pkg
cargo run -p muxdock-web-core --features web-lab --bin web_lab
```

Open the printed `WEB_LAB_URL`. The page reports five independent checks and
accepts desktop keyboard, IME text, a touch shortcut row, file/photo pickers,
desktop drop, and clipboard file/image items. Text and image-rich clipboard
content prefers the text; image-only paste becomes an attachment. The 100 MiB
per-file limit and Host-issued attachment credit are the same as native Live
Share. Its responsive layout uses the Visual Viewport height and safe-area
insets. Android-phone and iPad viewing plus English/Chinese input passed manual
acceptance on 2026-08-22; attachment picker acceptance and iPhone and
Android-tablet checks remain follow-ups.

Enter stays outside the horizontally scrollable shortcut group so it remains
visible while browsing the other keys. Esc and up/down precede the remaining
shortcuts and history controls. Real-phone shortcut acceptance remains pending.
Rotation investigation and layout changes are deferred until the reported
phone's automatic rotation can be verified independently.

Both the public Preview and lab render the latest authenticated Agent telemetry
from encrypted SessionInfo: target/project, model, effort, git, context usage,
and five-hour/weekly subscription quota. The browser does not poll those
sources itself; later Host metadata replaces the card in place.

Terminal output is rendered from the restored ScreenBuffer cells rather than
from proportional browser text flow. Canonical columns and one/two-cell widths
keep mixed Chinese/ASCII tables aligned, while foreground/background ANSI,
xterm-256, RGB truecolor, and SGR styles survive the WASM-to-DOM handoff.
Characters are inserted with textContent only. Default and ANSI-16 colors use
MuxDock's shipped Dark+ palette; a custom Host theme's first 16 entries are not
part of protocol v7, while extended and RGB colors remain exact.

The lab also prints `WEB_PREVIEW_URL`, which serves the production HTML against
the same disposable fixture room. Use it to verify that public wording and
behavior work without enabling lab-only browser event reports.

For a non-sensitive real-device probe on a trusted LAN, keep the broker on a
real `wss://` endpoint and expose only the fixture page:

```text
set MUXDOCK_WEB_LAB_BROKER_URL=wss://broker.example.com/ws
set MUXDOCK_WEB_LAB_LISTEN=0.0.0.0:0
set MUXDOCK_WEB_LAB_PUBLIC_HOST=192.168.1.20
cargo run -p muxdock-web-core --features web-lab --bin web_lab
```

The external broker URL is validated under the production transport policy;
plain `ws://` remains loopback-only. The printed LAN page itself is HTTP and is
therefore suitable only for a disposable fixture room on a trusted network.
A production web Joiner must serve its code and invite-bearing page over HTTPS.

Generated wasm-bindgen output under `web/pkg/` is intentionally ignored.

## Build the static Preview

Run the browser input and message-order regression tests before packaging:

```text
node --test crates/muxdock-web-core/tests/*.test.mjs
```

These exercise the actual connection/message handlers with delayed binary
reads, interleaved control frames, reconnects, and decoder failures. Binary
WebSocket messages use ArrayBuffer and are decoded synchronously so sealed
frames reach WASM in arrival order.

`cargo xtask package-web` builds an optimized WASM module, runs the
Cargo.lock-matched `wasm-bindgen` CLI, and assembles the production page under
`target/web-joiner/`. The output includes `security-headers.conf`; apply those
headers at the HTTPS static host rather than serving that file as page content.

The public `index.html` is separate from `lab.html`. Both use the same
JavaScript and Rust/WASM Joiner, but only the lab document enables diagnostic
event POSTs. Neither page changes the canonical invite or broker protocol.

To exercise host-mode-aware Escape, set `MUXDOCK_WEB_LAB_WIN32_ESCAPE=1`
before starting the lab. Its authenticated snapshot enables mode 9001 and
it confirms a correctly encoded Escape while ignoring a bare Escape byte.
Without that flag, Escape is accepted silently so connection status can be
checked without requiring terminal output.

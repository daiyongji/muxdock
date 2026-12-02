# Security

## Reporting a vulnerability

Please report security problems privately, not in a public issue. Use GitHub's
private vulnerability reporting: open the repository's **Security** tab and
choose **Report a vulnerability**, or go to
<https://github.com/daiyongji/muxdock/security/advisories/new>.

Please include:

- the MuxDock version and your OS;
- what an attacker can do, and what they need first (for example a Live Share
  invite, a position on the network, or control of an SSH host);
- steps to reproduce, or a proof of concept.

One person maintains MuxDock, so a reply can take a few days. Please keep the
details private until a release with the fix is out. We will agree on a
disclosure date with you, and credit you in the release notes if you want.

## Supported versions

MuxDock is in preview (0.1.x). Only the latest release gets security fixes, so
please check that the problem still exists there before you report it.

## Scope

In scope:

- the desktop app, including terminal emulation, clickable paths and file
  handling;
- the helper that MuxDock installs and runs on SSH hosts;
- Live Share and shared projects: the relay, the project Host, the browser
  viewer, and their end-to-end encryption;
- updates: the update manifest, its signature check, and the installers.

Report these to their own projects instead:

- problems in the agents MuxDock runs (Claude Code, Codex, OpenCode) or in
  OpenSSH;
- problems in third-party crates, unless MuxDock uses them in an unsafe way.
  If you are not sure, report it here.

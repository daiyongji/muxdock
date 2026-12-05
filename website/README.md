# MuxDock Website

Official landing page for MuxDock, the agent-native terminal for Windows and macOS.

The English site is the default at `/`; the complete Chinese version lives at
`/zh/`. Pages live in two route groups, `app/(en)` and `app/(zh)`, each with
its own root layout so `<html lang>` matches the page (ADR-0277). Every page
builds its title, description, canonical URL, hreflang alternates (with
`x-default`) and social cards through `pageMetadata` in `app/site.ts`. The
build also emits `robots.txt` and a bilingual `sitemap.xml`, and the home
pages carry schema.org `SoftwareApplication`, `WebSite` and `FAQPage` data.

## Release notes

`/changelog/` and `/zh/changelog/` render `app/release-notes.json`. After
writing a release's `docs/release/notes-vX.Y.Z.md` (English list, then Chinese
list), refresh it in the private repository and commit the JSON:

```sh
npm run import-notes
```

## Development

```sh
npm install
npm run dev
```

## Verification

```sh
npm run build
node --test tests/rendered-html.test.mjs
```

The default canonical URL is `https://www.muxdock.com`. Override it at build time
with `NEXT_PUBLIC_SITE_URL` when deploying to another domain.

The production bundle is emitted to `out/` as static files. Upload that
directory to any ordinary Nginx, Caddy, object-storage, or CDN-backed website;
no OpenAI Sites repository or runtime is involved.

## Release preparation

The release command is safe by default: it builds, runs the rendered-HTML and
release-script tests, lints, and creates a content-addressed archive under the
ignored `.deploy/` directory. It does not contact production.

```sh
npm run release
```

Until application packages exist, the download routes deliberately show that
downloads are pending. For a real application release, copy
`deploy/downloads.example.json`, replace every URL, byte size, and SHA-256 with
the verified artifact values, then build the website release with it. The
maintainer's release script normally generates this file instead of requiring
a manual edit:

```sh
npm run release -- --download-manifest deploy/downloads.json
```

Stable manifests require all three v0.1 install targets: Windows x86-64 MSI,
macOS Apple-silicon DMG, and macOS Intel DMG. Preview manifests may expose a
verified partial set. Either channel may add the optional
`windows-x86_64-portable` ZIP. Either channel accepts an artifact's verified
native state as `signed` or `unsigned`; updater-channel artifacts separately
require cargo-packager `.sig` files. Every URL must use HTTPS. A bad or
incomplete manifest fails the build instead of emitting invalid download links.
Production publication also refuses `NODE_TLS_REJECT_UNAUTHORIZED=0`; configure
a trusted CA instead of disabling certificate verification.

## Beta builds

`/beta/` and `/zh/beta/` offer a build from `main` between releases (ADR-0238).
Write a beta manifest beside the Portable ZIP:

```json
{
  "version": "0.1.33",
  "commit": "c83e993",
  "publishedAt": "2026-11-27T03:31:34Z",
  "highlights": { "en": ["…"], "zh": ["…"] },
  "artifacts": {
    "windows-x86_64-portable": {
      "url": "https://www.muxdock.com/releases/beta/c83e993/MuxDock-0.1.33-beta-c83e993-windows-x86_64-portable.zip",
      "sha256": "…",
      "size": 35845534,
      "signature": "unsigned",
      "sourcePath": "MuxDock-0.1.33-beta-c83e993-windows-x86_64-portable.zip"
    }
  }
}
```

Publish it together with the current stable manifest, its `sourcePath` lines
removed so the existing release files are only verified. Run it from
PowerShell: the Windows `tar` handles drive-letter paths, Git Bash's does not.

```sh
npm run release -- --download-manifest downloads-vX.Y.Z.json --beta-manifest beta.json --publish --host <user@host> --remote-sudo
```

`--beta-manifest` refuses to run without `--download-manifest`, because the
stable downloads would otherwise be rebuilt as pending. A beta never touches
the updater channels. Omit `--beta-manifest` to take the page back to "no beta".

## Production target

The official site is served from `www.muxdock.com`. Its immutable releases live
under `/opt/muxdock/website/releases/` on the production host, with
`/opt/muxdock/website/current` pointing at the active release. The Caddy site
block is tracked in `deploy/Caddyfile.www.muxdock.com`. Desktop artifacts and
channel objects persist separately under `public-releases/` and
`public-channels/`; active site releases expose them through `releases` and
`channels` symlinks.

Publishing is an explicit second mode. Configure an SSH host alias (preferred)
or pass `user@host`; the script checks the current public pages, Live Share
health, the Caddy/Broker PID snapshot, and the byte size plus SHA-256 of every
artifact URL before upload. It verifies the uploaded archive checksum,
extracts into a new immutable release directory, validates all four HTML
routes, normalizes directories to `0755` and files to `0644`, and atomically
switches the `current` symlink. The final public HTML
must exactly match the local release. The script never reloads Caddy or
restarts Broker.

```sh
npm run release -- --download-manifest deploy/downloads.json \
  --publish --host muxdock-prod --remote-sudo
```

For an updater-enabled desktop release, pass both generated manifests. Native
platform signing is optional; this stages the updater archives and adjacent
`.sig` files but leaves the stable channel unchanged:

```sh
npm run release -- --download-manifest <downloads.json> \
  --update-manifest <latest.json> --publish --host muxdock-prod
```

After smoke acceptance, the channel-only mode re-verifies those public files
and atomically promotes the exact candidate:

```sh
npm run release -- --update-manifest <latest.json> \
  --publish --promote-channel --host muxdock-prod
```

Use `--remote-sudo` only when the dedicated website root is owned by root; it
requires passwordless `sudo -n` for the activation command and leaves the
uploaded archive owned by the SSH account until activation cleans it up.

Use `npm run release -- --help` for alternate roots and non-production health
overrides. If post-activation HTTP verification fails, the script reports an
error and leaves both the new immutable release and the prior release intact;
rollback remains an explicit operator action.

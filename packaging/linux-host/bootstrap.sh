#!/bin/sh
# Self-contained download entry point. No second remote script is fetched.
muxdock_install() {
set -eu
umask 077
if ! command -v python3 >/dev/null 2>&1; then
    printf '%s\n' 'MuxDock Host installation requires Python 3.11 or newer; Rust is not required.' >&2
    exit 1
fi
if ! python3 -I -c 'import sys; raise SystemExit(sys.version_info < (3, 11))'; then
    printf '%s\n' 'MuxDock Host installation requires Python 3.11 or newer; Rust is not required.' >&2
    exit 1
fi
exec python3 -I - "$@" <<'MUXDOCK_HOST_BOOTSTRAP_PY'
"""Download, verify and install a precompiled Linux Host release."""
from __future__ import annotations

import argparse
import gzip
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import platform
import re
import ssl
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib

DEFAULT_BASE_URL = "https://www.muxdock.com"
TARGETS = ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl")
FILES = frozenset(("muxdock-host", "muxdock-session-runner", "install.sh", "installer.py", "VERSION"))
FLAG_OPTIONS = frozenset(("--init", "--enable", "--start", "--update", "--maintenance", "--check"))
VALUE_OPTIONS = frozenset(("--state-dir", "--broker", "--root", "--web-url", "--claude", "--codex", "--opencode", "--tool-path"))
MAX_MANIFEST_BYTES = 128 * 1024
MAX_DOWNLOAD_BYTES = 256 * 1024 * 1024
MAX_UNPACKED_BYTES = 512 * 1024 * 1024
MAX_TAR_OVERHEAD = 1024 * 1024
MAX_SCRIPT_BYTES = 4 * 1024 * 1024
BLOCK = 64 * 1024
READ_TIMEOUT_SECONDS = 30
DOWNLOAD_DEADLINE_SECONDS = 600
VERSION_PATTERN = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+-host\.[0-9]+\Z")


class BootstrapError(Exception):
    """A safe, user-facing bootstrap failure without credentials or tracebacks."""


def require_version(value: object) -> str:
    if not isinstance(value, str) or len(value) > 64 or not VERSION_PATTERN.fullmatch(value):
        raise BootstrapError("Invalid Host version; expected a release such as v0.1.14-host.1.")
    return value


def architecture(machine: str | None = None) -> str:
    machine = platform.machine() if machine is None else machine
    aliases = {"x86_64": TARGETS[0], "amd64": TARGETS[0], "aarch64": TARGETS[1], "arm64": TARGETS[1]}
    target = aliases.get(machine.lower())
    if target is None:
        raise BootstrapError(f"Unsupported architecture {machine!r}; Linux x86_64/amd64 and aarch64/arm64 are supported.")
    return target


def require_runtime() -> None:
    if sys.version_info < (3, 11):
        raise BootstrapError("Python 3.11 or newer is required; Rust is not required.")
    if sys.platform != "linux":
        raise BootstrapError("This installer is for Linux Server Host only.")
    if os.geteuid() == 0:
        raise BootstrapError("Run as the dedicated non-root service account. This installer does not use sudo.")


def base_url(value: str) -> str:
    try:
        parsed = urllib.parse.urlsplit(value)
        hostname = parsed.hostname
        _ = parsed.port
        try:
            loopback = hostname == "localhost" or ipaddress.ip_address(hostname or "").is_loopback
        except ValueError:
            loopback = False
        decoded_path = urllib.parse.unquote(parsed.path)
        if (len(value) > 2048 or not hostname or parsed.username is not None or parsed.password is not None
                or parsed.query or parsed.fragment or "?" in value or "#" in value
                or any(char.isspace() or ord(char) < 32 for char in value)
                or "\\" in decoded_path or "\0" in decoded_path
                or any(part in (".", "..") for part in decoded_path.split("/"))
                or (parsed.scheme != "https" and not (parsed.scheme == "http" and loopback))):
            raise ValueError()
        return value.rstrip("/")
    except (ValueError, UnicodeError):
        raise BootstrapError("--base-url must be HTTPS without credentials/query/fragment; HTTP loopback is allowed only for local tests.") from None


def options(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="install-host.sh", allow_abbrev=False,
        description="Install precompiled Linux MuxDock Host binaries with Python 3.11+; no Rust toolchain is required. Default: install files only; no init, enable or start.",
        epilog="Installer options are forwarded explicitly: --init --broker URL --root DIR, --state-dir DIR, --tool-path DIR, --claude/--codex/--opencode FILE, --web-url URL, --check, --enable, --start, --update --maintenance. After installation use muxdock-hostctl for local management.",
    )
    parser.add_argument("--version", help="pin an immutable release, e.g. v0.1.14-host.1; default: latest preview")
    parser.add_argument("--base-url", default=DEFAULT_BASE_URL, help="HTTPS download origin/prefix for a self-hosted mirror")
    parser.add_argument("--dry-run", action="store_true", help="download and verify, then ask the verified installer to print its plan only")
    parsed, remaining = parser.parse_known_args(argv)
    if remaining[:1] == ["--"]:
        remaining = remaining[1:]
    index = 0
    while index < len(remaining):
        argument = remaining[index]
        name, equals, value = argument.partition("=")
        if name in FLAG_OPTIONS and not equals:
            index += 1
        elif name in VALUE_OPTIONS:
            if equals:
                if not value:
                    parser.error(f"{name} requires a value")
                index += 1
            elif index + 1 < len(remaining) and not remaining[index + 1].startswith("--"):
                index += 2
            else:
                parser.error(f"{name} requires a value")
        else:
            # In particular, --bin-dir (including abbreviations) must never
            # override the verified archive. The existing installer owns paths.
            parser.error("Unsupported installer argument. Use --help; binary sources are managed by this bootstrap.")
    parsed.forwarded = remaining
    parsed.base_url = base_url(parsed.base_url)
    if parsed.version is not None:
        require_version(parsed.version)
    return parsed


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise BootstrapError("Download redirect refused. Use the final HTTPS mirror address with --base-url.")


def open_download(url: str):
    opener = urllib.request.build_opener(NoRedirect(), urllib.request.HTTPSHandler(context=ssl.create_default_context()))
    request = urllib.request.Request(url, headers={"User-Agent": "MuxDock-Host-Bootstrap/1", "Accept-Encoding": "identity"})
    try:
        response = opener.open(request, timeout=READ_TIMEOUT_SECONDS)
        if response.status != 200 or response.geturl() != url:
            response.close()
            raise BootstrapError("The release server returned an unexpected response.")
        if response.headers.get("Content-Encoding", "identity").lower() != "identity":
            response.close()
            raise BootstrapError("The release server must send original, untransformed artifact bytes.")
        return response
    except urllib.error.HTTPError as error:
        raise BootstrapError(f"Release download returned HTTP {error.code}; check the requested version and mirror.") from None
    except (urllib.error.URLError, UnicodeError, http.client.HTTPException):
        raise BootstrapError("Release download failed; check the network, mirror and TLS certificates.") from None


def response_chunks(response, maximum: int, expected: int | None = None):
    length = response.headers.get("Content-Length")
    if length is not None:
        if not length.isascii() or not length.isdecimal():
            raise BootstrapError("The release server returned an invalid download size.")
        if int(length) > maximum or (expected is not None and int(length) != expected):
            raise BootstrapError("Download size does not match the release manifest or exceeds its limit.")
    deadline = time.monotonic() + DOWNLOAD_DEADLINE_SECONDS
    total = 0
    while True:
        if time.monotonic() > deadline:
            raise BootstrapError("Release download exceeded its time limit.")
        # HTTPResponse.read1 returns after one underlying read, so a server
        # trickling bytes cannot hide the overall deadline inside read(BLOCK).
        chunk = response.read1(min(BLOCK, maximum - total + 1))
        if not chunk:
            break
        total += len(chunk)
        if total > maximum or (expected is not None and total > expected):
            raise BootstrapError("Downloaded bytes exceed the declared artifact size.")
        yield chunk
    if expected is not None and total != expected:
        raise BootstrapError("Downloaded size does not match the release manifest.")


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise BootstrapError("Release manifest contains duplicate fields.")
        result[key] = value
    return result


def validate_manifest(manifest: object, pinned: str | None) -> dict:
    if not isinstance(manifest, dict) or set(manifest) != {"schema", "version", "artifacts"}:
        raise BootstrapError("Release manifest must contain exactly schema, version and artifacts.")
    if type(manifest["schema"]) is not int or manifest["schema"] != 1:
        raise BootstrapError("Unsupported release manifest schema.")
    version = require_version(manifest["version"])
    if pinned is not None and version != pinned:
        raise BootstrapError("Release manifest version does not match the requested pinned version.")
    artifacts = manifest["artifacts"]
    if not isinstance(artifacts, dict) or set(artifacts) != set(TARGETS):
        raise BootstrapError("Release manifest must contain both supported Linux architectures.")
    for target, artifact in artifacts.items():
        if not isinstance(artifact, dict) or set(artifact) != {"file", "sha256", "size"}:
            raise BootstrapError("Invalid artifact metadata in release manifest.")
        expected = f"muxdock-host-{version}-{target}.tar.gz"
        if artifact["file"] != expected:
            raise BootstrapError("Artifact filename must be the expected release basename, not a path or URL.")
        if not isinstance(artifact["sha256"], str) or not re.fullmatch(r"[0-9a-fA-F]{64}", artifact["sha256"]):
            raise BootstrapError("Artifact SHA-256 is invalid.")
        if type(artifact["size"]) is not int or not 0 < artifact["size"] <= MAX_DOWNLOAD_BYTES:
            raise BootstrapError("Artifact size is invalid or exceeds the download limit.")
    return manifest


def fetch_manifest(base: str, pinned: str | None) -> dict:
    relative = f"host/releases/{pinned}/manifest.json" if pinned else "host/channels/preview/latest.json"
    with open_download(f"{base}/{relative}") as response:
        raw = b"".join(response_chunks(response, MAX_MANIFEST_BYTES))
    try:
        manifest = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    except (UnicodeError, ValueError, RecursionError):
        raise BootstrapError("Release manifest is not valid bounded UTF-8 JSON.") from None
    return validate_manifest(manifest, pinned)


def fetch_artifact(base: str, manifest: dict, target: str, destination: Path) -> None:
    artifact = manifest["artifacts"][target]
    url = f"{base}/host/releases/{manifest['version']}/{artifact['file']}"
    digest = hashlib.sha256()
    with open_download(url) as response, destination.open("xb") as output:
        for chunk in response_chunks(response, MAX_DOWNLOAD_BYTES, artifact["size"]):
            digest.update(chunk)
            output.write(chunk)
        output.flush()
        os.fsync(output.fileno())
    if digest.hexdigest() != artifact["sha256"].lower():
        raise BootstrapError("Artifact SHA-256 mismatch. Nothing was installed or executed.")


class TarReader:
    def __init__(self, source):
        self.source = source
        self.total = 0

    def read(self, count: int) -> bytes:
        remaining = MAX_UNPACKED_BYTES + MAX_TAR_OVERHEAD - self.total
        data = self.source.read(min(count, remaining + 1))
        self.total += len(data)
        if self.total > MAX_UNPACKED_BYTES + MAX_TAR_OVERHEAD:
            raise BootstrapError("Archive exceeds the decompressed-size limit.")
        return data

    def exact(self, count: int) -> bytes:
        data = self.read(count)
        if len(data) != count:
            raise BootstrapError("Archive is truncated.")
        return data


def unpack_archive(archive: Path, destination: Path, version: str) -> None:
    destination.mkdir(mode=0o700)
    seen = set()
    total_files = 0
    with gzip.open(archive, "rb") as compressed:
        reader = TarReader(compressed)
        while True:
            header = reader.exact(512)
            if header == bytes(512):
                if reader.exact(512) != bytes(512):
                    raise BootstrapError("Archive has an invalid end marker.")
                end_padding = 1024
                while remaining := reader.read(BLOCK):
                    end_padding += len(remaining)
                    if end_padding > MAX_TAR_OVERHEAD:
                        raise BootstrapError("Archive has excessive end padding.")
                    if any(remaining):
                        raise BootstrapError("Archive contains data after its end marker.")
                break
            try:
                member = tarfile.TarInfo.frombuf(header, "utf-8", "strict")
            except (tarfile.HeaderError, UnicodeError, ValueError):
                raise BootstrapError("Archive contains an invalid tar header.") from None
            # Parse one fixed header ourselves. TarFile iteration would process
            # PAX/GNU extension sizes before application limits can inspect them.
            if member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE) or member.linkname:
                raise BootstrapError("Archive must contain only five ordinary files; links, extensions and special files are forbidden.")
            if member.name not in FILES:
                raise BootstrapError("Archive contains an unexpected path; only the five top-level release files are allowed.")
            if member.name in seen:
                raise BootstrapError("Archive contains a duplicate filename.")
            limit = 128 if member.name == "VERSION" else MAX_SCRIPT_BYTES if member.name in ("install.sh", "installer.py") else MAX_UNPACKED_BYTES
            total_files += member.size
            if member.size <= 0 or member.size > limit or total_files > MAX_UNPACKED_BYTES:
                raise BootstrapError("Archive file sizes exceed the extraction limit.")
            seen.add(member.name)
            target = destination / member.name
            with target.open("xb") as output:
                remaining = member.size
                while remaining:
                    piece = reader.exact(min(remaining, BLOCK))
                    output.write(piece)
                    remaining -= len(piece)
            target.chmod(0o700 if member.name in ("muxdock-host", "muxdock-session-runner") else 0o600)
            padding = (-member.size) % 512
            if padding and any(reader.exact(padding)):
                raise BootstrapError("Archive contains invalid file padding.")
    if seen != FILES:
        raise BootstrapError("Archive is missing required release files.")
    try:
        archived_version = (destination / "VERSION").read_text(encoding="ascii").strip()
    except UnicodeError:
        raise BootstrapError("Archive VERSION is invalid.") from None
    if archived_version != version:
        raise BootstrapError("Archive VERSION does not match its release manifest. Nothing was executed.")


def bootstrap(parsed: argparse.Namespace) -> int:
    target = architecture()
    manifest = fetch_manifest(parsed.base_url, parsed.version)
    print(f"MuxDock Host {manifest['version']} for {target}: downloading verified precompiled binaries.", flush=True)
    with tempfile.TemporaryDirectory(prefix="muxdock-host-bootstrap-") as temporary:
        directory = Path(temporary)
        archive = directory / "release.tar.gz"
        package = directory / "package"
        fetch_artifact(parsed.base_url, manifest, target, archive)
        unpack_archive(archive, package, manifest["version"])
        command = [sys.executable, "-I", str(package / "installer.py")]
        if "--check" not in parsed.forwarded:
            command.extend(["--bin-dir", str(package)])
        command.extend(parsed.forwarded)
        if parsed.dry_run:
            command.append("--dry-run")
        # Only this manifest-verified local script executes. Its existing
        # explicit init/start and drained-upgrade gates remain authoritative.
        result = subprocess.run(command, check=False)
        if result.returncode:
            raise BootstrapError("The verified installer did not complete; see its error above. Existing installation and maintenance rules were not bypassed.")
    print("Verified release processed. No service is started unless --start was explicitly supplied.")
    return 0


def main(argv: list[str] | None = None) -> int:
    try:
        parsed = options(argv)
        require_runtime()
        os.umask(0o077)
        return bootstrap(parsed)
    except (BootstrapError, OSError, EOFError, http.client.HTTPException, zlib.error) as error:
        print(f"MuxDock Host installation stopped: {error}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("MuxDock Host installation interrupted; temporary files were removed.", file=sys.stderr)
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
MUXDOCK_HOST_BOOTSTRAP_PY
}
{ muxdock_install "$@"; }

#!/usr/bin/env python3
"""Install the Linux user Host without elevation or implicit service changes."""
from __future__ import annotations

import argparse
import datetime
import filecmp
import json
import os
from pathlib import Path
import pwd
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
from urllib.parse import urlsplit

UNIT = "muxdock-host.service"
BINARIES = ("muxdock-host", "muxdock-session-runner")


def fail(message: str) -> None:
    raise RuntimeError(message)


def absolute_path(value: str | Path) -> Path:
    path = Path(value)
    if not path.is_absolute() or ".." in path.parts or any(ord(char) < 32 for char in str(path)):
        fail("Paths must be absolute, with no parent traversal or control characters.")
    for ancestor in (path, *path.parents):
        if ancestor.is_symlink():
            fail(f"Refusing a symlink in installation path: {ancestor}")
    return path


def private_directory(path: Path) -> None:
    absolute_path(path)
    if not path.parent.exists():
        private_directory(path.parent)
    path.mkdir(mode=0o700, exist_ok=True)
    if not path.is_dir() or path.stat().st_uid != os.getuid():
        fail(f"Directory must be owned by the service account: {path}")
    path.chmod(0o700)


def atomic_bytes(path: Path, content: bytes, mode: int) -> None:
    private_directory(path.parent)
    if path.exists() and not path.is_file():
        fail(f"Refusing a non-file destination: {path}")
    absolute_path(path)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".muxdock-install-", delete=False) as stream:
            temporary = Path(stream.name)
            os.fchmod(stream.fileno(), mode)
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        temporary = None
        descriptor = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def systemd_quote(value: str | Path, *, command: bool = False) -> str:
    value = str(value)
    if any(ord(char) < 32 for char in value):
        fail("Control characters cannot be used in service paths.")
    value = value.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%")
    if command:
        value = value.replace("$", "$$")
    return f'"{value}"'


def systemd_file_path(value: str | Path) -> str:
    # EnvironmentFile= takes the rest of the line as a path and does not remove
    # quotes; systemd 255 ignores a quoted path as "not absolute". Only
    # specifiers are expanded there, so escape "%" and nothing else.
    value = str(value)
    if any(ord(char) < 32 for char in value) or not value.startswith("/") or value != value.strip() or value.endswith("\\"):
        fail("Service file paths must be absolute, without control characters or surrounding spaces.")
    return value.replace("%", "%%")


def render_unit(service_home: Path, state_dir: Path) -> str:
    executable = service_home / ".local/bin/muxdock-host"
    environment = service_home / ".config/muxdock-host/environment"
    return f"""[Unit]
Description=MuxDock shared project controller
StartLimitIntervalSec=60
StartLimitBurst=3

[Service]
Type=simple
ExecStart={systemd_quote(executable, command=True)} serve --state-dir {systemd_quote(state_dir, command=True)}
WorkingDirectory=%h
Environment={systemd_quote('HOME=' + str(service_home))}
EnvironmentFile={systemd_file_path(environment)}
UMask=0077
NoNewPrivileges=yes
Restart=on-failure
RestartSec=5
TimeoutStopSec=20
KillMode=control-group
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=default.target
"""


def render_environment(service_home: Path, tool_paths: list[Path]) -> str:
    paths = [*tool_paths, service_home / ".local/bin", Path("/usr/local/bin"), Path("/usr/bin"), Path("/bin")]
    value = ":".join(str(path) for path in paths)
    if any(":" in str(path) for path in paths) or any(ord(char) < 32 for char in value) or '"' in value or "\\" in value:
        fail("Tool PATH entries cannot contain quotes, backslashes or control characters.")
    return '# Owner-only environment for the controller. Configure provider secrets in config.toml [tools.env].\nPATH="' + value + '"\n'


def management_files(service_home: Path) -> list[tuple[Path, bytes, int]]:
    """Retain management commands after the downloaded archive is removed."""
    library = service_home / ".local/lib/muxdock-host"
    source = Path(__file__).resolve().parent
    wrapper = '#!/bin/sh\nexec bash ' + shlex.quote(str(library / "install.sh")) + ' "$@"\n'
    return [
        (library / name, (source / name).read_text(encoding="utf-8").replace("\r\n", "\n").encode(), 0o600)
        for name in ("install.sh", "installer.py")
    ] + [(service_home / ".local/bin/muxdock-hostctl", wrapper.encode(), 0o700)]


def run(command: list[str], *, capture: bool = False, check: bool = True, env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(command, check=check, text=True, capture_output=capture, env=env)


def init_search_path(environment_path: Path) -> str:
    """PATH for tool discovery during init: the controller's own PATH first.

    A non-interactive `ssh host 'curl … | bash'` does not read ~/.profile, so
    ~/.local/bin and --tool-path directories are missing from the installing
    shell. The service environment file already lists them, and it is the PATH
    the controller will run with.
    """
    service = ""
    try:
        for line in environment_path.read_text().splitlines():
            key, separator, value = line.strip().partition("=")
            if separator and key == "PATH":
                service = value.strip().strip('"')
    except OSError:
        pass
    return os.pathsep.join(part for part in (service, os.environ.get("PATH", "")) if part)


def linger_enabled(username: str) -> bool:
    result = run(["loginctl", "show-user", username, "--property=Linger", "--value"], capture=True, check=False)
    return result.returncode == 0 and result.stdout.strip() == "yes"


def manager_available() -> bool:
    # Never print the user manager's potentially sensitive environment.
    result = run(["systemctl", "--user", "show-environment"], capture=True, check=False)
    return result.returncode == 0


def load_private_json(path: Path) -> dict:
    absolute_path(path)
    if not path.is_file() or path.stat().st_size > 32 * 1024 * 1024:
        fail("Initialized Host state is absent or exceeds its size limit.")
    metadata = path.stat()
    if metadata.st_uid != os.getuid() or stat.S_IMODE(metadata.st_mode) & 0o077:
        fail(f"State must be owned by the service account with mode 0600: {path}")
    with path.open("rb") as stream:
        return json.load(stream)


def safe_url(value: str, secure: str, local: str) -> None:
    parsed = urlsplit(value)
    loopback = parsed.hostname in ("127.0.0.1", "localhost", "::1")
    if len(value) > 2048 or not parsed.hostname or parsed.username or parsed.password or parsed.query or parsed.fragment:
        fail("Endpoint must not contain credentials, query parameters or a fragment.")
    if parsed.scheme != secure and not (parsed.scheme == local and loopback):
        fail("Remote endpoints require TLS; plaintext is allowed only on loopback.")


def tool_program(value: Path) -> Path:
    # Provider CLIs are usually links (npm entry points, ~/.local/bin/claude,
    # ~/.local/bin/codex) that their updaters move to each new version before
    # deleting the old one. Keep the administrator's link so updates keep
    # working; only check that it currently leads to an executable.
    if not value.is_absolute() or ".." in value.parts or any(ord(char) < 32 for char in str(value)):
        fail("Provider programs must use absolute paths without parent traversal.")
    try:
        resolved = value.resolve(strict=True)
    except (OSError, RuntimeError):
        fail("An explicitly selected provider program does not exist.")
    if not resolved.is_file() or not os.access(resolved, os.X_OK):
        fail("An explicitly selected provider program is not executable.")
    return value


def validate_ready(state_dir: Path, installed_runner: Path) -> None:
    if state_dir.exists() and (state_dir.stat().st_uid != os.getuid() or stat.S_IMODE(state_dir.stat().st_mode) & 0o077):
        fail("Host state directory must belong to the service account with mode 0700.")
    state = load_private_json(state_dir / "state.json")
    if state.get("version") != 1 or len(state.get("host_secret", [])) != 32:
        fail("Host state has an unsupported format.")
    config_path = absolute_path(state_dir / "config.toml")
    metadata = config_path.stat()
    if metadata.st_uid != os.getuid() or stat.S_IMODE(metadata.st_mode) & 0o077:
        fail("config.toml must be owned by the service account with mode 0600.")
    with config_path.open("rb") as stream:
        config = tomllib.load(stream)
    safe_url(config["broker_url"], "wss", "ws")
    safe_url(config["web_url"], "https", "http")
    if config.get("development_runner", False):
        fail("Production user service requires development_runner = false.")
    if Path(config["runner_executable"]) != installed_runner:
        fail("runner_executable must point to the installed ~/.local/bin/muxdock-session-runner.")
    if not installed_runner.is_file() or not os.access(installed_runner, os.X_OK):
        fail("Installed runner is missing or not executable.")
    roots = config.get("allowed_roots", [])
    if not roots or any(not Path(root).is_absolute() or not Path(root).is_dir() for root in roots):
        fail("Configure existing absolute allowed_roots before enabling the service.")
    tools = config.get("tools", [])
    if not tools:
        fail("Configure at least one provider tool before enabling the service.")
    for tool in tools:
        program = Path(tool["program"])
        if not program.is_absolute() or not program.is_file() or not os.access(program, os.X_OK):
            fail(f"Configured {tool.get('tool', 'provider')} tool is not executable. Install it or remove its unused config entry.")


def require_maintenance(state_dir: Path, targets: list[Path]) -> None:
    if not manager_available():
        fail("Cannot verify the user service state; updates require a reachable user systemd manager.")
    if load_private_json(state_dir / "state.json").get("draining") is not True:
        fail("Enable maintenance (pause new sessions) in the management page before updating.")
    result = run(["systemctl", "--user", "is-active", UNIT], capture=True, check=False)
    if result.stdout.strip() not in ("inactive", "failed", "unknown"):
        fail("Stop the controller explicitly after draining before updating its binaries.")
    runners = run(["systemctl", "--user", "list-units", "muxdock-session-*.service", "--state=active,activating,deactivating", "--no-legend", "--no-pager"], capture=True)
    if runners.stdout.strip():
        fail("Active session runner services remain. Wait for or explicitly stop their sessions before updating.")
    expected = {str(path) for path in targets}
    for process in Path("/proc").iterdir():
        if not process.name.isdigit():
            continue
        try:
            executable = os.readlink(process / "exe").removesuffix(" (deleted)")
            if executable in expected:
                fail("An installed binary is still running outside the controller service; keep it intact until maintenance completes.")
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue


def arguments(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, help="directory containing the two compiled Linux binaries")
    parser.add_argument("--state-dir", type=Path, help="absolute Host state directory; default ~/.local/share/muxdock-host")
    parser.add_argument("--init", action="store_true", help="initialize fresh state and print its private management invitation")
    parser.add_argument("--broker")
    parser.add_argument("--root", type=Path)
    parser.add_argument("--web-url")
    for tool in ("claude", "codex", "opencode"):
        parser.add_argument(f"--{tool}", type=Path)
    parser.add_argument("--tool-path", type=Path, action="append", default=[], help="explicit Node/tool binary directory for a NEW service environment file")
    parser.add_argument("--enable", action="store_true", help="explicitly enable the ready controller at user-manager startup")
    parser.add_argument("--start", action="store_true", help="explicitly start the ready controller")
    parser.add_argument("--update", action="store_true", help="allow replacement of installed binaries/unit after maintenance checks")
    parser.add_argument("--maintenance", action="store_true", help="acknowledge a planned, drained update; never stops any process")
    parser.add_argument("--check", action="store_true", help="read-only configuration and linger checks")
    parser.add_argument("--dry-run", action="store_true", help="validate the installation plan without changing files or services")
    return parser.parse_args(argv)


def install(args: argparse.Namespace, service_home: Path, username: str) -> None:
    service_home = absolute_path(service_home)
    state_dir = absolute_path(args.state_dir or service_home / ".local/share/muxdock-host")
    bin_dir = absolute_path(service_home / ".local/bin")
    unit_path = absolute_path(service_home / ".config/systemd/user" / UNIT)
    environment_path = absolute_path(service_home / ".config/muxdock-host/environment")
    for path in args.tool_path:
        absolute_path(path)
        if not path.is_dir():
            fail("Each --tool-path must be an existing directory.")
    if args.maintenance and not args.update:
        fail("--maintenance is only meaningful together with --update.")
    if args.init:
        if not args.broker or not args.root:
            fail("--init requires --broker and --root.")
        safe_url(args.broker, "wss", "ws")
        if args.web_url:
            safe_url(args.web_url, "https", "http")
        absolute_path(args.root)
        if not args.root.is_dir():
            fail("--root must name an existing directory.")
        if (state_dir / "state.json").exists() or (state_dir / "config.toml").exists():
            fail("Existing Host configuration was preserved; --init only accepts fresh state.")
        for tool in ("claude", "codex", "opencode"):
            if getattr(args, tool):
                setattr(args, tool, tool_program(getattr(args, tool)))
    elif any((args.broker, args.root, args.web_url, args.claude, args.codex, args.opencode)):
        fail("Initialization options require --init. Edit existing config.toml explicitly.")
    if args.check:
        if args.bin_dir or args.init or args.enable or args.start or args.update:
            fail("--check is read-only and cannot be combined with installation or activation.")
        validate_ready(state_dir, bin_dir / "muxdock-session-runner")
        if not manager_available() or not linger_enabled(username):
            fail("Configuration is ready, but the user manager or linger is not ready.")
        print("Host configuration, user manager and linger are ready. No changes made.")
        return

    writes: list[tuple[Path, bytes, int]] = []
    for name in BINARIES:
        destination = absolute_path(bin_dir / name)
        if args.bin_dir:
            source = absolute_path(args.bin_dir / name)
            if not source.is_file() or not os.access(source, os.X_OK):
                fail(f"Source binary is missing or not executable: {name}")
            if not destination.exists() or not filecmp.cmp(source, destination, shallow=False):
                writes.append((destination, source.read_bytes(), 0o700))
        elif not destination.is_file():
            fail("Supply --bin-dir for the initial installation.")
    for destination, content, mode in management_files(service_home):
        absolute_path(destination)
        if not destination.exists() or destination.read_bytes() != content:
            writes.append((destination, content, mode))
    unit = render_unit(service_home, state_dir).encode()
    if not unit_path.exists() or unit_path.read_bytes() != unit:
        writes.append((unit_path, unit, 0o600))
    if not environment_path.exists():
        writes.append((environment_path, render_environment(service_home, args.tool_path).encode(), 0o600))
    elif args.tool_path:
        fail("Existing service environment was preserved. Edit its PATH explicitly rather than overriding it with --tool-path.")
    replacements = [destination for destination, _, _ in writes if destination.exists()]
    if replacements and not (args.update and args.maintenance):
        fail("Installed files differ. Existing binaries/unit were preserved; use a planned --update --maintenance after draining.")
    if replacements:
        require_maintenance(state_dir, [bin_dir / name for name in BINARIES])
    if args.dry_run:
        for destination, _, mode in writes:
            print(f"Would install mode {mode:04o}: {destination}")
        if args.init:
            print("Would initialize fresh Host state; the management invitation is only generated during explicit --init.")
        if args.enable or args.start:
            print("Would validate initialized configuration, user manager and linger before explicit activation.")
        print("Dry run complete. No files, services, processes or system settings changed.")
        return

    if replacements:
        private_directory(state_dir / "updates")
        stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ-")
        backup = Path(tempfile.mkdtemp(prefix=stamp, dir=state_dir / "updates"))
        backup_paths = {*(bin_dir / name for name in BINARIES), unit_path, *replacements}
        for destination in sorted(path for path in backup_paths if path.is_file()):
            atomic_bytes(backup / destination.name, destination.read_bytes(), stat.S_IMODE(destination.stat().st_mode))
        print(f"Previous installed files preserved in {backup}")
    for destination, content, mode in writes:
        atomic_bytes(destination, content, mode)
    if args.init:
        command = [str(bin_dir / "muxdock-host"), "init", "--state-dir", str(state_dir), "--broker", args.broker,
                   "--root", str(args.root), "--runner", str(bin_dir / "muxdock-session-runner")]
        if args.web_url:
            command.extend(["--web-url", args.web_url])
        for tool in ("claude", "codex", "opencode"):
            value = getattr(args, tool)
            if value:
                command.extend([f"--{tool}", str(value)])
        # Explicit init is the sole operation that prints a secret.
        run(command, env={**os.environ, "PATH": init_search_path(environment_path)})
    lingering = linger_enabled(username)
    if not lingering:
        print("Linger is not enabled. Ask the system administrator to run:")
        print("  " + shlex.join(["sudo", "loginctl", "enable-linger", username]))
        print("This installer does not run sudo or change system-wide login settings.")
    if args.enable or args.start:
        validate_ready(state_dir, bin_dir / "muxdock-session-runner")
        if not manager_available() or not lingering:
            fail("Activation was not performed. Prepare the user manager and linger, then retry --enable/--start.")
        run(["systemctl", "--user", "daemon-reload"])
        if args.enable:
            run(["systemctl", "--user", "enable", UNIT])
        if args.start:
            run(["systemctl", "--user", "start", UNIT])
    print(f"Installed controller: {bin_dir / 'muxdock-host'}")
    print(f"Host state: {state_dir}")
    print(f"Manage installation: {bin_dir / 'muxdock-hostctl'} --help")
    if not args.enable and not args.start:
        print("No service was enabled or started. Review config.toml and the service environment before activation.")


def main() -> int:
    try:
        os.umask(0o077)
        if sys.platform != "linux" or os.geteuid() == 0:
            fail("Run this installer on Linux as the dedicated, non-root service account.")
        for command in ("systemctl", "loginctl", "systemd-run"):
            if shutil.which(command) is None:
                fail(f"Required systemd tool is unavailable: {command}")
        account = pwd.getpwuid(os.getuid())
        install(arguments(), Path(account.pw_dir), account.pw_name)
        return 0
    except (RuntimeError, OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        print(f"Installation stopped: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

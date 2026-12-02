#!/usr/bin/env python3
"""Stage both immutable Linux Host archives and a separate preview manifest.

This does not build binaries, execute them, contact the website, publish a
channel, or use the desktop updater/signing pipeline. Requires Python 3.11+.
"""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys
import tarfile
import tempfile


TARGETS = {
    "x86_64-unknown-linux-musl": 62,
    "aarch64-unknown-linux-musl": 183,
}
BINARIES = ("muxdock-host", "muxdock-session-runner")
MEMBERS = (*BINARIES, "install.sh", "installer.py", "VERSION")
VERSION_PATTERN = re.compile(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)-host\.[1-9][0-9]*\Z")
MAX_BINARY_BYTES = 1024 * 1024 * 1024
MAX_SCRIPT_BYTES = 4 * 1024 * 1024
HAS_POSIX_MODE = os.name != "nt"


class PackageError(RuntimeError):
    """Invalid release inputs or an immutable-output conflict."""


def safe_path(value: Path | str) -> Path:
    path = Path(os.path.abspath(value))
    for candidate in (path, *path.parents):
        try:
            metadata = candidate.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(metadata.st_mode) or getattr(metadata, "st_file_attributes", 0) & 0x400:
            raise PackageError(f"Refusing a symlink/reparse point: {candidate}")
    return path


def regular_file(path: Path, maximum: int) -> os.stat_result:
    path = safe_path(path)
    metadata = path.lstat()
    if not stat.S_ISREG(metadata.st_mode) or not 0 < metadata.st_size <= maximum:
        raise PackageError(f"Expected a nonempty bounded regular file: {path}")
    return metadata


def signature(metadata: os.stat_result) -> tuple[int, ...]:
    # Windows path stat may expose creation time as ctime while fstat exposes
    # change time. Birth time is stable across both APIs; mtime/size/identity
    # still detect replacement or writes during a packaging pass.
    change_marker = metadata.st_ctime_ns if os.name != "nt" else getattr(metadata, "st_birthtime_ns", 0)
    return (metadata.st_dev, metadata.st_ino, metadata.st_mode, metadata.st_size,
            metadata.st_mtime_ns, change_marker)


def open_binary(stack: ExitStack, path: Path, machine: int):
    before = regular_file(path, MAX_BINARY_BYTES)
    # Windows cross-build output does not carry meaningful POSIX execute bits.
    # Its ELF entry/segments are checked below; every archived binary is 0755.
    if HAS_POSIX_MODE and not before.st_mode & 0o111:
        raise PackageError(f"Binary has no executable permission: {path}")
    stream = stack.enter_context(path.open("rb"))
    if signature(os.fstat(stream.fileno())) != signature(before):
        raise PackageError(f"Input changed while opening: {path}")
    validate_elf(stream, machine, before.st_size, path.name)
    stream.seek(0)
    return stream, before


def validate_elf(stream, expected_machine: int, size: int, label: str) -> None:
    """Check an ELF64 static executable, without executing either architecture."""
    header = stream.read(64)
    if len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01":
        raise PackageError(f"Expected a little-endian ELF64 executable, not a Windows executable: {label}")
    (kind, machine, version, entry, program_offset, _sections, _flags, header_size,
     program_size, program_count, _section_size, _section_count, _strings) = struct.unpack("<HHIQQQIHHHHHH", header[16:])
    if machine != expected_machine:
        raise PackageError(f"ELF architecture mismatch for {label}: expected {expected_machine}, found {machine}")
    if kind not in (2, 3) or version != 1 or entry == 0 or header_size != 64:
        raise PackageError(f"ELF is not an executable/PIE with an entry point: {label}")
    if program_size != 56 or not 1 <= program_count <= 128 or program_offset < 64 or program_offset + program_count * program_size > size:
        raise PackageError(f"Invalid or truncated ELF program headers: {label}")
    executable_entry = False
    for index in range(program_count):
        stream.seek(program_offset + index * program_size)
        program = stream.read(program_size)
        if len(program) != program_size:
            raise PackageError(f"Truncated ELF program header: {label}")
        segment, flags, offset, address, _physical, file_size, memory_size, _align = struct.unpack("<IIQQQQQQ", program)
        if segment == 3:
            raise PackageError(f"Expected a static musl-target binary without PT_INTERP: {label}")
        if segment == 1:
            if file_size > memory_size or offset + file_size > size or address + memory_size > 2 ** 64:
                raise PackageError(f"Invalid or truncated ELF load segment: {label}")
            executable_entry |= bool(flags & 1 and address <= entry < address + file_size)
    if not executable_entry:
        raise PackageError(f"ELF entry point is not inside an executable PT_LOAD segment: {label}")


def normalized_script(path: Path) -> bytes:
    before = regular_file(path, MAX_SCRIPT_BYTES)
    content = path.read_bytes()
    if signature(path.stat()) != signature(before):
        raise PackageError(f"Installer source changed while reading: {path}")
    try:
        text = content.decode("utf-8-sig").replace("\r\n", "\n").replace("\r", "\n")
    except UnicodeError as error:
        raise PackageError(f"Installer must be UTF-8: {path}") from error
    if "\x00" in text:
        raise PackageError(f"Installer contains a NUL byte: {path}")
    if path.name == "install.sh" and not text.startswith(("#!/usr/bin/env bash\n", "#!/bin/bash\n")):
        raise PackageError("install.sh must start with a Bash shebang")
    if path.name == "installer.py":
        try:
            compile(text, path.name, "exec")
        except SyntaxError as error:
            raise PackageError("installer.py does not parse as Python") from error
    return (text.rstrip("\n") + "\n").encode("utf-8")


def archive_entry(name: str, size: int) -> tarfile.TarInfo:
    item = tarfile.TarInfo(name)
    item.type = tarfile.REGTYPE
    item.size = size
    item.mode = 0o755 if name in (*BINARIES, "install.sh") else 0o644
    item.uid = item.gid = item.mtime = 0
    item.uname = item.gname = ""
    return item


def write_archive(destination: Path, sources: dict[str, Path], machine: int,
                  scripts: dict[str, bytes], version: str) -> None:
    with ExitStack() as stack:
        binaries = {name: open_binary(stack, sources[name], machine) for name in BINARIES}
        with destination.open("wb") as raw:
            # Suppress both filesystem timestamps and gzip's source filename.
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, compresslevel=9, mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode="w|", format=tarfile.USTAR_FORMAT) as archive:
                    for name in MEMBERS:
                        if name in binaries:
                            stream, before = binaries[name]
                            archive.addfile(archive_entry(name, before.st_size), stream)
                        else:
                            content = (version + "\n").encode("ascii") if name == "VERSION" else scripts[name]
                            archive.addfile(archive_entry(name, len(content)), io.BytesIO(content))
            raw.flush()
            os.fsync(raw.fileno())
        for name, (stream, before) in binaries.items():
            if signature(os.fstat(stream.fileno())) != signature(before) or signature(sources[name].stat()) != signature(before):
                raise PackageError(f"Binary changed while packaging: {sources[name]}")
    destination.chmod(0o644)


def digest_file(path: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as stream:
        while block := stream.read(1024 * 1024):
            digest.update(block)
            size += len(block)
    return digest.hexdigest(), size


def identical_release(existing: Path, staged: Path) -> bool:
    safe_path(existing)
    if not existing.is_dir() or {path.name for path in existing.iterdir()} != {path.name for path in staged.iterdir()}:
        return False
    for expected in staged.iterdir():
        actual = existing / expected.name
        regular_file(actual, MAX_BINARY_BYTES * 3)
        if digest_file(actual) != digest_file(expected):
            return False
    return True


def write_preview_pointer(path: Path, content: bytes) -> None:
    safe_path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        regular_file(path, MAX_SCRIPT_BYTES)
        if path.read_bytes() == content:
            return
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".host-preview-", delete=False) as stream:
            temporary = Path(stream.name)
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        temporary.chmod(0o644)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def package_release(version: str, x86_64_bin_dir: Path, aarch64_bin_dir: Path,
                    output_dir: Path, *, installer_dir: Path | None = None) -> Path:
    if len(version) > 64 or not VERSION_PATTERN.fullmatch(version):
        raise PackageError("Version must be vMAJOR.MINOR.PATCH-host.N with a positive Host revision")
    directories = dict(zip(TARGETS, (safe_path(x86_64_bin_dir), safe_path(aarch64_bin_dir)), strict=True))
    scripts_root = safe_path(installer_dir if installer_dir is not None else Path(__file__).parent)
    scripts = {name: normalized_script(scripts_root / name) for name in ("install.sh", "installer.py")}
    sources = {target: {name: directory / name for name in BINARIES} for target, directory in directories.items()}
    # Validate BOTH complete architectures before creating output or a candidate channel.
    with ExitStack() as stack:
        for target, machine in TARGETS.items():
            for path in sources[target].values():
                open_binary(stack, path, machine)
    output = safe_path(output_dir)
    output.mkdir(parents=True, exist_ok=True)
    release = safe_path(output / "releases" / version)
    preview = safe_path(output / "channels" / "preview" / "latest.json")
    with tempfile.TemporaryDirectory(prefix=".muxdock-host-package-", dir=output) as temporary:
        staged = Path(temporary) / version
        staged.mkdir(mode=0o755)
        staged.chmod(0o755)
        manifest = {"schema": 1, "version": version, "artifacts": {}}
        for target, machine in TARGETS.items():
            filename = f"muxdock-host-{version}-{target}.tar.gz"
            write_archive(staged / filename, sources[target], machine, scripts, version)
            sha256, size = digest_file(staged / filename)
            manifest["artifacts"][target] = {"file": filename, "sha256": sha256, "size": size}
        manifest_bytes = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")
        (staged / "manifest.json").write_bytes(manifest_bytes)
        entries = sorted(manifest["artifacts"].values(), key=lambda artifact: artifact["file"])
        (staged / "SHA256SUMS").write_bytes("".join(f"{item['sha256']}  {item['file']}\n" for item in entries).encode("ascii"))
        for path in staged.iterdir():
            path.chmod(0o644)
        release.parent.mkdir(parents=True, exist_ok=True)
        if release.exists():
            if not identical_release(release, staged):
                raise PackageError(f"Immutable release already exists with different or incomplete contents: {release}")
        else:
            try:
                # Same-filesystem directory rename publishes the complete version together.
                os.rename(staged, release)
            except OSError:
                if not release.exists() or not identical_release(release, staged):
                    raise PackageError(f"Cannot publish immutable release without replacing existing contents: {release}") from None
        # This is a LOCAL staging pointer. Website activation/promotion is a separate publisher operation.
        write_preview_pointer(preview, manifest_bytes)
    return release / "manifest.json"


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--x86_64-bin-dir", type=Path, required=True)
    parser.add_argument("--aarch64-bin-dir", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True, help="Local staging root corresponding to website/public/host")
    return parser.parse_args(argv)


def main(argv=None) -> int:
    if sys.version_info < (3, 11):
        print("Host packaging requires Python 3.11 or newer.", file=sys.stderr)
        return 1
    args = arguments(argv)
    try:
        manifest = package_release(args.version, args.x86_64_bin_dir, args.aarch64_bin_dir, args.output_dir)
    except (PackageError, OSError) as error:
        print(f"Host packaging failed: {error}", file=sys.stderr)
        return 1
    print(manifest)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

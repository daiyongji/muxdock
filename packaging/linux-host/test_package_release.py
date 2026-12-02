"""Package format tests using deliberately FAKE ELF headers, never real binaries.

These fixtures validate packaging/validation behavior, not CPU execution,
linking, provider behavior, Linux compatibility or release acceptance.
"""
import contextlib
import gzip
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("host_packager", Path(__file__).with_name("package_release.py"))
packager = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packager)


def fake_elf(machine, *, kind=2, flags=5, entry=0x400078, segment=1):
    """A structural ELF test fixture; its payload is text, NOT machine code."""
    payload = b"FAKE ELF TEST FIXTURE - DO NOT EXECUTE\n"
    ident = b"\x7fELF\x02\x01\x01" + bytes(9)
    size = 64 + 56 + len(payload)
    header = struct.pack("<HHIQQQIHHHHHH", kind, machine, 1, entry, 64, 0, 0, 64, 56, 1, 0, 0, 0)
    program = struct.pack("<IIQQQQQQ", segment, flags, 0, 0x400000, 0, size, size, 0x1000)
    return ident + header + program + payload


class PackageReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="muxdock-host-package-test-")
        self.root = Path(self.temporary.name).resolve()
        self.x64 = self.root / "x64 binaries"
        self.arm64 = self.root / "arm64 binaries"
        self.scripts = self.root / "installer sources"
        self.output = self.root / "host staging"
        self.version = "v0.1.14-host.1"
        for directory, machine in ((self.x64, 62), (self.arm64, 183)):
            directory.mkdir()
            for name in packager.BINARIES:
                path = directory / name
                path.write_bytes(fake_elf(machine))
                path.chmod(0o755)
        self.scripts.mkdir()
        (self.scripts / "install.sh").write_bytes(b"#!/usr/bin/env bash\r\nset -euo pipefail\r\n# fake installer\r\n")
        (self.scripts / "installer.py").write_bytes(b"#!/usr/bin/env python3\r\n# fake installer\r\npass\r\n")

    def tearDown(self):
        self.temporary.cleanup()

    def package(self, *, version=None, output=None):
        return packager.package_release(version or self.version, self.x64, self.arm64,
                                         output or self.output, installer_dir=self.scripts)

    def test_manifest_archives_and_strict_ustar_members_match_public_contract(self):
        manifest_path = self.package()
        manifest_bytes = manifest_path.read_bytes()
        manifest = json.loads(manifest_bytes)
        self.assertEqual(set(manifest), {"schema", "version", "artifacts"})
        self.assertEqual(manifest["schema"], 1)
        self.assertEqual(manifest["version"], self.version)
        self.assertEqual(set(manifest["artifacts"]), set(packager.TARGETS))
        self.assertEqual((self.output / "channels/preview/latest.json").read_bytes(), manifest_bytes)
        expected_sums = []
        for target, machine in packager.TARGETS.items():
            artifact = manifest["artifacts"][target]
            self.assertEqual(set(artifact), {"file", "sha256", "size"})
            self.assertEqual(artifact["file"], f"muxdock-host-{self.version}-{target}.tar.gz")
            compressed = (manifest_path.parent / artifact["file"]).read_bytes()
            self.assertEqual(artifact["size"], len(compressed))
            self.assertEqual(artifact["sha256"], hashlib.sha256(compressed).hexdigest())
            expected_sums.append(f"{artifact['sha256']}  {artifact['file']}\n")
            self.assertEqual(compressed[3] & 8, 0, "gzip must not retain source filename")
            self.assertEqual(int.from_bytes(compressed[4:8], "little"), 0)
            raw = gzip.decompress(compressed)
            names = []
            offset = 0
            # Model the bootstrap's plain 512-byte parser. PAX/GNU extended
            # headers and directory/symlink members must not be needed.
            while raw[offset:offset + 512] != bytes(512):
                header = raw[offset:offset + 512]
                self.assertEqual(len(header), 512)
                self.assertEqual(header[257:265], b"ustar\x0000")
                self.assertEqual(header[156:157], b"0")
                names.append(header[:100].split(b"\0", 1)[0].decode("ascii"))
                size = int(header[124:136].rstrip(b"\0 "), 8)
                offset += 512 + ((size + 511) // 512) * 512
            self.assertEqual(names, list(packager.MEMBERS))
            with tarfile.open(fileobj=io.BytesIO(compressed), mode="r:gz") as archive:
                self.assertEqual(archive.getnames(), list(packager.MEMBERS))
                for entry in archive:
                    self.assertTrue(entry.isfile())
                    self.assertEqual((entry.mtime, entry.uid, entry.gid, entry.uname, entry.gname), (0, 0, 0, "", ""))
                    self.assertFalse(entry.pax_headers)
                    content = archive.extractfile(entry).read()
                    if entry.name in packager.BINARIES:
                        self.assertEqual(entry.mode, 0o755)
                        self.assertEqual(struct.unpack_from("<H", content, 18)[0], machine)
                    else:
                        self.assertNotIn(b"\r", content)
                    if entry.name == "VERSION":
                        self.assertEqual(content, (self.version + "\n").encode("ascii"))
        self.assertEqual((manifest_path.parent / "SHA256SUMS").read_text(encoding="ascii"), "".join(sorted(expected_sums, key=lambda line: line.split("  ")[1])))

    def test_archive_is_reproducible_across_source_mtime_and_newline_changes(self):
        first = self.package()
        for directory in (self.x64, self.arm64):
            for path in directory.iterdir():
                os.utime(path, (123456789, 987654321))
        for path in self.scripts.iterdir():
            path.write_bytes(path.read_bytes().replace(b"\r\n", b"\n"))
        second = self.package(output=self.root / "another staging directory")
        for path in first.parent.iterdir():
            self.assertEqual(path.read_bytes(), (second.parent / path.name).read_bytes())

    def test_identical_release_reuses_existing_bytes_without_modifying_timestamps(self):
        manifest = self.package()
        timestamps = {path.name: path.stat().st_mtime_ns for path in manifest.parent.iterdir()}
        self.assertEqual(self.package(), manifest)
        self.assertEqual(timestamps, {path.name: path.stat().st_mtime_ns for path in manifest.parent.iterdir()})

    def test_different_immutable_release_is_rejected_before_preview_changes(self):
        manifest = self.package()
        original = {path.name: path.read_bytes() for path in manifest.parent.iterdir()}
        latest = (self.output / "channels/preview/latest.json").read_bytes()
        with (self.x64 / "muxdock-host").open("ab") as stream:
            stream.write(b"changed binary fixture")
        with self.assertRaisesRegex(packager.PackageError, "Immutable release"):
            self.package()
        self.assertEqual(original, {path.name: path.read_bytes() for path in manifest.parent.iterdir()})
        self.assertEqual(latest, (self.output / "channels/preview/latest.json").read_bytes())
        self.assertFalse(list(self.output.glob(".muxdock-host-package-*")))

    def test_changed_installer_requires_a_new_host_version(self):
        self.package()
        (self.scripts / "installer.py").write_text("# changed fixture\npass\n", encoding="utf-8")
        with self.assertRaisesRegex(packager.PackageError, "Immutable release"):
            self.package()

    def test_new_host_revision_preserves_old_release_and_stages_only_host_preview(self):
        desktop = self.output / "channels/stable/latest.json"
        desktop.parent.mkdir(parents=True)
        desktop.write_bytes(b"desktop sentinel")
        first = self.package()
        old_bytes = first.read_bytes()
        second = self.package(version="v0.1.14-host.2")
        self.assertEqual(first.read_bytes(), old_bytes)
        self.assertEqual((self.output / "channels/preview/latest.json").read_bytes(), second.read_bytes())
        self.assertEqual(desktop.read_bytes(), b"desktop sentinel")

    def test_missing_second_architecture_fails_without_output(self):
        (self.arm64 / "muxdock-session-runner").unlink()
        with self.assertRaises(FileNotFoundError):
            self.package()
        self.assertFalse(self.output.exists())

    def test_windows_executable_wrong_architecture_and_non_executable_elf_are_rejected(self):
        bad_inputs = [b"MZ" + bytes(150), fake_elf(183), fake_elf(62, kind=1),
                      fake_elf(62, entry=0), fake_elf(62, flags=4), fake_elf(62, segment=3),
                      fake_elf(62)[:90]]
        for content in bad_inputs:
            with self.subTest(prefix=content[:20]):
                (self.x64 / "muxdock-host").write_bytes(content)
                with self.assertRaises(packager.PackageError):
                    self.package()
                self.assertFalse(self.output.exists())

    def test_static_pie_is_accepted_and_posix_non_executable_mode_is_rejected(self):
        binary = self.x64 / "muxdock-host"
        binary.write_bytes(fake_elf(62, kind=3))
        self.package()
        binary.chmod(0o600)
        # NTFS has no POSIX x bits; force that validation branch with this
        # controlled fixture rather than claiming it tested Linux execution.
        with patch.object(packager, "HAS_POSIX_MODE", True):
            with self.assertRaisesRegex(packager.PackageError, "executable permission"):
                self.package(version="v0.1.14-host.2")

    def test_invalid_versions_and_incomplete_existing_release_are_rejected(self):
        for version in ("../v1", "v0.1.14", "v0.1.14-host.0", "v01.1.14-host.1", "v0.1.14-host.1\n", "v0.1.14-host.1/other"):
            with self.subTest(version=version), self.assertRaises(packager.PackageError):
                self.package(version=version)
        release = self.output / "releases" / self.version
        release.mkdir(parents=True)
        (release / "manifest.json").write_bytes(b"incomplete")
        with self.assertRaisesRegex(packager.PackageError, "Immutable release"):
            self.package()
        self.assertEqual((release / "manifest.json").read_bytes(), b"incomplete")

    def test_source_and_output_symlinks_are_rejected(self):
        link = self.root / "linked binaries"
        try:
            link.symlink_to(self.x64, target_is_directory=True)
        except OSError:
            self.skipTest("This environment cannot create symlink fixtures")
        with self.assertRaisesRegex(packager.PackageError, "symlink/reparse"):
            packager.package_release(self.version, link, self.arm64, self.output, installer_dir=self.scripts)
        self.output.symlink_to(self.scripts, target_is_directory=True)
        with self.assertRaisesRegex(packager.PackageError, "symlink/reparse"):
            self.package()

    def test_reparse_validation_does_not_depend_on_windows_symlink_privileges(self):
        class ReparseMetadata:
            st_mode = 0o100644
            st_file_attributes = 0x400
        with patch.object(Path, "lstat", return_value=ReparseMetadata()):
            with self.assertRaisesRegex(packager.PackageError, "symlink/reparse"):
                packager.safe_path(self.output)

    def test_source_change_during_archiving_never_publishes_partial_release(self):
        original = tarfile.TarFile.addfile
        mutated = False
        def changing_archive(archive, entry, stream=None):
            nonlocal mutated
            original(archive, entry, stream)
            if entry.name == "muxdock-host" and not mutated:
                mutated = True
                with (self.x64 / "muxdock-host").open("ab") as source:
                    source.write(b"input changed during packaging")
        with patch.object(tarfile.TarFile, "addfile", changing_archive):
            with self.assertRaisesRegex(packager.PackageError, "changed while packaging"):
                self.package()
        self.assertFalse((self.output / "releases" / self.version).exists())
        self.assertFalse((self.output / "channels/preview/latest.json").exists())
        self.assertFalse(list(self.output.glob(".muxdock-host-package-*")))

    def test_malformed_installer_sources_fail_before_creating_output(self):
        for content in (b"not a Bash script\n", b"#!/usr/bin/env bash\n\x00"):
            (self.scripts / "install.sh").write_bytes(content)
            with self.assertRaises(packager.PackageError):
                self.package()
            self.assertFalse(self.output.exists())

    def test_cli_requires_both_architectures_and_prints_the_staged_manifest(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            packager.arguments(["--version", self.version, "--x86_64-bin-dir", str(self.x64), "--output-dir", str(self.output)])
        output = io.StringIO()
        with patch.object(packager, "package_release", return_value=self.output / "manifest.json") as packaging, contextlib.redirect_stdout(output):
            result = packager.main(["--version", self.version, "--x86_64-bin-dir", str(self.x64), "--aarch64-bin-dir", str(self.arm64), "--output-dir", str(self.output)])
        self.assertEqual(result, 0)
        packaging.assert_called_once_with(self.version, self.x64, self.arm64, self.output)
        self.assertEqual(output.getvalue().strip(), str(self.output / "manifest.json"))

    def test_real_cli_can_package_fixture_binaries_without_executing_them(self):
        result = subprocess.run([sys.executable, str(Path(__file__).with_name("package_release.py")),
                                 "--version", self.version, "--x86_64-bin-dir", str(self.x64),
                                 "--aarch64-bin-dir", str(self.arm64), "--output-dir", str(self.output)],
                                check=False, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(Path(result.stdout.strip()).is_file())


if __name__ == "__main__":
    unittest.main()

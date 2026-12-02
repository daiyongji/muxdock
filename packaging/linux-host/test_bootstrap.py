"""Offline/local-HTTP verification of the self-contained curl entry point.

The downloaded installer in every test is a harmless recorder. Real homes,
user services, provider accounts and published releases are never changed.
"""
from __future__ import annotations

import contextlib
import copy
import gzip
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import threading
import types
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("bootstrap.sh")
MARKER = "MUXDOCK_HOST_BOOTSTRAP_PY"
TEXT = SCRIPT.read_text(encoding="utf-8")
PYTHON = TEXT.split(f"<<'{MARKER}'\n", 1)[1].rsplit(f"\n{MARKER}", 1)[0]
bootstrap = types.ModuleType("bootstrap_test_subject")
bootstrap.__file__ = str(SCRIPT)
exec(compile(PYTHON, str(SCRIPT), "exec"), bootstrap.__dict__)

VERSION = "v0.1.14-host.1"
OTHER_VERSION = "v0.1.14-host.2"
FAKE_INSTALLER = b'''import json, os, pathlib, sys
args = sys.argv[1:]
package = pathlib.Path(__file__).parent
record = {
    "args": args,
    "package": str(package),
    "files": sorted(path.name for path in package.iterdir()),
    "host": (package / "muxdock-host").read_text(),
    "executable": os.access(package / "muxdock-host", os.X_OK),
    "version": (package / "VERSION").read_text().strip(),
}
pathlib.Path(os.environ["MUXDOCK_BOOTSTRAP_TEST_RECORD"]).write_text(json.dumps(record))
print("fixture installer invoked; no services or real home were touched")
'''


def archive(target: str, *, version: str = VERSION, members=None, suffix: bytes = b"") -> bytes:
    if members is None:
        members = [
            ("muxdock-host", f"fixture host {target}".encode(), tarfile.REGTYPE, ""),
            ("muxdock-session-runner", b"fixture runner", tarfile.REGTYPE, ""),
            ("install.sh", b"#!/bin/sh\nexit 0\n", tarfile.REGTYPE, ""),
            ("installer.py", FAKE_INSTALLER, tarfile.REGTYPE, ""),
            ("VERSION", (version + "\n").encode(), tarfile.REGTYPE, ""),
        ]
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as output:
        for name, content, kind, link in members:
            info = tarfile.TarInfo(name)
            info.type = kind
            info.linkname = link
            info.mode = 0o7777  # Extraction must never preserve archive privileges.
            info.size = len(content)
            output.addfile(info, io.BytesIO(content))
    return gzip.compress(raw.getvalue() + suffix, mtime=0)


class LocalReleases:
    def __init__(self):
        self.packages = {target: archive(target) for target in bootstrap.TARGETS}
        self.manifest = self.make_manifest(VERSION)
        self.responses = {}
        self.requests = []
        owner = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                owner.requests.append(self.path)
                response = owner.responses.get(self.path)
                if response is None:
                    if self.path in ("/host/channels/preview/latest.json", f"/host/releases/{VERSION}/manifest.json"):
                        body = json.dumps(owner.manifest).encode()
                        response = (200, {"Content-Length": str(len(body))}, body)
                    else:
                        for target, package in owner.packages.items():
                            if self.path == f"/host/releases/{VERSION}/muxdock-host-{VERSION}-{target}.tar.gz":
                                response = (200, {"Content-Length": str(len(package))}, package)
                                break
                if response is None:
                    response = (404, {}, b"missing fixture")
                status, headers, body = response
                self.send_response(status)
                for key, value in headers.items():
                    self.send_header(key, value)
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def make_manifest(self, version):
        return {"schema": 1, "version": version, "artifacts": {
            target: {"file": f"muxdock-host-{version}-{target}.tar.gz", "sha256": hashlib.sha256(package).hexdigest(), "size": len(package)}
            for target, package in self.packages.items()
        }}

    def replace_package(self, target, content):
        self.packages[target] = content
        self.manifest = self.make_manifest(VERSION)

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()


class BootstrapTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="muxdock-bootstrap-test-")
        self.directory = Path(self.temporary.name)
        self.test_home = self.directory / "fixture home"
        self.test_home.mkdir()
        self.record = self.test_home / "installer-record.json"
        self.releases = LocalReleases()

    def tearDown(self):
        self.releases.close()
        self.temporary.cleanup()

    def run_download(self, *flags, machine="x86_64"):
        options = bootstrap.options(["--base-url", self.releases.base, *flags])
        with patch.object(bootstrap.platform, "machine", return_value=machine), patch.dict(os.environ, {"MUXDOCK_BOOTSTRAP_TEST_RECORD": str(self.record)}), contextlib.redirect_stdout(io.StringIO()):
            return bootstrap.bootstrap(options)

    def assert_not_executed(self):
        self.assertFalse(self.record.exists(), "unverified installer must never execute")

    def test_default_latest_installs_only_verified_package_and_cleans_its_temporary_directory(self):
        self.assertEqual(self.run_download(), 0)
        record = json.loads(self.record.read_text())
        self.assertEqual(record["version"], VERSION)
        self.assertEqual(record["files"], sorted(bootstrap.FILES))
        self.assertTrue(record["executable"])
        self.assertEqual(record["args"], ["--bin-dir", record["package"]])
        self.assertFalse(Path(record["package"]).exists())
        self.assertEqual(self.releases.requests[0], "/host/channels/preview/latest.json")

    def test_pinned_version_and_arm_alias_select_only_the_expected_release_path(self):
        self.run_download("--version", VERSION, machine="arm64")
        record = json.loads(self.record.read_text())
        self.assertIn("aarch64-unknown-linux-musl", record["host"])
        self.assertEqual(self.releases.requests, [f"/host/releases/{VERSION}/manifest.json",
            f"/host/releases/{VERSION}/muxdock-host-{VERSION}-aarch64-unknown-linux-musl.tar.gz"])

    def test_explicit_installer_arguments_are_preserved_without_adding_actions(self):
        requested = ["--init", "--broker", "wss://relay.example/projects/v1/ws", "--root", str(self.test_home),
            "--state-dir", str(self.test_home / "state"), "--tool-path", str(self.test_home), "--dry-run"]
        self.run_download(*requested)
        record = json.loads(self.record.read_text())
        self.assertEqual(record["args"][2:], requested)
        self.assertNotIn("--enable", record["args"])
        self.assertNotIn("--start", record["args"])
        self.assertFalse((self.test_home / "state").exists())

    def test_check_does_not_pass_bin_dir_that_the_existing_installer_forbids(self):
        self.run_download("--check", "--state-dir", str(self.test_home / "state"))
        record = json.loads(self.record.read_text())
        self.assertEqual(record["args"], ["--check", "--state-dir", str(self.test_home / "state")])

    def test_hash_mismatch_never_executes_an_installer(self):
        self.releases.manifest["artifacts"][bootstrap.TARGETS[0]]["sha256"] = "00" * 32
        with self.assertRaisesRegex(bootstrap.BootstrapError, "SHA-256 mismatch"):
            self.run_download()
        self.assert_not_executed()

    def test_download_size_mismatch_never_executes_an_installer(self):
        self.releases.manifest["artifacts"][bootstrap.TARGETS[0]]["size"] += 1
        with self.assertRaisesRegex(bootstrap.BootstrapError, "size"):
            self.run_download()
        self.assert_not_executed()

    def test_wrong_manifest_version_is_rejected_before_artifact_download(self):
        self.releases.manifest = self.releases.make_manifest(OTHER_VERSION)
        with self.assertRaisesRegex(bootstrap.BootstrapError, "pinned version"):
            self.run_download("--version", VERSION)
        self.assertEqual(len(self.releases.requests), 1)
        self.assert_not_executed()

    def test_wrong_archive_version_is_rejected_after_hash_validation(self):
        self.releases.replace_package(bootstrap.TARGETS[0], archive(bootstrap.TARGETS[0], version=OTHER_VERSION))
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Archive VERSION"):
            self.run_download()
        self.assert_not_executed()

    def test_unsupported_cpu_is_rejected_without_network_access(self):
        with self.assertRaisesRegex(bootstrap.BootstrapError, "Unsupported architecture"):
            self.run_download(machine="mips64")
        self.assertEqual(self.releases.requests, [])
        self.assert_not_executed()

    def test_all_supported_cpu_aliases_and_linux_nonroot_requirements(self):
        for machine in ("x86_64", "AMD64"):
            self.assertEqual(bootstrap.architecture(machine), bootstrap.TARGETS[0])
        for machine in ("aarch64", "ARM64"):
            self.assertEqual(bootstrap.architecture(machine), bootstrap.TARGETS[1])
        with patch.object(bootstrap.sys, "platform", "darwin"):
            with self.assertRaisesRegex(bootstrap.BootstrapError, "Linux"):
                bootstrap.require_runtime()
        with patch.object(bootstrap.os, "geteuid", return_value=0):
            with self.assertRaisesRegex(bootstrap.BootstrapError, "non-root"):
                bootstrap.require_runtime()

    def test_path_traversal_absolute_paths_links_extensions_and_duplicates_are_rejected(self):
        variants = [
            [("../escaped", b"bad", tarfile.REGTYPE, "")],
            [(str(self.directory / "escaped"), b"bad", tarfile.REGTYPE, "")],
            [("muxdock-host", b"", tarfile.SYMTYPE, "/etc/passwd")],
            [("muxdock-host", b"", tarfile.LNKTYPE, "installer.py")],
            [("muxdock-host", b"", tarfile.FIFOTYPE, "")],
            [("muxdock-host", b"x", tarfile.XHDTYPE, "")],
            [("muxdock-host", b"x", tarfile.REGTYPE, ""), ("muxdock-host", b"y", tarfile.REGTYPE, "")],
        ]
        for members in variants:
            with self.subTest(kind=members[0][2]):
                self.releases.replace_package(bootstrap.TARGETS[0], archive(bootstrap.TARGETS[0], members=members))
                with self.assertRaises(bootstrap.BootstrapError):
                    self.run_download()
                self.assert_not_executed()
                self.assertFalse((self.directory / "escaped").exists())

    def test_oversized_tar_declaration_is_rejected_without_reading_its_payload(self):
        info = tarfile.TarInfo("muxdock-host")
        info.size = bootstrap.MAX_UNPACKED_BYTES + 1
        content = gzip.compress(info.tobuf(format=tarfile.USTAR_FORMAT) + bytes(1024))
        self.releases.replace_package(bootstrap.TARGETS[0], content)
        with self.assertRaisesRegex(bootstrap.BootstrapError, "extraction limit"):
            self.run_download()
        self.assert_not_executed()

    def test_total_unpacked_limit_applies_across_individually_small_files(self):
        members = [("muxdock-host", b"x" * 600, tarfile.REGTYPE, ""), ("muxdock-session-runner", b"x" * 600, tarfile.REGTYPE, "")]
        self.releases.replace_package(bootstrap.TARGETS[0], archive(bootstrap.TARGETS[0], members=members))
        with patch.object(bootstrap, "MAX_UNPACKED_BYTES", 1000):
            with self.assertRaisesRegex(bootstrap.BootstrapError, "extraction limit"):
                self.run_download()
        self.assert_not_executed()

    def test_archive_rejects_extra_data_and_excessive_zero_padding_after_end(self):
        for suffix in (b"hidden extra file", bytes(bootstrap.MAX_TAR_OVERHEAD + 1)):
            with self.subTest(length=len(suffix)):
                self.releases.replace_package(bootstrap.TARGETS[0], archive(bootstrap.TARGETS[0], suffix=suffix))
                with self.assertRaises(bootstrap.BootstrapError):
                    self.run_download()
                self.assert_not_executed()

    def test_manifest_rejects_arbitrary_urls_missing_architecture_and_ambiguous_fields(self):
        good = self.releases.manifest
        bad = copy.deepcopy(good)
        bad["artifacts"][bootstrap.TARGETS[0]]["file"] = "https://untrusted.invalid/run.py"
        with self.assertRaisesRegex(bootstrap.BootstrapError, "basename"):
            bootstrap.validate_manifest(bad, None)
        for mutate in (lambda data: data.update(schema=True), lambda data: data.update(extra="ignored?"),
                lambda data: data["artifacts"].pop(bootstrap.TARGETS[1]),
                lambda data: data["artifacts"][bootstrap.TARGETS[0]].update(size=True)):
            bad = copy.deepcopy(good); mutate(bad)
            with self.assertRaises(bootstrap.BootstrapError):
                bootstrap.validate_manifest(bad, None)
        body = json.dumps(good).replace('"schema": 1', '"schema": 1, "schema": 1').encode()
        self.releases.responses["/host/channels/preview/latest.json"] = (200, {}, body)
        with self.assertRaisesRegex(bootstrap.BootstrapError, "duplicate fields"):
            self.run_download()

    def test_manifest_download_is_bounded_and_redirects_are_never_followed(self):
        self.releases.responses["/host/channels/preview/latest.json"] = (200, {}, b"x" * (bootstrap.MAX_MANIFEST_BYTES + 1))
        with self.assertRaisesRegex(bootstrap.BootstrapError, "exceed"):
            self.run_download()
        self.releases.responses["/host/channels/preview/latest.json"] = (302, {"Location": self.releases.base + "/unverified.py"}, b"")
        with self.assertRaisesRegex(bootstrap.BootstrapError, "redirect"):
            self.run_download()
        self.assertNotIn("/unverified.py", self.releases.requests)
        self.assert_not_executed()

    def test_plaintext_remote_or_credential_urls_and_binary_override_are_rejected(self):
        for value in ("http://example.com", "https://user:secret@example.com", "https://example.com/?token=secret", "https://example.com/#fragment", "https://example.com/%2e%2e/path", "file:///tmp"):
            with self.subTest(value=value):
                with self.assertRaises(bootstrap.BootstrapError):
                    bootstrap.base_url(value)
        self.assertEqual(bootstrap.base_url("https://mirror.example/base/"), "https://mirror.example/base")
        for name in ("--bin-dir", "--bin-d", "--bin"):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                bootstrap.options([name, str(self.directory)])

    @unittest.skipIf(os.geteuid() == 0, "positive pipe entry must run as a non-root service account")
    def test_actual_pipe_entry_is_self_contained_and_installs_only_through_the_verified_recorder(self):
        environment = dict(os.environ, MUXDOCK_BOOTSTRAP_TEST_RECORD=str(self.record))
        # Source arrives on stdin exactly as curl | bash -s -- ... supplies it.
        # The fake installer receives an explicit temporary home path; HOME itself
        # is never changed, and no real installer/service command is executed.
        result = subprocess.run(["bash", "-s", "--", "--base-url", self.releases.base, "--version", VERSION,
            "--state-dir", str(self.test_home / "state"), "--dry-run"], input=SCRIPT.read_bytes(),
            capture_output=True, env=environment, cwd=self.directory, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        record = json.loads(self.record.read_text())
        self.assertEqual(record["args"][2:], ["--state-dir", str(self.test_home / "state"), "--dry-run"])
        self.assertFalse(Path(record["package"]).exists())
        self.assertFalse((self.test_home / "state").exists())

    def test_truncated_pipe_never_invokes_python_main_or_downloads_an_installer(self):
        environment = dict(os.environ, MUXDOCK_BOOTSTRAP_TEST_RECORD=str(self.record))
        fragments = [
            TEXT[:TEXT.rfind(f"\n{MARKER}")],  # Complete Python main, missing its heredoc delimiter.
            TEXT[:TEXT.rfind("\n}\n{ muxdock_install")],  # Complete heredoc, missing function close.
            TEXT[:TEXT.rfind("; }") + 1],  # Incomplete final braced invocation.
        ]
        for shell in ("bash", "sh"):
            for index, fragment in enumerate(fragments):
                with self.subTest(shell=shell, truncation=index):
                    result = subprocess.run([shell, "-s", "--", "--base-url", self.releases.base,
                        "--version", VERSION], input=fragment.encode(), capture_output=True,
                        env=environment, cwd=self.directory, timeout=20)
                    self.assertNotEqual(result.returncode, 0)
                    self.assert_not_executed()
                    self.assertEqual(self.releases.requests, [])

    def test_pipe_help_needs_no_release_download_or_installation(self):
        result = subprocess.run(["sh", "-s", "--", "--help"], input=SCRIPT.read_bytes(),
            capture_output=True, cwd=self.directory, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertIn("no Rust toolchain", " ".join(result.stdout.decode().split()))
        self.assertEqual(self.releases.requests, [])
        self.assert_not_executed()

    @unittest.skipIf(os.geteuid() == 0, "download entry must run as a non-root service account")
    def test_broken_http_body_reports_a_clear_error_without_traceback_or_execution(self):
        self.releases.responses["/host/channels/preview/latest.json"] = (200, {"Transfer-Encoding": "chunked"}, b"invalid-size\r\n")
        result = subprocess.run(["bash", "-s", "--", "--base-url", self.releases.base], input=SCRIPT.read_bytes(),
            capture_output=True, cwd=self.directory, timeout=20)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("MuxDock Host installation stopped:", result.stderr.decode())
        self.assertNotIn("Traceback", result.stderr.decode())
        self.assert_not_executed()


if __name__ == "__main__":
    unittest.main(verbosity=2)

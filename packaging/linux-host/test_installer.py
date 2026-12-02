"""Fixture-only installer checks. Never writes the real home or runs systemctl."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("host_installer", Path(__file__).with_name("installer.py"))
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="muxdock-install-test-")
        self.root = Path(self.temporary.name).resolve()
        self.service_home = self.root / "service home"
        self.service_home.mkdir(mode=0o700)
        self.source = self.root / "release binaries"
        self.source.mkdir(mode=0o700)
        for name in installer.BINARIES:
            path = self.source / name
            path.write_bytes(b"fixture version one")
            path.chmod(0o700)
        self.state = self.service_home / ".local/share/muxdock-host"

    def tearDown(self):
        self.temporary.cleanup()

    def execute(self, *flags):
        args = installer.arguments(["--bin-dir", str(self.source), *flags])
        with patch.object(installer, "linger_enabled", return_value=True), patch.object(installer, "run") as commands, contextlib.redirect_stdout(io.StringIO()):
            installer.install(args, self.service_home, "fixture-user")
            return commands.call_args_list

    def first_install(self):
        self.assertEqual(self.execute(), [])

    def test_first_install_is_private_and_does_not_initialize_or_start_services(self):
        self.first_install()
        for name in installer.BINARIES:
            path = self.service_home / ".local/bin" / name
            self.assertEqual(path.read_bytes(), b"fixture version one")
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o700)
        unit = self.service_home / ".config/systemd/user/muxdock-host.service"
        self.assertEqual(stat.S_IMODE(unit.stat().st_mode), 0o600)
        self.assertIn("KillMode=control-group", unit.read_text())
        self.assertNotIn("PartOf=", unit.read_text())
        self.assertNotIn("BindsTo=", unit.read_text())
        self.assertFalse((self.state / "state.json").exists())

    def test_dry_run_writes_nothing(self):
        self.execute("--dry-run")
        self.assertFalse((self.service_home / ".local").exists())
        self.assertFalse((self.service_home / ".config").exists())

    def test_management_command_survives_without_source_archive_or_shell_path_expansion(self):
        self.first_install()
        command = self.service_home / ".local/bin/muxdock-hostctl"
        self.assertEqual(stat.S_IMODE(command.stat().st_mode), 0o700)
        self.assertIn(".local/lib/muxdock-host/install.sh", command.read_text())
        result = subprocess.run([str(command), "--help"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--check", result.stdout)
        self.assertIn("--maintenance", result.stdout)

    def test_management_script_symlink_is_rejected_before_installing_binaries(self):
        library = self.service_home / ".local/lib/muxdock-host"
        library.mkdir(parents=True)
        (library / "installer.py").symlink_to(self.source / "muxdock-host")
        with self.assertRaisesRegex(RuntimeError, "symlink"):
            self.execute()
        self.assertFalse((self.service_home / ".local/bin/muxdock-host").exists())

    def test_different_installed_binary_is_preserved_without_explicit_maintenance(self):
        self.first_install()
        (self.source / "muxdock-host").write_bytes(b"fixture version two")
        with self.assertRaisesRegex(RuntimeError, "preserved"):
            self.execute()
        self.assertEqual((self.service_home / ".local/bin/muxdock-host").read_bytes(), b"fixture version one")

    def test_existing_state_is_never_reinitialized(self):
        self.first_install()
        installer.atomic_bytes(self.state / "state.json", b"existing state", 0o600)
        with self.assertRaisesRegex(RuntimeError, "Existing Host configuration was preserved"):
            self.execute("--init", "--broker", "wss://relay.example/projects/v1/ws", "--root", str(self.root))
        self.assertEqual((self.state / "state.json").read_bytes(), b"existing state")

    def test_init_finds_tools_on_the_service_path_before_the_login_path(self):
        # `ssh host 'curl … | bash'` skips ~/.profile, so ~/.local/bin and
        # --tool-path directories exist only in the service environment.
        tools = self.root / "node bin"
        tools.mkdir()
        with patch.dict(installer.os.environ, {"PATH": "/login/bin"}):
            commands = self.execute("--init", "--broker", "wss://relay.example/projects/v1/ws", "--root", str(self.root), "--tool-path", str(tools))
        (init,) = [call for call in commands if "init" in call.args[0]]
        searched = init.kwargs["env"]["PATH"].split(installer.os.pathsep)
        self.assertEqual(searched[:2], [str(tools), str(self.service_home / ".local/bin")])
        self.assertEqual(searched[-1], "/login/bin")

    def test_start_requires_ready_configuration_and_never_runs_on_missing_state(self):
        self.first_install()
        with self.assertRaisesRegex(RuntimeError, "state is absent"):
            self.execute("--start")

    def test_unit_quotes_paths_without_shell_or_systemd_expansion(self):
        unit = installer.render_unit(Path('/home/a %user $cash "quoted"'), Path('/data/state %x $value'))
        self.assertIn('%%user $$cash \\"quoted\\"', unit)
        self.assertIn('--state-dir "/data/state %%x $$value"', unit)
        self.assertIn('\nEnvironmentFile=/home/a %%user $cash "quoted"/.config/muxdock-host/environment\n', unit)
        self.assertNotIn("sh -c", unit)
        self.assertNotIn("sudo", unit)
        with self.assertRaises(RuntimeError):
            installer.render_unit(Path("/home/user\nInjected=yes"), self.state)

    def test_active_controller_blocks_update_even_with_maintenance_acknowledgement(self):
        self.first_install()
        installer.atomic_bytes(self.state / "state.json", json.dumps({"draining": True}).encode(), 0o600)
        (self.source / "muxdock-host").write_bytes(b"fixture version two")
        args = installer.arguments(["--bin-dir", str(self.source), "--update", "--maintenance"])
        with patch.object(installer, "manager_available", return_value=True), patch.object(installer, "run", return_value=subprocess.CompletedProcess([], 0, "active\n", "")):
            with self.assertRaisesRegex(RuntimeError, "Stop the controller explicitly"):
                installer.install(args, self.service_home, "fixture-user")
        self.assertEqual((self.service_home / ".local/bin/muxdock-host").read_bytes(), b"fixture version one")

    def test_drained_update_keeps_previous_binary_without_restarting_anything(self):
        self.first_install()
        installer.atomic_bytes(self.state / "state.json", json.dumps({"draining": True}).encode(), 0o600)
        (self.source / "muxdock-host").write_bytes(b"fixture version two")
        args = installer.arguments(["--bin-dir", str(self.source), "--update", "--maintenance"])
        def command(argv, **_):
            if "is-active" in argv:
                return subprocess.CompletedProcess(argv, 3, "inactive\n", "")
            if "list-units" in argv:
                return subprocess.CompletedProcess(argv, 0, "", "")
            self.fail("Installer attempted an unexpected service command")
        with patch.object(installer, "manager_available", return_value=True), patch.object(installer, "linger_enabled", return_value=True), patch.object(installer, "run", side_effect=command), contextlib.redirect_stdout(io.StringIO()):
            installer.install(args, self.service_home, "fixture-user")
        self.assertEqual((self.service_home / ".local/bin/muxdock-host").read_bytes(), b"fixture version two")
        backups = list((self.state / "updates").glob("*/muxdock-host"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), b"fixture version one")
        self.assertEqual((backups[0].parent / "muxdock-session-runner").read_bytes(), b"fixture version one")

    def test_symlink_destinations_and_remote_plaintext_endpoints_are_rejected(self):
        (self.service_home / ".local").symlink_to(self.source, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "symlink"):
            self.execute()
        with self.assertRaisesRegex(RuntimeError, "TLS"):
            installer.safe_url("ws://remote.example/projects/v1/ws", "wss", "ws")

    def test_explicit_tool_links_are_kept_so_provider_updates_keep_working(self):
        target = self.source / "provider-script"
        target.write_text("#!/usr/bin/env node\n")
        target.chmod(0o700)
        alias = self.source / "codex"
        alias.symlink_to(target)
        self.assertEqual(installer.tool_program(alias), alias)
        target.chmod(0o600)
        with self.assertRaisesRegex(RuntimeError, "not executable"):
            installer.tool_program(alias)
        target.unlink()
        with self.assertRaisesRegex(RuntimeError, "does not exist"):
            installer.tool_program(alias)

    @unittest.skipUnless(shutil.which("systemd-analyze"), "systemd-analyze unavailable")
    def test_generated_unit_passes_systemd_syntax_verification(self):
        self.first_install()
        unit = self.service_home / ".config/systemd/user/muxdock-host.service"
        result = subprocess.run(["systemd-analyze", "--user", "verify", str(unit)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        # verify still exits 0 when it ignores a setting, so check its warnings too.
        self.assertNotIn("ignoring", result.stderr, result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)

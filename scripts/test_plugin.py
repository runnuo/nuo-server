"""Unit tests for nuo-server/scripts/plugin.py."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

SCRIPT = Path(__file__).resolve().with_name("plugin.py")
SERVER_ROOT = SCRIPT.parent.parent


def run_plugin(cwd, *args):
    return subprocess.run(
        [sys.executable, "-B", str(SCRIPT), *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=60,
    )


AGENT_TOML = """schema_version = 5
id = "sample-agent"
name = "Sample Agent"
version = "0.1.0"
description = "Standalone agent fixture for plugin.py tests."
prompt_file = "prompt.md"
"""

LEGACY_ROLE_TOML = """schema_version = 5
id = "sample-role"
name = "Sample Role"
version = "0.1.0"
description = "Legacy role fixture for plugin.py tests."
prompt_file = "prompt.md"
"""


class PluginScriptTest(unittest.TestCase):
    def test_configure_uses_sibling_sdk_or_explicit_pin_and_preserves_custom_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            project = root / "workspace" / "nuo-ext-test"
            project.mkdir(parents=True)
            (project / "tool.toml").write_text('id = "test"\nversion = "0.1.0"\n')
            (project / "Cargo.toml").write_text(
                '[package]\nname = "nuo-tool-test"\nversion = "0.1.0"\n'
                '[dependencies]\nnuo-tool-sdk = "0.1"\n'
            )
            script = project.parent / "nuo-server-local/scripts/plugin.py"
            script.parent.mkdir(parents=True)
            shutil.copyfile(SCRIPT, script)
            config = project / ".cargo/config.toml"
            env = os.environ.copy()
            env.pop("NUO_LIB", None)
            command = [sys.executable, "-B", script, "configure"]
            for sdk in (project.parent / "nuo-lib", root / "pinned-sdk"):
                crate = sdk / "crates/nuo-tool-sdk"
                crate.mkdir(parents=True)
                (crate / "Cargo.toml").touch()
                if sdk.parent == root:
                    env["NUO_LIB"] = str(sdk)
                subprocess.run(command, env=env, cwd=project, check=True, timeout=10)
                patch = tomllib.loads(config.read_text())["patch"]["crates-io"]
                self.assertEqual(patch["nuo-tool-sdk"]["path"], str(crate))

            custom = "[build]\njobs = 2\n"
            config.write_text(custom)
            result = subprocess.run(command, env=env, cwd=project, capture_output=True,
                                    text=True, timeout=10)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("refusing to overwrite", result.stderr)
            self.assertEqual(config.read_text(), custom)

    def test_standalone_agent_build_stages_manifest_and_prompt(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "agent.toml").write_text(AGENT_TOML, encoding="utf-8")
            (root / "prompt.md").write_text("Be thorough.\n", encoding="utf-8")
            res = run_plugin(root, "build")
            self.assertEqual(res.returncode, 0, res.stderr)
            staged = root / "dist" / "sample-agent"
            self.assertTrue((staged / "agent.toml").is_file())
            self.assertEqual((staged / "prompt.md").read_text(encoding="utf-8"), "Be thorough.\n")
            self.assertFalse((staged / "role.toml").exists())

    def test_standalone_agent_replaces_legacy_role_dist_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "agent.toml").write_text(AGENT_TOML, encoding="utf-8")
            (root / "prompt.md").write_text("Migrated.\n", encoding="utf-8")
            legacy = root / "dist" / "sample-agent"
            legacy.mkdir(parents=True)
            (legacy / "role.toml").write_text(
                AGENT_TOML.replace("Standalone agent", "Legacy staged"), encoding="utf-8"
            )
            (legacy / "prompt.md").write_text("Old.\n", encoding="utf-8")

            res = run_plugin(root, "build")
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertTrue((legacy / "agent.toml").is_file())
            self.assertFalse((legacy / "role.toml").exists())
            self.assertEqual((legacy / "prompt.md").read_text(encoding="utf-8"), "Migrated.\n")

    def test_legacy_role_manifest_remains_supported(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "role.toml").write_text(LEGACY_ROLE_TOML, encoding="utf-8")
            (root / "prompt.md").write_text("Legacy prompt.\n", encoding="utf-8")
            res = run_plugin(root, "build")
            self.assertEqual(res.returncode, 0, res.stderr)
            staged = root / "dist" / "sample-role"
            self.assertTrue((staged / "role.toml").is_file())
            self.assertTrue((staged / "prompt.md").is_file())

    def test_refuses_unexpected_output_directory_and_invalid_agent_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "agent.toml").write_text(AGENT_TOML, encoding="utf-8")
            (root / "prompt.md").write_text("Safe.\n", encoding="utf-8")
            foreign = root / "dist" / "sample-agent"
            foreign.mkdir(parents=True)
            (foreign / "keep.txt").write_text("user data", encoding="utf-8")

            res = run_plugin(root, "build")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("unexpected output", res.stderr)
            self.assertEqual((foreign / "keep.txt").read_text(encoding="utf-8"), "user data")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "agent.toml").write_text(AGENT_TOML + 'entry = "legacy.txt"\n', encoding="utf-8")
            (root / "prompt.md").write_text("Bad.\n", encoding="utf-8")
            res = run_plugin(root, "build")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("agent schema 5 required", res.stderr)

    def test_standalone_agent_check_and_pack_with_server_binary(self):
        candidate = os.environ.get("NUO_TEST_SERVER_BIN") or str(
            SERVER_ROOT / "target" / "debug" / "nuo-server"
        )
        server = Path(candidate)
        if not (server.is_file() and os.access(server, os.X_OK)):
            self.skipTest("nuo-server debug binary not built")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "agent.toml").write_text(AGENT_TOML, encoding="utf-8")
            (root / "prompt.md").write_text("Verified by server.\n", encoding="utf-8")
            res = run_plugin(root, "test", "--server", str(server))
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertTrue((root / "dist" / "sample-agent" / "agent.toml").is_file())


if __name__ == "__main__":
    unittest.main()

"""Exercise source policy without Git credentials, network access or Cargo builds."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import dev as policy


class SourcePolicy(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve() / "nuo-server"
        (self.root / ".cargo").mkdir(parents=True)
        self.lib = self.root.parent / "nuo-lib"
        self.lib.mkdir()
        self.manifest = self.root / "Cargo.toml"
        self.manifest.write_text(
            '[package]\nname = "nuo-server"\n[dependencies]\n'
            f'netune = {{ git = "{policy.NETUNE}", tag = "v0.2.1" }}\n'
        )
        (self.lib / "Cargo.toml").write_text(self.manifest.read_text())
        (self.root / ".cargo/local.toml.example").write_text(
            f'[patch."{policy.LIB}"]\nnuo-host = {{ path = "../nuo-lib/crates/nuo-host" }}\n'
            f'[patch."{policy.AGENT}"]\n'
        )
        self.netune = f"git+{policy.NETUNE}?tag=v0.2.1#" + "a" * 40
        self.host = f"git+{policy.LIB}?tag=v0.0.2#" + "b" * 40
        self.graph = dict(workspace_root=str(self.root), target_directory=str(self.root / "target"),
                          workspace_members=[], packages=[])
        self.add("nuo-host", self.host)
        self.add("netune", self.netune)

    def add(self, name, source):
        self.graph["packages"].append(dict(
            name=name, id=name, source=source,
            manifest_path=str(self.lib / "crates" / name / "Cargo.toml")
        ))

    def check(self, local=False):
        with redirect_stdout(StringIO()):
            policy.verify(self.root, self.graph, local)

    def test_release_and_local_are_mutually_exclusive(self):
        self.check()
        with self.assertRaisesRegex(ValueError, "expected"):
            self.check(local=True)
        self.graph["packages"][0]["source"] = None
        self.check(local=True)
        with self.assertRaisesRegex(ValueError, "unexpected source"):
            self.check()

    def test_reject_external_path(self):
        self.add("external", None)
        with self.assertRaisesRegex(ValueError, "path dependency"):
            self.check()

    def test_reject_mixed_commits(self):
        self.add("netune-trace", self.netune[:-1] + "c")
        with self.assertRaisesRegex(ValueError, "mixed revisions"):
            self.check()

    def test_reject_duplicate(self):
        self.add("nuo-host", self.host)
        with self.assertRaisesRegex(ValueError, "multiple copies"):
            self.check()

    def test_reject_local_netune(self):
        self.graph["packages"][0]["source"] = None
        self.graph["packages"][1]["source"] = None
        with self.assertRaisesRegex(ValueError, "unexpected source"):
            self.check(local=True)

    def test_reject_shared_build_directory(self):
        self.graph["target_directory"] = str(self.lib / "target")
        with self.assertRaisesRegex(ValueError, "independent target"):
            self.check()

    def test_align_only_direct_pin_and_repeat(self):
        original = self.manifest.read_text() + (
            f'netune-egress = {{ git = "{policy.NETUNE}", tag = "v0.2.1" }}\n'
        )
        self.manifest.write_text(original.replace("v0.2.1", "v0.1.4"))
        with redirect_stdout(StringIO()):
            policy.align_netune(self.root)
            policy.align_netune(self.root)
        self.assertEqual(original, self.manifest.read_text())


if __name__ == "__main__":
    unittest.main()

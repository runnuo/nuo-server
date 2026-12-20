"""Run an actual daemon with an isolated stand-in for the user manager."""
import importlib.util
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from unittest.mock import patch

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("upgrade", Path(__file__).resolve().parents[1] / "scripts/dev/upgrade.py")
upgrade = importlib.util.module_from_spec(spec)
spec.loader.exec_module(upgrade)


def exercise(root, candidate):
    binary = root / "bin/nuo-server"
    binary.parent.mkdir()
    # Server service verbs must see this executable, even during rollback.
    ctl = root / "bin/systemctl"
    ctl.write_text("""#!/bin/sh
case "$2" in
    show-environment) env | grep -E '^(HOME|XDG_.*)=' ;;
    is-active|is-enabled) test -f "$HOME/active" ;;
    show|daemon-reload|enable|disable|start) exit 0 ;;
    *) exit 2 ;;
esac
""")
    ctl.chmod(0o700)
    child = None
    marker = root / "active"

    def start():
        nonlocal child
        assert child is None
        child = subprocess.Popen([binary, "--port", "0"], cwd=root, stderr=subprocess.DEVNULL)
        marker.touch()

    def stop():
        nonlocal child
        if child is not None:
            child.terminate()
            try:
                child.wait(timeout=15)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
            child = None
        marker.unlink(missing_ok=True)

    manager = upgrade.manager
    real_ready = upgrade.ready
    reject_once = False

    def supervise(verb, *args, **kwargs):
        if verb == "start":
            start()
        elif verb == "stop":
            stop()
        else:
            return manager(verb, *args, **kwargs)
        return 0

    def verify(server):
        nonlocal reject_once
        # The mock unit start in the Rust subprocess records no system state.
        if child is None:
            start()
        real_ready(server)
        if reject_once:
            reject_once = False
            (data / "candidate-only").touch()
            raise ValueError("injected failed rollout")

    data = root / ".local/share/nuo"
    with patch.object(upgrade, "manager", supervise), patch.object(upgrade, "ready", verify):
        try:
            upgrade.install(candidate, binary)
            assert (data / "nuo.db").exists()
            (data / "history").write_text("prior")
            reject_once = True
            try:
                upgrade.install(candidate, binary)
            except ValueError as error:
                assert str(error) == "injected failed rollout"
            else:
                raise AssertionError("failed candidate was accepted")
            assert child.poll() is None and not (data / "candidate-only").exists()
            assert (data / "history").read_text() == "prior"
            assert list(data.parent.glob(".nuo-rollback-*/failed-data/candidate-only"))
            with sqlite3.connect((data / "nuo.db").as_uri() + "?mode=ro", uri=True) as db:
                assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            db.close()
        finally:
            stop()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "run").mkdir(mode=0o700)
        with patch.dict(os.environ, {"HOME": tmp, "PATH": f"{tmp}/bin:{os.defpath}",
                                     "XDG_RUNTIME_DIR": str(root / "run"),
                                     "DBUS_SESSION_BUS_ADDRESS": "unix:path=/nonexistent"}, clear=True):
            manager_env = f"HOME={tmp}\nXDG_RUNTIME_DIR={root / 'run'}\n"
            with patch.object(upgrade, "output", return_value=manager_env):
                with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(root / ".config")}):
                    upgrade.check_environment()
                with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(root / "other")}):
                    try:
                        upgrade.check_environment()
                    except RuntimeError as error:
                        assert "XDG_CONFIG_HOME" in str(error)
                    else:
                        raise AssertionError("mismatched XDG_CONFIG_HOME accepted")
            exercise(root, Path(sys.argv[1]).resolve())
    print("running service rollback passed")

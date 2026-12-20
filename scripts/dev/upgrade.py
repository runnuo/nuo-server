"""Offline Linux user-service cutover. Run during a maintenance window."""
import fcntl
import http.client
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

SOCKET = "nuo-server.socket"
SERVICE = "nuo-server.service"


def output(*args):
    return subprocess.check_output(args, text=True, timeout=30).strip()


def manager(*args, check=True):
    return subprocess.run(["systemctl", "--user", *args], check=check, timeout=330,
                          stdout=subprocess.DEVNULL).returncode


def check_target(path):
    if path.is_symlink() or (path.exists() and (not path.is_file() or path.stat().st_uid != os.getuid())):
        raise RuntimeError(f"refusing to replace {path}")


def ready(server):
    record = Path(output(server, "--print-discovery-path"))
    version = output(server, "--version").split()[1]
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        try:
            info = json.loads(record.read_text())
            if not server.samefile(f"/proc/{int(info['pid'])}/exe"):
                raise ValueError("wrong service image")
            conn = http.client.HTTPConnection("127.0.0.1", int(info["port"]), timeout=2)
            try:
                conn.request("GET", "/healthz")
                response = conn.getresponse()
                health = json.loads(response.read())
            finally:
                conn.close()
            if health["phase"]["phase"] == "failed":
                raise RuntimeError("service initialization failed")
            if (response.status == 200 and health["version"] == info["version"] == version
                    and health["phase"]["phase"] == "ready"
                    and health["persistence_health"]["kind"] == "healthy"):
                print(f"Ready pid={info['pid']} protocol={info['protocol']} version={version}")
                return
        except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError):
            pass
        time.sleep(0.25)
    raise TimeoutError("service did not become ready")


def stop():
    # One systemd transaction prevents socket reactivation between stops.
    manager("stop", SOCKET, SERVICE)


def check_environment():
    # Never log manager environment values. They may contain credentials.
    env = dict(line.split("=", 1) for line in output("systemctl", "--user", "show-environment").splitlines()
               if "=" in line)
    # An explicit XDG default in a login shell matches an unset manager value.
    defaults = {
        "HOME": "", "XDG_RUNTIME_DIR": "",
        "XDG_DATA_HOME": str(Path.home() / ".local/share"),
        "XDG_CONFIG_HOME": str(Path.home() / ".config"),
        "XDG_STATE_HOME": str(Path.home() / ".local/state"),
    }
    for key, default in defaults.items():
        if (env.get(key) or default) != (os.getenv(key) or default):
            raise RuntimeError(f"systemd and installer disagree on {key}")
    for key in set(env) | set(os.environ):
        if key == "NUO_HOME" or (key.startswith("NUO_") and key.endswith("_DIR")):
            if env.get(key) or os.getenv(key):
                raise RuntimeError(f"custom path {key} requires a manual upgrade")


def check_offline(data):
    lock = data / "nuo.db.owner.lock"
    if lock.exists():
        check_target(lock)
        with lock.open("rb") as lease:
            fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)


def install(candidate, server):
    check_target(server)
    if not candidate.is_file() or not os.access(candidate, os.X_OK):
        raise RuntimeError(f"missing executable {candidate}")
    if (server.parent.parent / "share/nuo/installer/server.sha256").exists():
        raise RuntimeError("use the owning release installer")
    check_environment()
    units = Path(os.getenv("XDG_CONFIG_HOME") or Path.home() / ".config") / "systemd/user"
    files = [units / SERVICE, units / SOCKET]
    for unit in files:
        check_target(unit)
    if files[0].exists() and f"ExecStart={server}" not in files[0].read_text().splitlines():
        raise RuntimeError("different service registration, check PREFIX")
    for unit in files:
        if output("systemctl", "--user", "show", "-p", "DropInPaths", "--value", unit.name):
            raise RuntimeError(f"unit overrides require manual upgrade: {unit}")
        fragment = output("systemctl", "--user", "show", "-p", "FragmentPath", "--value", unit.name)
        if fragment and Path(fragment) != unit:
            raise RuntimeError(f"refusing to replace {fragment}")
        if unit.exists() and any(line.strip().startswith(("EnvironmentFile=", "Environment=NUO_", "Environment=XDG_"))
                                 for line in unit.read_text().splitlines()):
            raise RuntimeError(f"unit environment requires manual upgrade: {unit}")
    old = server.exists()
    registered = [unit for unit in files if unit.exists()]
    if registered and (not old or len(registered) != 2):
        raise RuntimeError("repair partial registration before upgrading")
    active = [name for name in (SOCKET, SERVICE) if manager("is-active", "--quiet", name, check=False) == 0]
    if active and not registered:
        raise RuntimeError("unmanaged service is active")
    enabled = manager("is-enabled", "--quiet", SOCKET, check=False) == 0
    data = Path(output(candidate, "--print-data-path"))
    expected = Path(os.getenv("XDG_DATA_HOME") or Path.home() / ".local/share") / "nuo"
    if data != expected or data.resolve() != data:
        raise RuntimeError(f"unexpected data directory {data}")
    if not data.is_absolute() or data.name != "nuo" or data.is_symlink() or data in server.parents:
        raise RuntimeError(f"unsupported data location {data}")
    if data.exists() and (not data.is_dir() or data.stat().st_uid != os.getuid()):
        raise RuntimeError(f"unmanaged data directory {data}")
    data.parent.mkdir(parents=True, exist_ok=True)
    backup = Path(tempfile.mkdtemp(prefix=".nuo-rollback-", dir=data.parent))
    print(f"Recovery directory {backup}", file=sys.stderr, flush=True)
    if old:
        shutil.copy2(server, backup / "nuo-server")
    for unit in registered:
        shutil.copy2(unit, backup / unit.name)
    with tempfile.TemporaryDirectory(dir=server.parent) as work:
        staged = Path(work) / "nuo-server"
        shutil.copyfile(candidate, staged)
        staged.chmod(0o755)
        output(staged, "--version")
        # The service command refuses foreign units. Check exactly the same
        # rendered bytes before interrupting a healthy installation.
        for unit in registered:
            rendered = subprocess.check_output(
                [staged, "--print-systemd-unit", unit.suffix[1:]], timeout=30)
            expected = rendered.replace(os.fsencode(staged), os.fsencode(server))
            if unit.read_bytes() != expected:
                raise RuntimeError(f"unit template changed, migrate manually: {unit}")
        changed = False
        try:
            if registered:
                stop()
            if data.exists():
                check_offline(data)
                subprocess.run(["cp", "-a", "--reflink=auto", "--", data, backup / "data"], check=True)
                db = backup / "data/nuo.db"
                if db.exists():
                    with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as conn:
                        if conn.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                            raise RuntimeError("snapshot failed SQLite quick_check")
                    conn.close()
            staged.replace(server)
            changed = True
            subprocess.run([server, "service", "install"], check=True, timeout=330)
            subprocess.run([server, "service", "start"], check=True, timeout=330)
            ready(server)
        except BaseException:
            if changed:
                if registered or any(unit.exists() for unit in files):
                    stop()
                    if not enabled:
                        manager("disable", SOCKET)
                # Never discard a failed migration or writes accepted during startup.
                if data.exists():
                    check_offline(data)
                    data.rename(backup / "failed-data")
                if (backup / "data").exists():
                    (backup / "data").rename(data)
                if old:
                    shutil.copy2(backup / "nuo-server", staged)
                    staged.replace(server)
                else:
                    server.unlink()
                for unit in files:
                    if unit in registered:
                        shutil.copy2(backup / unit.name, unit)
                    else:
                        unit.unlink(missing_ok=True)
                manager("daemon-reload")
            if active:
                manager("start", *active)
                if SERVICE in active:
                    ready(server)
            raise


if __name__ == "__main__":
    if sys.platform != "linux" or os.getenv("NUO_HOME"):
        raise SystemExit("requires the Linux user systemd instance")
    os.umask(0o077)
    prefix = Path(os.getenv("PREFIX") or Path.home() / ".local")
    bindir = (prefix / "bin").resolve()
    bindir.mkdir(parents=True, exist_ok=True)
    with (bindir / ".nuo-server.install.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        install(Path(sys.argv[1]), bindir / "nuo-server")

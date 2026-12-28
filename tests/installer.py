"""Exercise the release installer offline with a disposable prefix and mock services."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"
TARGET = "x86_64-unknown-linux-gnu"


def exercise(home):
    prefix = home / "Nuo test prefix"
    manifest = home / "manifest.json"
    config = home / "config"
    env = dict(HOME=str(home), XDG_CONFIG_HOME=str(config), TMPDIR=str(home),
               PATH=f"{home}:{os.defpath}", NUO_UPDATE_MANIFEST_URL=manifest.as_uri())

    def stub(name, body):
        path = home / name
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
        path.chmod(0o755)

    stub("uname", 'case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; *) exit 1 ;; esac')
    stub("systemctl", 'echo "$*" >> "$HOME/service-calls"')
    stub("curl", """
while [ "$1" != "--output" ]; do shift; done
cp "$HOME/manifest.json" "$2"
touch "$HOME/fetched"
""")

    def run(*args, fail=False, systemd=False):
        options = [] if systemd else ["--no-systemd"]
        result = subprocess.run(["sh", INSTALLER, "--prefix", prefix, *options, *args],
                                cwd=home, env=env, capture_output=True, text=True, timeout=15)
        assert (result.returncode != 0) == fail, (args, result.stdout, result.stderr)

    release = {"version": "v0.1.0", "protocol": 50}
    components = {"cli": "nuo", "server": "nuo-server"}
    for key, binary in components.items():
        source = home / binary
        source.write_bytes(binary.encode())
        digest = hashlib.sha256(source.read_bytes()).hexdigest()
        release[key] = {TARGET: {"url": source.as_uri(), "sha256": digest}}
    manifest.write_text(json.dumps(release))

    def installed(*selected):
        for key, binary in components.items():
            dest = prefix / "bin" / binary
            receipt = prefix / "share" / f"nuo-{key}" / "installer" / f"{key}.sha256"
            if key in selected:
                assert os.access(dest, os.X_OK) and dest.read_bytes() == binary.encode()
                assert receipt.read_text().strip() == release[key][TARGET]["sha256"]
            else:
                assert not dest.exists() and not receipt.exists()

    unit = config / "systemd/user/nuo-server.service"
    unit.parent.mkdir(parents=True)
    unit.write_text("preserve me")
    run("--help")
    run("--cli-only", "--server-only", fail=True)
    run("--cli-only", "--version", "0.1.0")
    installed("cli")
    run("--cli-only", "--uninstall")
    run("--server-only")
    installed("server")
    run()
    installed("cli", "server")
    # A bad CLI download must leave the already validated server untouched.
    server = prefix / "bin/nuo-server"
    original = server.stat()
    (home / "nuo").write_bytes(b"bad checksum")
    run(fail=True)
    assert server.stat().st_ino == original.st_ino, "partial upgrade replaced the server"
    installed("cli", "server")
    run("--uninstall")
    installed()
    assert not (home / "service-calls").exists(), "--no-systemd invoked systemctl"
    assert unit.is_file() and unit.read_text() == "preserve me", "unrelated service changed"

    # Use the intact server artifact to isolate version and URL policy failures.
    run("--version=v0.2.0", "--server-only", fail=True)
    env["NUO_UPDATE_MANIFEST_URL"] = "https://example.invalid/manifest.json"
    run("--server-only", fail=True)
    assert (home / "fetched").exists()
    installed()
    # Mock the release endpoints and render an actual unit with a spaced prefix.
    del env["NUO_UPDATE_MANIFEST_URL"]
    release["server"][TARGET]["url"] = "https://example.invalid/nuo-server"
    manifest.write_text(json.dumps(release))
    sums = []
    for ext in ("service", "socket"):
        name = f"nuo-server.{ext}"
        content = (INSTALLER.parent / "deploy/systemd" / name).read_bytes()
        (home / name).write_bytes(content)
        sums.append(f"{hashlib.sha256(content).hexdigest()}  {name}\n")
    (home / "SHA256SUMS").write_text("".join(sums))
    stub("curl", """
while [ "$1" != "--output" ]; do shift; done
case "$3" in
    */releases/download/v0.1.0/nuo-release-manifest.json) src=manifest.json ;;
    */nuo-server|*/SHA256SUMS|*/nuo-server.service|*/nuo-server.socket) src=${3##*/} ;;
    *) exit 1 ;;
esac
cp "$HOME/$src" "$2"
""")
    run("--server-only", "--version=v0.1.0", systemd=True)
    installed("server")
    assert f'ExecStart="{server}"' in unit.read_text().splitlines()
    assert (home / "service-calls").read_text().strip() == "--user daemon-reload"
    run("--server-only", "--uninstall", systemd=True)
    installed()
    assert not unit.exists()

    # Stop at --help if an invalid argument is accidentally accepted.
    for option in ("--prefix=", "--version="):
        run(option, "--help", fail=True)


with tempfile.TemporaryDirectory() as tmp:
    exercise(Path(tmp).resolve())
print("release installer ok")

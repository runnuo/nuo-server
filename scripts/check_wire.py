"""Exercise an isolated real daemon with a dependency-free Node 22+ Wire peer."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def mount_workflow(server, home, env, package):
    """Prepare a paused workflow in this fixture's disposable instance."""
    def plugin(*args):
        return subprocess.check_output(
            [server, "plugin", *args], env=env, cwd=home, timeout=30, text=True
        )

    receipt = json.loads(plugin("install", package.resolve(), "--json"))
    bundle, = receipt["inventory"]["bundles"]
    plan = "wire-review"
    draft = plugin("draft", bundle["digest"], plan, "wire-session")
    section = "[schedules.app]"
    if draft.count(section) != 1 or "enabled = false" not in draft:
        raise RuntimeError("expected one disabled workflow draft")
    config = Path(home) / "nuo-server/config/server.toml"
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(draft.replace(section, section + '\nremote_actions = ["status"]'),
                      encoding="utf-8")
    env["NUO_TEST_EXTENSION_PLAN"] = plan


def stage_capabilities(home, env):
    """The connector must stay blocked until its command has been reviewed."""
    root = Path(home) / "nuo-server"
    skill = root / "data/skills/wire-review"
    skill.mkdir(parents=True)
    (skill / "SKILL.md").write_text(
        "---\nname: wire-review\ndescription: Check the fixture\ntags: [review]\n---\nPrivate fixture body\n",
        encoding="utf-8",
    )
    config = root / "config/agent.toml"
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(
        '[mcp.fixture]\ncommand = ["unreviewed-wire-fixture"]\nenabled = false\n',
        encoding="utf-8",
    )
    env["NUO_TEST_SKILL"] = "wire-review"


def check(server, peer, workflow=None, capabilities=False):
    with tempfile.TemporaryDirectory() as home:
        env = dict(os.environ, NUO_HOME=home)
        if capabilities:
            stage_capabilities(home, env)
        record = Path(subprocess.check_output(
            [server, "--print-discovery-path"], env=env, text=True, cwd=home
        ).strip())
        if not record.resolve().is_relative_to(Path(home).resolve()):
            raise RuntimeError("daemon discovery escaped the test directory")
        daemon = subprocess.Popen(
            [server, "run", "--port", "0", "--grace", "1"], cwd=home, env=env
        )
        try:
            for _ in range(200):
                if daemon.poll() is not None:
                    raise RuntimeError("daemon exited during startup")
                if record.exists():
                    break
                time.sleep(0.05)
            info = json.loads(record.read_bytes())
            if info["protocol"] != 54 or not info["local_endpoint"] or "uds_path" in info:
                raise RuntimeError("expected Wire 54 discovery")
            if not info["token"] or info["pid"] != daemon.pid or not info["port"]:
                raise RuntimeError("expected an authenticated test daemon")
            subprocess.run([server, "plugin", "list", "--json"], env=env, cwd=home,
                           stdout=subprocess.DEVNULL, timeout=30, check=True)
            env.update(DAEMON_URL=f"http://127.0.0.1:{info['port']}", DAEMON_TOKEN=info["token"])
            if workflow:
                mount_workflow(server, home, env, workflow)
            if peer:
                env["NUO_TEST_DISCOVERY"] = str(record)
                subprocess.run(peer, env=env, timeout=360, check=True)
            else:
                subprocess.run(["node", ROOT / "tests/daemon-smoke.mjs"], env=env, cwd=home,
                               timeout=40, check=True)
        finally:
            daemon.terminate()
            try:
                daemon.wait(timeout=10)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, default=ROOT / "target/debug/nuo-server")
    parser.add_argument("--workflow", type=Path,
                        help="install one draftable workflow and share only its status")
    parser.add_argument("--capabilities", action="store_true",
                        help="provide one user skill and a disabled, untrusted MCP connector")
    parser.add_argument("--peer", nargs=argparse.REMAINDER,
                        help="run a consumer command in the caller's directory instead of Node")
    args = parser.parse_args()
    if args.peer == []:
        parser.error("--peer requires a command")
    check(args.server.resolve(), args.peer, args.workflow, args.capabilities)

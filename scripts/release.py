"""Assemble the verified Linux pair. Never build or publish from this step."""
import hashlib
import json
import os
import platform
from pathlib import Path
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT.parent / "nuo-cli"
LIB = ROOT.parent / "nuo-lib"
AGENT = ROOT.parent / "nuo-agent"
SOURCES = (ROOT, CLI, LIB, AGENT)
TRIPLE = "x86_64-unknown-linux-gnu"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def version(repo):
    manifest = tomllib.loads((repo / "Cargo.toml").read_text())
    return manifest["workspace"]["package"]["version"]


def main():
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise SystemExit(f"packaging requires a {TRIPLE} runner")
    versions = {version(repo) for repo in SOURCES}
    if len(versions) != 1:
        raise SystemExit("workspace versions differ")
    tag = "v" + versions.pop()
    if os.getenv("GITHUB_REF_TYPE") == "tag" and os.environ["GITHUB_REF_NAME"] != tag:
        raise SystemExit("tag differs from package version")
    server = Path(os.getenv("NUO_TEST_SERVER_BIN", ROOT / "target/release/nuo-server")).resolve()
    cli = Path(os.getenv("NUO_TEST_BIN", CLI / "target/release/nuo")).resolve()
    dist = ROOT / "dist"
    dist.mkdir(exist_ok=True)
    if any(dist.iterdir()):
        raise SystemExit("stage into an empty dist directory")
    protocol = int(output(server, "--print-protocol-version"))
    for binary in (server, cli):
        if output(binary, "--version").split()[1] != tag[1:]:
            raise SystemExit(f"wrong binary version in {binary}")
        shutil.copy2(binary, dist / f"{binary.name}-{TRIPLE}")
    name = f"nuo-{TRIPLE}"
    manifest = {"version": tag, "protocol": protocol, "artifacts": {TRIPLE: {
        "url": f"https://github.com/runnuo/nuo-server/releases/download/{tag}/{name}",
        "sha256": digest(dist / name),
    }}}
    (dist / "nuo-release-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    sources = {}
    for repo in SOURCES:
        commit = output("git", "-C", repo, "rev-parse", "HEAD") if (repo / ".git").exists() else None
        if os.getenv("GITHUB_REF_TYPE") == "tag":
            if not commit or output("git", "-C", repo, "status", "--porcelain"):
                raise SystemExit(f"release requires a clean checkout of {repo.name}")
            if output("git", "-C", repo, "rev-list", "-n", "1", f"refs/tags/{tag}") != commit:
                raise SystemExit(f"{repo.name} is not at {tag}")
        sources[repo.name] = {"revision": commit, "lock_sha256": digest(repo / "Cargo.lock")}
    (dist / "sources.json").write_text(json.dumps(sources, indent=2) + "\n")
    checks = "".join(f"{digest(path)}  {path.name}\n" for path in sorted(dist.iterdir()))
    (dist / "SHA256SUMS").write_text(checks)


if __name__ == "__main__":
    main()

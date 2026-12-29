"""Enforce nuo-server boundaries using this workspace's own Cargo graph."""
import json
import re
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
ALLOWED = {
    "nuo-trust": [],
    "nuo-model-routing": ["nuo-host", "nuo-model-wire", "nuo-persistence", "nuo-protocol"],
    "nuo-persistence": ["nuo-authorization", "nuo-host", "nuo-protocol", "nuo-trust"],
    "nuo-server": ["nuo-app-sdk", "nuo-agent", "nuo-agent-tools", "nuo-authorization", "nuo-context", "nuo-host", "nuo-model-routing", "nuo-model-wire", "nuo-persistence", "nuo-plugin-host", "nuo-protocol", "nuo-sessions", "nuo-skills", "nuo-tool-execution", "nuo-tool-sdk", "nuo-wire-server", "nuo-workspace", "nuo-trust"],
    "nuo-sessions": ["nuo-protocol"],
    "nuo-wire-server": ["nuo-host", "nuo-protocol"],
    "nuo-plugin-host": ["nuo-app-sdk", "nuo-host", "nuo-model-routing", "nuo-model-wire", "nuo-persistence", "nuo-protocol", "nuo-tool-sdk", "nuo-trust"],
}
SIBLINGS = {
    "nuo-app-sdk": "nuo-lib",
    "nuo-agent": "nuo-agent",
    "nuo-agent-tools": "nuo-agent",
    "nuo-authorization": "nuo-agent",
    "nuo-context": "nuo-agent",
    "nuo-host": "nuo-lib",
    "nuo-model-wire": "nuo-lib",
    "nuo-protocol": "nuo-lib",
    "nuo-skills": "nuo-agent",
    "nuo-tool-execution": "nuo-agent",
    "nuo-tool-sdk": "nuo-lib",
    "nuo-workspace": "nuo-agent",
}


def cargo(*args):
    return subprocess.check_output(["cargo", *args], cwd=ROOT, text=True)


packages = json.loads(cargo("metadata", "--locked", "--no-deps", "--format-version", "1"))["packages"]
names = {p["name"] for p in packages}
if names != ALLOWED.keys():
    raise SystemExit(f"unreviewed workspace membership change: {names ^ ALLOWED.keys()}")
for package in packages:
    name = package["name"]
    expected_root = ROOT if name == "nuo-server" else ROOT / "crates" / name
    if Path(package["manifest_path"]).parent != expected_root:
        raise SystemExit(f"unexpected package location for {name}: {package['manifest_path']}")
    deps = package["dependencies"]
    if name == "nuo-trust" and deps:
        raise SystemExit("nuo-trust must remain dependency-free")
    if name in ["nuo-wire-server", "nuo-server"] and not any(
        d["name"] == "nuo-protocol" and d["kind"] is None and "wire" in d["features"]
        for d in deps
    ):
        raise SystemExit(f"{name} must enable Wire directly")
    for dep in deps:
        target = dep["name"]
        if not target.startswith("nuo-"):
            continue
        if target not in ALLOWED[name]:
            raise SystemExit(f"forbidden dependency: {name} -> {target}")
        if target in names:
            if dep.get("path") != str(ROOT / "crates" / target):
                raise SystemExit(f"{name} must use the workspace source of {target}")
        else:
            expected_git = f"git+https://github.com/runnuo/{SIBLINGS[target]}.git"
            source = dep.get("source") or ""
            if not source.startswith(expected_git):
                raise SystemExit(f"{name} must resolve {target} from {expected_git}, got {source!r}")

# Dev dependencies must not leak into the daemon through normal or build edges.
tree = cargo("tree", "--locked", "-p", "nuo-server", "-e", "normal,build",
             "--prefix", "none", "--format", "{p} [{f}]")
for line in tree.splitlines():
    name = line.split()[0]
    features = line.rsplit("[", 1)[-1].split("]")[0].split(",")
    if name in {"mockito", "wat"} or (name == "nuo-host" and "test-path-override" in features):
        raise SystemExit(f"test dependency in daemon build: {line}")

# Cargo enforces package edges. Check direct Rust paths for capability
# modules that share the application package and must stay reusable within it.
CAPABILITIES = {"acp", "workflows", "schedules", "jobs", "media", "voice", "computer", "memory", "providers", "security", "workspace", "integrations"}
OUTER = r"(?:daemon|transport|composition|hosting|handlers)"
REVERSE_EDGE = re.compile(r"\bcrate\s*::\s*(?:\{[^}]*?\b)?" + OUTER + r"\b")
OPEN_INSTANCE = re.compile(r"\bPersistenceHandle\s*::\s*(?:open|for_instance)\b")
ENTRY_POINTS = {
    "src/daemon/storage.rs",
    "src/composition/bootstrap.rs",
    "src/composition/provider_registry.rs",
    "src/test_support.rs",
}


def check_source(path, source):
    # Check code, excluding standalone line comments and rustdoc links.
    code = re.sub(r"(?m)^\s*//[^\n]*", "", source)
    relative = path.relative_to(ROOT)
    if relative.parts[0] == "src" and Path(relative.parts[1]).stem in CAPABILITIES:
        if match := REVERSE_EDGE.search(code):
            raise SystemExit(f"{relative}: reverse application dependency {match.group()}")
    if relative.as_posix() not in ENTRY_POINTS and OPEN_INSTANCE.search(code):
        raise SystemExit(f"{relative}: inject the instance writer at composition time")
    if relative.parts[:2] == ("src", "hosting") and re.search(r"\.\s*reader\s*\(", code):
        raise SystemExit(f"{relative}: use an asynchronous persistence query")


for directory in [ROOT / "src", ROOT / "crates/nuo-plugin-host/src"]:
    for path in directory.rglob("*.rs"):
        check_source(path, path.read_text(encoding="utf-8"))

print(f"{len(names)} packages and {len(CAPABILITIES)} application modules passed dependency checks")

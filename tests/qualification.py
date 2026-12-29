"""Hermetic concurrent turns, crash recovery and offline restore on Linux."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
SERVER = Path(os.getenv("NUO_TEST_SERVER_BIN", ROOT / "target/release/nuo-server")).resolve()
CLI_SIBLING = "nuo-cli-local" if ROOT.name == "nuo-server-local" else "nuo-cli"
CLI_ROOT = Path(os.getenv("NUO_CLI_ROOT", ROOT.parent / CLI_SIBLING))
CLI = Path(os.getenv("NUO_TEST_BIN", CLI_ROOT / "target/release/nuo")).resolve()


class MockServer(ThreadingHTTPServer):
    request_queue_size = 128


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.headers.get("Authorization") != "Bearer test-key" or req["model"] != "mock-1":
            self.send_error(400)
            return
        msg = {"content": "pong", "role": "assistant"}
        if req.get("stream"):
            kind = "text/event-stream"
            parts = [{"index": 0, "delta": msg}, {"index": 0, "delta": {}, "finish_reason": "stop"}]
            data = "".join("data: " + json.dumps({"id": "mock", "object": "chat.completion.chunk",
                                                 "choices": [p]}) + "\n\n" for p in parts)
            data += "data: [DONE]\n\n"
        else:
            kind = "application/json"
            data = json.dumps({"id": "mock", "object": "chat.completion",
                               "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}]})
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data.encode())


def configure(home, port):
    config, state = home / "nuo-server/config", home / "nuo-server/state"
    config.mkdir(parents=True)
    state.mkdir()
    (config / "model_providers.toml").write_text(f'''version = 1
[providers.mock-provider]
root_url = "http://127.0.0.1:{port}/v1"
default_protocol = "openai-chat-completions"
catalog = {{ source = "none" }}
[[model_providers.mock-provider.inject]]
id = "mock-1"
''')
    (state / "connections.toml").write_text('[[connections]]\nname="mock"\nprovider="mock-provider"\n')
    (state / "credentials.toml").write_text('[connections]\nmock="test-key"\n')
    (config / "client.toml").write_text('[connection]\ndefault_connection="mock"\ndefault_model="mock-1"\n')


def command(home, *args):
    return dict(args=args, env={"HOME": str(home), "NUO_HOME": str(home), "PATH": os.defpath,
                                "TERM": "dumb", "NUO_PORT": "0", "NO_COLOR": "1"},
                cwd=home, stdin=subprocess.DEVNULL)


def cli(home, *args):
    proc = subprocess.run(**command(home, CLI, *args), capture_output=True, timeout=60, text=True)
    if proc.returncode:
        raise RuntimeError(f"{args} failed: {proc.stderr[-500:]} {proc.stdout[-500:]}")
    return proc.stdout


@contextmanager
def daemon(home):
    proc = subprocess.Popen(**command(home, SERVER, "--port", "0"), stdout=subprocess.DEVNULL)
    try:
        record = home / "nuo-server/instance/server.json"
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"premature exit {proc.returncode}")
            try:
                info = json.loads(record.read_text())
                if info["pid"] == proc.pid:
                    url = f"http://127.0.0.1:{info['port']}/readyz"
                    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(url, timeout=1) as reply:
                        if json.load(reply)["ready"]:
                            break
            except (OSError, ValueError, KeyError):
                pass
            time.sleep(.05)
        else:
            raise TimeoutError("readiness deadline")
        check = json.loads(cli(home, "status", "--check", "--json"))
        if not check["ok"] or check["protocol"] != info["protocol"]:
            raise RuntimeError("CLI readiness mismatch")
        yield proc
        if proc.poll() is None:
            proc.terminate()
            if proc.wait(timeout=30):
                raise RuntimeError("unclean shutdown")
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)


def turn(home, index):
    start = time.monotonic()
    rows = cli(home, "--new", "--headless", "-p", f"ping {index}", "--json")
    events = [json.loads(line) for line in rows.splitlines() if line]
    if not (any(e.get("delta") == "pong" for e in events) and
            any(e.get("type") == "round_completed" for e in events)):
        raise RuntimeError(f"incomplete turn {index}: {rows[-300:]}")
    return (time.monotonic() - start) * 1000


def ids(home):
    rows = json.loads(cli(home, "thread", "ls", "--json"))
    return {row.get("thread_id") or row["id"] for row in rows}


def exercise(home, args):
    durations = []
    peak_rss = peak_fds = peak_wal = 0
    with daemon(home) as proc, ThreadPoolExecutor(args.workers) as pool:
        start = time.monotonic()
        while len(durations) < args.rounds or time.monotonic() - start < args.seconds:
            first = len(durations)
            batch = min(args.workers, max(1, args.rounds - first)) if not args.seconds else args.workers
            durations.extend(pool.map(lambda n: turn(home, n), range(first, first + batch)))
            stats = Path(f"/proc/{proc.pid}/status").read_text().splitlines()
            rss = next(line for line in stats if line.startswith("VmRSS"))
            rss_kib = int(rss.split()[1])
            fds = len(list(Path(f"/proc/{proc.pid}/fd").iterdir()))
            peak_rss = max(peak_rss, rss_kib)
            peak_fds = max(peak_fds, fds)
            try:
                wal_bytes = (home / "nuo-server/data/nuo.db-wal").stat().st_size
            except FileNotFoundError:
                wal_bytes = 0
            peak_wal = max(peak_wal, wal_bytes)
            print(json.dumps(dict(turns=len(durations), rss_kib=rss_kib, fds=fds,
                                  wal_bytes=wal_bytes)), flush=True)
            if (fds > args.max_fds or rss_kib > args.max_rss_mib * 1024
                    or wal_bytes > args.max_wal_mib * 1024**2):
                raise RuntimeError(f"resource budget exceeded at {len(durations)} turns")
            if args.seconds:
                time.sleep(1)
        before = ids(home)
        if len(before) != len(durations):
            raise RuntimeError(f"expected {len(durations)} distinct threads, found {len(before)}")
        proc.kill()
        proc.wait(timeout=10)
    restart = time.monotonic()
    with daemon(home):
        restart_ms = round((time.monotonic() - restart) * 1000, 1)
        if ids(home) != before:
            raise RuntimeError("acknowledged threads changed after crash")
    copy = home.parent / "restored"
    shutil.copytree(home / "nuo-server", copy / "nuo-server", ignore=shutil.ignore_patterns("instance", "cache"))
    db = copy / "nuo-server/data/nuo.db"
    with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as conn:
        if conn.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise RuntimeError("restored database failed integrity_check")
    conn.close()
    with daemon(copy):
        if ids(copy) != before:
            raise RuntimeError("restored history differs")
        turn(copy, "after restore")
    durations.sort()
    print(json.dumps({"turns": len(durations), "workers": args.workers,
                      "peak_wal_bytes": peak_wal,
                      "peak_fds": peak_fds, "peak_rss_kib": peak_rss, "restart_ms": restart_ms,
                      "p50_ms": round(durations[math.ceil(len(durations)*.5)-1], 1),
                      "p95_ms": round(durations[math.ceil(len(durations)*.95)-1], 1),
                      "crash_recovery": "passed", "restore": "passed"}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--rounds", type=int, default=8)
    parser.add_argument("--seconds", type=int, default=0)
    parser.add_argument("--max-fds", type=int, default=256)
    parser.add_argument("--max-rss-mib", type=int, default=512)
    parser.add_argument("--max-wal-mib", type=int, default=512)
    args = parser.parse_args()
    if min(args.workers, args.rounds, args.max_fds, args.max_rss_mib, args.max_wal_mib) < 1 or args.seconds < 0:
        parser.error("workers, rounds and resource limits must be positive and seconds nonnegative")
    with tempfile.TemporaryDirectory() as tmp, MockServer(("127.0.0.1", 0), Provider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            home = Path(tmp) / "live"
            configure(home, server.server_port)
            exercise(home, args)
        finally:
            server.shutdown()

"""Check a slow connection, token rotation and process death during a turn."""
import json
from pathlib import Path
import socket
import subprocess
import tempfile
import threading

from qualification import CLI, SERVER, MockServer, Provider, cli, command, configure, daemon, ids, turn


class PausedProvider(Provider):
    pause = threading.Event()
    reached = threading.Event()
    release = threading.Event()

    def do_POST(self):
        if self.pause.is_set():
            self.reached.set()
            self.release.wait(timeout=30)
            return
        super().do_POST()


def storage(home, operation):
    result = subprocess.run(**command(home, SERVER, "storage", operation),
                            check=True, capture_output=True, timeout=30)
    return json.loads(result.stdout)


def exercise(home):
    record = home / "nuo-server/instance/server.json"
    with daemon(home) as proc:
        info = json.loads(record.read_text())
        with socket.create_connection(("127.0.0.1", info["port"]), timeout=15) as slow:
            slow.sendall(b"GET /readyz HTTP/1.1\r\nHost: ")
            turn(home, "before crash")
            try:
                assert slow.recv(1) == b""
            except ConnectionResetError:
                pass
        before = ids(home)
        assert storage(home, "status")["journal"]["segment_bytes"] > 0
        busy = subprocess.run(**command(home, SERVER, "storage", "compact"),
                              capture_output=True, timeout=10)
        assert busy.returncode != 0 and b"lock" in busy.stderr
        assert len(before) == 1
        PausedProvider.pause.set()
        with subprocess.Popen(**command(home, CLI, "--new", "--headless", "-p", "interrupted", "--json"),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as client:
            try:
                assert PausedProvider.reached.wait(timeout=15)
                proc.kill()
                proc.wait(timeout=10)
                stdout, _ = client.communicate(timeout=15)
                assert b'"round_completed"' not in stdout
                assert client.returncode != 0, "interrupted CLI returned success"
            finally:
                PausedProvider.pause.clear()
                PausedProvider.release.set()
                if client.poll() is None:
                    client.kill()
    with daemon(home):
        fresh = json.loads(record.read_text())
        assert fresh["token"] and info["token"] and fresh["token"] != info["token"]
        assert before <= ids(home)
        assert json.loads(cli(home, "status", "--check", "--json"))["ok"]
        turn(home, "after crash")
        # Block creation of new journal segments in this disposable tree.
        # Existing durable threads must survive and no false commit may escape.
        saved = ids(home)
        journal = home / "nuo-server/data/journal"
        backup = home / "prior-journal"
        journal.rename(backup)
        try:
            journal.write_text("unavailable")
            failed = subprocess.run(**command(home, CLI, "--new", "--headless", "-p", "storage failure", "--json"),
                                    capture_output=True, timeout=30)
            assert failed.returncode != 0
            assert b"journal append failed" in failed.stdout
            assert b'"round_completed"' not in failed.stdout
        finally:
            journal.unlink(missing_ok=True)
            backup.rename(journal)
    with daemon(home):
        assert saved <= ids(home)
        turn(home, "after journal repair")
    report = storage(home, "compact")
    assert report["failed_sessions"] == 0 and report["compacted_sessions"] > 0
    assert report["after"]["checkpoint_bytes"] > 0
    assert storage(home, "compact")["compacted_sessions"] == 0
    with daemon(home):
        assert saved <= ids(home)
        resumed = cli(home, "--headless", "--resume", "-p", "after checkpoint", "--json")
        assert '"round_completed"' in resumed and "pong" in resumed
    print("slow header timeout, interrupted turn, token rotation, reconnect, journal failure and checkpoint recovery passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, MockServer(("127.0.0.1", 0), PausedProvider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            configure(Path(tmp), server.server_port)
            exercise(Path(tmp))
        finally:
            server.shutdown()

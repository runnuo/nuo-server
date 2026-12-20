"""Pass real listeners via the systemd protocol in a private foreground process."""
import fcntl
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve()
if len(sys.argv) > 2 and sys.argv[2] == "launch":
    descriptors = [int(v) for v in sys.argv[3:]]
    copies = [fcntl.fcntl(fd, fcntl.F_DUPFD_CLOEXEC, 10) for fd in descriptors]
    for i, fd in enumerate(copies, start=3):
        os.dup2(fd, i, inheritable=True)
    for fd in descriptors:
        if fd >= 3 + len(copies):
            os.close(fd)
    os.environ.update(LISTEN_PID=str(os.getpid()), LISTEN_FDS=str(len(copies)))
    os.execv(binary, [str(binary)])


def test(mode):
    with tempfile.TemporaryDirectory() as tmp, socket.socket() as tcp, \
            socket.socket(socket.AF_UNIX) as unix, socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notify:
        home = Path(tmp)
        notify.settimeout(20)
        notify.bind(tmp + "/notify")
        tcp.bind(("127.0.0.1", 0))
        tcp.listen()
        unix.bind(tmp + "/control.sock")
        unix.listen()
        env = dict(HOME=tmp, NUO_HOME=tmp, NUO_DEV="0", PATH=os.defpath, NOTIFY_SOCKET=tmp + "/notify")
        fds = [s.fileno() for s in mode_to_sockets(mode, tcp, unix)]
        cmd = [sys.executable, Path(__file__).resolve(), binary, "launch", *map(str, fds)]
        with subprocess.Popen(cmd, pass_fds=fds, env=env, cwd=home, stdout=subprocess.DEVNULL) as daemon:
            try:
                if mode == "duplicate":
                    assert daemon.wait(timeout=8) != 0
                    return
                assert notify.recv(256).startswith(b"STATUS=")
                assert notify.recv(256) == b"READY=1"
                discovery = json.loads(next(home.rglob("server.json")).read_text())
                assert discovery["pid"] == daemon.pid
                if mode != "unix":
                    assert discovery["port"] == tcp.getsockname()[1]
                    with socket.create_connection(tcp.getsockname(), timeout=4) as probe:
                        probe.sendall(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                        assert b"200 OK" in probe.recv(256)
                else:
                    assert not discovery.get("port")
                if mode != "tcp":
                    assert discovery["local_endpoint"]["address"] == tmp + "/control.sock"
                else:
                    assert not discovery.get("local_endpoint")
                daemon.terminate()
                assert notify.recv(256) == b"STOPPING=1"
                assert daemon.wait(timeout=10) == 0
                assert (home / "control.sock").is_socket()
            finally:
                if daemon.poll() is None:
                    daemon.kill()


def mode_to_sockets(mode, tcp, unix):
    return {"both":[unix,tcp], "tcp":[tcp], "unix":[unix], "duplicate":[tcp,tcp]}[mode]


for case in ["both", "tcp", "unix", "duplicate"]:
    test(case)
    print("activation", case, "ok")

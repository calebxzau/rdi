"""Test the old script's self-update and N4 against loopback, without player data."""
import argparse
import hashlib
import http.server
import os
from pathlib import Path
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time


def run(old, tree, root):
    platform = "macos-arm64" if sys.platform == "darwin" else "linux-x64"
    script = (tree / "scripts/rdi.sh").read_bytes()
    archive, = (tree / "launcher/bootstrap" / platform).glob("*.tar.gz")
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    requests = []
    bootstrap = f"/update2/{platform}/bootstrap/{digest}"

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            if self.path == f"/update/script/{platform}/hash":
                data = hashlib.sha1(script).hexdigest().encode()
            elif self.path == f"/update/script/{platform}":
                data = script
            elif self.path == bootstrap:
                data = archive.read_bytes()
            else:
                data = b'{"code":-1,"msg":"offline test"}'
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tarfile.open(old) as package:
        package.extractall(root, filter="data")
    app = root / "rdi"
    assert (app / "rdi.sh").read_bytes() != script
    jar = app / "lib/rdi-ui.jar"
    before = hashlib.sha256(jar.read_bytes()).digest()
    files = {"mc/versions/test/saves/world/level.dat": b"test", "dlc/test": b"data",
             "config.toml": b"solidWindow = true\n", "local_credentials.json": b'{"loginInfos":{}}',
             "msa_sessions.json": b"{}"}
    for name, value in files.items():
        path = app / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(value)
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = dict(os.environ, HOME=str(root), RDI_DEBUG_URL=f"http://127.0.0.1:{server.server_port}")
        for key in ("RDI_DATA_DIR", "RDI_SCRIPT_UPDATED", "RDI_PROTO_USR", "RDI_PROTO_PWD"):
            env.pop(key, None)
        entry = "RDI.command" if platform == "macos-arm64" else "rdi.sh"
        log = app / "logs/launcher.log"
        for first in (True, False):
            log.unlink(missing_ok=True)
            proc = subprocess.Popen(["sh", app / entry, "--debug"], cwd=root, env=env, start_new_session=True)
            try:
                for _ in range(150):
                    if log.exists() and " INFO First frame" in log.read_text(errors="replace"):
                        if not first or proc.poll() == 0:
                            break
                    if proc.poll() is not None and proc.returncode:
                        raise RuntimeError(f"Launcher exited {proc.returncode}")
                    time.sleep(.5)
                else:
                    raise RuntimeError("No first frame")
                assert not (root / ".rdi/logs/launcher-stdout.log").exists(), "Compose was started"
                assert not (app / "runtime/.n4-pending").exists()
                assert (app / "rdi.sh").read_bytes() == script
                assert (app / "runtime/installed.json").is_file()
                assert requests.count(bootstrap) == 1
                assert f"/update2/{platform}/latest" in requests
                assert hashlib.sha256(jar.read_bytes()).digest() == before
                for name, value in files.items():
                    assert (app / name).read_bytes() == value, name
                print("PASS", platform, "migration" if first else "relaunch", flush=True)
            except Exception:
                if log.exists():
                    print(log.read_text(errors="replace")[-1400:])
                raise
            finally:
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                proc.wait(timeout=10)
        server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old", type=Path)
    parser.add_argument("tree", type=Path)
    parser.add_argument("--keep", type=Path)
    args = parser.parse_args()
    if args.keep:
        args.keep.mkdir()
        run(args.old.resolve(), args.tree.resolve(), args.keep.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="RDI 迁移 ") as tmp:
            run(args.old.resolve(), args.tree.resolve(), Path(tmp))

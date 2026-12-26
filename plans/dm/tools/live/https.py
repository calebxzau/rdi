"""Run launcher selection against two loopback TLS listeners with a one-use CA."""
import argparse
import base64
import json
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ADDRESS = "127.0.0.2"


def context(executable, work):
    def openssl(*args):
        subprocess.run([executable, *args], cwd=work, check=True, stdout=subprocess.DEVNULL)

    openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-days", "1", "-subj", "/CN=DM test CA", "-keyout", "ca.key", "-out", "ca.pem",
            "-addext", "basicConstraints=critical,CA:TRUE")
    openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-subj", "/CN=DM test", "-keyout", "server.key", "-out", "server.csr")
    Path(work, "server.ext").write_text(f"subjectAltName=IP:{ADDRESS}\nextendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-in", "server.csr", "-days", "1", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "server.pem", "-extfile", "server.ext")
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(Path(work, "server.pem"), Path(work, "server.key"))
    return ctx


def test(options):
    events = []
    api_ticket = None

    class Handler(BaseHTTPRequestHandler):
        def reply(self, data, status=200):
            body = json.dumps({"code": 0, "data": data}).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            direct = self.server.server_port == 15566
            auth = self.headers.get("Authorization")
            if self.path.startswith("/hosts/") and not direct and auth == f"Bearer {api_ticket}" and api_ticket:
                events.append("host")
                self.reply({"id": self.path.split("/")[-1]})
            elif self.path == "/server-entry" and direct and not auth:
                events.append("discover")
                self.reply({"master": {"accelerated": True, "url": f"https://{ADDRESS}:{port}"},
                            "gateway": {"id": 1, "addr": "gateway.example:3456"}})
            elif self.path == "/info" and not auth:
                if direct:
                    events.append("direct")
                    self.reply({"publicHost": "direct.example", "tunnelPort": 15567, "worldCheckpointApiVersion": 3})
                else:
                    events.append("failed")
                    self.reply(None, 504)
            else:
                self.send_error(403)

        def do_POST(self):
            nonlocal api_ticket
            if (self.path != "/api/player/dm-ticket" or self.server.server_port != port
                    or self.headers.get("Authorization") != "Bearer test-login"):
                return self.send_error(403)
            claims = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            claims["sub"] = "66a00000-0000-0000-0000-000100000000"
            events.append(claims["aud"])
            ticket = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=") + ".fixture"
            if claims["aud"] == "api":
                api_ticket = ticket
            self.reply(ticket)

    with tempfile.TemporaryDirectory() as work, ExitStack() as stack:
        ctx = context(options.openssl, work)
        for listen in (15566, 0):
            server = stack.enter_context(ThreadingHTTPServer((ADDRESS, listen), Handler))
            server.socket = ctx.wrap_socket(server.socket, server_side=True)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            stack.callback(server.shutdown)
        port = server.server_port
        env = dict(os.environ, RDI_DM_TEST_PORT=str(port), RDI_DM_TEST_CA=str(Path(work, "ca.pem")),
                   RDI_DM_TEST_CORE=str(options.core.resolve()))
        for key in ("RDI_DM_BACKEND", "RDI_DM_MANAGED_GAME_DIR", "RDI_DM_PREFETCH_GAME_DIR"):
            env.pop(key, None)
        for expected in [["discover", "tunnel", "api", "host", "failed", "direct"], ["discover"]]:
            subprocess.run([options.test, "--ignored", "--exact", "dm::tunnel::tests::https_core_selection_and_failover",
                            "--nocapture"], env=env, check=True, timeout=60)
            if events != expected:
                raise RuntimeError(f"unexpected requests {events}, expected {expected}")
            print(events)
            events.clear()
            env["RDI_DM_BACKEND"] = "kotlin"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--openssl", default="openssl")
    parser.add_argument("--test", type=Path, required=True)
    parser.add_argument("--core", type=Path, required=True)
    test(parser.parse_args())

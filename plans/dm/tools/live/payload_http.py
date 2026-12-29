"""Run only as a child of live.py in a fresh loopback workspace with payload.py inputs."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import threading
import time
from urllib.parse import urlsplit
import uuid


def request(url, data, headers=None):
    target = urlsplit(url)
    if target.scheme != "http" or target.hostname != "127.0.0.1" or not target.port:
        raise ValueError("expected an isolated HTTP endpoint")
    conn = http.client.HTTPConnection(target.hostname, target.port, timeout=30)
    try:
        conn.request("POST" if data is not None else "GET", target.path, body=data, headers=headers or {})
        response = conn.getresponse()
        body = response.read()
        if response.status != 200:
            raise RuntimeError(f"{target.path}: HTTP {response.status}")
        return body
    finally:
        conn.close()


def json_result(data):
    parsed = json.loads(data)
    if parsed["code"] != 0:
        raise RuntimeError(parsed["msg"])
    return parsed["data"]


def ticket(config, aud, host=None):
    fields = {"aud": aud}
    if host:
        fields["room"] = host
    return json_result(request(config["ticketUrl"], json.dumps(fields).encode(),
                              {"Authorization": "Bearer local-test-only", "Content-Type": "application/json"}))


def control(stream, host, token, base):
    packet = (b"DMG2\x01" + uuid.UUID(host).bytes + len(token).to_bytes(2, "big") + token.encode()
              + bytes([base["sequence"]]) + uuid.UUID(base["cycleId"]).bytes + bytes.fromhex(base["manifestSha1"]))
    stream.sendall(packet)
    with stream.makefile("rb") as reader:
        reply = reader.read(19)
    if len(reply) != 19 or reply[0] != 1:
        raise RuntimeError(f"gateway registration failed: {reply[:1]}")
    return str(uuid.UUID(bytes=reply[1:17]))


def respond(stream, stop, errors):
    try:
        while not stop.is_set():
            try:
                opcode = stream.recv(1)
            except TimeoutError:
                continue
            if opcode != b"\x06":
                raise RuntimeError("unexpected control frame")
            stream.sendall(b"\x07")
    except Exception as error:
        errors.append(error)


def codec(*args):
    classpath = Path("classpath.txt").read_text().splitlines()[1]
    subprocess.run(["java.exe", "-Xmx700m", "--enable-native-access=ALL-UNNAMED",
                    "-Drdi.zstd.path=" + Path("zstd.txt").read_text(encoding="utf-8"), "-classpath",
                    "classes;core/META-INF/jarjar/*;" + classpath,
                    "ipcprobe.PayloadCodec", *args], check=True)


def main():
    root = Path(os.environ["RDI_DM_LIVE_DIR"])
    if root.resolve() != Path.cwd() or not (root / "payload.json").exists():
        raise ValueError("invalid test workspace")
    owner, guest = (json.loads(Path(role + ".json").read_text()) for role in ("host", "guest"))
    origin = owner["origin"]
    if origin != guest["origin"]:
        raise ValueError("inconsistent dm-master")
    mods = {"version": 1, "registries": {"overall": hashlib.sha1(b"").hexdigest(), "namespaces": {}}}
    meta = {"hostPlayerId": owner["accountId"], "createRequestId": "01900000-0000-7000-8000-000000000020",
            "modpackId": "01900000-0000-7000-8000-000000000022", "packVer": "1", "name": "P0 payload",
            "modFingerprint": mods, "capturedAtMs": 1700000000000}
    Path("meta.json").write_text(json.dumps(meta))
    Path("mods.json").write_text(json.dumps(mods))
    codec("create")
    host_headers = {"Authorization": "Bearer " + ticket(owner, "api")}
    visitor_headers = {"Authorization": "Bearer " + ticket(guest, "api")}
    initial = json_result(request(origin + "hosts", Path("input.dmin").read_bytes(), host_headers))
    host = initial["id"]
    url = origin + f"hosts/{host}/"
    json_result(request(url + "members", json.dumps({"qq": guest["qq"]}).encode(),
                        {**host_headers, "Content-Type": "application/json"}))
    checkpoint = url + "world-checkpoint/"
    def download(label):
        path = "entries" if label == "entries" else "sync"
        body = request(checkpoint + path, Path(label + ".request").read_bytes(), visitor_headers)
        Path(label + ".response").write_bytes(body)
        return body
    download("cold")
    with socket.create_connection(("127.0.0.1", int(os.environ["RDI_DM_GATEWAY_PORT"])), timeout=10) as stream:
        session = control(stream, host, ticket(owner, "tunnel", host), initial["version"])
        stop = threading.Event()
        errors = []
        stream.settimeout(1)
        worker = threading.Thread(target=respond, args=(stream, stop, errors))
        worker.start()
        try:
            codec("upload", host, session, owner["accountId"])
            download("warm")
            # The normal anchor interval is 180 seconds. Keep the real gateway
            # control connection alive until the first eligible upload.
            print("waiting for anchor interval", flush=True)
            time.sleep(181)
            sha = Path("input.sha1").read_text()
            data = Path("input.dmup").read_bytes()
            if hashlib.sha1(data).hexdigest() != sha:
                raise RuntimeError("invalid packet digest")
            headers = {"X-DM-Session": session, "X-DM-Upload-Sha1": sha}
            version = json_result(request(checkpoint + "upload", data, headers))
            status = json_result(request(checkpoint + "status", None, headers))
            if status["version"] != version or status["uploadSha1"] != sha:
                raise RuntimeError("server receipt mismatch")
            deadline = time.monotonic() + 30
            while "encoded patch exceeds history limit" not in Path("dm-master.log").read_text(encoding="utf-8"):
                if time.monotonic() >= deadline:
                    raise TimeoutError("missing history fallback")
                time.sleep(.2)
            # The server logs the patch limit before publishing the replacement anchor.
            while download("gap")[:2] == b"\x01\x00":
                if time.monotonic() >= deadline:
                    raise TimeoutError("anchor not yet published")
                time.sleep(.5)
            for label in ("entries", "current"):
                download(label)
            codec("verify", host)
            result = {name: Path(name).stat().st_size for name in (
                "input.dmin", "input.dmup", "cold.request", "cold.response", "warm.request", "warm.response",
                "gap.request", "gap.response", "entries.request", "entries.response", "current.request",
                "current.response", "expected.manifest")}
            result.update({"version": version, "uploadSha1": sha, "hostId": host, "players": 2, "gameJvms": 0})
            Path("payload-result.json").write_text(json.dumps(result, indent=2))
            print(result, flush=True)
        finally:
            stop.set()
            worker.join()
            if errors:
                raise errors[0]


if __name__ == "__main__":
    main()

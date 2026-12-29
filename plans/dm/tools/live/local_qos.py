"""One loopback-only pair of DM routes per real Minecraft client."""
import asyncio
from concurrent.futures import Future
from contextlib import AsyncExitStack, contextmanager
import http.client
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from https import ADDRESS, context
from local_tls import relay

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from qos.lab import Lab


def info(port, direct_gateway):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        connection.request("GET", "/info", headers={"Connection": "close"})
        response = connection.getresponse()
        data = response.read()
        if response.status == 200:
            payload = json.loads(data)
            payload["data"]["tunnelPort"] = direct_gateway
            data = json.dumps(payload).encode()
        return response.status, data
    finally:
        connection.close()


async def proxy(reader, writer, port, direct_gateway, entry, inject, info_counts, uploads):
    try:
        header = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 15)
        request, *headers = header[:-4].split(b"\r\n")
        method, target, _ = request.split()
        if method == b"GET" and target == b"/server-entry":
            status, body = 200, json.dumps({"code": 0, "data": entry}).encode()
        elif method == b"GET" and target == b"/info":
            if inject is not None and not inject:
                inject.append("master-html")
                status, body = 503, b"<html>temporary relay failure</html>"
            else:
                status, body = await asyncio.to_thread(info, port, direct_gateway)
                if status == 200:
                    info_counts[str(port)] = info_counts.get(str(port), 0) + 1
        else:
            # One request per connection. Never buffer a checkpoint or a download.
            upload_record = None
            if method == b"POST" and target.endswith(b"/world-checkpoint/upload"):
                length = next((int(h.split(b":", 1)[1]) for h in headers
                               if h.lower().startswith(b"content-length:")), None)
                started = time.monotonic()
                upload_record = {"port": port, "body_bytes": length}
                uploads.append(upload_record)
            upstream, out = await asyncio.open_connection("127.0.0.1", port)
            fields = [line for line in headers if not line.lower().startswith(b"connection:")]
            out.write(b"\r\n".join([request, *fields, b"Connection: close", b"", b""]))

            async def upload():
                while chunk := await reader.read(65536):
                    out.write(chunk)
                    await out.drain()
                out.close()

            task = asyncio.create_task(upload())
            try:
                if upload_record is not None:
                    line = await upstream.readline()
                    writer.write(line)
                    if line.startswith(b"HTTP/"):
                        upload_record["status"] = int(line.split()[1])
                while chunk := await upstream.read(65536):
                    writer.write(chunk)
                    await writer.drain()
                if upload_record is not None:
                    upload_record["elapsed_ms"] = round((time.monotonic() - started) * 1000)
            finally:
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
                out.close()
            return
        kind = "text/html" if body.startswith(b"<") else "application/json"
        writer.write((f"HTTP/1.1 {status} DM\r\nConnection: close\r\nContent-Type: {kind}\r\n"
                      f"Content-Length: {len(body)}\r\n\r\n").encode() + body)
        await writer.drain()
    except (ConnectionError, asyncio.IncompleteReadError, TimeoutError, http.client.HTTPException):
        # A dropped/paused path must reach the client as an interrupted connection.
        pass
    finally:
        writer.close()


@contextmanager
def services(root, master, gateway, issuers, openssl, profile, fault):
    if fault not in (None, "guest-blackhole", "master-html", "guest-close"):
        raise ValueError("unknown QoS fault")
    with tempfile.TemporaryDirectory() as work, Lab(profile, upload_fifo_bytes=1024**2) as lab:
        ctx = context(openssl, work)
        shutil.copyfile(Path(work, "ca.pem"), root / "ca.pem")
        subprocess.run(["keytool.exe", "-importcert", "-noprompt", "-file", root / "ca.pem",
                        "-alias", "dm-test", "-keystore", root / "test.p12", "-storetype", "PKCS12",
                        "-storepass", "isolated"], check=True)
        started = Future()
        injected = []
        info_counts = {}
        uploads = []

        async def serve():
            async with AsyncExitStack() as stack:
                async def listen(handler, tls=True):
                    server = await stack.enter_async_context(await asyncio.start_server(
                        handler, ADDRESS if tls else "127.0.0.1", 0, ssl=ctx if tls else None))
                    return server.sockets[0].getsockname()[1]

                async def close_after_probe(reader, writer):
                    # Only the second connection fails, after a successful DMG2 probe.
                    if len(injected) == 1:
                        injected.append("guest-close")
                        writer.close()
                        return
                    if not injected:
                        injected.append("probe")
                    await relay(reader, writer, gateway)

                endpoints = {}
                for role, issuer in issuers.items():
                    direct = lab.listen(role, "direct", "gateway", gateway)
                    backend = gateway
                    if role == "guest" and fault == "guest-close":
                        backend = await listen(close_after_probe, tls=False)
                    fast = lab.listen(role, "accelerated", "gateway", backend)
                    if role == "guest" and fault == "guest-blackhole":
                        lab.set_fault(role, "accelerated", "blackhole", service="gateway")
                    entry = {"gateway": {"id": 1, "addr": f"127.0.0.1:{fast}"}}
                    for path in ("accelerated", "direct"):
                        port = lab.listen(role, path, "master", master)
                        inject = injected if role == "host" and path == "accelerated" and fault == "master-html" else None
                        front = await listen(lambda r, w, p=port, d=direct, e=entry, i=inject:
                                             proxy(r, w, p, d, e, i, info_counts, uploads))
                        origin = f"https://{ADDRESS}:{front}/"
                        if path == "accelerated":
                            entry["master"] = {"accelerated": True, "url": origin}
                    signing = await listen(lambda r, w, p=issuer: relay(r, w, p))
                    endpoints[role] = origin, f"https://{ADDRESS}:{signing}"
                stop = asyncio.Event()
                started.set_result((endpoints, asyncio.get_running_loop(), stop))
                await stop.wait()

        def run():
            try:
                asyncio.run(serve(), loop_factory=asyncio.SelectorEventLoop)
            except Exception as error:
                if not started.done():
                    started.set_exception(error)
                else:
                    raise

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        endpoints, loop, stop = started.result(timeout=15)
        try:
            yield endpoints
        finally:
            loop.call_soon_threadsafe(stop.set)
            thread.join(timeout=10)
            stats = dict(lab.stats(), fault=fault, injected=injected, info_ok=info_counts, uploads=uploads)
            (root / "qos.json").write_text(json.dumps(stats, indent=2))


def verify(root):
    stats = json.loads((root / "qos.json").read_text())
    lines = {(s["player"], s["service"], s["path"]): s for s in stats["listeners"]}
    fault = stats["fault"]
    for role in stats["players"]:
        for service in ("master", "gateway"):
            fast = lines[role, service, "accelerated"]
            if not fast["accepted"]:
                raise AssertionError(f"{role} never used accelerated {service}")
            fallback = (service == "gateway" and role == "guest" and fault in ("guest-blackhole", "guest-close"))
            route = lines[role, service, "direct"] if fallback else fast
            if min(route["up_bytes"], route["down_bytes"]) == 0:
                raise AssertionError(f"{role} missing traffic for {service} on {route['path']}")
            if service == "gateway" and max(route["up_bytes"], route["down_bytes"]) < 1024:
                raise AssertionError(f"{role} only sent a probe, no game traffic on {route['path']}")
            if fallback and fault == "guest-close" and "guest-close" not in stats["injected"]:
                raise AssertionError("guest disconnect was never injected")
            if fallback and fault == "guest-blackhole" and fast["down_bytes"] != 0:
                raise AssertionError("blackhole unexpectedly forwarded data")
    if fault == "master-html" and ("master-html" not in stats["injected"] or
                                   not stats["info_ok"].get(str(lines["host", "master", "direct"]["port"]))):
        raise AssertionError("Master HTML fallback missing")
    if (root / "large.bin").is_file():
        size = (root / "large.bin").stat().st_size
        if not any((item["body_bytes"] or 0) >= size and item.get("status") == 200
                   for item in stats["uploads"]):
            raise AssertionError("large DM upload missing")
    print("verified QoS routes", stats["profile"], fault, len(stats["players"]), flush=True)

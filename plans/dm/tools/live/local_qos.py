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
from qos.periodic import PeriodicFault, UPLOAD_FAULTS


HOST_FAULTS = (*UPLOAD_FAULTS, "control-ready")


async def refuse_login(reader, writer):
    # Read the two uncompressed frames (handshake and hello) without logging their contents.
    async def skip_frame():
        length = 0
        for shift in (0, 7, 14):
            part = (await reader.readexactly(1))[0]
            length |= (part & 127) << shift
            if part < 128:
                if not 0 < length <= 8192:
                    raise ValueError("unexpected test login frame size")
                await reader.readexactly(length)
                return
        raise ValueError("invalid test login length")

    async with asyncio.timeout(10):
        await skip_frame()
        await skip_frame()
        # Both supported versions use packet 0 and a short JSON component during login.
        reason = b'{"text":"DM test login refusal"}'
        writer.write(bytes([len(reason) + 2, 0, len(reason)]) + reason)
        await writer.drain()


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


async def proxy(reader, writer, port, direct_gateway, entry, inject, info_counts, uploads,
                events, role, path, periodic):
    flow = events.connect(role, path, "master-tls")
    events.record(flow, "both", "accepted")
    try:
        header = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 15)
        request, *headers = header[:-4].split(b"\r\n")
        method, target, _ = request.split()
        if method == b"GET" and target == b"/server-entry":
            events.record(flow, "up", "server-entry")
            status, body = 200, json.dumps({"code": 0, "data": entry}).encode()
        elif method == b"GET" and target == b"/info":
            if inject is not None and not inject:
                inject.append("master-html")
                events.record(flow, "down", "master-html")
                status, body = 503, b"<html>temporary relay failure</html>"
            else:
                status, body = await asyncio.to_thread(info, port, direct_gateway)
                if status == 200:
                    info_counts[str(port)] = info_counts.get(str(port), 0) + 1
                    events.record(flow, "down", "info-ok")
        else:
            # One request per connection. Only the small JSON receipt may be buffered.
            upload_record = None
            action = periodic.choose(method, target, headers) if periodic else None
            if method == b"POST" and target == b"/speedtest/upload":
                events.record(flow, "up", "speed-probe")
            elif method == b"PUT" and b"/candidates/" in target:
                events.record(flow, "up", "candidate-report")
            elif method == b"GET" and target.endswith(b"/world-checkpoint/status"):
                events.record(flow, "up", "checkpoint-status")
            if method == b"POST" and target.endswith(b"/world-checkpoint/upload"):
                length = next((int(h.split(b":", 1)[1]) for h in headers
                               if h.lower().startswith(b"content-length:")), None)
                started = time.monotonic()
                upload_record = {"port": port, "body_bytes": length, "connection": flow["connection"]}
                uploads.append(upload_record)
                events.record(flow, "up", "upload-start", total=length)
            upstream, out = await asyncio.open_connection("127.0.0.1", port)
            fields = [line for line in headers if not line.lower().startswith(b"connection:")]
            out.write(b"\r\n".join([request, *fields, b"Connection: close", b"", b""]))
            if action:
                try:
                    await periodic.forward(action, flow, reader, writer, upstream, out)
                    if upload_record is not None and action == "retry":
                        upload_record["status"] = 200
                finally:
                    out.close()
                return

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
    except (ConnectionError, asyncio.IncompleteReadError, TimeoutError, http.client.HTTPException) as error:
        # A dropped/paused path must reach the client as an interrupted connection.
        events.record(flow, "both", "interrupted", error=error)
    finally:
        writer.close()
        events.record(flow, "both", "closed")


@contextmanager
def services(root, master, gateway, issuers, openssl, profile, fault):
    if fault not in (None, "guest-blackhole", "master-html", "guest-close", "guest-refusal", *HOST_FAULTS):
        raise ValueError("unknown QoS fault")
    if fault in HOST_FAULTS and profile != "Q0":
        raise ValueError("one-shot host faults require Q0")
    with tempfile.TemporaryDirectory() as work, Lab(
            profile, upload_fifo_bytes=1024**2, cut_control=fault == "control-ready") as lab:
        periodic = PeriodicFault(root, fault, lab.events) if fault in UPLOAD_FAULTS else None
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

                async def fail_after_probe(reader, writer):
                    # Only the second connection fails, after a successful DMG2 probe.
                    if len(injected) == 1:
                        injected.append(fault)
                        flow = lab.events.connect("guest", "accelerated", "gateway-backend")
                        lab.events.record(flow, "both", fault)
                        try:
                            if fault == "guest-refusal":
                                await refuse_login(reader, writer)
                        finally:
                            writer.close()
                        return
                    if not injected:
                        injected.append("probe")
                    await relay(reader, writer, gateway)

                endpoints = {}
                for role, issuer in issuers.items():
                    direct = lab.listen(role, "direct", "gateway", gateway)
                    backend = gateway
                    if role == "guest" and fault in ("guest-close", "guest-refusal"):
                        backend = await listen(fail_after_probe, tls=False)
                    fast = lab.listen(role, "accelerated", "gateway", backend)
                    if role == "guest" and fault == "guest-blackhole":
                        lab.set_fault(role, "accelerated", "blackhole", service="gateway")
                    entry = {"gateway": {"id": 1, "addr": f"127.0.0.1:{fast}"}}
                    for path in ("accelerated", "direct"):
                        port = lab.listen(role, path, "master", master)
                        inject = injected if role == "host" and path == "accelerated" and fault == "master-html" else None
                        front = await listen(lambda r, w, p=port, d=direct, e=entry, i=inject, name=role, line=path:
                                             proxy(r, w, p, d, e, i, info_counts, uploads, lab.events,
                                                   name, line, periodic if name == "host" else None))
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
            if periodic:
                stats["periodic"] = periodic.summary()
            (root / "qos.json").write_text(json.dumps(stats, indent=2))


def verify_host_fault(root, stats):
    fault = stats["fault"]
    events = [event for event in stats["events"] if event["role"] == "host"]
    if fault == "control-ready":
        cut, = (event for event in events if event["phase"] == "control-cut")
        restored, = (event for event in events if event["phase"] == "control-recovered")
        control = [event for event in events if event["phase"].startswith("control-")
                   and event["connection"] in (cut["connection"], restored["connection"])]
        expected = ["control-ready", "control-pong", "control-cut",
                    "control-ready", "control-pong", "control-recovered"]
        if [event["phase"] for event in control] != expected:
            raise AssertionError("missing control disconnect or new READY and PONG")
        if cut["connection"] == restored["connection"]:
            raise AssertionError("host control connection did not recover")
        return
    result = stats["periodic"]
    if result["stage"] != "recovered":
        raise AssertionError(f"periodic DMUP did not recover from {fault}")
    sequence = result["target"]["sequence"]
    if int((root / "final.txt").read_text().split("|")[1]) <= sequence:
        raise AssertionError("final checkpoint did not advance beyond the interrupted DMUP")
    trace = [event for event in events if event.get("sequence") == sequence]
    expected = ["upload-initial", fault, "upload-status-confirmed"]
    if fault != "upload-receipt":
        expected.extend(("upload-retry", "upload-retry-confirmed"))
    if [event["phase"] for event in trace] != expected:
        raise AssertionError("unexpected periodic DMUP recovery sequence")
    initial = trace[0]
    if initial["bytes"] != initial["total_bytes"] * UPLOAD_FAULTS[fault] // 100:
        raise AssertionError("wrong DMUP interruption offset")


def verify(root, *, manual_rejoin=False):
    stats = json.loads((root / "qos.json").read_text())
    lines = {(s["player"], s["service"], s["path"]): s for s in stats["listeners"]}
    fault = stats["fault"]
    if fault == "guest-refusal":
        if (stats["injected"] != ["probe", fault] or lines["guest", "gateway", "direct"]["accepted"]
                or lines["guest", "gateway", "accelerated"]["accepted"] < 4
                or not (root / "guest" / "manual-after-refusal").is_file()):
            raise AssertionError("expected a visible login rejection followed only by a manual rejoin")
    if manual_rejoin:
        phases = [e["phase"] for e in stats["events"] if e["role"] == "host"]
        if stats["events_dropped"] or "candidate-report" not in phases or "speed-probe" in phases:
            raise AssertionError("manual rejoin requires candidate registration without active speed tests")
    if fault in HOST_FAULTS:
        verify_host_fault(root, stats)
        if fault == "control-ready" or not (root / "round-1.json").exists():
            print("verified host QoS fault", fault, flush=True)
            return
    # The single-player fixture also provisions an unused guest account.
    roles = ("host",) if manual_rejoin else stats["players"]
    for role in roles:
        for service in ("master", "gateway"):
            fast = lines[role, service, "accelerated"]
            if not fast["accepted"]:
                raise AssertionError(f"{role} never used accelerated {service}")
            fallback = (service == "gateway" and role == "guest" and fault in ("guest-blackhole", "guest-close"))
            route = lines[role, service, "direct"] if fallback else fast
            if min(route["up_bytes"], route["down_bytes"]) == 0:
                raise AssertionError(f"{role} missing traffic for {service} on {route['path']}")
            if service == "gateway":
                if manual_rejoin:
                    if route["accepted"] < 2:
                        raise AssertionError("manual rejoin did not open a second host tunnel")
                elif max(route["up_bytes"], route["down_bytes"]) < 1024:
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
    print("verified QoS routes", stats["profile"], fault, len(roles), flush=True)

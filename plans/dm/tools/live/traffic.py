"""Count only test clients' HTTP bytes, leaving service-to-service traffic outside the meter."""
import asyncio
import json
import threading
import time


class Traffic:
    def __init__(self, root, port, rate=0, final_fault=None, recovery_fault=None,
                 interrupt_download=False, active_download=False):
        self.target = port
        self.rate = rate
        self.root = root
        self.final_fault = final_fault
        self.recovery_fault = recovery_fault
        self.interrupt_download = interrupt_download
        self.active_download = active_download
        self.tasks = set()
        self.error = None
        self.loop = asyncio.new_event_loop()
        self.thread = threading.Thread(target=self.loop.run_forever)
        self.thread.start()
        self.server = self.call(asyncio.start_server(self.handle, "127.0.0.1", 0))
        self.port = self.server.sockets[0].getsockname()[1]

    def intercept(self, endpoint):
        if not self.final_fault or endpoint != "upload":
            return None
        # Inspect only the isolated host. A periodic upload can race with leaving.
        meta, = (self.root / "host/rdi/dm/hosting").glob("*/session-meta.json")
        pending = json.loads(meta.read_text(encoding="utf-8")).get("pendingUpload")
        if not pending or not pending.get("final"):
            return None
        (self.root / "intercepted.json").write_text(json.dumps(pending))
        fault, self.final_fault = self.final_fault, None
        return fault

    def call(self, operation):
        return asyncio.run_coroutine_threadsafe(operation, self.loop).result(timeout=10)

    async def handle(self, source, client):
        task = asyncio.current_task()
        self.tasks.add(task)
        service = None
        try:
            upstream, service = await asyncio.open_connection("127.0.0.1", self.target)
            while True:
                line = await source.readline()
                if not line:
                    break
                started = time.time_ns() // 1_000_000
                method, path, protocol = line.split()
                if protocol != b"HTTP/1.1":
                    raise ValueError("expected HTTP/1.1")
                endpoint = path.split(b"?")[0].split(b"/")[-1].decode("ascii")
                fault = self.intercept(endpoint)
                if fault == "restart":
                    # The final packet is durable. Drop this connection before
                    # sending anything to the service, then require another session.
                    (self.root / "restart-gateway").touch()
                    async with asyncio.timeout(8):
                        while not (self.root / "gateway-restarted").exists():
                            await asyncio.sleep(.05)
                    return
                sent, request = await self.copy(source, service, line)
                line = await upstream.readline()
                if not line:
                    raise asyncio.IncompleteReadError(line, 1)
                status = int(line.split()[1])
                sync = endpoint == "sync" and status == 200 and request[:1] == b"\x01"
                if self.active_download and sync and request[:3] == b"\x01\x00\x01":
                    self.active_download = False
                    await self.hold_refresh(source, client, upstream, line, sent)
                    return
                if self.interrupt_download and endpoint == "sync" and status == 200:
                    self.interrupt_download = False
                    headers = await upstream.readuntil(b"\r\n\r\n")
                    # Preserve HTTP framing but break the socket partway through
                    # a compressed cold download. The fixture contains over 4KiB.
                    partial = await upstream.readexactly(4096)
                    client.write(line + headers + partial)
                    await client.drain()
                    (self.root / "download-interruption.json").write_text(json.dumps({
                        "timeMs": time.time_ns() // 1_000_000, "up": sent,
                        "down": len(line) + len(headers) + len(partial)
                    }))
                    return
                if self.recovery_fault and (self.root / "host/recovery-selected").is_file():
                    # Change just one response after the real screen callback.
                    # Keep PostgreSQL, the lease service and the local files untouched.
                    version = self.recovery_fault == "version" and method == b"GET" and path.count(b"/") == 2 and path.startswith(b"/hosts/")
                    lease = self.recovery_fault == "lease" and method == b"PUT" and b"/takeover/" in path
                    if version or lease:
                        if status != 200:
                            raise ValueError(f"unexpected recovery status {status}")
                        headers = await upstream.readuntil(b"\r\n\r\n")
                        length, = [int(h.split(b":", 1)[1]) for h in headers.splitlines()
                                   if h.lower().startswith(b"content-length:")]
                        envelope = json.loads(await upstream.readexactly(length))
                        if version:
                            envelope["data"]["checkpointSequence"] += 1
                        else:
                            envelope = {"code": 1, "msg": "lease lost", "data": {"reason": "ClaimLost"}}
                        body = json.dumps(envelope).encode()
                        (self.root / "recovery-fault").write_text(self.recovery_fault)
                        self.recovery_fault = None
                        client.write(line + b"Content-Type: application/json\r\nConnection: close\r\nContent-Length: "
                                     + str(len(body)).encode() + b"\r\n\r\n" + body)
                        await client.drain()
                        return
                if fault == "receipt":
                    if status != 200:
                        raise ValueError(f"upload did not commit, HTTP {status}")
                    (self.root / "dropped-receipt").touch()
                    return
                marker = endpoint == "sync-chunks" and method != b"GET"
                early_poll = self.active_download and sync and request[:3] == b"\x01\x00\x00"
                received, response = await self.copy(upstream, client, line, 65536 if marker else 8,
                                                     early_poll=early_poll)
                record = {"startMs": started, "endMs": time.time_ns() // 1_000_000,
                          "method": method.decode(), "endpoint": endpoint, "status": status,
                          "up": sent, "down": received}
                if request[:4] in (b"DMIN", b"DMUP"):
                    record["type"] = request[:4].decode()
                if marker:
                    data = json.loads(response)["data"]
                    record["result"] = data.get("outcome") or data["reason"]
                if path.startswith(b"/speedtest/"):
                    record["type"] = "speedtest"
                if endpoint == "sync" and status == 200 and response[:1] == b"\x01":
                    record["type"] = ["Current", "DMPT", "Manifest", "DMWD"][response[1]]
                    record["mode"] = ["prefetch", "takeover"][request[1]]
                with (self.root / "http.jsonl").open("a", encoding="utf-8") as output:
                    output.write(json.dumps(record) + "\n")
        except (ConnectionResetError, BrokenPipeError, asyncio.IncompleteReadError):
            # The peer can cancel an active download. Keep a separate interruption marker.
            with (self.root / "http-interruptions.jsonl").open("a", encoding="utf-8") as output:
                output.write(json.dumps({"timeMs": time.time_ns() // 1_000_000}) + "\n")
        except Exception as error:
            self.error = error
        finally:
            client.close()
            if service:
                service.close()
            self.tasks.discard(task)

    async def hold_refresh(self, source, client, upstream, line, sent):
        # Send a real partial reply. The visitor must cancel it before takeover,
        # well before the 30s HTTP read timeout. No server state is changed.
        headers = await upstream.readuntil(b"\r\n\r\n")
        frame = b""
        if b"transfer-encoding: chunked" in headers.lower():
            frame = await upstream.readuntil(b"\r\n")
            if int(frame, 16) < 1:
                raise ValueError("empty sync response")
        prefix = line + headers + frame + await upstream.readexactly(1)
        client.write(prefix)
        await client.drain()
        held = time.time_ns() // 1_000_000
        (self.root / "host/prefetch-blocked").touch()
        try:
            async with asyncio.timeout(27):
                if await source.read(1):
                    raise ValueError("another request before the pending response was cancelled")
        except ConnectionResetError:
            pass
        (self.root / "cancelled-read.json").write_text(json.dumps({
            "startedMs": held, "cancelledMs": time.time_ns() // 1_000_000,
            "up": sent, "down": len(prefix),
        }))

    async def copy(self, source, sink, line, prefix_limit=8, early_poll=False):
        length = 0
        chunked = False
        header = line
        while True:
            field = await source.readuntil(b"\r\n")
            header += field
            if len(header) > 65536:
                raise ValueError("oversized HTTP header")
            if field == b"\r\n":
                break
            key, value = field.lower().split(b":", 1)
            if key == b"content-length":
                length = int(value)
            if key == b"transfer-encoding":
                chunked = value.strip() == b"chunked"
        sink.write(header)
        await sink.drain()
        size = len(header)
        prefix = bytearray()
        started = time.monotonic()
        while True:
            if chunked:
                frame = await source.readuntil(b"\r\n")
                size += len(frame)
                sink.write(frame)
                length = int(frame.split(b";")[0], 16)
            while length:
                data = await source.readexactly(min(65536, length))
                length -= len(data)
                size += len(data)
                if early_poll and len(prefix) < 4:
                    # Bytes 2 and 3 of the v3 response are the poll delay, little-endian.
                    # Schedule the next poll at 60–75s, before the original host exits.
                    part = bytearray(data)
                    for index in range(max(2, len(prefix)), min(4, len(prefix) + len(data))):
                        part[index - len(prefix)] = (60, 0)[index - 2]
                    data = bytes(part)
                if len(prefix) < prefix_limit:
                    prefix.extend(data[:prefix_limit - len(prefix)])
                sink.write(data)
                await sink.drain()
                if self.rate:
                    await asyncio.sleep(max(0, size / self.rate - (time.monotonic() - started)))
            if not chunked:
                break
            ending = await source.readexactly(2)
            if ending != b"\r\n":
                raise ValueError("unexpected chunk boundary")
            size += 2
            sink.write(ending)
            if not int(frame.split(b";")[0], 16):
                break
        await sink.drain()
        return size, bytes(prefix)

    async def close(self):
        self.server.close()
        await self.server.wait_closed()
        for task in self.tasks:
            task.cancel()
        await asyncio.gather(*self.tasks, return_exceptions=True)

    def stop(self):
        try:
            self.call(self.close())
        finally:
            self.loop.call_soon_threadsafe(self.loop.stop)
            self.thread.join()
            self.loop.close()
        if self.error:
            raise self.error

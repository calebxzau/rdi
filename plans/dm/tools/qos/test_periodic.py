"""Loopback HTTP fixture with a frozen DMUP and an in-memory receipt."""
import asyncio
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest

from lab import Lab
from periodic import PeriodicFault, UPLOAD_FAULTS, field, receipt

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "live"))
from local_qos import proxy, verify


class PeriodicTest(unittest.IsolatedAsyncioTestCase):
    async def test_interruption_and_recovery(self):
        for fault in UPLOAD_FAULTS:
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as work, Lab() as lab:
                await asyncio.wait_for(self.exercise(Path(work), lab, fault), 15)

    async def exercise(self, root, lab, fault):
        host = "019b93c4-7e00-7000-8000-000000000001"
        path = f"/hosts/{host}/world-checkpoint/"
        directory = root / "host/rdi/dm/hosting" / host
        pending = directory / "pending-upload"
        pending.mkdir(parents=True)
        body = b"DMUP\x01" + bytes(range(256)) * 1000
        digest = hashlib.sha1(body).hexdigest()
        (pending / "upload.dmup").write_bytes(body)
        base = {"sequence": 1}
        target = {"sequence": 2}
        meta = {"lastConfirmed": base, "pendingUpload": {"target": target, "sha1": digest, "final": True}}
        record = directory / "session-meta.json"
        record.write_text(json.dumps(meta))
        headers = [b"X-DM-Session: isolated", b"Authorization: secret-ticket",
                   f"X-DM-Upload-Sha1: {digest}".encode(), f"Content-Length: {len(body)}".encode()]
        periodic = PeriodicFault(root, fault, lab.events)
        self.assertIsNone(periodic.choose(b"POST", (path + "upload").encode(), headers))
        meta["pendingUpload"]["final"] = False
        record.write_text(json.dumps(meta))
        received = []
        committed = False
        first_closed = asyncio.Event()

        async def master(reader, writer):
            nonlocal committed
            try:
                request, *fields = (await reader.readuntil(b"\r\n\r\n")).splitlines()
                if request.startswith(b"POST"):
                    length = int(field(fields, b"content-length"))
                    try:
                        data = await reader.readexactly(length)
                    except asyncio.IncompleteReadError as error:
                        received.append(error.partial)
                        return
                    received.append(data)
                    committed = True
                    reply = target
                else:
                    reply = {"version": target if committed else base,
                             "uploadSha1": digest if committed else None}
                packet = json.dumps({"code": 0, "data": reply}).encode()
                writer.write(f"HTTP/1.1 200 OK\r\nContent-Length: {len(packet)}\r\n\r\n".encode() + packet)
                await writer.drain()
            finally:
                first_closed.set()
                writer.close()

        async def client(port, upload, cut=False):
            reader, writer = await asyncio.open_connection("127.0.0.1", port)
            try:
                request = f"POST {path}upload" if upload else f"GET {path}status"
                fields = headers if upload else headers[:2]
                writer.write(b"\r\n".join([request.encode() + b" HTTP/1.1", *fields, b"", b""]))
                if upload:
                    writer.write(body)
                if cut:
                    try:
                        # The peer can reset while this client is still sending the remaining bytes.
                        await writer.drain()
                        self.assertEqual(await reader.read(), b"")
                    except (BrokenPipeError, ConnectionResetError):
                        pass
                else:
                    await writer.drain()
                    return (await receipt(reader))[1]
            finally:
                writer.close()

        async with await asyncio.start_server(master, "127.0.0.1", 0) as server:
            backend = server.sockets[0].getsockname()[1]
            ports = {}
            for line in ("accelerated", "direct"):
                ports[line] = lab.listen("host", line, "master", backend)

            async def frontend(reader, writer, line):
                await proxy(reader, writer, ports[line], 0, {}, None, {}, [], lab.events,
                            "host", line, periodic)

            async with await asyncio.start_server(lambda r, w: frontend(r, w, "accelerated"),
                                                  "127.0.0.1", 0) as fast, \
                    await asyncio.start_server(lambda r, w: frontend(r, w, "direct"),
                                               "127.0.0.1", 0) as direct:
                await client(fast.sockets[0].getsockname()[1], upload=True, cut=True)
                await first_closed.wait()
                port = direct.sockets[0].getsockname()[1]
                status = await client(port, upload=False)
                if fault == "upload-receipt":
                    self.assertEqual(status["version"], target)
                    self.assertEqual(received, [body])
                else:
                    self.assertEqual(status["version"], base)
                    self.assertEqual(await client(port, upload=True), target)
                    self.assertEqual(received, [body[:len(body) * UPLOAD_FAULTS[fault] // 100], body])
        stats = dict(lab.stats(), fault=fault, periodic=periodic.summary())
        trace = json.dumps(stats)
        self.assertNotIn("secret-ticket", trace)
        (root / "qos.json").write_text(trace)
        (root / "final.txt").write_text(f"{host}|3")
        verify(root)

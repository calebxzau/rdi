"""One-shot faults for a frozen periodic DMUP on the isolated Master."""
import asyncio
import hashlib
import json
from uuid import UUID


UPLOAD_FAULTS = {"upload-25": 25, "upload-90": 90, "upload-receipt": 100}


def field(headers, name):
    value, = (line.split(b":", 1)[1].strip() for line in headers
              if line.lower().startswith(name + b":"))
    return value


async def receipt(reader):
    # Master emits small, length-delimited JSON replies for upload and status.
    header = await reader.readuntil(b"\r\n\r\n")
    status, *fields = header.splitlines()
    length = int(field(fields, b"content-length"))
    if not 0 < length <= 1024**2 or status.split()[1] != b"200":
        raise ValueError("unexpected checkpoint response")
    body = await reader.readexactly(length)
    envelope = json.loads(body)
    if envelope["code"] != 0:
        raise ValueError("checkpoint failed")
    return header + body, envelope["data"]


class PeriodicFault:
    def __init__(self, root, fault, events):
        self.root = root
        self.fault = fault
        self.events = events
        self.target = None
        self.stage = "armed"

    def choose(self, method, path, headers):
        if self.stage == "armed" and method == b"POST" and path.endswith(b"/world-checkpoint/upload"):
            host = str(UUID(path.split(b"/")[2].decode()))
            directory = self.root / "host/rdi/dm/hosting" / host
            meta = json.loads((directory / "session-meta.json").read_text(encoding="utf-8"))
            pending = meta.get("pendingUpload")
            if not pending or pending["final"]:
                return None
            digest = field(headers, b"x-dm-upload-sha1").decode()
            length = int(field(headers, b"content-length"))
            if digest != pending["sha1"] or length != (directory / "pending-upload/upload.dmup").stat().st_size:
                raise ValueError("DMUP does not match the frozen packet")
            self.target = pending["target"]
            self.base = meta["lastConfirmed"]
            self.digest = digest
            self.length = length
            self.session = field(headers, b"x-dm-session")
            self.path = path
            self.stage = "sending"
            return "initial"
        if self.target is None:
            return None
        if method == b"GET" and path == self.path.removesuffix(b"/upload") + b"/status":
            if self.stage == "cut" and field(headers, b"x-dm-session") == self.session:
                return "status"
        if method == b"POST" and path == self.path and field(headers, b"x-dm-upload-sha1").decode() == self.digest:
            if self.stage != "retry" or field(headers, b"x-dm-session") != self.session:
                raise ValueError("unexpected replay of periodic DMUP")
            if int(field(headers, b"content-length")) != self.length:
                raise ValueError("changed DMUP length")
            self.stage = "resending"
            return "retry"
        return None

    async def forward(self, action, flow, source, client, upstream, out):
        sequence = self.target["sequence"]
        if action != "status":
            limit = self.length
            if action == "initial":
                limit = self.length * UPLOAD_FAULTS[self.fault] // 100
            digest = hashlib.sha1()
            sent = 0
            while sent < limit:
                chunk = await source.readexactly(min(65536, limit - sent))
                if sent == 0 and not chunk.startswith(b"DMUP\x01"):
                    raise ValueError("missing DMUP header")
                out.write(chunk)
                await out.drain()
                sent += len(chunk)
                digest.update(chunk)
            self.events.record(flow, "up", "upload-" + action, size=sent,
                               total=self.length, sequence=sequence)
            if sent < self.length:
                self.cut(flow, client, out, "up")
                return
            if digest.hexdigest() != self.digest:
                raise ValueError("changed DMUP bytes")

        packet, data = await receipt(upstream)
        if action == "status":
            committed = self.fault == "upload-receipt"
            expected = self.target if committed else self.base
            if data["version"] != expected or (committed and data["uploadSha1"] != self.digest):
                raise ValueError("unexpected checkpoint status after interruption")
            self.stage = "recovered" if committed else "retry"
        elif data != self.target:
            raise ValueError("unexpected upload receipt")
        elif action == "initial":
            self.cut(flow, client, out, "down")
            return
        else:
            self.stage = "recovered"
        client.write(packet)
        await client.drain()
        self.events.record(flow, "down", "upload-" + action + "-confirmed",
                           size=len(packet), sequence=sequence)

    def cut(self, flow, client, out, direction):
        self.stage = "cut"
        self.events.record(flow, direction, self.fault, sequence=self.target["sequence"])
        # Flush exactly the selected prefix to the local Master. Aborting both
        # ends loses queued writes on the Windows proactor event loop.
        out.close()
        client.transport.abort()

    def summary(self):
        return {"stage": self.stage, "target": self.target}

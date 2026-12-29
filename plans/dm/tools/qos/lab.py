"""Loopback-only TCP shaping for DM. Run the asyncio loop in a private thread."""
import asyncio
from collections import deque
from dataclasses import dataclass
import math
import random
import threading
import time

if __package__:
    from .control import ControlFault
    from .events import Events
else:
    from control import ControlFault
    from events import Events


@dataclass(frozen=True)
class Profile:
    down_bps: int
    up_bps: int
    rtt_ms: int
    jitter_ms: int
    cycle: tuple[float, float, str] | None = None


PROFILES = {
    "Q0": Profile(0, 0, 0, 0),
    "Q1": Profile(10_000_000, 2_000_000, 60, 5),
    "Q2": Profile(2_000_000, 600_000, 110, 10),
    "Q3": Profile(800_000, 250_000, 180, 20),
    "Q4": Profile(400_000, 100_000, 300, 30),
    "Q5": Profile(2_000_000, 600_000, 110, 10, (5, 1, "pause")),
    "Q6": Profile(2_000_000, 600_000, 110, 10, (10, 2, "disconnect")),
}
LOOPBACK = "127.0.0.1"
PATHS = ("direct", "accelerated")
SERVICES = ("master", "gateway")
FAULTS = ("normal", "pause", "disconnect", "blackhole")


class _Bandwidth:
    """One token bucket for all of a player's connections in one direction."""

    def __init__(self, rate, fifo_bytes=0):
        self.fifo_bytes = fifo_bytes
        self.fifo = deque()
        self.admission = asyncio.Lock()
        self.space = asyncio.Event()
        self.lock = asyncio.Lock()
        self.set_rate(rate)
        self.total = self.queued = self.peak = 0

    def set_rate(self, rate):
        self.rate = rate
        self.chunk = min(32 * 1024, rate // 50) if rate else 32 * 1024
        self.tokens = 0.0
        self.last = time.monotonic()

    async def acquire(self, size):
        # A queued chunk may exceed the new limit after an in-flight rate change.
        while size and self.rate:
            async with self.lock:
                while True:
                    now = time.monotonic()
                    self.tokens = min(self.rate * 0.05, self.tokens + (now - self.last) * self.rate)
                    self.last = now
                    grant = min(size, self.chunk)
                    if self.tokens >= grant:
                        self.tokens -= grant
                        size -= grant
                        break
                    await asyncio.sleep((grant - self.tokens) / self.rate)

    async def enqueue(self, size):
        ticket = asyncio.Event()
        if self.fifo_bytes:
            # Hold the FIFO lock while waiting for space. Otherwise a bulk producer
            # can fill each new slot before an older game message runs again.
            async with self.admission:
                while self.queued + size > self.fifo_bytes:
                    self.space.clear()
                    await self.space.wait()
                if not self.fifo:
                    ticket.set()
                self.fifo.append(ticket)
        else:
            ticket.set()
        self.queued += size
        self.peak = max(self.peak, self.queued)
        return ticket

    def release(self, ticket, size):
        self.queued -= size
        if self.fifo_bytes:
            self.fifo.remove(ticket)
            if self.fifo:
                self.fifo[0].set()
            self.space.set()


class _Listener:
    def __init__(self, player, path, service, backend_port, channels, profile, rng, events, control):
        self.player = player
        self.path = path
        self.service = service
        self.backend_port = backend_port
        self.channels = channels
        self.profile = profile
        self.rng = rng
        self.events = events
        self.control = control
        self.connections = set()
        self.blackholes = set()
        self.override = False
        self.resume = asyncio.Event()
        self.fault = "normal"
        self.resume.set()
        self.timer = None
        self.accepted = self.errors = 0
        self.last_error = None
        self.transferred = {"up": 0, "down": 0}

    def set_fault(self, fault):
        if self.fault != fault:
            route = dict(role=self.player, path=self.path, service=self.service, connection=None)
            self.events.record(route, "both", fault)
        self.fault = fault
        if fault == "normal":
            self.resume.set()
        else:
            self.resume.clear()
        if fault != "blackhole":
            for task in self.blackholes:
                task.cancel()
        if fault == "disconnect":
            for task in self.connections:
                task.cancel()

    def accept(self, client, front):
        self.accepted += 1
        flow = self.events.connect(self.player, self.path, self.service)
        self.events.record(flow, "both", "accepted")
        if self.fault == "disconnect":
            self.events.record(flow, "both", "rejected")
            front.transport.abort()
            return
        task = asyncio.create_task(self.relay(client, front, flow))
        self.connections.add(task)
        if self.fault == "blackhole":
            self.blackholes.add(task)
        task.add_done_callback(self.connections.discard)
        task.add_done_callback(self.blackholes.discard)
        # A task cancelled before its first step never enters relay's finally block.
        def closed(task):
            front.transport.abort()
            self.events.record(flow, "both", "aborted" if task.cancelled() else "closed")

        task.add_done_callback(closed)

    async def relay(self, client, front, flow):
        backend = None
        try:
            if asyncio.current_task() in self.blackholes:
                # Keep the frontend open until the caller times out or the fault clears.
                while await client.read(32768):
                    pass
                return
            await self.resume.wait()
            remote, backend = await asyncio.open_connection(LOOPBACK, self.backend_port)
            control = self.control.observe(flow) if self.control else None
            owner = asyncio.current_task()
            async with asyncio.TaskGroup() as pipes:
                pipes.create_task(self.pipe(client, backend, "up", flow, control, owner))
                pipes.create_task(self.pipe(remote, front, "down", flow, control, owner))
        except Exception as error:
            self.errors += 1
            self.last_error = type(error).__name__
            self.events.record(flow, "both", "error", error=error)
        finally:
            if backend is not None:
                backend.transport.abort()

    async def pipe(self, reader, writer, direction, flow, control, owner):
        channel = self.channels[direction]
        transferred = 0
        # Count a chunk only after asyncio has flushed its write buffer to the socket.
        writer.transport.set_write_buffer_limits(high=0)
        pending = asyncio.Queue(maxsize=0 if channel.fifo_bytes else 16)
        queued = {}  # Release outstanding reservations when a connection is cancelled.

        async def read():
            while True:
                data = await reader.read(channel.chunk)
                delay = self.profile.rtt_ms / 2
                delay += self.rng.uniform(-self.profile.jitter_ms, self.profile.jitter_ms)
                ready = time.monotonic() + delay / 1000
                ticket = await channel.enqueue(len(data))
                queued[ticket] = len(data)
                await pending.put((ticket, ready, data))
                if not data:
                    return

        try:
            async with asyncio.TaskGroup() as tasks:
                tasks.create_task(read())
                while True:
                    ticket, ready, data = await pending.get()
                    await ticket.wait()
                    wait = ready - time.monotonic()
                    if wait > 0:
                        await asyncio.sleep(wait)
                    await self.resume.wait()
                    if not data:
                        writer.write_eof()
                        break
                    await channel.acquire(len(data))
                    await self.resume.wait()
                    writer.write(data)
                    await writer.drain()
                    if not transferred:
                        self.events.record(flow, direction, "first-bytes", size=len(data))
                    transferred += len(data)
                    self.transferred[direction] += len(data)
                    channel.total += len(data)
                    channel.release(ticket, queued.pop(ticket))
                    if control and control.forwarded(direction, data):
                        owner.cancel()
                        break
        except Exception as error:
            self.events.record(flow, direction, "pipe-error", size=transferred, error=error)
            raise
        finally:
            self.events.record(flow, direction, "pipe-end", size=transferred)
            for ticket, size in queued.items():
                channel.release(ticket, size)

    def stats(self):
        return {
            "player": self.player, "path": self.path, "service": self.service,
            "port": self.port, "backend_port": self.backend_port, "fault": self.fault,
            "accepted": self.accepted, "active": len(self.connections),
            "errors": self.errors, "last_error": self.last_error,
            "up_bytes": self.transferred["up"], "down_bytes": self.transferred["down"],
        }


class Lab:
    """Synchronous context manager. All socket and counter access is serialized on the loop."""

    def __init__(self, profile="Q0", *, seed=0, upload_fifo_bytes=0, cut_control=False):
        if type(upload_fifo_bytes) is not int or not (upload_fifo_bytes == 0 or
                                                      32768 <= upload_fifo_bytes <= 16 * 1024**2):
            raise ValueError("upload_fifo_bytes must be zero or between 32 KiB and 16 MiB")
        self.upload_fifo_bytes = upload_fifo_bytes
        self.profile = profile
        self.config = PROFILES[profile]
        self.rng = random.Random(seed)
        self.events = Events()
        self.control = ControlFault(self.events) if cut_control else None
        self.listeners = []
        self.players = {}
        self.loop = None
        self.cycle_fault = "normal"

    def __enter__(self):
        if self.loop is not None or self.listeners:
            raise RuntimeError("Use a fresh Lab for each run")
        self.loop = asyncio.new_event_loop()
        self.thread = threading.Thread(target=self.loop.run_forever, name="dm-qos")
        self.thread.start()
        self.cycle = self._run(self._cycle()) if self.config.cycle else None
        return self

    def _run(self, coroutine):
        if self.loop is None:
            coroutine.close()
            raise RuntimeError("Use Lab within a with block")
        return asyncio.run_coroutine_threadsafe(coroutine, self.loop).result()

    async def _cycle(self):
        async def repeat():
            period, duration, fault = self.config.cycle
            while True:
                await asyncio.sleep(period - duration)
                self._apply_cycle(fault)
                await asyncio.sleep(duration)
                self._apply_cycle("normal")

        return asyncio.create_task(repeat())

    def _apply_cycle(self, fault):
        self.cycle_fault = fault
        for listener in self.listeners:
            if not listener.override:
                listener.set_fault(fault)

    def listen(self, player, path, service, backend_port, port=0):
        if not isinstance(player, str) or not player or path not in PATHS or service not in SERVICES:
            raise ValueError("invalid player, path or service")
        if not 1 <= backend_port <= 65535 or not 0 <= port <= 65535:
            raise ValueError("invalid TCP port")
        return self._run(self._listen(player, path, service, backend_port, port))

    async def _listen(self, player, path, service, backend_port, port):
        if player not in self.players:
            self.players[player] = {
                "up": _Bandwidth(self.config.up_bps, self.upload_fifo_bytes),
                "down": _Bandwidth(self.config.down_bps),
            }
        control = self.control if player == "host" and service == "gateway" else None
        listener = _Listener(player, path, service, backend_port, self.players[player],
                             self.config, self.rng, self.events, control)
        listener.set_fault(self.cycle_fault)
        listener.server = await asyncio.start_server(listener.accept, LOOPBACK, port)
        listener.port = listener.server.sockets[0].getsockname()[1]
        self.listeners.append(listener)
        return listener.port

    def set_fault(self, player, path, fault, service=None, duration_s=None):
        if fault not in FAULTS or service not in (*SERVICES, None):
            raise ValueError("invalid fault or service")
        if duration_s is not None and (not math.isfinite(duration_s) or duration_s <= 0):
            raise ValueError("duration_s must be positive and finite")
        self._run(self._set_fault(player, path, fault, service, duration_s))

    async def _set_fault(self, player, path, fault, service, duration_s):
        targets = [listener for listener in self.listeners
                   if listener.player == player and listener.path == path
                   and (service is None or listener.service == service)]
        if not targets:
            raise ValueError("no matching listener")
        for listener in targets:
            if listener.timer:
                listener.timer.cancel()
            listener.override = True
            listener.set_fault(fault)
            if duration_s is not None:
                listener.timer = self.loop.call_later(duration_s, self._restore, listener)

    def _restore(self, listener):
        listener.override = False
        listener.set_fault(self.cycle_fault)

    def set_upload_limit(self, player, bytes_per_sec):
        if type(bytes_per_sec) is not int or not 1_000 <= bytes_per_sec <= 100_000_000:
            raise ValueError("upload limit must be 1000..100000000 B/s")
        self._run(self._set_upload_limit(player, bytes_per_sec))

    async def _set_upload_limit(self, player, bytes_per_sec):
        self.players[player]["up"].set_rate(bytes_per_sec)

    def stats(self):
        return self._run(self._stats())

    async def _stats(self):
        players = {}
        for player, channels in self.players.items():
            players[player] = {}
            for direction, channel in channels.items():
                players[player][direction + "_limit_bps"] = channel.rate
                players[player][direction + "_bytes"] = channel.total
                players[player][direction + "_queue_bytes"] = channel.queued
                players[player][direction + "_peak_queue_bytes"] = channel.peak
        return {"profile": self.profile, "players": players, "upload_fifo_bytes": self.upload_fifo_bytes,
                "listeners": [listener.stats() for listener in self.listeners], **self.events.snapshot()}

    async def _close(self):
        tasks = [self.cycle] if self.cycle else []
        for listener in self.listeners:
            listener.server.close()
            listener.server.abort_clients()
            if listener.timer:
                listener.timer.cancel()
            tasks.extend(listener.connections)
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        for listener in self.listeners:
            await listener.server.wait_closed()

    def __exit__(self, *_):
        try:
            self._run(self._close())
        finally:
            self.loop.call_soon_threadsafe(self.loop.stop)
            self.thread.join()
            self.loop.close()
            self.loop = None

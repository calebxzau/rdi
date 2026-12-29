"""Loopback traffic only. No DM accounts, game assets or services required."""
import asyncio
from concurrent.futures import ThreadPoolExecutor
import json
import socket
import socketserver
import threading
import time
import unittest

from lab import Lab, _Bandwidth
from events import Events


class Echo(socketserver.BaseRequestHandler):
    def handle(self):
        try:
            while data := self.request.recv(65536):
                self.request.sendall(data)
        except ConnectionError:
            pass  # The lab deliberately closes active sockets in fault tests.


def connect(port):
    return socket.create_connection(("127.0.0.1", port), timeout=5)


def read_exact(client, size):
    data = bytearray()
    while len(data) < size:
        part = client.recv(size - len(data))
        if not part:
            break
        data.extend(part)
    return data


def exchange(port, data):
    with connect(port) as client:
        client.sendall(data)
        client.shutdown(socket.SHUT_WR)
        received = bytearray()
        while part := client.recv(65536):
            received.extend(part)
        return received


class FifoTest(unittest.IsolatedAsyncioTestCase):
    async def test_old_waiter_precedes_bulk_refill(self):
        chunk = 4096
        channel = _Bandwidth(250_000, fifo_bytes=1024**2)
        full = [await channel.enqueue(chunk) for _ in range(256)]

        async def upload():
            await channel.enqueue(chunk)
            return await channel.enqueue(chunk)

        bulk = asyncio.create_task(upload())
        await asyncio.sleep(0)
        game = asyncio.create_task(channel.enqueue(5))
        await asyncio.sleep(0)
        for ticket in full[:2]:
            channel.release(ticket, chunk)
            await asyncio.sleep(0)
        # The second bulk request must wait behind the already blocked game request.
        self.assertIs(await asyncio.wait_for(game, 1), channel.fifo[-1])
        self.assertFalse(bulk.done())
        channel.release(full[2], chunk)
        self.assertIs(await asyncio.wait_for(bulk, 1), channel.fifo[-1])


class LabTest(unittest.TestCase):
    def setUp(self):
        server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Echo)
        self.backend = server.server_address[1]
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
        worker.start()
        self.addCleanup(worker.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

    def wait_for(self, condition, timeout=3):
        until = time.monotonic() + timeout
        while not condition():
            self.assertLess(time.monotonic(), until)
            time.sleep(0.01)

    def test_shared_upstream_and_independent_player(self):
        with Lab("Q2") as lab, ThreadPoolExecutor(max_workers=3) as pool:
            master = lab.listen("host", "direct", "master", self.backend)
            gateway = lab.listen("host", "accelerated", "gateway", self.backend)
            guest = lab.listen("guest", "direct", "gateway", self.backend)
            data = b"x" * 300_000
            start = time.monotonic()
            jobs = [pool.submit(exchange, port, data) for port in (master, gateway, guest)]
            self.assertEqual(jobs[2].result(), data)
            guest_elapsed = time.monotonic() - start
            for job in jobs[:2]:
                self.assertEqual(job.result(), data)
            shared_elapsed = time.monotonic() - start
            print(f"Q2 300000 B guest {guest_elapsed:.3f}s, shared 600000 B {shared_elapsed:.3f}s")
            self.assertGreaterEqual(shared_elapsed, 0.95)
            self.assertLess(guest_elapsed + 0.15, shared_elapsed)
            self.assertLess(shared_elapsed, 2.5)
            stats = lab.stats()
            json.dumps(stats)
            host = stats["players"]["host"]
            self.assertEqual(host["up_bytes"], 600_000)
            self.assertEqual(host["down_bytes"], 600_000)
            self.assertGreater(host["up_peak_queue_bytes"], 0)
            self.assertEqual(host["up_queue_bytes"], 0)
            self.assertEqual([item["up_bytes"] for item in stats["listeners"]], [len(data)] * 3)

    def test_pause_resume_and_disconnect(self):
        with Lab() as lab:
            direct = lab.listen("host", "direct", "gateway", self.backend)
            accelerated = lab.listen("host", "accelerated", "gateway", self.backend)
            with connect(direct) as client:
                client.sendall(b"before")
                self.assertEqual(client.recv(6), b"before")
                lab.set_fault("host", "direct", "pause", duration_s=0.4)
                client.sendall(b"after")
                client.settimeout(0.1)
                with self.assertRaises(TimeoutError):
                    client.recv(5)
                self.assertEqual(exchange(accelerated, b"other"), b"other")
                client.settimeout(2)
                self.assertEqual(client.recv(5), b"after")
                lab.set_fault("host", "direct", "disconnect")
                self.assert_closed(client)
                with connect(direct) as rejected:
                    self.assert_closed(rejected)
                lab.set_fault("host", "direct", "normal")
                self.assertEqual(exchange(direct, b"recovered"), b"recovered")

    def test_error_events_keep_direction_and_omit_messages(self):
        events = Events()
        flow = events.connect("guest", "accelerated", "gateway")
        error = ExceptionGroup("trace-secret", [ConnectionResetError("ticket-secret")])
        events.record(flow, "down", "pipe-error", error=error)
        snapshot = events.snapshot()
        event, = snapshot["events"]
        self.assertEqual(event["direction"], "down")
        self.assertEqual(event["error_type"], "ConnectionResetError")
        self.assertNotIn("secret", json.dumps(snapshot))

    def test_event_history_is_bounded(self):
        events = Events(limit=2)
        flow = events.connect("host", "direct", "gateway")
        for direction in ("up", "down", "both"):
            events.record(flow, direction, "sample")
        snapshot = events.snapshot()
        self.assertEqual(snapshot["events_dropped"], 1)
        self.assertEqual([x["direction"] for x in snapshot["events"]], ["down", "both"])
        self.assertLessEqual(*[x["monotonic_ns"] for x in snapshot["events"]])

    def test_disconnect_is_local_to_one_host(self):
        with Lab() as lab:
            ports = {f"host-{i}": lab.listen(f"host-{i}", "direct", "gateway", self.backend)
                     for i in range(3)}
            clients = {name: connect(port) for name, port in ports.items()}
            for client in clients.values():
                self.addCleanup(client.close)
                client.sendall(b"before")
                self.assertEqual(read_exact(client, 6), b"before")
            lab.set_fault("host-0", "direct", "disconnect", service="gateway")
            self.assert_closed(clients["host-0"])
            for name in ("host-1", "host-2"):
                clients[name].sendall(b"after")
                self.assertEqual(read_exact(clients[name], 5), b"after")
            lab.set_fault("host-0", "direct", "normal", service="gateway")
            self.assertEqual(exchange(ports["host-0"], b"recovered"), b"recovered")
            events = lab.stats()["events"]
            self.assertEqual([x["role"] for x in events if x["phase"] == "disconnect"], ["host-0"])
            self.assertEqual(sum(x["phase"] == "accepted" for x in events), 4)

    def test_only_host_control_recovers_after_ready(self):
        with socket.socket() as source, Lab(cut_control=True) as lab:
            source.bind(("127.0.0.1", 0))
            source.listen()
            source.settimeout(3)
            backend = source.getsockname()[1]
            fast = lab.listen("host", "accelerated", "gateway", backend)
            direct = lab.listen("host", "direct", "gateway", backend)
            guest = lab.listen("guest", "accelerated", "gateway", self.backend)
            self.assertEqual(exchange(guest, b"DMG2\x01ticket"), b"DMG2\x01ticket")
            for role in (2, 4):
                data = b"DMG2" + bytes([role]) + b"\x01" * 19 + b"\x07"
                with connect(fast) as client:
                    client.sendall(data)
                    server, _ = source.accept()
                    with server:
                        self.assertEqual(read_exact(server, len(data)), data)
                        server.sendall(data)
                        self.assertEqual(read_exact(client, len(data)), data)
            for index, port in enumerate((fast, direct)):
                with connect(port) as client:
                    server, _ = source.accept()
                    with server:
                        request = b"DMG2\x01secret-ticket"
                        client.sendall(request[:3])
                        self.assertEqual(read_exact(server, 3), request[:3])
                        client.sendall(request[3:])
                        self.assertEqual(read_exact(server, len(request) - 3), request[3:])
                        ready = b"\x01" + bytes([index]) * 16 + b"\x01\x02"
                        server.sendall(ready[:10])
                        self.assertEqual(read_exact(client, 10), ready[:10])
                        server.sendall(ready[10:] + b"\x06")
                        self.assertEqual(read_exact(client, 10), ready[10:] + b"\x06")
                        failed = b"\x05" + b"\x07" * 8
                        client.sendall(failed)
                        self.assertEqual(read_exact(server, 9), failed)
                        client.sendall(b"\x07")
                        self.assertEqual(server.recv(1), b"\x07")
                        if index == 0:
                            self.assert_closed(client)
                        else:
                            server.sendall(b"\x06")
                            self.assertEqual(client.recv(1), b"\x06")
            events = lab.stats()["events"]
            phases = [e["phase"] for e in events if e["phase"].startswith("control-")]
            self.assertEqual(phases, ["control-ready", "control-pong", "control-cut",
                                      "control-ready", "control-pong", "control-recovered"])
            self.assertNotIn("ticket", json.dumps(events))

    def assert_closed(self, client):
        try:
            self.assertEqual(client.recv(1), b"")
        except ConnectionResetError:
            pass

    def test_blackhole_service_and_shutdown(self):
        with Lab() as lab:
            direct = lab.listen("host", "direct", "gateway", self.backend)
            master = lab.listen("host", "direct", "master", self.backend)
            lab.set_fault("host", "direct", "blackhole", service="gateway")
            client = connect(direct)
            self.addCleanup(client.close)
            client.sendall(b"request")
            client.settimeout(0.15)
            with self.assertRaises(TimeoutError):
                client.recv(1)
            self.assertEqual(exchange(master, b"ok"), b"ok")
            self.assertEqual(lab.stats()["listeners"][0]["up_bytes"], 0)
        self.assert_closed(client)
        with self.assertRaises(OSError):
            connect(direct)

    def test_upstream_fifo_and_live_rate_change(self):
        capacity = 128 * 1024
        with Lab("Q2", upload_fifo_bytes=capacity) as lab:
            master = lab.listen("host", "direct", "master", self.backend)
            gateway = lab.listen("host", "direct", "gateway", self.backend)
            lab.set_upload_limit("host", 100_000)
            with connect(master) as bulk, connect(gateway) as game:
                bulk.sendall(b"x" * 200_000)
                self.wait_for(lambda: lab.stats()["players"]["host"]["up_queue_bytes"] > 120_000)
                game.sendall(b"probe")
                game.settimeout(0.2)
                with self.assertRaises(TimeoutError):
                    game.recv(5)
                lab.set_upload_limit("host", 2_000_000)
                game.settimeout(2)
                self.assertEqual(game.recv(5), b"probe")
                host = lab.stats()["players"]["host"]
                self.assertLessEqual(host["up_peak_queue_bytes"], capacity)
                self.assertEqual(host["up_limit_bps"], 2_000_000)
                lab.set_fault("host", "direct", "disconnect")
                self.wait_for(lambda: lab.stats()["players"]["host"]["up_queue_bytes"] == 0)

    def test_downstream_limit(self):
        with socket.socket() as source, Lab("Q4") as lab:
            source.bind(("127.0.0.1", 0))
            source.listen()
            source.settimeout(3)
            port = lab.listen("guest", "direct", "gateway", source.getsockname()[1])
            with connect(port) as client:
                server, _ = source.accept()
                with server:
                    start = time.monotonic()
                    server.sendall(b"x" * 200_000)
                    server.shutdown(socket.SHUT_WR)
                    received = bytearray()
                    while part := client.recv(65536):
                        received.extend(part)
                    elapsed = time.monotonic() - start
                self.assertEqual(received, b"x" * 200_000)
                self.assertGreaterEqual(elapsed, 0.55)
                self.assertLess(elapsed, 2)
                self.assertEqual(lab.stats()["players"]["guest"]["down_bytes"], 200_000)

    def test_periodic_faults(self):
        with Lab("Q5") as pause, Lab("Q6") as disconnect:
            q5 = pause.listen("host", "direct", "gateway", self.backend)
            q6 = disconnect.listen("host", "direct", "gateway", self.backend)
            with connect(q5) as first, connect(q6) as second:
                self.wait_for(lambda: pause.stats()["listeners"][0]["fault"] == "pause", 6)
                first.sendall(b"probe")
                first.settimeout(0.1)
                with self.assertRaises(TimeoutError):
                    first.recv(5)
                first.settimeout(3)
                self.assertEqual(first.recv(5), b"probe")
                self.wait_for(lambda: disconnect.stats()["listeners"][0]["fault"] == "disconnect", 5)
                self.assert_closed(second)
                self.wait_for(lambda: disconnect.stats()["listeners"][0]["fault"] == "normal")
                self.assertEqual(exchange(q6, b"recovered"), b"recovered")

    def test_unavailable_backend_is_reported(self):
        with socket.socket() as unavailable, Lab() as lab:
            unavailable.bind(("127.0.0.1", 0))
            port = lab.listen("guest", "accelerated", "master", unavailable.getsockname()[1])
            with connect(port) as client:
                self.assert_closed(client)
            stats = lab.stats()
            listener = stats["listeners"][0]
            self.assertEqual(listener["errors"], 1)
            failure, = (event for event in stats["events"] if event["phase"] == "error")
            self.assertEqual(failure["error_type"], listener["last_error"])
            self.assertGreater(failure["time_ns"], 0)


if __name__ == "__main__":
    unittest.main()

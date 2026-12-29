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


class Echo(socketserver.BaseRequestHandler):
    def handle(self):
        try:
            while data := self.request.recv(65536):
                self.request.sendall(data)
        except ConnectionError:
            pass  # The lab deliberately closes active sockets in fault tests.


def connect(port):
    return socket.create_connection(("127.0.0.1", port), timeout=5)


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
            listener = lab.stats()["listeners"][0]
            self.assertEqual(listener["errors"], 1)
            self.assertTrue(listener["last_error"])


if __name__ == "__main__":
    unittest.main()

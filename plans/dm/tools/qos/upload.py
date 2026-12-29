"""Real-time loopback TCP with a synthetic HTTP receiver and synthetic game traffic."""
import argparse
import asyncio
from contextlib import AsyncExitStack
from dataclasses import dataclass
import json
import math
import socket
import time

from lab import Lab, PROFILES


HOST = "127.0.0.1"
MIB = 1 << 20
PING, PONG = b"\x06", b"\x07"


@dataclass(frozen=True)
class Case:
    size: int
    budget: int
    cap: int
    kind: str = "periodic"


def cases(rate):
    yield Case(0, 0, 0, "idle")
    for cap in (0, rate * 3 // 4):
        yield Case(48_301, 120, cap)
        yield Case(512 * 1024, 60, cap, "probe")
        for size in (1, 4, 8, 20, 33):
            yield Case(size * MIB, 120, cap)
            yield Case(size * MIB, 20, cap, "final")


def percentiles(values):
    ordered = sorted(values)
    return {
        label: round(ordered[math.ceil(q * len(ordered)) - 1] * 1000, 2)
        for label, q in (("p50", .5), ("p95", .95), ("p99", .99), ("max", 1))
    }


async def receive_http(reader, writer):
    """Reply only after consuming the entire HTTP body."""
    try:
        headers = await reader.readuntil(b"\r\n\r\n")
        lines = headers.splitlines()
        if not lines[0].startswith(b"POST "):
            raise ValueError("unexpected method")
        length, = [int(line.split(b":", 1)[1]) for line in lines if line.startswith(b"Content-Length:")]
        left = length
        while left:
            block = await reader.read(min(left, 65536))
            if not block:
                return
            left -= len(block)
        reply = str(length).encode()
        writer.write(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: "
                     + str(len(reply)).encode() + b"\r\n\r\n" + reply)
        await writer.drain()
    except ConnectionResetError:
        # The sender aborts a timed-out request.
        return
    finally:
        writer.close()


async def upload(port, case):
    path = "/speedtest/upload" if case.kind == "probe" else "/world-checkpoint/upload"
    header = (f"POST {path} HTTP/1.1\r\nHost: localhost\r\n"
              f"Content-Length: {case.size}\r\nConnection: close\r\n\r\n").encode()
    writer = None
    start = time.monotonic()
    try:
        async with asyncio.timeout(case.budget):
            reader, writer = await asyncio.open_connection(HOST, port)
            writer.transport.set_write_buffer_limits(high=65536, low=16384)
            writer.write(header)
            chunk = bytes(8192 if case.cap else 65536)
            sent = 0
            pacing_start = time.monotonic()
            while sent < case.size:
                block = chunk[:case.size - sent]
                if case.cap:
                    # No accumulated burst after a blocked socket.
                    pacing_start = max(pacing_start, time.monotonic() - len(chunk) / case.cap)
                    await asyncio.sleep(max(0, pacing_start - time.monotonic()))
                    pacing_start += len(block) / case.cap
                writer.write(block)
                await writer.drain()
                sent += len(block)
            headers = await reader.readuntil(b"\r\n\r\n")
            receipt = await reader.read()
            if not headers.startswith(b"HTTP/1.1 200 OK") or receipt != str(case.size).encode():
                raise ValueError("missing or incomplete HTTP receipt")
            return True, time.monotonic() - start
    except TimeoutError:
        return False, time.monotonic() - start
    finally:
        if writer:
            writer.transport.abort()


async def echo(reader, writer):
    try:
        while True:
            await reader.readexactly(128)
            writer.write(bytes(16))
            await writer.drain()
    except (asyncio.IncompleteReadError, ConnectionResetError):
        pass
    finally:
        writer.close()


async def game(port, start, stop, samples):
    """Independent 20Hz sends. Keep measuring even when replies are queued."""
    reader, writer = await asyncio.open_connection(HOST, port)
    sent = asyncio.Queue()

    async def replies():
        while True:
            started = await sent.get()
            await reader.readexactly(16)
            if started is not None:
                samples.append(time.monotonic() - started)
            sent.task_done()

    receive = asyncio.create_task(replies())
    try:
        scheduled = time.monotonic()
        while not stop.is_set():
            scheduled += .05
            await asyncio.sleep(max(0, scheduled - time.monotonic()))
            if stop.is_set():
                break
            sent.put_nowait(time.monotonic() if start.is_set() else None)
            writer.write(bytes(128))
            await writer.drain()
        await asyncio.wait_for(sent.join(), 20)
        if receive.done():
            receive.result()
    finally:
        receive.cancel()
        await asyncio.gather(receive, return_exceptions=True)
        writer.close()


async def pong(port):
    reader, writer = await asyncio.open_connection(HOST, port)
    try:
        while await reader.readexactly(1) == PING:
            writer.write(PONG)
            await writer.drain()
    except (asyncio.IncompleteReadError, ConnectionResetError):
        pass
    finally:
        writer.close()


async def run_case(lab, case, index, http_port, game_port):
    # Stagger setup to avoid bursting all TCP handshakes into the same event-loop turn.
    await asyncio.sleep(index * .25)
    player = f"host-{index}"
    start = asyncio.Event()
    stop = asyncio.Event()
    game_rtt, control_rtt, gaps = [], [], []
    control_done = asyncio.get_running_loop().create_future()

    async def ping(reader, writer):
        await start.wait()
        previous = time.monotonic()
        scheduled = previous + .05
        try:
            while not stop.is_set():
                try:
                    await asyncio.wait_for(stop.wait(), max(0, scheduled - time.monotonic()))
                    break
                except TimeoutError:
                    pass
                scheduled += 5
                started = time.monotonic()
                writer.write(PING)
                await writer.drain()
                if await reader.readexactly(1) != PONG:
                    raise ValueError("bad control reply")
                received = time.monotonic()
                control_rtt.append(received - started)
                gaps.append(received - previous)
                previous = received
        except Exception as error:
            control_done.set_exception(error)
        else:
            control_done.set_result(None)
        finally:
            writer.close()

    async with await asyncio.start_server(ping, HOST, 0) as control_server:
        control_port = control_server.sockets[0].getsockname()[1]
        http = lab.listen(player, "direct", "master", http_port)
        relay = lab.listen(player, "direct", "gateway", game_port)
        control = lab.listen(player, "direct", "gateway", control_port)
        async with asyncio.TaskGroup() as tasks:
            tasks.create_task(pong(control))
            tasks.create_task(game(relay, start, stop, game_rtt))
            await asyncio.sleep(.5)
            start.set()
            if case.size:
                complete, elapsed = await upload(http, case)
                if not complete:
                    # Discard the proxy backlog after the client deadline.
                    lab.set_fault(player, "direct", "disconnect", service="master")
            else:
                await asyncio.sleep(20)
                complete, elapsed = True, 20
            stop.set()
            await asyncio.wait_for(control_done, 25)
    stats = lab.stats()
    links = [row for row in stats["listeners"] if row["player"] == player]
    if any(row["errors"] for row in links):
        raise RuntimeError(f"TCP relay errors: {links}")
    if not game_rtt or not control_rtt:
        raise RuntimeError("no measurements")
    result = {
        "profile": lab.profile, "fifo_B": stats["upload_fifo_bytes"],
        "kind": case.kind, "body_B": case.size,
        "cap_Bps": case.cap, "budget_s": case.budget, "received": complete,
        "elapsed_s": round(elapsed, 4),
        "body_Bps": round(case.size / elapsed) if complete and case.size else None,
        "game_n": len(game_rtt), "game_ms": percentiles(game_rtt),
        "ping_n": len(control_rtt), "ping_ms": percentiles(control_rtt),
        "pong_gap_max_ms": round(max(gaps) * 1000, 2),
        "queue_peak_B": stats["players"][player]["up_peak_queue_bytes"],
        "http_up_B": sum(row["up_bytes"] for row in links if row["service"] == "master"),
    }
    print(json.dumps(result), flush=True)


async def main(args):
    # Fail immediately when the sandbox does not permit loopback sockets.
    with socket.socket() as test:
        test.bind((HOST, 0))
    with Lab(args.profile, seed=args.seed, upload_fifo_bytes=args.fifo_mib * MIB) as lab:
        async with AsyncExitStack() as servers:
            http = await servers.enter_async_context(await asyncio.start_server(receive_http, HOST, 0))
            game_server = await servers.enter_async_context(await asyncio.start_server(echo, HOST, 0))
            http_port = http.sockets[0].getsockname()[1]
            game_port = game_server.sockets[0].getsockname()[1]
            async with asyncio.TaskGroup() as tasks:
                for index, case in enumerate(cases(PROFILES[args.profile].up_bps)):
                    if args.short and case.size > 4 * MIB:
                        continue
                    tasks.create_task(run_case(lab, case, index, http_port, game_port))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("profile", choices=("Q1", "Q2", "Q3", "Q4"))
    parser.add_argument("--fifo-mib", type=int, choices=(0, 1), default=0)
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--short", action="store_true", help="repeat only smaller scenarios")
    asyncio.run(main(parser.parse_args()))

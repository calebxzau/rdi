"""TLS only on the test loopback. Forward plaintext to isolated local DM services."""
import asyncio
import contextlib
import shutil
import subprocess
import tempfile
import threading
from concurrent.futures import Future
from pathlib import Path

from https import ADDRESS, context


async def relay(reader, writer, port):
    async def copy(source, destination):
        try:
            while data := await source.read(65536):
                destination.write(data)
                await destination.drain()
        finally:
            destination.close()

    try:
        upstream, out = await asyncio.open_connection("127.0.0.1", port)
        await asyncio.gather(copy(reader, out), copy(upstream, writer))
    except ConnectionError:
        pass
    finally:
        writer.close()


@contextlib.contextmanager
def services(root, master, issuer, openssl):
    with tempfile.TemporaryDirectory() as work:
        ctx = context(openssl, work)
        shutil.copyfile(Path(work, "ca.pem"), root / "ca.pem")
        subprocess.run(["keytool.exe", "-importcert", "-noprompt", "-file", root / "ca.pem",
                        "-alias", "dm-test", "-keystore", root / "test.p12", "-storetype", "PKCS12",
                        "-storepass", "isolated"], check=True)
        started = Future()

        async def serve():
            stop = asyncio.Event()
            async with await asyncio.start_server(lambda r, w: relay(r, w, master), ADDRESS, 15566, ssl=ctx), \
                    await asyncio.start_server(lambda r, w: relay(r, w, issuer), ADDRESS, 0, ssl=ctx) as api:
                started.set_result((api.sockets[0].getsockname()[1], asyncio.get_running_loop(), stop))
                await stop.wait()

        def run():
            try:
                asyncio.run(serve())
            except Exception as error:
                if not started.done():
                    started.set_exception(error)
                else:
                    raise

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        port, loop, stop = started.result(timeout=10)
        try:
            yield f"https://{ADDRESS}:15566/", f"https://{ADDRESS}:{port}"
        finally:
            loop.call_soon_threadsafe(stop.set)
            thread.join(timeout=10)

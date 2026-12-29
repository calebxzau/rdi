#!/bin/sh
# The qdisc commands only run after unshare has created a private network namespace.
set -eu
exec unshare --user --map-root-user --net -- sh -eu -c '
    ip link set lo up
    tc qdisc add dev lo root netem delay 20ms 2ms loss 2%
    python3 - <<PY
import socket
import time

with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    with socket.create_connection(listener.getsockname(), timeout=5) as client:
        server, _ = listener.accept()
        with server:
            server.settimeout(5)
            start = time.monotonic()
            for i in range(100):
                data = i.to_bytes(4, "big")
                client.sendall(data)
                server.sendall(server.recv(4, socket.MSG_WAITALL))
                if client.recv(4, socket.MSG_WAITALL) != data:
                    raise RuntimeError("TCP echo changed")
            print("100 round trips, mean %.1f ms" % ((time.monotonic() - start) * 10))
PY
    tc -s qdisc show dev lo
'

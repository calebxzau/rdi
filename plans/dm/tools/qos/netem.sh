#!/bin/sh
# The qdisc commands only run after unshare has created a private network namespace.
set -eu
if [ "$#" -gt 2 ]; then
    echo "usage: $0 [rdi_dm-test-binary [dm_gateway-test-binary]]" >&2
    exit 2
fi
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
    run_test() {
        "$1" --list | grep -Fx "$2: test" >/dev/null || {
            echo "Missing test $2 in $1" >&2
            exit 1
        }
        "$1" --exact "$2"
    }
    if [ "$#" -ge 1 ]; then
        run_test "$1" client::tunnel::tests::falls_back_to_a_reachable_gateway
        run_test "$1" client::tunnel::tests::forwards_multiple_visitors_and_preserves_half_close_and_partial_control
        run_test "$1" client::tunnel::tests::gated_tunnel_requires_a_new_acknowledgement_after_route_switch
    fi
    if [ "$#" -eq 2 ]; then
        run_test "$2" rooms::probe_echoes_nonce_without_routing_or_guest_capacity
    fi
    tc -s qdisc show dev lo
' sh "$@"

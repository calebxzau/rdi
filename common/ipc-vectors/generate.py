"""Generate or verify the RDI IPC v1 wire fixtures using only the Python standard library."""

import argparse
import json
from pathlib import Path
from struct import pack


ROOT = Path(__file__).parent
FRAME_LIMIT = 262144
CHUNK_SIZE = 65536
REQUEST_ID = 0x89ABCDEF
NONCE = 0xFEDCBA9876543210
JSON, RAW, JSON_BIN = 0, 1, 2
MORE = 4


def u32(value):
    return pack(">I", value)


def frame(packet_id, payload):
    return u32(1 + len(payload)) + bytes([packet_id]) + payload


def name(value):
    return pack(">H", len(value)) + value


def json_bin(metadata, data):
    return u32(len(metadata)) + metadata + data


def request(req_id, meta, method, body):
    return frame(3, u32(req_id) + bytes([meta]) + name(method) + body)


def response(req_id, meta, body):
    return frame(4, u32(req_id) + bytes([meta]) + body)


def error(req_id, code, message):
    return frame(5, u32(req_id) + name(code) + message)


def event(meta, topic, body):
    return frame(6, bytes([meta]) + name(topic) + body)


def chunk(req_id, flags, data):
    return frame(7, u32(req_id) + bytes([flags]) + data)


def cancel(req_id):
    return frame(8, u32(req_id))


def valid_frames():
    yield "hello_mc", frame(0, b'\x00\x01' + (
        b'{"instanceId":"01950a2c-1234-7000-8000-000000000001","pid":18420,'
        b'"mcVersion":"1.21.1","loader":"neoforge","coreVersion":"5-mc-client-1.21.1-neoforge",'
        b'"features":["lifecycle.v1","mcp.v1","window.v1","screenshot.v1"]}'
    ))
    yield "hello_launcher", frame(0, b'\x00\x01' + (
        b'{"launcherVersion":"6.10.1","maxFrameLen":262144,"chunkPayloadSize":65536,'
        b'"features":["lifecycle.v1","mcp.v1","window.v1","screenshot.v1","dm.v1"]}'
    ))
    yield "ping", frame(1, pack(">Q", NONCE))
    yield "pong", frame(2, pack(">Q", NONCE))
    yield "rpc_req_json", request(REQUEST_ID, JSON, b"window.set_title", '{"title":"世界"}'.encode())
    yield "rpc_resp_json", response(REQUEST_ID, JSON, b'{"accepted":true}')
    yield "rpc_err", error(REQUEST_ID, b"INVALID_PARAMS", "无效参数".encode())
    yield "event_json", event(JSON, b"lifecycle.state", b'{"state":"title"}')
    yield "cancel", cancel(0xFFFFFFFF)
    yield "rpc_req_raw", request(2, RAW, "测试.回显".encode(), b"\x00\xff\x80")
    yield "rpc_resp_raw", response(2, RAW, b"\x00\xff\x80")
    yield "rpc_req_raw_empty", request(2, RAW, b"test.echo", b"")
    yield "rpc_resp_raw_empty", response(2, RAW, b"")
    yield "event_raw_empty", event(RAW, b"test.data", b"")
    mixed = json_bin('{"name":"图标"}'.encode(), b"\x00\xfe\xff")
    yield "rpc_req_json_bin", request(3, JSON_BIN, b"window.set_icon", mixed)
    yield "rpc_resp_json_bin", response(3, JSON_BIN, mixed)
    yield "event_json_bin", event(JSON_BIN, b"test.data", mixed)
    yield "event_max_frame", event(RAW, b"x", b"\xff" * (FRAME_LIMIT - 5))
    yield "rpc_req_max_method", request(5, JSON, b"m" * 256, b"{}")
    yield "event_max_topic", event(JSON, b"t" * 256, b"{}")
    yield "rpc_err_max_code", error(5, b"E" * 256, b"error")
    full = bytes(range(256)) * 256
    yield "rpc_req_full", request(7, RAW, b"test.echo", full)
    yield "rpc_resp_full", response(7, RAW, full)
    yield "rpc_req_more", request(7, RAW | MORE, b"test.echo", full)
    yield "rpc_resp_more", response(7, RAW | MORE, full)
    yield "chunk_more", chunk(7, 1, full)
    yield "chunk_tail_full", chunk(7, 0, full)
    yield "chunk_tail_one", chunk(7, 0, b"\xff")


def invalid_frames():
    yield "len_zero", u32(0)
    yield "len_over_limit", u32(FRAME_LIMIT + 1)
    yield "len_unsigned_max", u32(0xFFFFFFFF)
    yield "truncated_length", b"\x00\x00\x00"
    yield "truncated_packet_id", u32(1)
    yield "truncated_payload", cancel(1)[:-1]
    yield "trailing_bytes", cancel(1) + b"\x00"
    yield "unknown_packet", frame(9, b"")
    yield "reserved_packet", frame(0xFF, b"")
    yield "hello_short_version", frame(0, b"\x01")
    yield "hello_invalid_utf8", frame(0, b"\x00\x01\xff")
    yield "ping_truncated_nonce", frame(1, b"\x00" * 7)
    yield "pong_extra_byte", frame(2, b"\x00" * 9)
    yield "cancel_extra_byte", frame(8, u32(1) + b"\x01")
    yield "req_id_zero_req", request(0, JSON, b"test", b"{}")
    yield "req_id_zero_resp", response(0, JSON, b"{}")
    yield "req_id_zero_error", error(0, b"BUSY", b"busy")
    yield "req_id_zero_chunk", chunk(0, 0, b"x")
    yield "req_id_zero_cancel", cancel(0)
    yield "meta_reserved_08", request(1, 0x08, b"test", b"{}")
    yield "meta_reserved_80", response(1, 0x80, b"{}")
    yield "meta_reserved_codec", event(3, b"test", b"{}")
    yield "event_more", event(MORE, b"test", b"{}")
    yield "chunk_reserved_flags", chunk(1, 2, b"x")
    yield "method_empty", request(1, JSON, b"", b"{}")
    yield "topic_empty", event(JSON, b"", b"{}")
    yield "code_empty", error(1, b"", b"error")
    yield "method_too_long", request(1, JSON, b"m" * 257, b"{}")
    yield "topic_too_long", event(JSON, b"t" * 257, b"{}")
    yield "code_too_long", error(1, b"e" * 257, b"error")
    yield "method_truncated", frame(3, u32(1) + b"\x00\x00\x02x")
    yield "topic_invalid_utf8", event(RAW, b"\x80", b"x")
    yield "error_invalid_utf8", error(1, b"BUSY", b"\xff")
    yield "json_empty", response(1, JSON, b"")
    yield "json_invalid_utf8", event(JSON, b"test", b"\xff")
    yield "json_bin_short_prefix", response(1, JSON_BIN, b"\x00\x00\x01")
    yield "json_bin_empty_metadata", response(1, JSON_BIN, json_bin(b"", b"x"))
    yield "json_bin_truncated", response(1, JSON_BIN, u32(3) + b"{}")
    yield "json_bin_unsigned_max", event(JSON_BIN, b"test", u32(0xFFFFFFFF) + b"{}")
    yield "json_bin_invalid_utf8", request(1, JSON_BIN, b"test", json_bin(b"\xff", b"x"))
    short = b"x" * (CHUNK_SIZE - 1)
    yield "req_short_more", request(1, RAW | MORE, b"test", short)
    yield "resp_short_more", response(1, RAW | MORE, short)
    yield "chunk_short_more", chunk(1, 1, short)
    yield "chunk_empty_tail", chunk(1, 0, b"")
    yield "req_oversized", request(1, RAW, b"test", short + b"xx")
    yield "resp_oversized", response(1, RAW, short + b"xx")
    yield "chunk_oversized", chunk(1, 0, short + b"xx")


def sequences():
    full = bytes(range(256)) * 256
    first = request(1, RAW | MORE, b"test.echo", full)
    tail = chunk(1, 0, b"\xff")
    yield "request_65537", first + tail
    yield "response_131072", response(1, RAW | MORE, full) + chunk(1, 0, full)
    yield "interleaved", (
        first + response(2, RAW | MORE, full) + frame(1, pack(">Q", NONCE))
        + chunk(1, 1, full[::-1]) + chunk(2, 0, b"ok") + tail
    )
    # The first UTF-8 byte of 图 is the last byte in the first frame.
    prefix = b'{"name":"'
    metadata = prefix + b"x" * (CHUNK_SIZE - 5 - len(prefix)) + '图"}'.encode()
    body = json_bin(metadata, b"\x00\xff")
    yield "json_bin_split_utf8", (
        response(1, JSON_BIN | MORE, body[:CHUNK_SIZE]) + chunk(1, 0, body[CHUNK_SIZE:])
    )
    yield "cancel_mid_request", first + cancel(1) + tail + cancel(1)
    yield "cancel_after_request", first + tail + cancel(1)
    yield "cancel_then_late_response", request(1, JSON, b"test.echo", b"{}") + cancel(1) + response(1, JSON, b"{}")
    yield "orphan_chunk", frame(1, pack(">Q", NONCE)) + tail
    yield "json_bin_overrun_after_reassembly", (
        response(1, JSON_BIN | MORE, u32(CHUNK_SIZE) + full[4:]) + tail
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="compare generated bytes with checked-in files")
    args = parser.parse_args()
    manifest = []
    files = {}
    for kind, samples in (("valid", valid_frames()), ("invalid", invalid_frames()), ("sequence", sequences())):
        for label, data in samples:
            path = f"vectors/{label}.bin"
            if path in files:
                raise SystemExit(f"Duplicate fixture {path}")
            manifest.append({"name": label, "file": path, "kind": kind})
            files[path] = data
    files["manifest.json"] = (json.dumps({"vectors": manifest}, indent=2) + "\n").encode()
    if args.check:
        for path, data in files.items():
            if not (ROOT / path).is_file() or (ROOT / path).read_bytes() != data:
                raise SystemExit(f"Missing or different file {path}")
        extra = {p.relative_to(ROOT).as_posix() for p in (ROOT / "vectors").glob("*.bin")} - files.keys()
        if extra:
            raise SystemExit(f"Unlisted files {sorted(extra)}")
    else:
        (ROOT / "vectors").mkdir(exist_ok=True)
        for path, data in files.items():
            (ROOT / path).write_bytes(data)
    print(f"{len(manifest)} fixtures and manifest {'verified' if args.check else 'generated'}")


if __name__ == "__main__":
    main()

package calebxzau.rdi.mc.ipc;

import java.io.DataInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.BufferUnderflowException;
import java.nio.ByteBuffer;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.Packet.*;

/** Stateless v1 codec. Every encoded frame includes the four-byte big-endian length. */
public final class FrameCodec {
    private static final byte HELLO = 0;
    private static final byte PING = 1;
    private static final byte PONG = 2;
    private static final byte RPC_REQ = 3;
    private static final byte RPC_RESP = 4;
    private static final byte RPC_ERR = 5;
    private static final byte EVENT = 6;
    private static final byte CHUNK = 7;
    private static final byte CANCEL = 8;

    private FrameCodec() {}

    public static void write(OutputStream output, Packet packet) throws IOException {
        output.write(encode(packet));
    }

    public static Packet read(InputStream input) throws IOException {
        int length = checkLength(new DataInputStream(input).readInt());
        byte[] frame = input.readNBytes(length);
        if (frame.length != length) {
            throw new EOFException("Truncated IPC frame");
        }
        return decodePayload(ByteBuffer.wrap(frame));
    }

    public static Packet decode(byte[] frame) throws IOException {
        if (frame.length < Integer.BYTES) {
            throw new EOFException("Truncated IPC frame length");
        }
        ByteBuffer bytes = ByteBuffer.wrap(frame);
        if (checkLength(bytes.getInt()) != bytes.remaining()) {
            throw new IOException("IPC frame length mismatch");
        }
        return decodePayload(bytes);
    }

    private static int checkLength(int length) throws IOException {
        if (length < 1 || length > MAX_FRAME_LEN) {
            throw new IOException("Invalid IPC frame length");
        }
        return length;
    }

    private static Packet decodePayload(ByteBuffer bytes) throws IOException {
        try {
            Packet packet = switch (bytes.get()) {
                case HELLO -> new Hello(Short.toUnsignedInt(bytes.getShort()), IpcMeta.decodeJson(bytes));
                case PING -> new Ping(bytes.getLong());
                case PONG -> new Pong(bytes.getLong());
                case RPC_REQ -> {
                    int id = checkId(bytes.getInt());
                    IpcMeta meta = IpcMeta.decode(bytes.get());
                    String method = readName(bytes);
                    byte[] body = readBody(bytes);
                    validateRpc(meta, body);
                    yield new RpcReq(id, meta, method, body);
                }
                case RPC_RESP -> {
                    int id = checkId(bytes.getInt());
                    IpcMeta meta = IpcMeta.decode(bytes.get());
                    byte[] body = readBody(bytes);
                    validateRpc(meta, body);
                    yield new RpcResp(id, meta, body);
                }
                case RPC_ERR -> new RpcErr(checkId(bytes.getInt()), readName(bytes), IpcMeta.decodeText(bytes));
                case EVENT -> {
                    IpcMeta meta = IpcMeta.decode(bytes.get());
                    String topic = readName(bytes);
                    byte[] body = readBody(bytes);
                    validateEvent(meta, body);
                    yield new Event(meta, topic, body);
                }
                case CHUNK -> {
                    int id = checkId(bytes.getInt());
                    int flags = bytes.get();
                    if ((flags & ~1) != 0) {
                        throw new IOException("Reserved IPC chunk flags set");
                    }
                    boolean more = flags == 1;
                    byte[] data = readBody(bytes);
                    validateFragment(more, data.length);
                    yield new Chunk(id, more, data);
                }
                case CANCEL -> new Cancel(checkId(bytes.getInt()));
                default -> throw new IOException("Unknown IPC packet ID");
            };
            if (bytes.hasRemaining()) {
                throw new IOException("Trailing IPC packet bytes");
            }
            return packet;
        } catch (BufferUnderflowException e) {
            throw new IOException("Truncated IPC packet", e);
        }
    }

    public static byte[] encode(Packet packet) throws IOException {
        ByteBuffer frame = switch (packet) {
            case Hello hello -> {
                if (hello.version() < 0 || hello.version() > 0xffff || hello.json().isEmpty()) {
                    throw new IOException("Invalid IPC Hello");
                }
                ByteBuffer json = frameText(hello.json());
                yield frame(HELLO, Short.BYTES + json.remaining())
                        .putShort((short) hello.version()).put(json);
            }
            case Ping ping -> frame(PING, Long.BYTES).putLong(ping.nonce());
            case Pong pong -> frame(PONG, Long.BYTES).putLong(pong.nonce());
            case RpcReq req -> {
                validateRpc(req.meta(), req.body());
                ByteBuffer method = name(req.method());
                yield frame(RPC_REQ, Integer.BYTES + 1 + Short.BYTES + method.remaining() + req.body().length)
                        .putInt(checkId(req.reqId())).put(req.meta().encode())
                        .putShort((short) method.remaining()).put(method).put(req.body());
            }
            case RpcResp resp -> {
                validateRpc(resp.meta(), resp.body());
                yield frame(RPC_RESP, Integer.BYTES + 1 + resp.body().length)
                        .putInt(checkId(resp.reqId())).put(resp.meta().encode()).put(resp.body());
            }
            case RpcErr err -> {
                ByteBuffer code = name(err.code());
                ByteBuffer message = frameText(err.message());
                yield frame(RPC_ERR, Integer.BYTES + Short.BYTES + code.remaining() + message.remaining())
                        .putInt(checkId(err.reqId())).putShort((short) code.remaining()).put(code).put(message);
            }
            case Event event -> {
                validateEvent(event.meta(), event.body());
                ByteBuffer topic = name(event.topic());
                yield frame(EVENT, 1 + Short.BYTES + topic.remaining() + event.body().length)
                        .put(event.meta().encode()).putShort((short) topic.remaining()).put(topic).put(event.body());
            }
            case Chunk chunk -> {
                validateFragment(chunk.more(), chunk.data().length);
                yield frame(CHUNK, Integer.BYTES + 1 + chunk.data().length)
                        .putInt(checkId(chunk.reqId())).put((byte) (chunk.more() ? 1 : 0)).put(chunk.data());
            }
            case Cancel cancel -> frame(CANCEL, Integer.BYTES).putInt(checkId(cancel.reqId()));
        };
        return frame.array();
    }

    private static ByteBuffer frame(byte id, int payloadLength) throws IOException {
        int length = checkLength(1 + payloadLength);
        return ByteBuffer.allocate(Integer.BYTES + length).putInt(length).put(id);
    }

    private static ByteBuffer frameText(String text) throws IOException {
        if (text.length() > MAX_FRAME_LEN) {
            throw new IOException("IPC text exceeds frame limit");
        }
        return IpcMeta.encodeText(text);
    }

    private static int checkId(int id) throws IOException {
        if (id == 0) {
            throw new IOException("Zero IPC request ID");
        }
        return id;
    }

    static ByteBuffer name(String text) throws IOException {
        checkNameLength(text.length());
        ByteBuffer bytes = IpcMeta.encodeText(text);
        checkNameLength(bytes.remaining());
        return bytes;
    }

    private static String readName(ByteBuffer bytes) throws IOException {
        int length = Short.toUnsignedInt(bytes.getShort());
        checkNameLength(length);
        if (bytes.remaining() < length) {
            throw new EOFException("Truncated IPC name");
        }
        String text = IpcMeta.decodeText(bytes.slice(bytes.position(), length));
        bytes.position(bytes.position() + length);
        return text;
    }

    private static void checkNameLength(int length) throws IOException {
        if (length < 1 || length > MAX_NAME_LEN) {
            throw new IOException("Invalid IPC name length");
        }
    }

    private static byte[] readBody(ByteBuffer bytes) {
        byte[] body = new byte[bytes.remaining()];
        bytes.get(body);
        return body;
    }

    private static void validateEvent(IpcMeta meta, byte[] body) throws IOException {
        if (meta.more() || body.length > MAX_FRAME_LEN) {
            throw new IOException("Invalid IPC event");
        }
        IpcMeta.validateBody(meta.codec(), body);
    }

    static void validateEvent(Event event) throws IOException {
        int topicLength = name(event.topic()).remaining();
        validateEvent(event.meta(), event.body());
        checkLength(4 + topicLength + event.body().length);
    }

    private static void validateRpc(IpcMeta meta, byte[] body) throws IOException {
        if (meta.more()) {
            validateFragment(true, body.length);
        } else {
            if (body.length > CHUNK_PAYLOAD_SIZE) {
                throw new IOException("IPC RPC body requires fragmentation");
            }
            IpcMeta.validateBody(meta.codec(), body);
        }
    }

    private static void validateFragment(boolean more, int size) throws IOException {
        if (size < 1 || size > CHUNK_PAYLOAD_SIZE || (more && size != CHUNK_PAYLOAD_SIZE)) {
            throw new IOException("Invalid IPC fragment size");
        }
    }
}

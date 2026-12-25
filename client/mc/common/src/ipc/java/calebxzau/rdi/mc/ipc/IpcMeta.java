package calebxzau.rdi.mc.ipc;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.StandardCharsets;

import static calebxzau.rdi.mc.ipc.IpcConstants.MAX_MESSAGE_BYTES;

public record IpcMeta(Codec codec, boolean more) {
    public enum Codec { JSON, RAW, JSON_BIN }

    static IpcMeta decode(int bits) throws IOException {
        if ((bits & ~0x07) != 0) {
            throw new IOException("Reserved IPC meta bits set");
        }
        Codec codec = switch (bits & 3) {
            case 0 -> Codec.JSON;
            case 1 -> Codec.RAW;
            case 2 -> Codec.JSON_BIN;
            default -> throw new IOException("Reserved IPC body codec");
        };
        return new IpcMeta(codec, (bits & 4) != 0);
    }

    byte encode() {
        int kind = switch (codec) {
            case JSON -> 0;
            case RAW -> 1;
            case JSON_BIN -> 2;
        };
        return (byte) (kind | (more ? 4 : 0));
    }

    /** Validate a complete body after reassembly. JSON parsing belongs to the handler. */
    public static void validateBody(Codec codec, byte[] body) throws IOException {
        if (body.length > MAX_MESSAGE_BYTES) {
            throw new IOException("IPC message exceeds limit");
        }
        switch (codec) {
            case RAW -> {}
            case JSON -> validateJson(ByteBuffer.wrap(body));
            case JSON_BIN -> validateJson(metadata(ByteBuffer.wrap(body)));
        }
    }

    public record JsonBin(String json, ByteBuffer binary) {}

    /** The read-only binary view shares the supplied body. */
    public static JsonBin splitJsonBin(byte[] body) throws IOException {
        ByteBuffer bytes = ByteBuffer.wrap(body);
        String json = decodeJson(metadata(bytes));
        return new JsonBin(json, bytes.slice().asReadOnlyBuffer());
    }

    private static ByteBuffer metadata(ByteBuffer bytes) throws IOException {
        if (bytes.remaining() < Integer.BYTES || bytes.remaining() > MAX_MESSAGE_BYTES) {
            throw new IOException("Invalid IPC JSON_BIN body length");
        }
        int length = bytes.getInt();
        if (length <= 0 || length > bytes.remaining()) {
            throw new IOException("Invalid IPC JSON_BIN metadata length");
        }
        ByteBuffer json = bytes.slice(bytes.position(), length);
        bytes.position(bytes.position() + length);
        return json;
    }

    public static byte[] joinJsonBin(String json, byte[] binary) throws IOException {
        if (json.isEmpty() || json.length() > MAX_MESSAGE_BYTES - Integer.BYTES) {
            throw new IOException("Invalid IPC JSON_BIN metadata length");
        }
        ByteBuffer metadata = encodeText(json);
        int headerLength = Integer.BYTES + metadata.remaining();
        if (binary.length > MAX_MESSAGE_BYTES - headerLength) {
            throw new IOException("IPC JSON_BIN exceeds message limit");
        }
        return ByteBuffer.allocate(headerLength + binary.length)
                .putInt(metadata.remaining()).put(metadata).put(binary).array();
    }

    static String decodeJson(ByteBuffer bytes) throws IOException {
        if (!bytes.hasRemaining()) {
            throw new IOException("Empty IPC JSON");
        }
        return decodeText(bytes);
    }

    private static void validateJson(ByteBuffer bytes) throws IOException {
        if (!bytes.hasRemaining()) {
            throw new IOException("Empty IPC JSON");
        }
        var decoder = StandardCharsets.UTF_8.newDecoder();
        var scratch = CharBuffer.allocate(Math.min(bytes.remaining(), 4096));
        while (true) {
            var result = decoder.decode(bytes, scratch.clear(), true);
            if (result.isUnderflow()) {
                return;
            }
            if (result.isError()) {
                result.throwException();
            }
        }
    }

    static String decodeText(ByteBuffer bytes) throws IOException {
        return StandardCharsets.UTF_8.newDecoder().decode(bytes).toString();
    }

    static ByteBuffer encodeText(String text) throws IOException {
        return StandardCharsets.UTF_8.newEncoder().encode(CharBuffer.wrap(text));
    }
}

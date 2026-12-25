package calebxzau.rdi.mc.ipc;

import com.google.gson.Gson;
import org.junit.jupiter.api.DynamicTest;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestFactory;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.stream.Stream;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.IpcMeta.Codec.*;
import static calebxzau.rdi.mc.ipc.Packet.*;
import static org.junit.jupiter.api.Assertions.*;

class FrameCodecTest {
    private record Manifest(List<Vector> vectors) {}
    private record Vector(String name, String file, String kind) {}

    @TestFactory
    Stream<DynamicTest> sharedVectors() throws IOException {
        Path directory = Path.of(System.getProperty("rdi.ipc.vectors"));
        Manifest manifest = new Gson().fromJson(Files.readString(directory.resolve("manifest.json")), Manifest.class);
        assertFalse(manifest.vectors().isEmpty());
        return manifest.vectors().stream().map(vector -> DynamicTest.dynamicTest(vector.name(), () -> {
            byte[] bytes = Files.readAllBytes(directory.resolve(vector.file()));
            switch (vector.kind()) {
                case "valid" -> {
                    Packet packet = FrameCodec.decode(bytes);
                    assertArrayEquals(bytes, FrameCodec.encode(packet));
                    checkFields(vector.name(), packet);
                }
                case "invalid" -> assertThrows(IOException.class, () -> FrameCodec.decode(bytes));
                case "sequence" -> checkSequence(bytes);
                default -> fail("Unknown vector kind " + vector.kind());
            }
        }));
    }

    private static void checkFields(String name, Packet packet) throws IOException {
        switch (name) {
            case "ping" -> assertEquals(new Ping(0xfedcba9876543210L), packet);
            case "pong" -> assertEquals(new Pong(0xfedcba9876543210L), packet);
            case "cancel" -> assertEquals(new Cancel(0xffffffff), packet);
            case "rpc_err" -> assertEquals(new RpcErr(0x89abcdef, "INVALID_PARAMS", "无效参数"), packet);
            case "rpc_req_json" -> {
                RpcReq request = assertInstanceOf(RpcReq.class, packet);
                assertEquals(0x89abcdef, request.reqId());
                assertEquals(new IpcMeta(JSON, false), request.meta());
                assertEquals("window.set_title", request.method());
                assertEquals("{\"title\":\"世界\"}", IpcMeta.decodeJson(ByteBuffer.wrap(request.body())));
            }
            case "rpc_resp_json_bin" -> {
                RpcResp response = assertInstanceOf(RpcResp.class, packet);
                assertEquals(new IpcMeta(JSON_BIN, false), response.meta());
                var body = IpcMeta.splitJsonBin(response.body());
                assertEquals("{\"name\":\"图标\"}", body.json());
                assertEquals(ByteBuffer.wrap(new byte[]{0, -2, -1}), body.binary());
            }
            case "rpc_req_more" -> assertEquals(new IpcMeta(RAW, true), ((RpcReq) packet).meta());
            case "chunk_more" -> assertTrue(((Chunk) packet).more());
            case "chunk_tail_one" -> assertFalse(((Chunk) packet).more());
        }
    }

    private static void checkSequence(byte[] bytes) throws IOException {
        var input = new ByteArrayInputStream(bytes);
        var output = new ByteArrayOutputStream();
        int count = 0;
        while (input.available() > 0) {
            FrameCodec.write(output, FrameCodec.read(input));
            count++;
        }
        assertTrue(count > 1);
        assertArrayEquals(bytes, output.toByteArray());
    }

    @Test
    void fragmentedReadsAndConsecutiveFrames() throws IOException {
        var output = new ByteArrayOutputStream();
        FrameCodec.write(output, new Ping(-1L));
        FrameCodec.write(output, new Cancel(-1));
        var input = new ByteArrayInputStream(output.toByteArray()) {
            @Override
            public synchronized int read(byte[] bytes, int offset, int length) {
                return super.read(bytes, offset, Math.min(1, length));
            }
        };
        assertEquals(new Ping(-1L), FrameCodec.read(input));
        assertEquals(new Cancel(-1), FrameCodec.read(input));
        assertThrows(IOException.class, () -> FrameCodec.read(input));
    }

    @Test
    void rejectLengthBeforeReadingPayload() {
        for (int length : new int[]{0, MAX_FRAME_LEN + 1, -1}) {
            var input = new ByteArrayInputStream(ByteBuffer.allocate(5).putInt(length).put((byte) 1).array());
            assertThrows(IOException.class, () -> FrameCodec.read(input));
            assertEquals(1, input.available());
        }
    }

    @Test
    void validateOutgoingPackets() throws IOException {
        var raw = new IpcMeta(RAW, false);
        var more = new IpcMeta(RAW, true);
        String topic = "界".repeat(85);
        var event = new Event(raw, topic, new byte[MAX_FRAME_LEN - 4 - 255]);
        assertEquals(MAX_FRAME_LEN + 4, FrameCodec.encode(event).length);
        assertThrows(IOException.class, () -> FrameCodec.encode(new Event(raw, topic + "a", event.body())));
        assertThrows(IOException.class, () -> FrameCodec.encode(new Event(raw, topic + "界", new byte[0])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new Event(more, topic, new byte[0])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new RpcReq(0, raw, "x", new byte[0])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new RpcResp(1, more, new byte[1])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new Chunk(1, false, new byte[0])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new Chunk(1, true, new byte[1])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new RpcResp(1, raw, new byte[CHUNK_PAYLOAD_SIZE + 1])));
        assertThrows(IOException.class, () -> FrameCodec.encode(new Hello(1, "\ud800")));
    }

    @Test
    void jsonBinPreservesMetadataBytesAndBinary() throws IOException {
        byte[] binary = {0, -1, 1};
        String json = "{\"标题\":\"图\"}";
        byte[] body = IpcMeta.joinJsonBin(json, binary);
        assertEquals(16, ByteBuffer.wrap(body).getInt());
        var split = IpcMeta.splitJsonBin(body);
        assertEquals(json, split.json());
        assertEquals(ByteBuffer.wrap(binary), split.binary());
        assertThrows(IOException.class, () -> IpcMeta.splitJsonBin(new byte[]{0, 0, 0, 1, -1}));
        assertThrows(IOException.class, () -> IpcMeta.splitJsonBin(new byte[]{-1, -1, -1, -1}));
    }

    @Test
    void deferUtf8ValidationUntilReassembled() throws IOException {
        byte[] body = new byte[CHUNK_PAYLOAD_SIZE];
        body[body.length - 1] = (byte) 0xe4;
        byte[] frame = FrameCodec.encode(new RpcResp(1, new IpcMeta(JSON, true), body));
        assertArrayEquals(body, ((RpcResp) FrameCodec.decode(frame)).body());
        assertThrows(IOException.class, () -> IpcMeta.validateBody(JSON, body));
    }
}

package calebxzau.rdi.mc.ipc;

import org.junit.jupiter.api.Test;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.IpcMeta.Codec.*;
import static calebxzau.rdi.mc.ipc.Packet.*;
import static org.junit.jupiter.api.Assertions.*;

class ChunkAssemblerTest {
    private final ChunkAssembler assembler = new ChunkAssembler();
    private final byte[] full = new byte[CHUNK_PAYLOAD_SIZE];

    private static ByteArrayInputStream sequence(String name) throws IOException {
        Path vectors = Path.of(System.getProperty("rdi.ipc.vectors"), "vectors");
        return new ByteArrayInputStream(Files.readAllBytes(vectors.resolve(name + ".bin")));
    }

    private Packet process(ByteArrayInputStream input) throws IOException {
        return switch (FrameCodec.read(input)) {
            case RpcReq req -> {
                assembler.begin(req.reqId(), req.method(), req.meta().codec(), req.body());
                yield null;
            }
            case RpcResp resp -> {
                assembler.begin(resp.reqId(), null, resp.meta().codec(), resp.body());
                yield null;
            }
            case Chunk chunk -> {
                var partial = assembler.append(chunk);
                yield partial == null ? null : partial.complete();
            }
            case Ping ping -> ping;
            default -> throw new IOException("Unexpected fixture packet");
        };
    }

    @Test
    void interleavedRequestAndResponse() throws IOException {
        var input = sequence("interleaved");
        assertNull(process(input));
        assertNull(process(input));
        assertInstanceOf(Ping.class, process(input));
        assertNull(process(input));
        var response = assertInstanceOf(RpcResp.class, process(input));
        assertEquals(65538, response.body().length);
        assertEquals('o', response.body()[65536]);
        assertEquals('k', response.body()[65537]);
        var request = assertInstanceOf(RpcReq.class, process(input));
        assertEquals("test.echo", request.method());
        assertEquals(131073, request.body().length);
        assertEquals(-1, request.body()[131072]);
        assertEquals(0, input.available());
    }

    @Test
    void checkJsonBinOnlyAfterReassembly() throws IOException {
        var input = sequence("json_bin_split_utf8");
        assertNull(process(input));
        var response = assertInstanceOf(RpcResp.class, process(input));
        var mixed = IpcMeta.splitJsonBin(response.body());
        assertTrue(mixed.json().endsWith("图\"}"));
        assertEquals(ByteBuffer.wrap(new byte[]{0, -1}), mixed.binary());

        input = sequence("json_bin_overrun_after_reassembly");
        assertNull(process(input));
        var invalid = input;
        assertThrows(IOException.class, () -> process(invalid));
        assertFalse(assembler.contains(1));
    }

    @Test
    void idleDeadlineAndSlotRelease() throws IOException {
        for (int id = 1; id <= MAX_ASSEMBLIES; id++) {
            assembler.begin(id, null, RAW, full);
        }
        assertThrows(ChunkAssembler.Busy.class, () -> assembler.begin(5, null, RAW, full));
        long beforeProgress = System.nanoTime();
        assembler.append(new Chunk(1, true, full));
        assertEquals(List.of(2, 3, 4), assembler.expired(beforeProgress + CHUNK_IDLE_TIMEOUT.toNanos()).stream().sorted().toList());
        assembler.discard(2);
        assembler.begin(5, null, RAW, full);
        assembler.clear();
        assertFalse(assembler.contains(1));
    }

    @Test
    void twoMaximumMessagesAndSharedBudget() throws IOException {
        for (int id : new int[]{1, 2}) {
            assembler.begin(id, null, RAW, full);
            var more = new Chunk(id, true, full);
            for (int i = 1; i < MAX_MESSAGE_FRAMES - 1; i++) {
                assembler.append(more);
            }
            assertThrows(IOException.class, () -> assembler.append(more));
        }
        assembler.begin(3, null, RAW, full);
        assertNull(assembler.append(new Chunk(3, true, full)));
        assertThrows(ChunkAssembler.Busy.class, () -> assembler.append(new Chunk(3, false, new byte[1])));
        assertFalse(assembler.contains(3));
        for (int id : new int[]{1, 2}) {
            var last = new Chunk(id, false, full);
            assertEquals(MAX_MESSAGE_BYTES, ((RpcResp) assembler.append(last).complete()).body().length);
            assertFalse(assembler.contains(id));
        }
    }
}

package calebxzau.rdi.mc.ipc;

import org.junit.jupiter.api.Test;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.IpcMeta.Codec.RAW;
import static calebxzau.rdi.mc.ipc.Packet.*;
import static org.junit.jupiter.api.Assertions.*;

class OutboxTest {
    private final Outbox queue = new Outbox();
    private final IpcMeta raw = new IpcMeta(RAW, false);

    @Test
    void removeBeforeAndAfterFirstFrame() {
        var body = new byte[CHUNK_PAYLOAD_SIZE * 2 + 1];
        assertTrue(queue.offer(new RpcReq(2, raw, "echo", body), null, false));
        assertTrue(queue.remove(2));
        assertTrue(queue.isEmpty());
        assertTrue(queue.offer(new RpcReq(4, raw, "echo", body), null, false));
        var first = assertInstanceOf(RpcReq.class, queue.pop().packet());
        assertTrue(first.meta().more());
        assertEquals(CHUNK_PAYLOAD_SIZE, first.body().length);
        assertFalse(queue.remove(4));
        assertTrue(queue.isEmpty());
        assertTrue(queue.offer(new Cancel(4), null, true));
        assertEquals(new Cancel(4), queue.pop().packet());
    }

    @Test
    void controlReserveAndRoundRobin() {
        var body = new byte[CHUNK_PAYLOAD_SIZE + 1];
        assertTrue(queue.offer(new RpcResp(1, raw, body), null, true));
        assertTrue(queue.offer(new RpcResp(3, raw, body), null, true));
        for (int i = 0; i < 240; i++) {
            assertTrue(queue.offer(new Event(raw, "state", new byte[0]), null, false));
        }
        assertFalse(queue.offer(new Event(raw, "state", new byte[0]), null, false));
        assertTrue(queue.offer(new Ping(1), null, true));
        for (int id : new int[]{1, 3, 1, 3}) {
            for (int i = 0; i < 8; i++) {
                assertInstanceOf(Event.class, queue.pop().packet());
            }
            Packet frame = queue.pop().packet();
            assertEquals(id, frame instanceof RpcResp response ? response.reqId() : ((Chunk) frame).reqId());
        }
    }

    @Test
    void bulkByteBudgetReleasedOnCancellation() {
        var body = new byte[MAX_MESSAGE_BYTES];
        assertTrue(queue.offer(new RpcResp(1, raw, body), null, true));
        assertTrue(queue.offer(new RpcResp(3, raw, body), null, true));
        assertFalse(queue.offer(new RpcResp(5, raw, body), null, true));
        assertTrue(queue.remove(1));
        assertTrue(queue.offer(new RpcResp(5, raw, body), null, true));
    }
}

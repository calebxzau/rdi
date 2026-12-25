package calebxzau.rdi.mc.ipc;

import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.concurrent.CompletableFuture;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.Packet.*;

/** Single-writer queue. The client monitor serializes dequeue and cancellation. */
final class Outbox {
    private static final int HIGH_CAPACITY = 256;
    private static final int RESERVED_CONTROL = 16;
    private static final int HIGH_BURST = 8;
    private static final int BULK_CAPACITY = 64;
    private static final int BULK_BYTES = 64 * 1024 * 1024;

    record Frame(Packet packet, CompletableFuture<Void> receipt) {}

    private static final class Transfer {
        final int id;
        final String method;
        final IpcMeta.Codec codec;
        final byte[] body;
        int offset;

        Transfer(int id, String method, IpcMeta.Codec codec, byte[] body) {
            this.id = id;
            this.method = method;
            this.codec = codec;
            this.body = body;
        }

        Packet next() {
            int start = offset;
            offset = Math.min(start + CHUNK_PAYLOAD_SIZE, body.length);
            byte[] data = Arrays.copyOfRange(body, start, offset);
            boolean more = offset < body.length;
            if (start != 0) {
                return new Chunk(id, more, data);
            }
            var meta = new IpcMeta(codec, more);
            return method == null ? new RpcResp(id, meta, data) : new RpcReq(id, meta, method, data);
        }
    }

    private final ArrayDeque<Frame> high = new ArrayDeque<>();
    private final ArrayDeque<Transfer> bulk = new ArrayDeque<>();
    private int bulkBytes;
    private int highBurst;

    boolean offer(Packet packet, CompletableFuture<Void> receipt, boolean control) {
        if (packet instanceof RpcReq req && req.body().length > CHUNK_PAYLOAD_SIZE) {
            return transfer(req.reqId(), req.method(), req.meta().codec(), req.body());
        }
        if (packet instanceof RpcResp resp && resp.body().length > CHUNK_PAYLOAD_SIZE) {
            return transfer(resp.reqId(), null, resp.meta().codec(), resp.body());
        }
        if (high.size() >= (control ? HIGH_CAPACITY : HIGH_CAPACITY - RESERVED_CONTROL)) {
            return false;
        }
        high.addLast(new Frame(packet, receipt));
        return true;
    }

    private boolean transfer(int id, String method, IpcMeta.Codec codec, byte[] body) {
        if (bulk.size() >= BULK_CAPACITY || body.length > BULK_BYTES - bulkBytes) {
            return false;
        }
        bulkBytes += body.length;
        bulk.addLast(new Transfer(id, method, codec, body));
        return true;
    }

    boolean isEmpty() {
        return high.isEmpty() && bulk.isEmpty();
    }

    Frame pop() {
        if (!high.isEmpty() && (bulk.isEmpty() || highBurst < HIGH_BURST)) {
            highBurst = Math.min(highBurst + 1, HIGH_BURST);
            return high.removeFirst();
        }
        Transfer transfer = bulk.removeFirst();
        highBurst = 0;
        Packet packet = transfer.next();
        if (transfer.offset == transfer.body.length) {
            bulkBytes -= transfer.body.length;
        } else {
            bulk.addLast(transfer);
        }
        return new Frame(packet, null);
    }

    /** True means the first frame was still queued and no Cancel should be sent. */
    boolean remove(int id) {
        for (var iterator = high.iterator(); iterator.hasNext();) {
            Packet packet = iterator.next().packet();
            if ((packet instanceof RpcReq req && req.reqId() == id)
                    || (packet instanceof RpcResp resp && resp.reqId() == id)
                    || (packet instanceof RpcErr err && err.reqId() == id)) {
                iterator.remove();
                return true;
            }
        }
        for (var iterator = bulk.iterator(); iterator.hasNext();) {
            Transfer transfer = iterator.next();
            if (transfer.id == id) {
                iterator.remove();
                bulkBytes -= transfer.body.length;
                return transfer.offset == 0;
            }
        }
        return false;
    }

    void clear(Throwable cause) {
        for (Frame frame : high) {
            if (frame.receipt() != null) {
                frame.receipt().completeExceptionally(cause);
            }
        }
        bulk.clear();
        high.clear();
        bulkBytes = 0;
    }
}

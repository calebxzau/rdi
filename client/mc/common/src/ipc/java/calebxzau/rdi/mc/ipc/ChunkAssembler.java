package calebxzau.rdi.mc.ipc;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import static calebxzau.rdi.mc.ipc.IpcConstants.*;
import static calebxzau.rdi.mc.ipc.Packet.*;

/** The client owns a shared request/response budget and serializes access to it. */
final class ChunkAssembler {
    static final class Busy extends IOException {
        Busy() {
            super("IPC reassembly budget exhausted");
        }
    }

    static final class Partial {
        final int id;
        final String method;
        final IpcMeta.Codec codec;
        final List<byte[]> parts = new ArrayList<>();
        long lastProgress;
        int bytes;

        Partial(int id, String method, IpcMeta.Codec codec, byte[] first) {
            this.id = id;
            this.method = method;
            this.codec = codec;
            add(first);
        }

        void add(byte[] data) {
            parts.add(data);
            bytes += data.length;
            lastProgress = System.nanoTime();
        }

        Packet complete() throws IOException {
            byte[] body = new byte[bytes];
            int offset = 0;
            for (byte[] part : parts) {
                System.arraycopy(part, 0, body, offset, part.length);
                offset += part.length;
            }
            parts.clear();
            IpcMeta.validateBody(codec, body);
            var meta = new IpcMeta(codec, false);
            return method == null ? new RpcResp(id, meta, body) : new RpcReq(id, meta, method, body);
        }
    }

    private final Map<Integer, Partial> active = new HashMap<>();
    private int retained;

    void begin(int id, String method, IpcMeta.Codec codec, byte[] first) throws IOException {
        if (active.containsKey(id)) {
            throw new IOException("Duplicate IPC fragment start");
        }
        if (active.size() >= MAX_ASSEMBLIES || first.length > MAX_REASSEMBLY_BYTES - retained) {
            throw new Busy();
        }
        active.put(id, new Partial(id, method, codec, first));
        retained += first.length;
    }

    boolean contains(int id) {
        return active.containsKey(id);
    }

    /** The sole reader finishes a detached tail before accepting another frame. */
    Partial append(Chunk chunk) throws IOException {
        int id = chunk.reqId();
        Partial partial = active.get(id);
        if (partial == null) {
            throw new IOException("Orphan IPC chunk");
        }
        int size = partial.bytes + chunk.data().length;
        if (size > MAX_MESSAGE_BYTES || (chunk.more() && partial.parts.size() + 1 >= MAX_MESSAGE_FRAMES)) {
            throw new IOException("Oversized IPC message");
        }
        // The fragment arrays remain live until the contiguous destination is filled.
        int required = chunk.data().length + (chunk.more() ? 0 : size);
        if (required > MAX_REASSEMBLY_BYTES - retained) {
            discard(id);
            throw new Busy();
        }
        partial.add(chunk.data());
        retained += chunk.data().length;
        if (chunk.more()) {
            return null;
        }
        discard(id);
        return partial;
    }

    void discard(int id) {
        Partial partial = active.remove(id);
        if (partial != null) {
            retained -= partial.bytes;
        }
    }

    List<Integer> expired(long now) {
        return active.entrySet().stream()
                .filter(entry -> now - entry.getValue().lastProgress >= CHUNK_IDLE_TIMEOUT.toNanos())
                .map(Map.Entry::getKey).toList();
    }

    void clear() {
        active.clear();
        retained = 0;
    }
}

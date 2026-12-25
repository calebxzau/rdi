package calebxzau.rdi.mc.ipc;

/** Request IDs and nonces retain the unsigned wire bits in Java int and long values. */
public sealed interface Packet {
    record Hello(int version, String json) implements Packet {}
    record Ping(long nonce) implements Packet {}
    record Pong(long nonce) implements Packet {}
    record RpcReq(int reqId, IpcMeta meta, String method, byte[] body) implements Packet {}
    record RpcResp(int reqId, IpcMeta meta, byte[] body) implements Packet {}
    record RpcErr(int reqId, String code, String message) implements Packet {}
    record Event(IpcMeta meta, String topic, byte[] body) implements Packet {}
    record Chunk(int reqId, boolean more, byte[] data) implements Packet {}
    record Cancel(int reqId) implements Packet {}
}

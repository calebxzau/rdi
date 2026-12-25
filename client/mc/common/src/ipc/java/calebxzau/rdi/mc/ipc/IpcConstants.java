package calebxzau.rdi.mc.ipc;

import java.time.Duration;

public final class IpcConstants {
    public static final int PROTOCOL_VERSION = 1;
    public static final int MAX_FRAME_LEN = 256 * 1024;
    public static final int CHUNK_PAYLOAD_SIZE = 64 * 1024;
    public static final int MAX_MESSAGE_BYTES = 32 * 1024 * 1024;
    public static final int MAX_MESSAGE_FRAMES = MAX_MESSAGE_BYTES / CHUNK_PAYLOAD_SIZE;
    public static final int MAX_REASSEMBLY_BYTES = 64 * 1024 * 1024;
    public static final int MAX_ASSEMBLIES = 4;
    public static final int MAX_NAME_LEN = 256;
    public static final int MAX_INFLIGHT_PER_DIR = 256;
    public static final Duration CHUNK_IDLE_TIMEOUT = Duration.ofSeconds(15);
    public static final Duration HANDSHAKE_TIMEOUT = Duration.ofSeconds(10);
    public static final Duration PING_INTERVAL = Duration.ofSeconds(15);
    public static final Duration PONG_TIMEOUT = Duration.ofSeconds(10);

    private IpcConstants() {}
}

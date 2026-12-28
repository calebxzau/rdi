package calebxzau.rdi.mc.client.dm;

import io.netty.util.AttributeKey;
import java.util.UUID;
import net.minecraft.network.Connection;
import net.minecraft.server.MinecraftServer;

public final class DmAdmission {
    private DmAdmission() {}
    public static final AttributeKey<UUID> SESSION = AttributeKey.valueOf("rdi.dm.admittedSession");

    public static boolean valid(MinecraftServer server, Connection connection) {
        if (connection.isMemoryConnection()) return true;
        UUID verified = connection.channel().attr(SESSION).get();
        return verified == null ? !DmJoinGate.isHosting(server) : verified.equals(DmJoinGate.sessionId(server));
    }
}

package calebxzau.rdi.mc.client.dm

import calebxzhou.rdi.mc.common.RDI
import net.minecraft.client.server.IntegratedServer
import net.minecraft.server.MinecraftServer
import org.slf4j.LoggerFactory
import java.security.PublicKey
import java.util.UUID

/** Who may log in to a world this client is hosting as a DM room. */
object DmJoinGate {
    private val logger = LoggerFactory.getLogger("rdi-dm-join")

    /** Server time minus this machine's, so a wrong clock on the host does not lock everyone out. */
    @Volatile
    private var clockOffsetSeconds = 0L

    private val verifier by lazy { DmJoinTicketVerifier(loadKeys()) { System.currentTimeMillis() / 1000 + clockOffsetSeconds } }

    fun syncClock(serverTimeSeconds: Long) {
        clockOffsetSeconds = serverTimeSeconds - System.currentTimeMillis() / 1000
    }

    @JvmStatic
    fun isHosting(server: MinecraftServer): Boolean =
        server is IntegratedServer && DmHostService.hostedRoom(server) != null

    /** Null when [server] is not hosting a DM room, so a plain LAN world works as before. */
    @JvmStatic
    fun check(server: MinecraftServer, ticket: String?): DmJoinCheck? {
        val room = (server as? IntegratedServer)?.let(DmHostService::hostedRoom) ?: return null
        return verifier.check(ticket, room)
    }

    @JvmStatic
    fun verifyJoinAccess(server: MinecraftServer, allowed: DmJoinCheck.Allowed, complete: java.util.function.Consumer<DmJoinCheck>) {
        val integrated = server as? IntegratedServer
        val session = integrated?.let(DmHostService::joinSession)
        if (integrated == null || session == null) {
            complete.accept(unavailable)
            return
        }
        Thread.startVirtualThread {
            complete.accept(verifyMember(session, allowed) { DmHostService.joinSession(integrated) })
        }
    }

    private val unavailable = DmJoinCheck.Refused("暂时无法验证进房权限，请稍后重试")

    /** The host may have reconnected while the master was checking this guest. */
    internal fun verifyMember(
        session: DmHostService.JoinSession,
        allowed: DmJoinCheck.Allowed,
        current: () -> DmHostService.JoinSession?,
    ): DmJoinCheck = runCatching {
        DmHttpClient(session.config).canJoinSession(session.hostId, session.sessionId, allowed.playerId).getOrThrow()
    }.fold(
        onSuccess = { canJoin ->
            if (current() != session) unavailable
            else if (canJoin) allowed else DmJoinCheck.Refused("私人房间仅限房主和受邀成员加入")
        },
        onFailure = { error ->
            logger.warn("DM join access check failed for host {}", session.hostId, error)
            unavailable
        },
    )

    @JvmStatic
    fun sessionId(server: MinecraftServer): UUID? =
        (server as? IntegratedServer)?.let(DmHostService::joinSession)?.sessionId

    private fun loadKeys(): List<PublicKey> {
        val developmentKey = System.getProperty("rdi.dm.ticketPublicKey")?.takeIf {
            RDI.DEBUG && DmIpc.network != DmNetwork.Service
        }
        val keys = (DmJoinTicketVerifier.BUILT_IN_KEYS + listOfNotNull(developmentKey)).mapNotNull { encoded ->
            DmJoinTicketVerifier.publicKey(encoded)
                .onFailure { error -> logger.error("Ignoring an invalid DM ticket key", error) }
                .getOrNull()
        }
        if (keys.isEmpty()) logger.error("No DM ticket key is configured; every guest will be refused")
        return keys
    }
}

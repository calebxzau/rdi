package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.ipc.GameIpc
import calebxzhou.rdi.mc.common.RDI
import net.minecraft.client.Minecraft
import java.util.UUID

/** Request tickets over the launcher's authenticated process connection, even before dm.attach. */
object DmTickets : DmTicketSource by DmTicketClient(::fetchTicket)

private fun fetchTicket(audience: DmTicketAudience, room: UUID?): Result<String> = runCatching {
    val account = Minecraft.getInstance().user.profileId
    require(account == RDI.PLAYER_ID) { "当前玩家与启动账号不符" }
    val config = requireNotNull(DmConfig.fromSystemProperty().getOrThrow()) { "未配置DM服务地址" }
    DmIpc.network.validateTransport(config)
    requestTicket(account, config.baseUri, audience, room, GameIpc::callDm).getOrThrow()
}

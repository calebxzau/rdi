package calebxzau.rdi.mc.client.syncchunk

import calebxzau.rdi.mc.client.dm.DmSyncUi
import net.minecraft.network.RegistryFriendlyByteBuf
import net.minecraft.network.codec.StreamCodec
import net.minecraft.network.protocol.common.custom.CustomPacketPayload
import net.minecraft.resources.ResourceLocation
import net.minecraft.server.level.ServerPlayer
import net.neoforged.neoforge.network.event.RegisterPayloadHandlersEvent

/** Opening the pause menu requests only a count. The existing suggest command lists the locations. */
internal data class DmBuildCount(val count: Int) : CustomPacketPayload {
    override fun type() = TYPE

    companion object {
        val TYPE = CustomPacketPayload.Type<DmBuildCount>(ResourceLocation.fromNamespaceAndPath("rdi", "dm_build_count"))
        val codec: StreamCodec<RegistryFriendlyByteBuf, DmBuildCount> = CustomPacketPayload.codec(
            { payload, buf -> buf.writeVarInt(payload.count) }, { buf -> DmBuildCount(buf.readVarInt()) },
        )

        fun register(event: RegisterPayloadHandlersEvent) {
            event.registrar("1").optional().playBidirectional(TYPE, codec) { payload, context ->
                if (context.flow().isServerbound) {
                    val player = context.player() as? ServerPlayer ?: return@playBidirectional
                    val count = SyncChunkService.suggestionCount(player) ?: return@playBidirectional
                    context.reply(DmBuildCount(count))
                } else {
                    DmSyncUi.showBuildCount(context.connection(), payload.count)
                }
            }
        }
    }
}

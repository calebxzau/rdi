package calebxzau.rdi.mc.client.dm

import calebxzhou.rdi.mc.client.mixin.mDmChannel20
import calebxzau.rdi.mc.v20.server.network.PacketBatchPolicy20
import calebxzau.rdi.mc.v20.server.network.ServerPacketExtensions20
import calebxzau.rdi.mc.zstdcodec.ZstdCompressionPipeline
import calebxzau.rdi.mc.zstdcodec.ZstdInboundPreparation
import calebxzau.rdi.mc.zstdcodec.ZstdSendingRecord
import io.netty.buffer.ByteBuf
import io.netty.channel.Channel
import io.netty.channel.ChannelHandlerContext
import io.netty.channel.ChannelOutboundHandlerAdapter
import io.netty.channel.ChannelPromise
import io.netty.util.AttributeKey
import net.minecraft.client.server.IntegratedServer
import net.minecraft.network.protocol.Packet
import net.minecraft.server.MinecraftServer
import net.minecraft.server.level.ServerPlayer
import java.util.ArrayDeque
import java.util.IdentityHashMap

/** Only negotiated remote DM guests get an outbound policy. The integrated server has no metrics recorder. */
internal object DmPacketExtensions20 {
    private val batching = AttributeKey.valueOf<Batching>("rdi.dm.batching")

    fun onJoin(player: ServerPlayer, accepted: Int, streamStarted: Boolean) {
        val connection = player.connection.connection
        if (connection.isMemoryConnection || !DmJoinGate.isHosting(player.server)) return
        val channel = (connection as mDmChannel20).`rdi$channel`()
        val name = player.gameProfile.name
        channel.eventLoop().execute {
            if (!channel.isActive) return@execute
            if (!streamStarted && accepted and ZstdInboundPreparation.STREAM != 0) {
                ServerPacketExtensions20.startStream(channel, name, remotePresent = true)
            }
            if (accepted and ZstdInboundPreparation.BATCH != 0) {
                ServerPacketExtensions20.startBatching(channel, name, ::configureBatching)
            }
            if (accepted and ZstdInboundPreparation.REFERENCES != 0) {
                ServerPacketExtensions20.startReferences(channel, name, remotePresent = true)
            }
        }
    }

    fun flushAtTickEnd(server: MinecraftServer) {
        if (server !is IntegratedServer || !DmJoinGate.isHosting(server)) return
        val settings = ServerPacketExtensions20.batchSettings()
        for (player in server.playerList.players) {
            val channel = (player.connection.connection as mDmChannel20).`rdi$channel`()
            if (channel.attr(batching).get() != null) {
                ServerPacketExtensions20.flushBatching(channel, settings, ::configureBatching)
            }
        }
    }

    private fun configureBatching(channel: Channel, settings: ServerPacketExtensions20.BatchSettings) {
        if (!channel.eventLoop().inEventLoop()) {
            channel.eventLoop().execute { configureBatching(channel, settings) }
            return
        }
        val state = channel.attr(batching).get() ?: Batching(settings).also {
            channel.attr(batching).set(it)
            channel.pipeline().addAfter("encoder", "rdi_dm_scope", it.scope)
            channel.pipeline().addBefore("encoder", "rdi_dm_record", it.record)
        }
        state.settings = settings
    }

    @JvmStatic
    fun encoded(context: ChannelHandlerContext, packet: Packet<*>, output: ByteBuf) {
        context.channel().attr(batching).get()?.scopes?.peekLast()?.put(output, packet)
    }

    /** Match the encoder's exact output, even for nested writes or a packet whose encoding fails. */
    private class Batching(var settings: ServerPacketExtensions20.BatchSettings) {
        val scopes = ArrayDeque<IdentityHashMap<ByteBuf, Packet<*>>>()
        val scope = object : ChannelOutboundHandlerAdapter() {
            override fun write(ctx: ChannelHandlerContext, msg: Any, promise: ChannelPromise) {
                scopes.addLast(IdentityHashMap())
                try {
                    ctx.write(msg, promise)
                } finally {
                    scopes.removeLast()
                }
            }
        }
        val record = object : ChannelOutboundHandlerAdapter() {
            override fun write(ctx: ChannelHandlerContext, msg: Any, promise: ChannelPromise) {
                val packet = if (msg is ByteBuf) scopes.peekLast()?.remove(msg) else null
                if (msg !is ByteBuf || packet == null || !ZstdCompressionPipeline.hasOutboundEncoder(ctx.channel())) {
                    ctx.write(msg, promise)
                    return
                }
                val policy = PacketBatchPolicy20.classify(packet, msg, emptySet(), settings.longWindow, settings.entityBatching)
                ctx.write(ZstdSendingRecord(msg, policy, null), promise)
            }
        }
    }
}

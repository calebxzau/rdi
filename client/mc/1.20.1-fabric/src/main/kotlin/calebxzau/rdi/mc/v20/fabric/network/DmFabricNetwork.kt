package calebxzau.rdi.mc.v20.fabric.network

import calebxzau.rdi.mc.v20.fabric.mixin.mDmLoginConnection20
import calebxzau.rdi.mc.client.dm.DmJoinGate
import calebxzau.rdi.mc.client.dm.DmPacketExtensions20
import calebxzau.rdi.mc.client.syncchunk.DmSyncChunkNetwork
import calebxzau.rdi.mc.client.syncchunk.SyncChunkService
import calebxzau.rdi.mc.v20.protocol.PacketExtensions20
import calebxzau.rdi.mc.v20.server.network.ServerPacketExtensions20
import calebxzau.rdi.mc.zstdcodec.ZstdCompressionPipeline
import io.netty.util.AttributeKey
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerTickEvents
import net.fabricmc.fabric.api.networking.v1.ServerLoginConnectionEvents
import net.fabricmc.fabric.api.networking.v1.ServerLoginNetworking
import net.fabricmc.fabric.api.networking.v1.ServerPlayConnectionEvents
import net.minecraft.network.chat.Component
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

/** Integrated hosts negotiate on the remote guest's own login. The local player bypasses the wire codec. */
object DmFabricNetwork {
    private val negotiationKey = AttributeKey.valueOf<Negotiation>("rdi.dm.fabric.packet-extensions")

    private class Negotiation(val offer: Int) {
        val accepted = CompletableFuture<Int>()
    }

    fun register() {
        DmSyncChunkNetwork.register()
        FabricChunkCacheServer.register { player ->
            !player.connection.connection.isMemoryConnection && DmJoinGate.isHosting(player.server)
        }
        ServerLoginConnectionEvents.QUERY_START.register { handler, server, sender, synchronizer ->
            val connection = (handler as mDmLoginConnection20).`rdi$connection`()
            if (connection.isMemoryConnection || !DmJoinGate.isHosting(server)) return@register
            val offer = ServerPacketExtensions20.offeredExtensions()
            if (server.compressionThreshold < 0 || !PacketExtensions20.supportsStream(offer)) {
                handler.disconnect(Component.literal("此房间未启用流式Zstd压缩，请联系房主检查房间配置。"))
                return@register
            }
            val channel = connection.channel
            val negotiation = Negotiation(offer)
            channel.attr(negotiationKey).set(negotiation)
            // Fabric removes the query ID before invoking the response receiver.
            synchronizer.waitFor(negotiation.accepted)
            val timeout = channel.eventLoop().schedule({
                server.execute {
                    if (channel.isActive && !negotiation.accepted.isDone) {
                        handler.disconnect(Component.literal("流式Zstd压缩协商超时，请更新RDI客户端后重试。"))
                    }
                }
            }, 10, TimeUnit.SECONDS)
            val close = channel.closeFuture()
            val cancel = io.netty.util.concurrent.GenericFutureListener<io.netty.util.concurrent.Future<in Void>> {
                negotiation.accepted.cancel(false)
            }
            close.addListener(cancel)
            negotiation.accepted.whenComplete { _, _ ->
                timeout.cancel(false)
                close.removeListener(cancel)
            }
            sender.sendPacket(PacketExtensions20.channel, PacketExtensions20.encode(offer))
        }
        ServerLoginNetworking.registerGlobalReceiver(PacketExtensions20.channel) { server, handler, understood, buffer, _, _ ->
            val connection = (handler as mDmLoginConnection20).`rdi$connection`()
            val channel = connection.channel
            val negotiation = channel.attr(negotiationKey).get() ?: return@registerGlobalReceiver
            val response = if (understood) PacketExtensions20.decode(buffer) else 0
            val accepted = PacketExtensions20.accepted(negotiation.offer, response)
            if (!PacketExtensions20.supportsStream(accepted)) {
                server.execute { handler.disconnect(Component.literal("房间要求流式Zstd压缩，请更新RDI客户端后重试。")) }
                return@registerGlobalReceiver
            }
            ServerPacketExtensions20.startStream(channel, handler.userName, remotePresent = true)
            if (!ZstdCompressionPipeline.isOutboundStreamEnabled(channel)) {
                server.execute { handler.disconnect(Component.literal("房间无法启动流式Zstd压缩，请联系房主。")) }
                return@registerGlobalReceiver
            }
            negotiation.accepted.complete(accepted)
        }
        ServerPlayConnectionEvents.JOIN.register { handler, _, server ->
            val player = handler.player
            if (!DmJoinGate.isHosting(server)) return@register
            SyncChunkService.onJoin(player)
            val connection = handler.connection
            if (connection.isMemoryConnection) return@register
            val accepted = connection.channel.attr(negotiationKey).get()?.accepted?.getNow(0) ?: 0
            if (!PacketExtensions20.supportsStream(accepted)) {
                handler.disconnect(Component.literal("房间的流式Zstd压缩未启动，连接已断开。"))
                return@register
            }
            DmPacketExtensions20.onJoin(player, accepted, streamStarted = true)
        }
        ServerTickEvents.END_SERVER_TICK.register(DmPacketExtensions20::flushAtTickEnd)
    }
}

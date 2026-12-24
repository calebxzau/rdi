package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.*
import calebxzau.rdi.mc.client.syncchunk.SyncChunkRequestError
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import org.slf4j.LoggerFactory
import java.io.IOException
import java.nio.file.Files
import java.nio.file.Path
import java.util.UUID
import java.util.HexFormat

internal class DmWorldCache(
    game: Path, val hostId: UUID, val config: DmConfig, val account: UUID,
) {
    val dm = game.toAbsolutePath().normalize().resolve("rdi/dm")
    val directory = dm.resolve("hosting/$hostId")
    val world = directory.resolve(WORLD_NAME)
    val origin = config.baseUri.normalize().toString()
    private val env = HexFormat.of().formatHex(sha1 { writeUTF(origin) })
    val root = dm.resolve("cache/$env/$account/$hostId")
    private val logger = LoggerFactory.getLogger(DmWorldCache::class.java)
    val session = DmWorldSession(this)
    data class Sample(val poll: Int, val speed: Long?)

    fun <T> access(replace: Boolean = false, cancelled: () -> Boolean = { false }, block: (WorldPool) -> T): T =
        HostCacheCoordinator.write(root, replace, cancelled) { active ->
            DmDiskCleanup.withHost(this) {
                active()
                block(WorldPool(root, hostId, active))
            }
        }

    fun completed(): Version? = access { it.current()?.version() }
    fun cancel() = HostCacheCoordinator.cancel(root)

    private fun size(dir: Path): Long = Files.walk(dir).use { paths ->
        paths.filter { Files.isRegularFile(it) }.mapToLong { ((Files.size(it) + 4095) / 4096) * 4096 }.sum()
    }

    private fun space(pool: WorldPool, target: Manifest, mode: Mode) {
        val keys = target.records.entries().map { it.first }.toList()
        val missing = keys.distinct().filter { !pool.store.exists(it) }.sumOf { it.obj.size.toLong() + 4096 }
        val reserve = if (mode == Mode.Takeover) {
            keys.sumOf { it.obj.size.toLong() + 4096 } + target.records.groups.size * 8192L + (256L shl 20)
        } else 512L shl 20
        val used = size(root)
        val others = Files.walk(dm.resolve("cache"), 3).use { paths ->
            paths.filter { it != root && it.nameCount == root.nameCount && Files.isRegularFile(it.resolve("lock")) }
                .sorted(compareBy { Files.getLastModifiedTime(it.resolve("lock")) }).toList()
        }
        var total = used + others.sumOf(::size)
        fun enough() = hasSpace(mode, Files.getFileStore(root).usableSpace, used, total, missing, reserve)
        if (mode == Mode.Prefetch && used + missing > 512L shl 20) {
            error("房间存档超过缓存上限，已暂停后台存档同步")
        }
        for (dir in others) {
            if (enough()) break
            if (!Files.notExists(dm.resolve("hosting").resolve(dir.fileName), java.nio.file.LinkOption.NOFOLLOW_LINKS)) continue
            try {
                HostCacheCoordinator.write(dir) { active ->
                    val bytes = size(dir)
                    Files.list(dir).use { children ->
                        children.filter { it.fileName.toString() != "lock" }.forEach { active(); deleteTree(it) }
                    }
                    total -= bytes
                }
            } catch (e: Exception) {
                pool.active()
                logger.debug("DM cache in use, skipping {}", dir, e)
            }
        }
        check(enough()) {
            if (mode == Mode.Takeover) "磁盘剩余空间不足，无法打开世界" else "缓存空间不足，已暂停后台存档同步"
        }
    }

    fun sync(client: DmHttpClient, candidate: UUID, mode: Mode, cancelled: () -> Boolean,
             ready: (WorldPool, Manifest) -> Unit = { _, _ -> }): Sample {
        if (mode == Mode.Prefetch) return syncOnce(client, candidate, mode, cancelled, ready)
        // Re-enter through resume so verified objects survive a broken connection.
        // Never replay materialization or a recovery decision on local I/O errors.
        return DmTransferRetry.run(cancelled) {
            syncOnce(client, candidate, mode, cancelled, ready)
        }
    }

    private fun syncOnce(client: DmHttpClient, candidate: UUID, mode: Mode, cancelled: () -> Boolean,
                         ready: (WorldPool, Manifest) -> Unit): Sample = access(mode == Mode.Takeover, cancelled) { pool ->
        var speed: Long? = null
        var base = pool.current(mode == Mode.Takeover)
        var repair = base == null && pool.repairing()
        fun receive(route: String, data: ByteArray, block: (java.io.DataInputStream) -> Unit) {
            pool.active()
            try {
                client.transfer(hostId, route, data, cancelled, block)?.let { speed = it }
            } catch (e: java.net.SocketTimeoutException) {
                throw DmTransferRetry.Temporary("存档下载超时", cause = e)
            }
        }
        fun complete(m: Manifest) {
            require(m.host == hostId && (base?.sequence ?: 0u) <= m.sequence)
            val keys = m.records.entries().map { it.first }.toList()
            val missing = pool.missing(m)
            var cursor = 0
            while (cursor < missing.size) {
                val start = cursor
                var bytes = 0
                while (cursor < missing.size && cursor - start < 256) {
                    val n = keys[missing[cursor]].obj.size
                    if (bytes + n > MAX_ENTRY) break
                    bytes += n
                    cursor++
                }
                val request = Entries(m.version(), missing.subList(start, cursor))
                receive("entries", request.encode()) { request.receiveFrames(it, m, pool.store::put).getOrThrow() }
            }
            pool.publish(m)
            base = m
            repair = false
        }
        var staged = pool.resume()
        repeat(8) {
            try {
                val resume = staged
                staged = null
                if (resume != null) {
                    if (resume.sequence >= (base?.sequence ?: 0u) && resume.version() != base?.version()) {
                        space(pool, resume, mode)
                        complete(resume)
                    } else pool.finishPublication(requireNotNull(base))
                }
                val state = when {
                    base != null -> Cache.Ready
                    repair -> Cache.Repair
                    else -> Cache.Empty
                }
                val req = SyncRequest(mode, state, candidate, base?.version())
                var target: Manifest? = null
                var poll = 180
                fun prepare(m: Manifest) {
                    require(m.host == hostId && m.sequence >= (base?.sequence ?: 0u))
                    space(pool, m, mode)
                    pool.stage(m)
                }
                receive("sync", req.encode()) { input ->
                    val (reply, delay) = Reply.read(input).getOrThrow()
                    poll = delay.coerceIn(30, 900)
                    target = when (reply) {
                        Reply.Current -> null
                        is Reply.World -> readWorldStaged(input, reply.target!!, ::prepare) { k, raw ->
                            pool.store.put(k, raw)
                        }.getOrThrow()
                        is Reply.ManifestBody -> readManifestBody(input, reply.target!!).getOrThrow().also(::prepare)
                        is Reply.Patch -> readPatchChain(input, reply.target!!, reply.count, requireNotNull(base)) { before, patch ->
                            lateinit var after: Manifest
                            Envelope.decodeCheckedFrames(patch.inputStream(), StreamType.Patch, before, null,
                                { key ->
                                    try {
                                        pool.store.get(key)
                                    } catch (e: Exception) {
                                        // A same-size damaged dictionary can pass the fast startup check.
                                        // Drop only the invalid pointer and re-negotiate missing entries.
                                        pool.active()
                                        if (!pool.store.verify(key)) pool.invalidate()
                                        throw e
                                    }
                                }, { header ->
                                    after = (header as Envelope.Patch).delta.applyTo(before).getOrThrow()
                                    require(after.host == hostId && after.sequence <= reply.target.sequence)
                                    space(pool, after, mode)
                                    // A partial final segment can resume via /entries. Intermediate
                                    // historical anchors may no longer be valid /entries targets.
                                    if (after.version() == reply.target) pool.stage(after)
                                }, pool.store::put).getOrThrow()
                            after
                        }.getOrThrow()
                    }
                }
                val next = target
                if (next != null) complete(next)
                if (mode == Mode.Prefetch || next == null) {
                    val current = requireNotNull(base)
                    if (mode == Mode.Takeover) space(pool, current, mode)
                    pool.active()
                    ready(pool, current)
                    return@access Sample(poll, speed)
                }
            } catch (e: ObjectCollision) {
                pool.invalidate()
                throw e
            } catch (e: SyncChunkRequestError) {
                if (e.reason in setOf("MembershipRevoked", "NotMember", "HostNotFound")) pool.discardTarget()
                if (e.reason != "TargetExpired") throw e
                pool.discardTarget()
                repair = true
            }
        }
        error("房间存档更新频繁，请稍后重试")
    }

    companion object {
        const val WORLD_NAME = "world"

        internal fun hasSpace(mode: Mode, free: Long, used: Long, total: Long, missing: Long, reserve: Long) =
            free >= reserve + missing && (mode == Mode.Takeover ||
                (total + missing <= 2L shl 30 && used + missing <= 512L shl 20))
        fun removeLevelPlayer(worldRoot: Path): Result<Unit> = runCatching {
            for (file in listOf("level.dat", "level.dat_old").map(worldRoot::resolve).filter(Files::isRegularFile)) {
                val tag = NbtIo.readCompressed(file, NbtAccounter.create(DmWorldDataCapture.MAX_LEVEL_DATA_BYTES))
                val data = tag.get("Data")
                require(data is CompoundTag) { "${file.fileName}的Data不是NBT复合标签" }
                if (data.contains("Player")) {
                    data.remove("Player")
                    NbtIo.writeCompressed(tag, file)
                }
            }
        }
    }
}

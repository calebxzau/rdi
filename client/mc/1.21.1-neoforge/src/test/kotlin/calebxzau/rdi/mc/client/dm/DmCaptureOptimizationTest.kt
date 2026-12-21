package calebxzau.rdi.mc.client.dm

import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import java.io.ByteArrayOutputStream
import java.io.DataOutputStream
import java.nio.file.Files
import java.util.Optional
import java.util.UUID
import java.util.concurrent.CompletableFuture
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DmCaptureOptimizationTest {
    private val nbt = DmNbtBuffer()

    @Test
    fun bufferGrowsAndResetsWithoutLeakingOrAliasingBytes() {
        val tags = listOf(
            CompoundTag().apply { putString("名字", "滑翔\u0000🔥") },
            CompoundTag().apply { putByteArray("large", ByteArray(300_000) { it.toByte() }) },
            CompoundTag(),
        )
        val frozen = tags.map(nbt::freeze)
        tags.forEachIndexed { index, tag ->
            val vanilla = ByteArrayOutputStream()
            NbtIo.write(tag, DataOutputStream(vanilla))
            assertContentEquals(vanilla.toByteArray(), frozen[index])
        }
    }

    @Test
    fun compactPoiMatchesEveryCombinationOfUnknownEmptyAndPresentSections() {
        // Old representation explicitly removed each known empty section, even with no disk base.
        val disk = CompoundTag().apply {
            putInt("DataVersion", 42)
            putString("custom", "keep")
            put("Sections", CompoundTag().apply {
                for (y in -2..2) put(y.toString(), CompoundTag().apply { putInt("stale", y) })
            })
        }
        repeat(243) { pattern ->
            var digits = pattern
            val values = (-2..2).associateWith { y ->
                val state = digits % 3
                digits /= 3
                when (state) {
                    0 -> null
                    1 -> Optional.empty()
                    else -> Optional.of(CompoundTag().apply { putInt("new", y) })
                }
            }
            val original = values.mapNotNull { (y, value) ->
                value?.let { DmSnapshotPoiOverlay(y, it.orElse(null), it.isEmpty) }
            }
            val compact = DmPoiSections.collect(-2, 3) { values[it] }
            assertEquals(null in values.values, compact.needsDisk)
            val overlays = compact.overlays { _, tag -> tag.copy() }
            if (!compact.needsDisk) assertTrue(overlays.none { it.knownEmpty })
            for (base in if (compact.needsDisk) listOf(null, disk) else listOf(null)) {
                val expected = DmSnapshotMemoryHelpers.mergePoiOverlay(base, original, 42)
                val result = DmSnapshotMemoryHelpers.mergePoiOverlay(base, overlays, 42, complete = !compact.needsDisk)
                assertContentEquals(expected?.let(nbt::freeze), result?.let(nbt::freeze), "pattern=$pattern")
            }
        }
    }

    @Test
    fun completeEmptyPoiProducesAnEmptyRecordAndUnknownPoiStaysAbsent() {
        val empty = DmPoiSections.collect(-4, 20) { Optional.empty<String>() }
        assertFalse(empty.needsDisk)
        val overlays = empty.overlays { _, _ -> error("empty") }
        assertTrue(overlays.isEmpty())
        val tag = DmSnapshotMemoryHelpers.mergePoiOverlay(null, overlays, 42, complete = true)!!
        assertEquals(42, tag.getInt("DataVersion"))
        assertTrue(tag.contains("Sections", 10) && tag.getCompound("Sections").isEmpty)
        assertNull(DmSnapshotMemoryHelpers.mergePoiOverlay(null, overlays, 42))
        assertFailsWith<IllegalArgumentException> { DmSnapshotMemoryHelpers.mergePoiOverlay(tag, overlays, 42, complete = true) }
    }

    @Test
    fun stagesTwoToNinePlayersWithPlainUtf8JsonAndCompressedNbt() {
        val root = Files.createTempDirectory("dm-frozen-party-")
        try {
            val world = Files.createDirectories(root.resolve("world"))
            val level = CompoundTag().apply { put("Data", CompoundTag()) }
            NbtIo.writeCompressed(level, world.resolve("level.dat"))
            Files.createDirectories(world.resolve("stats"))
            Files.createDirectories(world.resolve("advancements"))
            val ids = (1..9).map { UUID(0L, it.toLong()) }
            val offline = UUID(0L, 10L)
            Files.writeString(world.resolve("stats/$offline.json"), "{}")
            for (count in 2..9) {
                val files = DmFrozenWorldFiles()
                files.putNbt("level.dat", nbt.freeze(level))
                val expected = linkedMapOf<String, String>()
                for (id in ids.take(count)) {
                    val stats = """{"stats":{"示例":"$id"}}"""
                    val progress = """{"advancements":"进度🔥$id"}"""
                    files.putPlayerJson(id, stats, progress)
                    expected["stats/$id.json"] = stats
                    expected["advancements/$id.json"] = progress
                    files.putNbt("playerdata/$id.dat", nbt.freeze(CompoundTag().apply { putUUID("UUID", id) }))
                }
                val live = world.resolve("stats/${ids.first()}.json")
                Files.writeString(live, "later")
                val staging = root.resolve("stage-$count")
                val frozen = files.forStaging()
                val captured = DmWorldDataCapture.capture(
                    world, staging, DmWorldSyncPolicy.EMPTY,
                    deadlineNanos = System.nanoTime() + 10_000_000_000L, frozen = frozen,
                ) { false }.getOrThrow()
                assertEquals(files.paths + "stats/$offline.json", captured.files.map { it.path }.toSet())
                assertEquals("later", Files.readString(live))
                assertEquals("{}", Files.readString(staging.resolve("stats/$offline.json")))
                expected.forEach { (path, json) ->
                    assertContentEquals(json.encodeToByteArray(), Files.readAllBytes(staging.resolve(path)))
                }
                for (id in ids.take(count)) {
                    val tag = NbtIo.readCompressed(staging.resolve("playerdata/$id.dat"), NbtAccounter.unlimitedHeap())
                    assertEquals(id, tag.getUUID("UUID"))
                }
                assertEquals(level, NbtIo.readCompressed(staging.resolve("level.dat"), NbtAccounter.unlimitedHeap()))
            }
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun frozenOnlinePathsNeverHideOfflineOrFinalSaveFailures() {
        val online = UUID(0, 1)
        val offline = UUID(0, 2)
        val files = DmFrozenWorldFiles().apply { putPlayerJson(online, "{}", "{}") }
        for (dir in listOf("stats", "advancements")) {
            val health = DmSaveHealthTracker()
            val key = SaveKey.File("$dir/$online.json")
            val other = SaveKey.File("$dir/$offline.json")
            val cutoff = health.cutoff()
            health.finish(key, health.begin(key), false)
            health.checkFiles(cutoff, files.paths)
            assertFailsWith<IllegalStateException> { health.checkFiles(cutoff, emptySet()) }
            health.finish(other, health.begin(other), true)
            assertFailsWith<IllegalStateException> { health.checkFiles(cutoff, files.paths) }
            health.checkFiles(health.cutoff(), files.paths)
            health.stopping = true
            health.stoppedCleanly = true
            assertEquals(FinalSaveResult.PlayerSaveFailed, health.finalResult(
                CompletableFuture.completedFuture(null), System.nanoTime() + 1_000_000_000L,
            ))
        }
    }
}

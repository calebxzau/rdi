package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Chunk
import calebxzau.rdi.mc.client.dm.v3.FileOp
import calebxzau.rdi.mc.client.dm.v3.Group
import calebxzau.rdi.mc.client.dm.v3.Manifest
import calebxzau.rdi.mc.client.dm.v3.ObjectRef
import calebxzau.rdi.mc.client.dm.v3.Records
import calebxzau.rdi.mc.client.dm.v3.deleteTree
import calebxzau.rdi.mc.client.dm.v3.region
import calebxzau.rdi.mc.dm.DmFrozenBatches
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtAccounter
import net.minecraft.nbt.NbtIo
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.nio.file.Files
import java.nio.file.Path
import java.security.MessageDigest
import java.util.HexFormat
import java.util.UUID
import java.util.concurrent.CancellationException
import java.util.zip.GZIPOutputStream
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DmFrozenBatchesTest {
    private val operation = UUID.fromString("01900000-0000-7000-8000-000000000003")
    private val slot = DmFrozenBatches.Slot("", -1, 2, 0, 0)
    private val level = byteArrayOf(10, 0, 0, 10, 0, 4, 68, 97, 116, 97, 0, 0)
    private val chunk = byteArrayOf(10, 0, 0, 0)

    @Test
    fun outputsRealInitialAndCheckpointBatchesWithCompleteInventory() = temporary { root ->
        val output = System.getenv("RDI_DM_CAPTURE_TEST_OUT")?.let { Path.of(it) } ?: root
        val group = Group("", -1, 2, 0)
        val base = Manifest(
            UUID.fromString("01900000-0000-7000-8000-000000000002"), 1u, operation,
            Records(
                mapOf(group to (0..2).associateWith { Chunk.Put(ObjectRef(chunk), 1700000000u) }),
                mapOf(
                    "data" to FileOp.Dir,
                    "data/a.bin" to FileOp.Raw(ObjectRef("abc".encodeToByteArray())),
                    "level.dat" to FileOp.Nbt(ObjectRef(level)),
                ),
            ),
        )
        Files.write(output.resolve("base.dmmf"), base.encode())
        for (initial in listOf(true, false)) {
            val label = if (initial) "initial" else "checkpoint"
            val fixture = Files.createDirectory(output.resolve(label))
            val incoming = Files.createDirectory(root.resolve(label + "-incoming"))
            val staged = Files.createDirectory(root.resolve(label + "-world"))
            Files.createDirectory(staged.resolve("data"))
            val gzip = ByteArrayOutputStream().also { out -> GZIPOutputStream(out).use { it.write(level) } }
            val files = mapOf(
                "level.dat" to gzip.toByteArray(),
                (if (initial) "data/a.bin" else "data/b.bin") to "abc".encodeToByteArray(),
            ).map { (name, data) ->
                Files.write(staged.resolve(name), data)
                DmWorldFileEntry(name, data.size.toLong(), sha1(data))
            }
            val world = DmWorldDataCapture.Capture(files, listOf("data"), files.sumOf { it.bytes }, 1)
            val chunks = DmCapturedRegions()
            for (index in 0..2) {
                val key = DmRegionChunkKey(group.region(), index)
                if (initial || index == 2) {
                    chunks.changes.add(DmCapturedRegions.Change(key, chunk))
                    chunks.hashes[key] = 123L
                } else if (index == 1) {
                    chunks.changes.add(DmCapturedRegions.Change(key, null))
                } else {
                    chunks.hashes[key] = 123L
                }
            }
            val seal = freezeDmCapture(incoming, operation, if (initial) null else base, staged, world, chunks, { bytes ->
                val descriptor = json(bytes)
                assertContentEquals(bytes, Files.readAllBytes(incoming.resolve("0.ready")))
                assertEquals(operation.toString(), descriptor.getValue("operationId").jsonPrimitive.content)
                val entries = descriptor.getValue("entries").jsonArray.map { it.jsonObject }
                val types = entries.map { it.getValue("type").jsonPrimitive.content }
                assertEquals(if (initial) listOf("dir", "nbt", "raw", "put", "put", "put")
                    else listOf("dir", "nbt", "raw", "removeFile", "delete", "put", "reuse"), types)
                entries.forEach { entry ->
                    val name = entry["file"]?.jsonPrimitive?.content ?: return@forEach
                    val payload = Files.readAllBytes(incoming.resolve(name))
                    assertEquals(sha1(payload), entry.getValue("sha1").jsonPrimitive.content)
                    assertEquals(payload.size, entry.getValue("length").jsonPrimitive.int)
                }
                Files.newDirectoryStream(incoming).use { paths ->
                    paths.forEach { Files.copy(it, fixture.resolve(it.fileName)) }
                }
                0
            })
            Files.write(fixture.resolve("seal.json"), seal)
            assertEquals(1, json(seal).getValue("batchCount").jsonPrimitive.int)
            assertEquals(3, json(seal).getValue("slots").jsonArray.size)
            assertEquals(if (initial) 3 else 4, json(seal).getValue("files").jsonArray.size)
            assertEmpty(incoming)
        }
    }

    @Test
    fun sanitizedLevelBackupKeepsItsGzipBytesAndBothLevelsExcludeThePlayer() = temporary { root ->
        val world = Files.createDirectory(root.resolve("world"))
        val staged = root.resolve("staged")
        val incoming = Files.createDirectory(root.resolve("incoming"))
        val levelData = CompoundTag().apply {
            put("Data", CompoundTag().apply {
                putString("LevelName", "probe")
                put("Player", CompoundTag().apply { putInt("XpLevel", 37) })
            })
        }
        val names = listOf("level.dat", "level.dat_old")
        names.forEach { NbtIo.writeCompressed(levelData, world.resolve(it)) }
        val before = names.associateWith { Files.readAllBytes(world.resolve(it)) }
        val dataDir = Files.createDirectory(world.resolve("data"))
        NbtIo.writeCompressed(CompoundTag(), dataDir.resolve("mod.dat"))
        NbtIo.writeCompressed(CompoundTag(), dataDir.resolve("mod.dat_old"))
        GZIPOutputStream(Files.newOutputStream(dataDir.resolve("opaque.dat"))).use { it.write(42) }
        val capture = DmWorldDataCapture.capture(
            world, staged, DmWorldSyncPolicy.EMPTY, deadlineNanos = System.nanoTime() + 10_000_000_000L,
            cancelled = { false },
        ).getOrThrow()
        freezeDmCapture(incoming, operation, null, staged, capture, DmCapturedRegions(), { bytes ->
            val files = json(bytes).getValue("entries").jsonArray.map { it.jsonObject }
                .associateBy { it.getValue("path").jsonPrimitive.content }
            val types = mapOf("level.dat" to "nbt", "level.dat_old" to "raw",
                "data/mod.dat" to "nbt", "data/mod.dat_old" to "raw", "data/opaque.dat" to "raw")
            for ((path, type) in types) {
                val entry = files.getValue(path)
                assertEquals(type, entry.getValue("type").jsonPrimitive.content)
                val payload = incoming.resolve(entry.getValue("file").jsonPrimitive.content)
                assertContentEquals(Files.readAllBytes(staged.resolve(path)), Files.readAllBytes(payload))
                if (path in names) {
                    val data = NbtIo.readCompressed(payload, NbtAccounter.create(1024 * 1024L)).getCompound("Data")
                    assertFalse(data.contains("Player"))
                    assertEquals("probe", data.getString("LevelName"))
                    assertContentEquals(before.getValue(path), Files.readAllBytes(world.resolve(path)))
                }
            }
            0
        })
        assertEmpty(incoming)
    }

    @Test
    fun flushesBeforeTheNextBatchAndReleasesOnlyConfirmedFiles() = temporary { root ->
        val sizes = mutableListOf<Int>()
        val writer = DmFrozenBatches(root, operation, null, { bytes ->
            val batch = json(bytes)
            val sequence = batch.getValue("sequence").jsonPrimitive.int
            assertContentEquals(bytes, Files.readAllBytes(root.resolve("${sequence}.ready")))
            sizes.add(batch.getValue("entries").jsonArray.size)
            sequence
        })
        repeat(257) { writer.directory("data/${it}") }
        assertEquals(listOf(256), sizes)
        assertEmpty(root)
        val seal = json(writer.seal())
        assertEquals(listOf(256, 1), sizes)
        assertEquals(2, seal.getValue("batchCount").jsonPrimitive.int)
        assertEquals(257, seal.getValue("files").jsonArray.size)
        assertEmpty(root)
        assertFailsWith<IllegalStateException> { writer.seal() }
    }

    @Test
    fun byteLimitSplitsBatchesWithoutBufferingTheFullFile() = temporary { root ->
        val size = DmFrozenBatches.MAX_BATCH_BYTES
        val chunks = mutableListOf<Long>()
        val writer = DmFrozenBatches(root, operation, null, { bytes ->
            val batch = json(bytes)
            val file = batch.getValue("entries").jsonArray.single().jsonObject
            chunks += Files.size(root.resolve(file.getValue("file").jsonPrimitive.content))
            batch.getValue("sequence").jsonPrimitive.int
        })
        val digest = MessageDigest.getInstance("SHA-1")
        val block = ByteArray(1 shl 20)
        repeat(size / block.size) { digest.update(block) }
        val payload = object : InputStream() {
            var remaining = size
            override fun read(): Int = if (remaining == 0) -1 else error("expected block read")
            override fun read(bytes: ByteArray, offset: Int, length: Int): Int {
                val count = minOf(length, remaining)
                if (count == 0) return -1
                bytes.fill(0, offset, offset + count)
                remaining -= count
                return count
            }
        }
        writer.file("data/full", false, size.toLong(), HexFormat.of().formatHex(digest.digest()), payload)
        writer.put(slot, chunk)
        assertEquals(listOf(size.toLong()), chunks)
        assertFalse(Files.exists(root.resolve("0.bin")))
        writer.seal()
        assertEquals(listOf(size.toLong(), chunk.size.toLong()), chunks)
        assertEmpty(root)
    }

    @Test
    fun retriesExactDescriptorAndRetainsFilesUntilCorrectAcknowledgement() = temporary { root ->
        var attempts = 0
        val writer = DmFrozenBatches(root, operation, null, { bytes ->
            assertContentEquals(Files.readAllBytes(root.resolve("0.ready")), bytes)
            assertContentEquals(chunk, Files.readAllBytes(root.resolve("0.bin")))
            when (++attempts) {
                1 -> throw IOException("reply lost")
                2 -> 9
                else -> 0
            }
        })
        writer.put(slot, chunk)
        assertFailsWith<IOException> { writer.flush() }
        assertFailsWith<IllegalStateException> { writer.directory("other") }
        assertFailsWith<IllegalStateException> { writer.seal() }
        assertFailsWith<IllegalStateException> { writer.flush() }
        assertTrue(Files.exists(root.resolve("0.ready")))
        writer.flush()
        assertEmpty(root)
        assertEquals(1, json(writer.seal()).getValue("batchCount").jsonPrimitive.int)
    }

    @Test
    fun invalidLengthsDigestsOrCancellationNeverPublishReadyMarker() = temporary { root ->
        val scenarios = listOf(
            5L to sha1(chunk), 3L to sha1(chunk), 4L to "0".repeat(40),
            (DmFrozenBatches.MAX_BATCH_BYTES + 1).toLong() to sha1(chunk),
        )
        scenarios.forEachIndexed { index, (length, hash) ->
            val path = Files.createDirectory(root.resolve(index.toString()))
            val writer = DmFrozenBatches(path, operation, null, { error("unexpected delivery") })
            assertFailsWith<IllegalArgumentException> { writer.file("data/a", false, length, hash, chunk.inputStream()) }
            assertFailsWith<IllegalStateException> { writer.seal() }
            assertFalse(Files.exists(path.resolve("0.ready")))
        }
        val path = Files.createDirectory(root.resolve("cancel"))
        var checks = 0
        val writer = DmFrozenBatches(path, operation, null, { error("unexpected delivery") }) {
            if (++checks == 4) throw CancellationException()
        }
        writer.put(slot, chunk)
        assertFailsWith<CancellationException> { writer.flush() }
        assertFalse(Files.exists(path.resolve("0.ready")))
        assertFailsWith<IllegalStateException> { writer.seal() }
    }

    @Test
    fun missingBaseDeclarationCannotBecomeAnImplicitDeletion() = temporary { root ->
        val base = DmFrozenBatches.Base(JsonObject(emptyMap()), setOf("data"), setOf(slot))
        val writer = DmFrozenBatches(root, operation, base, { 0 })
        writer.directory("data")
        assertFailsWith<IllegalStateException> { writer.seal() }
        assertFailsWith<IllegalStateException> { writer.delete(slot) }
    }

    @Test
    fun rejectsDuplicateAndUnsafePathsOrInvalidSlotOperations() = temporary { root ->
        val unsafe = listOf("../x", "region/r.0.0.mca", "data/abc.mcc", "session.lock", "Level.dat", "rdi/host.json")
        unsafe.forEachIndexed { index, path ->
            val dir = Files.createDirectory(root.resolve(index.toString()))
            val writer = DmFrozenBatches(dir, operation, null, { error("unexpected delivery") })
            assertFailsWith<IllegalArgumentException> { writer.directory(path) }
        }
        val writer = DmFrozenBatches(Files.createDirectory(root.resolve("paths")), operation, null, { 0 })
        writer.directory("data/a")
        assertFailsWith<IllegalArgumentException> { writer.directory("Data/b") }
        val prefix = DmFrozenBatches(Files.createDirectory(root.resolve("prefix")), operation, null, { 0 })
        prefix.file("data", false, 4L, sha1(chunk), chunk.inputStream())
        assertFailsWith<IllegalArgumentException> { prefix.directory("data/a") }
        val other = DmFrozenBatches(Files.createDirectory(root.resolve("slots")), operation, null, { 0 })
        other.put(slot, chunk)
        assertFailsWith<IllegalArgumentException> { other.put(slot, chunk) }
        assertFailsWith<IllegalArgumentException> { slot.copy(slot = 1024) }
        assertFailsWith<IllegalArgumentException> { slot.copy(dimension = "../a") }
        val initial = DmFrozenBatches(Files.createDirectory(root.resolve("initial")), operation, null, { 0 })
        assertFailsWith<IllegalArgumentException> { initial.reuse(slot) }
    }

    @Test
    fun rejectsNonEmptyOrReplacedIncomingDirectory() = temporary { root ->
        val incoming = Files.createDirectory(root.resolve("incoming"))
        val writer = DmFrozenBatches(incoming, operation, null, { error("unexpected delivery") })
        Files.writeString(incoming.resolve("0.bin"), "stale")
        assertFailsWith<IllegalArgumentException> { DmFrozenBatches(incoming, operation, null, { 0 }) }
        assertFailsWith<java.nio.file.FileAlreadyExistsException> { writer.put(slot, chunk) }
        assertEquals("stale", Files.readString(incoming.resolve("0.bin")))
        assertFailsWith<IllegalStateException> { writer.seal() }
        val second = Files.createDirectory(root.resolve("second"))
        val replacing = DmFrozenBatches(second, operation, null, { error("unexpected delivery") })
        replacing.put(slot, chunk)
        Files.move(second, root.resolve("old"))
        Files.createDirectory(second)
        assertFailsWith<IllegalStateException> { replacing.flush() }
        assertFalse(Files.exists(second.resolve("0.ready")))
    }

    private fun json(bytes: ByteArray) = Json.parseToJsonElement(bytes.decodeToString()).jsonObject

    private fun sha1(data: ByteArray) = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-1").digest(data))

    private fun assertEmpty(path: Path) = Files.newDirectoryStream(path).use { assertFalse(it.iterator().hasNext()) }

    private fun temporary(action: (Path) -> Unit) {
        val root = Files.createTempDirectory("dm-freeze")
        try {
            action(root)
        } finally {
            deleteTree(root)
        }
    }
}

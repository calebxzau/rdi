package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.syncchunk.SyncChunkKey
import net.minecraft.nbt.CompoundTag
import net.minecraft.nbt.NbtIo
import java.io.ByteArrayOutputStream
import java.io.DataOutputStream
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardOpenOption
import java.util.zip.DeflaterOutputStream
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class DmSnapshotArchiveTest {
    @Test
    fun checkpointSkipsOnlySyntheticEmptyPoiAndKeepsModData() {
        val collector = DmCapturedRegions()
        val plan = DmSnapshotMemoryCapture.Plan(
            column = DmSnapshotArchive.Column("minecraft:overworld", 0, 0),
            terrain = null, terrainRead = null, entities = null, entitiesRead = null, entitiesAbsent = true,
            poiOverlays = emptyList(), poiRead = null, poiDataVersion = 42,
            terrainStored = false, entityStored = false, poiStored = false,
        )
        assertEquals(null, collector.checkpointPoi(plan, null))
        val clear = DmSnapshotPoiOverlay(3, null, knownEmpty = true)
        val mixed = plan.copy(poiStored = true, poiOverlays = listOf(clear))
        assertEquals(null, collector.checkpointPoi(mixed, null))
        val section = CompoundTag().apply { putInt("value", 7) }
        val disk = CompoundTag().apply {
            putInt("DataVersion", 42)
            putString("mod:note", "keep")
            put("Sections", CompoundTag().apply { put("3", section) })
        }
        val merged = collector.checkpointPoi(mixed, disk)!!
        assertTrue(merged.getCompound("Sections").isEmpty)
        assertEquals("keep", merged.getString("mod:note"))
        val populated = plan.copy(poiOverlays = listOf(DmSnapshotPoiOverlay(3, section, knownEmpty = false)))
        assertEquals(section, collector.checkpointPoi(populated, null)!!.getCompound("Sections").get("3"))
    }

    @Test
    fun captureClearsOnlyUnretainedChunkSlotsFromTheManifest() {
        val root = Files.createTempDirectory("dm-remote-slots-")
        try {
            val region = "region/r.0.0.mca"
            val remote = mapOf(
                region to setOf(0, 1, 1023),
                "DIM-1/entities/r.-1.-2.mca" to setOf(434),
                "dimensions/mod/base/poi/r.1.1.mca" to setOf(42),
                "moddata/r.0.0.mca" to setOf(1),
            )
            val tag = CompoundTag().apply { putInt("xPos", 0); putInt("zPos", 0) }
            writeAnvilRecord(root.resolve("region"), 0, 0, 2, compress(tag))
            val collector = DmCapturedRegions()
            collector.collect(root, setOf(SyncChunkKey("minecraft:overworld", 0, 0)), null, emptyMap(), remote,
                System.nanoTime() + 5_000_000_000L) {}
            assertEquals(
                setOf(DmRegionChunkKey(region, 1), DmRegionChunkKey(region, 1023),
                    DmRegionChunkKey("DIM-1/entities/r.-1.-2.mca", 434),
                    DmRegionChunkKey("dimensions/mod/base/poi/r.1.1.mca", 42)),
                collector.changes.filter { it.bytes == null }.map { it.key }.toSet(),
            )
            assertEquals(DmRegionChunkKey(region, 0), collector.changes.single { it.bytes != null }.key)
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun unusedVanillaRegionCannotClearOrReplaceKnownSlots() {
        val root = Files.createTempDirectory("dm-unused-region-")
        try {
            val keep = setOf(SyncChunkKey("minecraft:the_nether", -14, -51))
            val region = "DIM-1/entities/r.-1.-2.mca"
            val key = DmRegionChunkKey(region, 18 + 13 * 32)
            val file = root.resolve(region)
            Files.createDirectories(file.parent)
            Files.createFile(file)
            val remote = mapOf(region to setOf(key.index))
            fun capture(known: Map<DmRegionChunkKey, Long>, tables: Map<String, Set<Int>>) = DmCapturedRegions().apply {
                collect(root, keep, null, known, tables, System.nanoTime() + 5_000_000_000L) {}
            }

            assertTrue(capture(emptyMap(), emptyMap()).changes.isEmpty())
            assertEquals(0L, Files.size(file))
            assertFailsWith<IllegalStateException> { capture(emptyMap(), remote) }
            assertFailsWith<IllegalStateException> { capture(mapOf(key to 1L), emptyMap()) }
            // A complete header with a zero offset is positive evidence of an empty slot.
            Files.write(file, ByteArray(8192))
            val clear = capture(mapOf(key to 1L), remote).changes.single()
            assertEquals(key, clear.key)
            assertEquals(null, clear.bytes)
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun queuedEmptyReadRemembersItsSlotAndRejectsPartialHeadersAndOrphanSidecars() {
        val directory = Files.createTempDirectory("dm-empty-read-")
        try {
            val file = Files.createFile(directory.resolve("r.0.0.mca"))
            val key = DmRegionChunkKey("poi/r.0.0.mca", 1)
            val reads = DmCheckpointReads()
            assertTrue(ChunkReadResult.read(directory, 1, 0) is ChunkReadResult.Corrupt)
            assertEquals(null, reads.read(directory, key, 1, 0))
            Files.write(file, ByteArray(8192))
            reads.verify(key, false, emptyMap())
            reads.verify(key.copy(index = 2), true, emptyMap())
            assertFailsWith<IllegalStateException> { reads.verify(key, true, emptyMap()) }
            assertFailsWith<IllegalStateException> { reads.verify(key, false, mapOf(key to 1L)) }
            for (size in listOf(1, 4096, 8191)) {
                Files.write(file, ByteArray(size))
                assertFailsWith<IllegalStateException> { DmCheckpointReads().read(directory, key, 1, 0) }
            }
            Files.write(file, ByteArray(0))
            Files.write(directory.resolve("c.1.0.mcc"), byteArrayOf(1))
            assertFailsWith<IllegalStateException> { DmCheckpointReads().read(directory, key, 1, 0) }
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(directory).getOrThrow()
        }
    }

    @Test
    fun finalEmptyEntityStoreRemovesPreviousMemoryEntityWithoutWeakeningCorruptionChecks() {
        val root = Files.createTempDirectory("dm-entity-unload-")
        try {
            val keep = setOf(SyncChunkKey("minecraft:overworld", 0, 0))
            val region = "entities/r.0.0.mca"
            val key = DmRegionChunkKey(region, 0)
            val remote = mapOf(region to setOf(0))
            Files.createDirectories(root.resolve("entities"))
            Files.createFile(root.resolve(region))
            val health = DmSaveHealthTracker()
            fun capture() = DmCapturedRegions().apply {
                collect(root, keep, null, mapOf(key to 5L), remote, System.nanoTime() + 1_000_000_000, health) {}
            }
            assertFailsWith<IllegalStateException> { capture() }
            health.entityEmpty(SaveKey.Chunk(region, 0))
            assertEquals(listOf(DmCapturedRegions.Change(key, null)), capture().changes)
            Files.write(root.resolve(region), ByteArray(4096))
            assertFailsWith<IllegalStateException> { capture() }
        } finally {
            calebxzau.rdi.mc.client.dm.v3.deleteTree(root)
        }
    }

    @Test
    fun finalCaptureReusesConfirmedTerrainButPreservesRealMachineChanges() {
        val root = Files.createTempDirectory("dm-final-")
        try {
            val keep = setOf(SyncChunkKey("minecraft:overworld", 0, 0))
            val region = "region/r.0.0.mca"
            val remote = mapOf(region to setOf(0))
            fun capture(confirmed: Map<DmRegionChunkKey, Long>) = DmCapturedRegions().apply {
                collect(root, keep, null, confirmed, remote, System.nanoTime() + 1_000_000_000) {}
            }
            val tag = CompoundTag().apply {
                putInt("xPos", 0)
                putInt("zPos", 0)
                putLong("LastUpdate", 1)
                putInt("BurnTime", 99)
            }
            fun save() = writeAnvilRecord(root.resolve("region"), 0, 0, 2, compress(tag))
            save()
            val first = capture(emptyMap())
            assertEquals(1, first.changes.size)
            tag.putLong("LastUpdate", 123)
            save()
            assertTrue(capture(first.hashes).changes.isEmpty())
            tag.putInt("BurnTime", 98)
            save()
            assertEquals(1, capture(first.hashes).changes.size)
            Files.write(root.resolve(region), ByteArray(150))
            kotlin.test.assertFails { capture(first.hashes) }
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun columnsDeduplicateChunkKeysAndSortDeterministically(): Unit {
        val columns = DmSnapshotArchive.columns(
            listOf(
                SyncChunkKey("minecraft:the_nether", 3, -1),
                SyncChunkKey("minecraft:overworld", -2, 5),
                SyncChunkKey("minecraft:overworld", -2, 5),
                SyncChunkKey("minecraft:overworld", 1, 0),
            ),
        )

        assertEquals(
            listOf(
                DmSnapshotArchive.Column("minecraft:overworld", -2, 5),
                DmSnapshotArchive.Column("minecraft:overworld", 1, 0),
                DmSnapshotArchive.Column("minecraft:the_nether", 3, -1),
            ),
            columns,
        )
    }

    @Test
    fun readRecordSupportsNegativeCoordinatesAndExternalSidecars(): Unit {
        val root = Files.createTempDirectory("dm-snapshot-read-")
        try {
            val internalTag = CompoundTag().apply { putString("kind", "internal") }
            writeAnvilRecord(root, -1, -1, 2, compress(internalTag))
            val regionBytes = Files.readAllBytes(root.resolve("r.-1.-1.mca"))
            assertEquals("internal", DmSnapshotArchive.readRecord(root, -1, -1).getOrThrow()?.getString("kind"))
            assertContentEquals(regionBytes, Files.readAllBytes(root.resolve("r.-1.-1.mca")))

            val externalRoot = root.resolve("external")
            Files.createDirectories(externalRoot)
            val externalTag = CompoundTag().apply { putString("kind", "external") }
            writeAnvilRecord(externalRoot, -2, 3, 0x82, compress(externalTag), external = true)
            val externalRegionBytes = Files.readAllBytes(externalRoot.resolve("r.-1.0.mca"))
            val sidecarBytes = Files.readAllBytes(externalRoot.resolve("c.-2.3.mcc"))
            assertEquals("external", DmSnapshotArchive.readRecord(externalRoot, -2, 3).getOrThrow()?.getString("kind"))
            assertContentEquals(externalRegionBytes, Files.readAllBytes(externalRoot.resolve("r.-1.0.mca")))
            assertContentEquals(sidecarBytes, Files.readAllBytes(externalRoot.resolve("c.-2.3.mcc")))
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun readRecordAcceptsUnpaddedFinalInternalAndExternalRecords(): Unit {
        val root = Files.createTempDirectory("dm-snapshot-unpadded-")
        try {
            val internalTag = CompoundTag().apply { putString("kind", "internal-unpadded") }
            writeAnvilRecord(root, -33, 31, 2, compress(internalTag), padToAllocation = false)
            val internalRegion = root.resolve("r.-2.0.mca")
            val internalBytes = Files.readAllBytes(internalRegion)
            assertEquals("internal-unpadded", DmSnapshotArchive.readRecord(root, -33, 31).getOrThrow()?.getString("kind"))
            assertContentEquals(internalBytes, Files.readAllBytes(internalRegion))

            val externalRoot = root.resolve("external")
            val externalTag = CompoundTag().apply { putString("kind", "external-unpadded") }
            writeAnvilRecord(externalRoot, -32, -33, 0x82, compress(externalTag), external = true, padToAllocation = false)
            val externalRegion = externalRoot.resolve("r.-1.-2.mca")
            val externalRegionBytes = Files.readAllBytes(externalRegion)
            val externalSidecar = externalRoot.resolve("c.-32.-33.mcc")
            val externalSidecarBytes = Files.readAllBytes(externalSidecar)
            assertEquals("external-unpadded", DmSnapshotArchive.readRecord(externalRoot, -32, -33).getOrThrow()?.getString("kind"))
            assertContentEquals(externalRegionBytes, Files.readAllBytes(externalRegion))
            assertContentEquals(externalSidecarBytes, Files.readAllBytes(externalSidecar))
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun readRecordRejectsTruncatedHeadersPayloadsAndInvalidAllocationLengths(): Unit {
        val root = Files.createTempDirectory("dm-snapshot-truncated-")
        try {
            val payload = compress(CompoundTag().apply { putString("kind", "truncated") })
            writeAnvilRecord(root, 0, 0, 2, payload)
            val region = root.resolve("r.0.0.mca")
            val recordStart = 2L * 4096L

            java.io.RandomAccessFile(region.toFile(), "rw").use { file -> file.setLength(recordStart + 4L) }
            assertTrue(DmSnapshotArchive.readRecord(root, 0, 0).isFailure)

            writeAnvilRecord(root, 0, 0, 2, payload)
            java.io.RandomAccessFile(region.toFile(), "rw").use { file -> file.setLength(recordStart + 4L + 1L + payload.size - 1L) }
            assertTrue(DmSnapshotArchive.readRecord(root, 0, 0).isFailure)

            Files.write(region, ByteArray(8192))
            java.io.RandomAccessFile(region.toFile(), "rw").use { file ->
                file.seek(0)
                file.writeInt((3 shl 8) or 1)
            }
            assertTrue(DmSnapshotArchive.readRecord(root, 0, 0).isFailure)

            Files.write(region, ByteArray(8192 + 4 + 4093))
            java.io.RandomAccessFile(region.toFile(), "rw").use { file ->
                file.seek(0)
                file.writeInt((2 shl 8) or 1)
                file.seek(recordStart)
                file.writeInt(4093)
                file.writeByte(2)
            }
            val invalidLength = DmSnapshotArchive.readRecord(root, 0, 0)
            assertTrue(invalidLength.isFailure)
            assertTrue(invalidLength.exceptionOrNull()?.message?.contains("Invalid Anvil record length") == true)
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    @Test
    fun readRecordRejectsMissingTruncatedAndUnknownRecords(): Unit {
        val root = Files.createTempDirectory("dm-snapshot-invalid-")
        try {
            assertEquals(null, DmSnapshotArchive.readRecord(root, 1, 1).getOrThrow())

            Files.write(root.resolve("r.0.0.mca"), ByteArray(8191))
            val truncated = DmSnapshotArchive.readRecord(root, 1, 1)
            assertTrue(truncated.isFailure)
            assertTrue(truncated.exceptionOrNull()?.message?.contains("(1,1)") == true)

            writeAnvilRecord(root, 1, 1, 99, byteArrayOf(1))
            val unknown = DmSnapshotArchive.readRecord(root, 1, 1)
            assertTrue(unknown.isFailure)
            assertTrue(unknown.exceptionOrNull()?.message?.contains("(1,1)") == true)

            val externalRoot = root.resolve("missing-sidecar")
            writeAnvilRecord(externalRoot, 2, 2, 0x82, byteArrayOf(1), external = true)
            Files.delete(externalRoot.resolve("c.2.2.mcc"))
            val missingSidecar = DmSnapshotArchive.readRecord(externalRoot, 2, 2)
            assertTrue(missingSidecar.isFailure)
            assertTrue(missingSidecar.exceptionOrNull()?.message?.contains("(2,2)") == true)
        } finally {
            calebxzau.rdi.mc.client.dm.v3.removeTree(root).getOrThrow()
        }
    }

    private fun compress(tag: CompoundTag): ByteArray {
        val uncompressed = ByteArrayOutputStream()
        DataOutputStream(uncompressed).use { output -> NbtIo.write(tag, output) }
        val compressed = ByteArrayOutputStream()
        DeflaterOutputStream(compressed).use { output -> output.write(uncompressed.toByteArray()) }
        return compressed.toByteArray()
    }

    private fun writeAnvilRecord(
        directory: Path,
        x: Int,
        z: Int,
        version: Int,
        payload: ByteArray,
        external: Boolean = false,
        padToAllocation: Boolean = true,
    ) {
        Files.createDirectories(directory)
        val regionX = Math.floorDiv(x, 32)
        val regionZ = Math.floorDiv(z, 32)
        val localX = Math.floorMod(x, 32)
        val localZ = Math.floorMod(z, 32)
        val sectorOffset = 2
        val recordLength = if (external) 1 else payload.size + 1
        val sectorCount = (recordLength + 4 + 4095) / 4096
        val region = directory.resolve("r.$regionX.$regionZ.mca")
        java.io.RandomAccessFile(region.toFile(), "rw").use { file ->
            val fileLength = if (padToAllocation) {
                (sectorOffset + sectorCount).toLong() * 4096L
            } else {
                sectorOffset.toLong() * 4096L + 4L + recordLength
            }
            file.setLength(fileLength)
            file.seek((localX + localZ * 32L) * 4L)
            file.writeInt((sectorOffset shl 8) or sectorCount)
            file.seek(sectorOffset.toLong() * 4096L)
            file.writeInt(recordLength)
            file.writeByte(version)
            if (!external) file.write(payload)
        }
        if (external) {
            Files.write(
                directory.resolve("c.$x.$z.mcc"),
                payload,
                StandardOpenOption.CREATE,
                StandardOpenOption.TRUNCATE_EXISTING,
                StandardOpenOption.WRITE,
            )
        }
    }
}

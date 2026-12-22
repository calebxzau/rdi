package calebxzhou.rdi.master.service

import calebxzau.rdi.common.model.*
import calebxzhou.rdi.master.service.modpack.ModpackClientBlobStore
import calebxzhou.rdi.master.service.modpack.ModpackBlobGcService
import calebxzhou.rdi.master.service.modpack.DeltaBuffer
import calebxzhou.rdi.master.service.modpack.deltaHashes
import calebxzhou.rdi.common.archive.forEachArchiveEntry
import kotlinx.serialization.json.Json
import calebxzau.rdi.server.http.respondRangeFile
import calebxzhou.rdi.common.archive.TarZstArchiveWriter
import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.model.Mod
import calebxzhou.rdi.common.model.ModLoader
import calebxzhou.rdi.common.util.deleteRecursivelyNoSymlink
import calebxzhou.rdi.common.util.sha1
import calebxzhou.rdi.master.quotaErrors
import calebxzhou.rdi.master.service.modpack.ModpackManifestService as Manifests
import io.ktor.client.request.*
import io.ktor.client.statement.*
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.*
import io.ktor.server.plugins.statuspages.*
import io.ktor.server.routing.*
import io.ktor.server.response.respond
import io.ktor.server.testing.testApplication
import kotlinx.coroutines.*
import java.io.RandomAccessFile
import java.io.ByteArrayOutputStream
import java.util.concurrent.atomic.AtomicLong
import kotlin.io.path.createTempFile
import kotlin.test.*

class ModpackIncrementalTest {
    /** Build the client layer of a disposable upload sample for the launcher's offline repair test. */
    @Test
    @org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable(named = "RDI_REPAIR_SAMPLE", matches = ".+")
    fun exportRepairClientLayer() = runBlocking {
        val sample = java.io.File(System.getenv("RDI_REPAIR_SAMPLE"))
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack)
        try {
            version.storageDir.mkdirs()
            sample.resolve("published.tar.zst").copyTo(version.zstdPack)
            ModpackService.buildClientPackForTest(version)
            val manifest = Manifests.clientManifest(version, refresh = false)
            val output = sample.resolve("client-fixture").also { check(it.mkdir()) }
            version.clientZstdPack.copyTo(output.resolve("client.tar.zst"))
            output.resolve("manifest.json").writeText(Json.encodeToString(manifest))
        } finally {
            Manifests.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    /** Optional interoperability corpus. Copy into a disposable version so production archives stay read-only. */
    @Test
    @org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable(named = "RDI_CLIENT_ARCHIVES", matches = ".+")
    fun exportHistoricalSnapshots() = runBlocking {
        val samples = System.getenv("RDI_CLIENT_ARCHIVES") ?: return@runBlocking
        val out = java.io.File("build/historical-snapshots")
        out.mkdirs()
        val inputs = java.io.File(samples).walkTopDown().maxDepth(2).filter {
            it.isFile && (it.name.endsWith("-client.zip") || it.name.endsWith("-client.tar.zst"))
        }.toList()
        assertTrue(inputs.isNotEmpty())
        for (input in inputs) {
            val pack = ModpackServiceTestFixtures.modpack()
            val version = ModpackServiceTestFixtures.version(pack, input.name.substringBeforeLast("-client."))
            try {
                version.storageDir.mkdirs()
                input.copyTo(if (input.extension == "zip") version.clientZip else version.clientZstdPack)
                val manifest = Manifests.clientManifest(version, refresh = false)
                val snap = ModpackInstallSnapshot(manifest.modpackId, version.name, version.status, pack.mcVer,
                    pack.modloader, installRevision(requireNotNull(manifest.revision), pack.modloader, emptyList(), emptyList()),
                    manifest, emptyList(), emptyList())
                out.resolve(input.parentFile.name + "_" + input.name + ".json").writeText(Json.encodeToString(snap))
            } finally {
                Manifests.invalidate(version)
                pack.dir.deleteRecursivelyNoSymlink()
            }
        }
    }

    @Test
    fun blobSweepRequiresSevenDaysWithoutAnyReferenceAcrossRestarts() = runBlocking {
        val pack = ModpackServiceTestFixtures.modpack()
        val versions = listOf("old", "new").map { ModpackServiceTestFixtures.version(pack, it) }
        val root = pack.dir.resolve(".blobs")
        val store = ModpackClientBlobStore(root)
        val day = 86_400_000L
        val now = System.currentTimeMillis()
        try {
            pack.dir.mkdirs()
            val data = byteArrayOf(42)
            for (version in versions) {
                TarZstArchiveWriter(version.clientZstdPack.outputStream()).use { it.addFile("config/a", data) }
                Manifests.clientManifest(version, refresh = false)
            }
            val blob = store.file(store.ingest(data.inputStream(), 1, ByteArray(32)))
            assertTrue(blob.setLastModified(now - 90 * day))
            val unrelated = blob.parentFile.resolve("keep").apply { writeText("keep") }
            fun sweep(days: Int, live: List<calebxzhou.rdi.common.model.Modpack.Version>) =
                assertNotNull(ModpackBlobGcService.sweep(ModpackClientBlobStore(root), live, now + days * day, 0))
            assertEquals(1L, sweep(0, versions).active)
            assertEquals(1L, sweep(1, versions.drop(1)).active)
            assertEquals(0L, sweep(2, emptyList()).deleted)
            assertEquals(0L, sweep(8, emptyList()).deleted)
            assertEquals(1L, sweep(9, versions.take(1)).active)
            assertEquals(0L, sweep(10, emptyList()).deleted)
            assertEquals(0L, sweep(16, emptyList()).deleted)
            val then = now + 17 * day
            store.writing { assertNull(ModpackBlobGcService.sweep(store, emptyList(), then, 0)) }
            assertNull(ModpackBlobGcService.sweep(store, emptyList(), then, 0))
            versions.first().clientManifestFile.delete()
            assertNull(ModpackBlobGcService.sweep(store, versions, then, store.generation))
            assertTrue(blob.exists())
            val report = sweep(17, emptyList())
            assertEquals(1L, report.deleted)
            assertEquals(1L, report.freedBytes)
            assertFalse(blob.exists())
            assertTrue(unrelated.exists())

            // Recreated or accessed since the last survey, even if never observed live.
            store.ingest(data.inputStream(), 1, ByteArray(32))
            assertEquals(0L, sweep(18, emptyList()).deleted)
            assertTrue(blob.setLastModified(now + 23 * day))
            assertEquals(0L, sweep(25, emptyList()).deleted)
            assertEquals(0L, sweep(31, emptyList()).deleted)
            assertEquals(1L, sweep(32, emptyList()).deleted)
        } finally {
            versions.forEach(Manifests::invalidate)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun blobReportNeverMutatesObjectsOrBuildsMissingManifests() = runBlocking {
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack, "gc")
        val dir = version.storageDir.resolve(".blobs")
        val store = ModpackClientBlobStore(dir)
        val now = System.currentTimeMillis()
        try {
            version.storageDir.mkdirs()
            fun report(v: calebxzhou.rdi.common.model.Modpack.Version = version) =
                ModpackBlobGcService.scan(dir, listOf(v), now) { store.activeWriters }
            assertNull(report())
            assertFalse(version.clientManifestFile.exists())
            val archive = ByteArrayOutputStream()
            TarZstArchiveWriter(archive).use { it.addFile("config/a", byteArrayOf(1)) }
            version.clientZstdPack.writeBytes(archive.toByteArray())
            Manifests.clientManifest(version, refresh = false)
            val files = (1..3).map { value ->
                store.file(store.ingest(byteArrayOf(value.toByte()).inputStream(), 1, ByteArray(32)))
            }
            assertTrue(files.last().setLastModified(now - 90_000_000))
            val times = files.map { it.lastModified() }
            val result = assertNotNull(report())
            assertEquals(3L, result.count)
            assertEquals(3L, result.bytes)
            assertEquals(1L, result.active)
            assertEquals(1L, result.orphanRecent)
            assertEquals(1L, result.orphanOlder)
            assertEquals(100.0, result.smallPercent)
            assertEquals(archive.size().toLong(), result.archiveBytes)
            assertTrue(result.dryRun)
            assertNull(report(version.copy(status = calebxzhou.rdi.common.model.Modpack.Status.BUILDING)))
            store.writing { assertNull(report()) }
            assertEquals(times, files.map { it.lastModified() })
        } finally {
            Manifests.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun revisionVector() {
        val files = listOf(
            ModpackFileManifest.Entry("中文", 2, "c".repeat(40)),
            ModpackFileManifest.Entry("a", 1, "b".repeat(40)),
        )
        val manifest = ModpackFileManifest("pack", "v", files, clientArchiveSize = 42, clientArchiveSha1 = "a".repeat(40))
        val revision = manifest.contentRevision()
        assertEquals("fed2fa62adc68ec111c570cce8adef209b8b39a9", revision)
        val mods = listOf(Mod("mr", "p", "示例", "f", "abc"), Mod("cf", "2", "two", "3", "42", Mod.Side.CLIENT))
        val extra = Content(ContentPlatform.Modrinth, ContentType.ResPack, "a", "b", "tex", "def",
            side = ContentSide.Client, required = false)
        fun digest(values: List<Mod>) = installRevision(revision, ModLoader.forge, values, listOf(extra))
        assertEquals("6e18f0a73693bdd48f0591e54dab980a6f933b1d", digest(mods))
        assertEquals(digest(mods), digest(mods.reversed()))
        assertNotEquals(digest(mods), digest(mods.drop(1) + mods.first().copy(hash = "new")))
    }

    @Test
    fun historicalArchives() = runBlocking {
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack, "history")
        try {
            version.storageDir.mkdirs()
            assertFailsWith<RequestError> { Manifests.clientManifest(version, refresh = false) }
            val stream = ByteArrayOutputStream()
            TarZstArchiveWriter(stream).use { it.addFile("config/a", byteArrayOf(42)) }
            version.clientZstdPack.writeBytes(stream.toByteArray())
            val index = Manifests.clientIndex(version, refresh = false)
            assertSame(index, Manifests.clientIndex(version, refresh = false))
            assertEquals(version.clientPackFile.sha1, index.manifest.clientArchiveSha1)
            assertEquals("config/a", index.bySha1[byteArrayOf(42).sha1]?.path)
            Manifests.invalidate(version)
            assertNotSame(index, Manifests.clientIndex(version, refresh = false))
            version.clientManifestFile.writeText("""{"modpackId":"${pack._id}","version":"history","files":[]}""")
            Manifests.invalidate(version)
            assertEquals(index.manifest, Manifests.clientManifest(version, refresh = false))
            Manifests.deleteManifests(version)
            TarZstArchiveWriter(version.clientZstdPack).use { it.addDirectory("empty") }
            assertTrue(Manifests.clientManifest(version, refresh = false).emptyClientPack)
            val time = version.clientManifestFile.lastModified()
            Manifests.invalidate(version)
            assertTrue(Manifests.clientManifest(version, refresh = false).emptyClientPack)
            assertEquals(time, version.clientManifestFile.lastModified())
            assertNotNull(ModpackBlobGcService.scan(pack.dir.resolve(".blobs"), listOf(version), time) { 0 })
            assertFailsWith<RequestError> { Manifests.openClientArchive(version, index.manifest, refresh = false).close() }
            version.clientZstdPack.delete()
            assertTrue(Manifests.clientManifest(version, refresh = false).emptyClientPack)
            Manifests.deleteManifests(version)
            TarZstArchiveWriter(version.zstdPack).use { it.addDirectory("overrides/empty") }
            val empty = Manifests.clientManifest(version, refresh = false)
            assertTrue(empty.emptyClientPack)
            assertEquals(0L, empty.clientArchiveSize)
            assertNull(empty.clientArchiveSha1)
            assertFalse(version.clientPackFile.exists())
        } finally {
            Manifests.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun rangeBilling() = testApplication {
        val file = createTempFile().toFile()
        val charged = AtomicLong()
        val piece = 1024 * 1024
        file.writeBytes(ByteArray(piece) { it.toByte() })
        try {
            suspend fun ApplicationCall.sendFile(reserve: suspend (Long) -> Unit) {
                respondRangeFile(file.length(), { RandomAccessFile(file, "r") }, "hash", reserve = reserve)
            }
            application {
                install(StatusPages) { quotaErrors() }
                routing {
                    head("/") { call.sendFile { error("charged HEAD") } }
                    get("/") { call.sendFile { charged.addAndGet(it) } }
                    get("/denied") { call.sendFile { throw DownloadQuotaExceededException(0, "额度不足") } }
                }
            }
            val head = client.head("/")
            assertEquals(piece.toString(), head.headers[HttpHeaders.ContentLength])
            assertEquals("\"hash\"", head.headers[HttpHeaders.ETag])
            assertEquals("bytes", head.headers[HttpHeaders.AcceptRanges])
            suspend fun range(bytes: String) = client.get("/") { header(HttpHeaders.Range, "bytes=$bytes") }
            assertEquals(HttpStatusCode.PartialContent, range("0-0").status)
            assertEquals(HttpStatusCode.RequestedRangeNotSatisfiable, range("3-2").status)
            assertEquals("bytes */$piece", range("$piece-").headers[HttpHeaders.ContentRange])
            assertEquals(0L, charged.get())
            assertContentEquals(byteArrayOf(2, 3, 4), range("2-4").bodyAsBytes())
            assertEquals(3L, charged.get())
            assertEquals(HttpStatusCode.OK, range("1-2,4-5").status)
            assertEquals(HttpStatusCode.OK, client.get("/") {
                header(HttpHeaders.Range, "bytes=1-2")
                header(HttpHeaders.IfRange, "\"old\"")
            }.status)
            coroutineScope {
                List(64) { async { assertEquals(piece, range("0-").bodyAsBytes().size) } }.awaitAll()
            }
            assertEquals(66L * piece + 3, charged.get())
            val denied = client.get("/denied")
            assertEquals(HttpStatusCode.Forbidden, denied.status)
            assertEquals("DOWNLOAD_QUOTA_EXCEEDED", denied.headers["X-RDI-Error-Code"])
            assertTrue(denied.bodyAsText().contains("额度不足"))
        } finally {
            file.delete()
        }
    }

    @Test
    fun concurrentRangesShareVerificationAndDetectSameSizeChanges() = runBlocking {
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack)
        val checks = AtomicLong()
        val store = ModpackClientBlobStore(pack.dir.resolve("range-store")) {
            checks.incrementAndGet()
            it.sha1
        }
        val data = kotlin.random.Random(42).nextBytes(5 * 1024 * 1024)
        val hash = data.sha1
        try {
            version.storageDir.mkdirs()
            TarZstArchiveWriter(version.zstdPack).use { it.addFile("overrides/resourcepacks/a.zip", data) }
            ModpackService.buildClientPackForTest(version)
            Manifests.generate(version, store).getOrThrow()
            val file = store.file(hash)
            suspend fun ranges() = coroutineScope {
                List(64) {
                    async(Dispatchers.IO) {
                        val files = store.resolveOrMaterialize(version, listOf(hash), refresh = false)
                        assertEquals(file, requireNotNull(files)[hash])
                    }
                }.awaitAll()
            }
            checks.set(0)
            ranges()
            assertEquals(1L, checks.get())
            file.writeBytes(ByteArray(data.size))
            assertTrue(file.setLastModified(1000L))
            ranges()
            assertContentEquals(data, file.readBytes())
            assertTrue(checks.get() in 2L..4L)
        } finally {
            Manifests.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun blobBuildAndConcurrentBackfill() = runBlocking {
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack)
        val store = ModpackClientBlobStore(pack.dir.resolve("test-store"))
        val data = "example".encodeToByteArray()
        try {
            version.storageDir.mkdirs()
            TarZstArchiveWriter(version.zstdPack).use { it.addFile("overrides/a.txt", data) }
            ModpackService.buildClientPackForTest(version)
            Manifests.generate(version, store).getOrThrow()
            val file = store.file(data.sha1)
            assertContentEquals(data, file.readBytes())
            assertTrue(file.delete())
            List(12) {
                async(Dispatchers.IO) {
                    val files = store.resolveOrMaterialize(version, listOf(data.sha1), refresh = false)
                    assertContentEquals(data, requireNotNull(files)[data.sha1]!!.readBytes())
                }
            }.awaitAll()
            file.writeBytes(ByteArray(data.size))
            List(6) {
                async(Dispatchers.IO) {
                    store.resolveOrMaterialize(version, listOf(data.sha1), refresh = false)
                    assertContentEquals(data, file.readBytes())
                }
            }.awaitAll()
            assertTrue(file.setLastModified(1000L))
            store.resolveOrMaterialize(version, listOf(data.sha1), refresh = false)
            assertTrue(file.lastModified() > 1000)
            assertNull(store.resolveOrMaterialize(version, listOf("0".repeat(40)), refresh = false))
            assertFailsWith<RequestError> { store.resolveOrMaterialize(version, listOf(data.sha1), 2, refresh = false) }
            assertEquals(0, store.activeWriters)
            assertTrue(store.tmp.list()!!.isEmpty())
        } finally {
            Manifests.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun spillIsRemovedAfterHttpBodyIsWritten() = testApplication {
        val tmp = ModpackServiceTestFixtures.tempRoot()
        val data = kotlin.random.Random(99).nextBytes(5 * 1024 * 1024)
        val file = tmp.resolve("random").apply { writeBytes(data) }
        val buffer = DeltaBuffer(tmp)
        try {
            buffer.pack(mapOf(data.sha1 to file))
            val spill = requireNotNull(buffer.spill)
            application { routing { get("/") { call.respond(buffer.responseBody()) } } }
            val response = client.get("/")
            assertEquals(buffer.size, response.bodyAsBytes().size.toLong())
            assertFalse(spill.exists())
        } finally {
            buffer.dispose()
            tmp.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun deltaLimitsAndSpill() {
        val hash = "a".repeat(40)
        fun request(values: List<String>) = Json.encodeToString(ModpackClientDeltaRequest(values)).encodeToByteArray()
        assertEquals(listOf(hash), deltaHashes(request(List(8000) { hash.uppercase() })))
        assertFailsWith<RequestError> { deltaHashes(request(List(8001) { hash })) }
        assertFailsWith<RequestError> { deltaHashes(request(List(4001) { it.toString().padStart(40, '0') })) }
        assertFailsWith<RequestError> { deltaHashes(ByteArray(512 * 1024 + 1)) }
        val tmp = ModpackServiceTestFixtures.tempRoot()
        val buffer = DeltaBuffer(tmp)
        try {
            val files = (1..2).associate { seed ->
                val bytes = kotlin.random.Random(seed).nextBytes(8 * 1024 * 1024)
                bytes.sha1 to tmp.resolve("f$seed").apply { writeBytes(bytes) }
            }
            buffer.pack(files)
            val spill = requireNotNull(buffer.spill)
            assertEquals(buffer.size, spill.length())
            val names = mutableListOf<String>()
            forEachArchiveEntry(spill) { entry ->
                names += entry.path
                assertEquals(entry.path, entry.bytes!!.sha1)
            }
            assertEquals(files.keys.sorted(), names)
            buffer.dispose()
            assertFalse(spill.exists())
        } finally {
            buffer.dispose()
            tmp.deleteRecursivelyNoSymlink()
        }
    }
}

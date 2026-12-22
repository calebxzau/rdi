package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.model.Modpack
import calebxzhou.rdi.common.archive.TarZstArchiveWriter
import calebxzhou.rdi.common.util.deleteRecursivelyNoSymlink
import calebxzhou.rdi.master.service.modpack.ModpackManifestService
import calebxzhou.rdi.common.serdesJson
import calebxzau.rdi.common.model.ModpackInstallSnapshot
import com.mongodb.kotlin.client.coroutine.AggregateFlow
import com.auth0.jwt.JWT
import com.auth0.jwt.algorithms.Algorithm
import io.ktor.client.request.bearerAuth
import io.ktor.client.request.post
import io.ktor.client.request.setBody
import io.ktor.client.request.get
import calebxzhou.rdi.common.util.sha1
import io.ktor.client.request.head
import io.ktor.client.request.header
import io.ktor.client.statement.bodyAsBytes
import io.ktor.client.statement.bodyAsText
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.install
import io.ktor.server.engine.embeddedServer
import io.ktor.server.netty.Netty
import io.ktor.server.plugins.contentnegotiation.ContentNegotiation
import io.ktor.serialization.kotlinx.json.json
import calebxzhou.rdi.master.service.PlayerService.getPlayerNames
import io.ktor.server.auth.Authentication
import io.ktor.server.auth.authenticate
import io.ktor.server.auth.jwt.JWTPrincipal
import io.ktor.server.auth.jwt.jwt
import io.ktor.server.plugins.statuspages.StatusPages
import io.ktor.server.routing.routing
import io.ktor.server.routing.post
import calebxzhou.rdi.master.net.response
import io.ktor.server.testing.testApplication
import calebxzhou.rdi.master.quotaErrors
import org.bson.BsonDocument
import com.mongodb.kotlin.client.coroutine.MongoCollection
import com.mongodb.kotlin.client.coroutine.DistinctFlow
import com.mongodb.kotlin.client.coroutine.FindFlow
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.mockk
import io.mockk.mockkObject
import io.mockk.unmockkObject
import io.mockk.verify
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.flow.firstOrNull
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.flow.FlowCollector
import io.ktor.http.Parameters
import io.ktor.server.application.ApplicationCall
import io.mockk.slot
import kotlin.test.assertTrue
import calebxzhou.rdi.master.service.ModpackService.toBriefVo
import calebxzhou.rdi.master.service.ModpackService.toDetailVo
import org.bson.conversions.Bson
import com.mongodb.client.model.UpdateOptions
import com.mongodb.client.model.CountOptions
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import org.bson.types.ObjectId
import calebxzhou.rdi.master.exception.ParamError
import calebxzhou.rdi.master.service.modpack.ModpackQueryService

class ModpackServiceQueryTest {
    private lateinit var collection: MongoCollection<Modpack>

    @BeforeTest
    fun setup() {
        collection = mockk(relaxed = true)
        ModpackService.testDbcl = collection
        mockkObject(PlayerService)
    }

    @AfterTest
    fun cleanup() {
        unmockkObject(PlayerService)
        ModpackService.testDbcl = null
    }

    @Test
    fun staleGuardCannotReadRebuildingOrRemovedVersion() = kotlinx.coroutines.runBlocking {
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack)
        pack.versions.clear()
        pack.versions.add(version.copy(status = Modpack.Status.WAIT))
        stubFind(listOf(pack))
        val store = calebxzhou.rdi.master.service.modpack.ModpackClientBlobStore(pack.dir.resolve("test-store"))
        assertFailsWith<calebxzhou.rdi.common.exception.RequestError> { ModpackManifestService.clientManifest(version) }
        assertFailsWith<calebxzhou.rdi.common.exception.RequestError> { store.resolveOrMaterialize(version, listOf("a".repeat(40))) }
        pack.versions.clear()
        assertFailsWith<calebxzhou.rdi.common.exception.RequestError> { ModpackManifestService.clientManifest(version) }
        Unit
    }

    /** Run the Rust test binary against real HTTP routes with temporary catalog and account fixtures. */
    @Test
    @org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable(named = "RDI_LAUNCHER_TEST_EXE", matches = ".+")
    fun loopbackLauncherUpdates() = kotlinx.coroutines.runBlocking {
        val player = ModpackServiceTestFixtures.account()
        val pack = ModpackServiceTestFixtures.modpack(player._id)
        stubFind(listOf(pack))
        coEvery { PlayerService.getById(player._id) } returns player
        coEvery { PlayerService.run { listOf(pack.authorId).getPlayerNames() } } returns mapOf(pack.authorId to "owner")
        val algorithm = Algorithm.HMAC256("loopback-test-only")
        val token = JWT.create().withClaim("uid", player._id.toHexString()).sign(algorithm)
        val same = ModpackServiceTestFixtures.version(pack, "same").copy(publicationId = "first")
        val server = embeddedServer(Netty, host = "127.0.0.1", port = 0) {
            install(ContentNegotiation) { json(serdesJson) }
            install(StatusPages) { quotaErrors() }
            install(Authentication) {
                jwt("test") {
                    verifier(JWT.require(algorithm).build())
                    validate { JWTPrincipal(it.payload) }
                }
            }
            routing {
                authenticate("test") {
                    modpackRoutes()
                    // Fixture-only switch between two published states of the same version.
                    post("/test/republish") {
                        ModpackManifestService.preserveLocked(pack, same)
                        ModpackManifestService.deleteManifests(same)
                        check(pack.versions.remove(same))
                        check(same.clientZstdPack.delete())
                        val next = same.copy(publicationId = "second")
                        TarZstArchiveWriter(next.clientZstdPack).use { tar ->
                            tar.addFile("mods/kotlin.jar", "new".encodeToByteArray())
                        }
                        pack.versions.add(next)
                        response(data = "second")
                    }
                }
            }
        }
        mockkObject(DownloadQuotaService)
        try {
            coEvery { DownloadQuotaService.reserve(player._id, any()) } returns Unit
            val staticJar = kotlin.random.Random(123).nextBytes(7 * 1024 * 1024)
            pack.dir.mkdirs()
            pack.versions.add(same)
            TarZstArchiveWriter(same.clientZstdPack).use { tar ->
                tar.addFile("mods/ruok.jar", "removed".encodeToByteArray())
                tar.addFile("mods/kotlin.jar", "old".encodeToByteArray())
            }
            for (name in listOf("initial", "small", "complex", "empty")) {
                val v = ModpackServiceTestFixtures.version(pack, name)
                pack.versions.add(v)
                if (name == "empty") {
                    TarZstArchiveWriter(v.zstdPack).use { it.addDirectory("overrides/empty") }
                    continue
                }
                TarZstArchiveWriter(v.clientZstdPack).use { tar ->
                    tar.addFile("mods/static.jar", staticJar)
                    tar.addFile("config/small", (if (name == "initial") "original" else "changed").encodeToByteArray())
                    if (name == "complex") {
                        tar.addFile("saves/My/level.dat", "preset".encodeToByteArray())
                        tar.addFile("journeymap/mine", "default".encodeToByteArray())
                        tar.addFile("journeymap/other", "default".encodeToByteArray())
                        tar.addFile("shaderpacks/test.zip.txt", "preset".encodeToByteArray())
                        tar.addFile("config/world-gen.json", ByteArray(11 * 1024 * 1024) { 32 })
                    }
                }
            }
            val retired = ModpackServiceTestFixtures.version(pack, "retired")
            retired.mods += ModpackServiceTestFixtures.mod("kotlin-for-forge", projectId = "ordsPcFz")
                .copy(hash = "a".repeat(40))
            TarZstArchiveWriter(retired.clientZstdPack).use { it.addFile("config/old", byteArrayOf(42)) }
            ModpackManifestService.preserveLocked(pack, retired)
            ModpackManifestService.deleteManifests(retired)
            check(retired.clientZstdPack.delete())
            server.start(wait = false)
            val port = server.engine.resolvedConnectors().single().port
            val test = ProcessBuilder(System.getenv("RDI_LAUNCHER_TEST_EXE"), "--exact",
                "pack_install::tests::loopback_master_updates", "--ignored", "--nocapture")
            test.environment().apply {
                put("RDI_MASTER_TEST_URL", "http://127.0.0.1:${port}")
                put("RDI_MASTER_TEST_PACK", pack._id.toHexString())
                put("RDI_MASTER_TEST_TOKEN", token)
            }
            val process = test.redirectErrorStream(true).start()
            if (!process.waitFor(120, java.util.concurrent.TimeUnit.SECONDS)) {
                process.destroyForcibly()
                error("本地启动器更新超时")
            }
            val output = process.inputStream.bufferedReader().readText()
            assertEquals(0, process.exitValue(), output)
            assertTrue(output.contains("1 passed"), output)
        } finally {
            server.stop(100, 1000)
            unmockkObject(DownloadQuotaService)
            pack.versions.forEach(ModpackManifestService::invalidate)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun `authenticated snapshot and archive routes agree on bytes and quota errors`() = testApplication {
        val player = ModpackServiceTestFixtures.account()
        val pack = ModpackServiceTestFixtures.modpack(player._id)
        val version = ModpackServiceTestFixtures.version(pack)
        pack.versions.add(version)
        stubFind(listOf(pack))
        coEvery { PlayerService.getById(player._id) } returns player
        val algorithm = Algorithm.HMAC256("modpack-route-fixture")
        val token = JWT.create().withClaim("uid", player._id.toHexString()).sign(algorithm)
        application {
            install(StatusPages) { quotaErrors() }
            install(Authentication) {
                jwt("test") {
                    verifier(JWT.require(algorithm).build())
                    validate { JWTPrincipal(it.payload) }
                }
            }
            routing { authenticate("test") { modpackRoutes() } }
        }
        mockkObject(DownloadQuotaService)
        try {
            coEvery { DownloadQuotaService.reserve(player._id, any()) } throws DownloadQuotaExceededException(0, "额度不足")
            version.storageDir.mkdirs()
            TarZstArchiveWriter(version.clientZstdPack).use {
                it.addFile("config/a", byteArrayOf(42))
                it.addFile("config/b", byteArrayOf(1, 2, 3))
            }
            val base = "/modpack/${pack._id}/version/${version.name}"
            val snapshot = client.get("$base/install-snapshot") { bearerAuth(token) }
            assertEquals(HttpStatusCode.OK, snapshot.status)
            val manifest = ModpackManifestService.clientManifest(version)
            assertTrue(snapshot.bodyAsText().contains(requireNotNull(manifest.revision)))
            val head = client.head("$base/client") { bearerAuth(token) }
            assertEquals("\"${manifest.clientArchiveSha1}\"", head.headers["ETag"])
            val probe = client.get("$base/client") {
                bearerAuth(token)
                header("Range", "bytes=0-0")
            }
            assertEquals(HttpStatusCode.PartialContent, probe.status)
            assertEquals(version.clientZstdPack.readBytes()[0], probe.bodyAsBytes().single())
            val denied = client.get("$base/client") { bearerAuth(token) }
            assertEquals(HttpStatusCode.Forbidden, denied.status)
            assertEquals("DOWNLOAD_QUOTA_EXCEEDED", denied.headers["X-RDI-Error-Code"])
            coVerify(exactly = 1) { DownloadQuotaService.reserve(player._id, version.clientZstdPack.length()) }
            val hash = byteArrayOf(42).sha1
            val blob = "$base/client/blob/$hash"
            val delta = "$base/client/delta"
            val deniedBlob = client.get("$base/client/blob/${byteArrayOf(1, 2, 3).sha1}") { bearerAuth(token) }
            assertEquals(HttpStatusCode.Forbidden, deniedBlob.status)
            assertEquals("DOWNLOAD_QUOTA_EXCEEDED", deniedBlob.headers["X-RDI-Error-Code"])
            assertEquals(HttpStatusCode.NotFound, client.get("$base/client/blob/${"0".repeat(40)}") { bearerAuth(token) }.status)
            assertEquals("1", client.head(blob) { bearerAuth(token) }.headers["Content-Length"])
            val raw = client.get(blob) { bearerAuth(token) }
            assertEquals("private, max-age=31536000, immutable", raw.headers["Cache-Control"])
            assertEquals(42.toByte(), raw.bodyAsBytes().single())
            val body = """{"sha1s":["$hash","$hash"]}"""
            val rejected = client.post(delta) { bearerAuth(token); setBody(body) }
            assertEquals(HttpStatusCode.Forbidden, rejected.status)
            assertEquals("DOWNLOAD_QUOTA_EXCEEDED", rejected.headers["X-RDI-Error-Code"])
            assertEquals(HttpStatusCode.PayloadTooLarge, client.post(delta) {
                bearerAuth(token)
                setBody(ByteArray(512 * 1024 + 1))
            }.status)
            coEvery { DownloadQuotaService.reserve(player._id, any()) } returns Unit
            val packed = client.post(delta) { bearerAuth(token); setBody(body) }
            assertEquals("1", packed.headers["X-Delta-Blob-Count"])
            assertEquals("application/zstd", packed.headers["Content-Type"])
            val data = packed.bodyAsBytes()
            val count = data.size.toLong()
            val tar = com.github.luben.zstd.ZstdInputStream(data.inputStream()).use { it.readBytes() }
            assertEquals('0'.code.toByte(), tar[156], "Delta must start with a regular file, without PAX metadata")
            assertEquals(hash, tar.decodeToString(0, 40))
            if (System.getenv("RDI_CLIENT_ARCHIVES") != null) {
                val out = java.io.File("build/historical-snapshots")
                out.mkdirs()
                out.resolve("master-delta.tar.zst").writeBytes(data)
            }
            assertEquals(count.toString(), packed.headers["Content-Length"])
            coVerify(atLeast = 1) { DownloadQuotaService.reserve(player._id, count) }
            ModpackManifestService.deleteManifests(version)
            TarZstArchiveWriter(version.clientZstdPack).use { it.addDirectory("empty") }
            assertEquals(HttpStatusCode.NotFound, client.head("$base/client") { bearerAuth(token) }.status)
            assertEquals(HttpStatusCode.NotFound, client.get("$base/client") { bearerAuth(token) }.status)
        } finally {
            unmockkObject(DownloadQuotaService)
            ModpackManifestService.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun `snapshot reads current mods even when upload time is unchanged`() = runTest {
        val pack = ModpackServiceTestFixtures.modpack()
        val version = ModpackServiceTestFixtures.version(pack)
        pack.versions.add(version)
        stubFind(listOf(pack))
        try {
            version.storageDir.mkdirs()
            TarZstArchiveWriter(version.clientZstdPack).use { it.addFile("config/a", byteArrayOf(1)) }
            val first = ModpackManifestService.snapshot(version)
            val fresh = version.copy(mods = mutableListOf(ModpackServiceTestFixtures.mod("new")))
            pack.versions[0] = fresh
            val second = ModpackManifestService.snapshot(version)
            assertEquals(first.manifest, second.manifest)
            assertTrue(first.installRevision != second.installRevision)
            assertEquals(fresh.mods, second.mods)
            assertEquals(second, serdesJson.decodeFromString<ModpackInstallSnapshot>(serdesJson.encodeToString(second)))
        } finally {
            ModpackManifestService.invalidate(version)
            pack.dir.deleteRecursivelyNoSymlink()
        }
    }

    @Test
    fun `basic queries return mongo results and play count increments`() = runTest {
        val owner = ModpackServiceTestFixtures.account("owner")
        val pack = ModpackServiceTestFixtures.modpack(owner._id)
        stubFind(listOf(pack))
        coEvery { collection.updateOne(any<Bson>(), any<Bson>()) } returns mockk(relaxed = true)

        assertEquals(listOf(pack), ModpackService.listByAuthor(owner._id))
        assertEquals(pack, ModpackService.getById(pack._id))
        assertEquals(listOf(pack), ModpackService.searchByName("Pack"))
        ModpackService.incrementPlayCount(pack._id)
        coVerify(exactly = 1) { collection.updateOne(any<Bson>(), any<Bson>(), any<UpdateOptions>()) }
    }

    @Test
    fun `list uploadable uses author null and listed uploader branches`() = runTest {
        val player = ModpackServiceTestFixtures.account("uploader")
        val filter = slot<Bson>()
        val flow = mockk<FindFlow<Modpack>>()
        every { collection.find(capture(filter)) } returns flow
        coEvery { flow.collect(any()) } coAnswers { }

        assertTrue(ModpackQueryService.listUploadable(player).isEmpty())

        val filterText = filter.captured.toString()
        assertTrue(filterText.contains("authorId"))
        assertTrue(filterText.contains("allowUploaderIds"))
        // The driver may render the OR branch as either a named operator or a
        // composed BSON document. Check the actual predicates instead of its
        // pretty-printing choice.
        assertTrue(filterText.contains("null"))
        assertTrue(filterText.contains(player._id.toString()))
    }

    @Test
    fun `blank name search is short circuited`() = runTest {
        assertEquals(emptyList(), ModpackService.searchByName("  "))
        coVerify(exactly = 0) { collection.find(any<Bson>()).toList() }
    }

    @Test
    fun `brief and detail mapping includes latest version and fallback author`() = runTest {
        val authorId = org.bson.types.ObjectId()
        val pack = ModpackServiceTestFixtures.modpack(authorId, "Mapped", versions = mutableListOf())
        pack.versions += ModpackServiceTestFixtures.version(
            pack,
            mods = mutableListOf(ModpackServiceTestFixtures.mod("one"))
        )
        coEvery { PlayerService.getName(authorId) } returns null

        val brief = pack.toBriefVo()
        val detail = pack.toDetailVo()
        assertEquals("未知作者", brief.authorName)
        assertEquals(1, brief.modCount)
        assertEquals(123L, brief.fileSize)
        assertEquals("未知作者", detail.authorName)
        assertEquals(1, detail.versions.size)
        assertNull(detail.sourceUrl)
    }

    @Test
    fun `summaries follow last upload even after a larger old version is edited`() = runTest {
        val pack = ModpackServiceTestFixtures.modpack()
        val old = ModpackServiceTestFixtures.version(pack, "1.0", mods = mutableListOf(
            ModpackServiceTestFixtures.mod("one"), ModpackServiceTestFixtures.mod("two")
        )).copy(time = 300L, totalSize = 3000L)
        val latest = ModpackServiceTestFixtures.version(pack, "2.0").copy(time = 200L, totalSize = 500L)
        pack.versions.addAll(listOf(old, latest))
        coEvery { PlayerService.getName(pack.authorId) } returns "owner"
        coEvery { PlayerService.run { listOf(pack.authorId).getPlayerNames() } } returns mapOf(pack.authorId to "owner")

        val brief = pack.toBriefVo()
        assertEquals(200L, brief.lastUpdatedTime)
        assertEquals(500L, brief.fileSize)
        assertEquals(0, brief.modCount)
        assertEquals(brief, ModpackQueryService.toModpackVoList(listOf(pack)).single())
        val detail = pack.toDetailVo()
        assertEquals(0, detail.modCount)
        assertEquals(listOf(old, latest), detail.versions)
        pack.versions += latest.copy(name = "3.0", status = Modpack.Status.BUILDING)
        assertEquals("2.0", pack.toBriefVo().latestVersion)
    }

    @Test
    fun `list by ids returns empty without querying for empty input`() = runTest {
        assertEquals(emptyList(), ModpackService.listByIds(emptyList()))
        coVerify(exactly = 0) { collection.find(any<Bson>()).toList() }
    }

    @Test
    fun `find missing ids preserves order and removes duplicates`() = runTest {
        val foundId = ObjectId()
        val missingId = ObjectId()
        val distinctFlow = mockk<DistinctFlow<ObjectId>>()
        val fieldName = slot<String>()
        val filter = slot<Bson>()
        every { collection.distinct<ObjectId>(capture(fieldName), capture(filter)) } returns distinctFlow
        coEvery { distinctFlow.collect(any()) } coAnswers {
            firstArg<FlowCollector<ObjectId>>().emit(foundId)
        }

        assertEquals(
            listOf(missingId),
            ModpackQueryService.findMissingIds(listOf(foundId, missingId, foundId))
        )
        assertEquals("_id", fieldName.captured)
        val filterText = filter.captured.toString()
        assertTrue(filterText.contains("_id"))
        assertTrue(filterText.contains("\$in"))
        assertTrue(filterText.contains(foundId.toString()))
        assertTrue(filterText.contains(missingId.toString()))
        verify(exactly = 1) { collection.distinct<ObjectId>(any(), any<Bson>()) }
    }

    @Test
    fun `find missing ids returns empty and avoids database for empty input`() = runTest {
        assertEquals(emptyList(), ModpackQueryService.findMissingIds(emptyList()))
        verify(exactly = 0) { collection.distinct<ObjectId>(any(), any<Bson>()) }
    }

    @Test
    fun `find missing ids accepts exactly 512 entries`() = runTest {
        val ids = List(512) { ObjectId() }
        val distinctFlow = mockk<DistinctFlow<ObjectId>>()
        every { collection.distinct<ObjectId>(any(), any<Bson>()) } returns distinctFlow
        coEvery { distinctFlow.collect(any()) } coAnswers { }

        assertEquals(ids, ModpackQueryService.findMissingIds(ids))
        verify(exactly = 1) { collection.distinct<ObjectId>(any(), any<Bson>()) }
    }

    @Test
    fun `find missing ids rejects more than 512 before database access`() = runTest {
        val id = ObjectId()
        val ids = List(513) { id }

        assertFailsWith<ParamError> { ModpackQueryService.findMissingIds(ids) }
        verify(exactly = 0) { collection.distinct<ObjectId>(any(), any<Bson>()) }
    }

    @Test
    fun `search parses filters pagination and reports count`() = runTest {
        val call = mockk<ApplicationCall>(relaxed = true)
        every { call.parameters } returns Parameters.build {
            append("q", "magic")
            append("category", "TECH")
            append("mcVer", "1.21.1")
            append("sort", "POPULAR")
            append("limit", "2")
            append("offset", "3")
        }
        val pipeline = stubListing()
        coEvery { collection.countDocuments(any<Bson>(), any<CountOptions>()) } returns 5L

        val result = ModpackService.search(call)
        assertEquals(5, result.total)
        assertEquals(3, result.offset)
        assertEquals(2, result.limit)
        assertTrue(result.items.isEmpty())
        val stages = pipeline.captured
        assertTrue(stages.first().toString().contains("TECH"))
        assertTrue(stages.first().toString().contains("V211"))
        assertEquals(BsonDocument.parse("{\$sort: {playCount:-1, _id:1}}"), stages[2].toBsonDocument())
        assertEquals(BsonDocument.parse("{\$skip:3}"), stages[3].toBsonDocument())
        assertEquals(BsonDocument.parse("{\$limit:2}"), stages[4].toBsonDocument())
    }

    @Test
    fun `recent searches and simple lists slice versions before sorting and pagination`() = runTest {
        val pipeline = stubListing()
        val call = mockk<ApplicationCall>(relaxed = true)
        every { call.parameters } returns Parameters.build { append("sort", "UPDATED") }
        coEvery { collection.countDocuments(any<Bson>(), any<CountOptions>()) } returns 0L
        ModpackService.search(call)
        val stages = pipeline.captured.drop(1).map { it.toBsonDocument() }
        val projection = stages[0].getDocument("\$set")
        assertTrue(projection.getDocument("versions").containsKey("\$concatArrays"))
        assertEquals(BsonDocument.parse("{\$arrayElemAt:['\$versions.time',-1]}"), projection["lastUploadTime"])
        assertEquals(BsonDocument.parse("{\$sort:{lastUploadTime:-1,_id:1}}"), stages[1])
        assertEquals(listOf("\$set", "\$sort", "\$skip", "\$limit"), stages.map { it.firstKey })
        ModpackService.listSimple()
        assertEquals(stages.take(2), pipeline.captured.drop(1).map { it.toBsonDocument() })
    }

    @Test
    fun `search rejects invalid category before database access`() = runTest {
        val call = mockk<ApplicationCall>(relaxed = true)
        every { call.parameters } returns Parameters.build { append("category", "NOPE") }
        assertFailsWith<Exception> { ModpackService.search(call) }
        coVerify(exactly = 0) { collection.countDocuments(any<Bson>()) }
    }

    @Test
    fun `list all and simple use empty results without author lookups`() = runTest {
        stubListing()
        assertTrue(ModpackService.listAll().isEmpty())
        assertTrue(ModpackService.listSimple(hasIconOnly = true).isEmpty())
    }

    private fun stubListing(): io.mockk.CapturingSlot<List<Bson>> {
        val pipeline = slot<List<Bson>>()
        val flow = mockk<AggregateFlow<Modpack>>()
        every { collection.aggregate(capture(pipeline), Modpack::class.java) } returns flow
        coEvery { flow.collect(any()) } coAnswers { }
        return pipeline
    }

    private fun stubFind(items: List<Modpack>) {
        val flow = mockk<FindFlow<Modpack>>()
        every { collection.find(any<Bson>()) } returns flow
        coEvery { flow.collect(any()) } coAnswers {
            val collector = firstArg<FlowCollector<Modpack>>()
            items.forEach { collector.emit(it) }
        }
    }
}

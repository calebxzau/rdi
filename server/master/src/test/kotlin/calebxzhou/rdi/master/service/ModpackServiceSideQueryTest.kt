package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.model.*
import calebxzhou.rdi.master.exception.ParamError
import calebxzhou.rdi.master.service.modpack.ModpackSideQueryService
import calebxzau.rdi.server.infra.productionMongoCodecRegistry
import com.mongodb.kotlin.client.coroutine.MongoClient
import kotlinx.coroutines.runBlocking
import org.bson.Document
import org.bson.types.ObjectId
import org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable
import kotlin.test.*
import kotlin.time.measureTime

class ModpackServiceSideQueryTest {
    private val exact = ModSideQuery.Key("mr", "p", "f", hash = "h")
    private val project = ModSideQuery.Key("mr", "p")
    private val slug = ModSideQuery.Key("mr", slug = "demo")

    @Test
    fun latestValidVotePerPackAndLevel() {
        val votes = ModpackSideQueryService.Votes(listOf(exact, project, slug))
        fun row(side: String, file: String = "f") = Document("platform", "mr")
            .append("projectId", "p").append("fileId", file).append("hash", "h")
            .append("side", side).append("slug", "demo")
        val versions = List(100) { listOf(row("SERVER")) } + listOf(
            listOf(row("BOTH")), listOf(row("CLIENT", "other")),
            listOf(row("UNKNOWN"), row("SERVER").append("platform", "cf"),
                row("SERVER").append("clientOnlyOverride", true), row("SERVER").append("clientOverrideReplaced", true))
        )
        votes.add(Document("matches", versions))
        votes.add(Document("matches", listOf(listOf(row("CLIENT")))))
        assertEquals(ModSideCounts(1, 0, 1), votes.result(exact))
        assertEquals(ModSideCounts(2, 0, 0), votes.result(project))
        assertEquals(votes.result(project), votes.result(slug))
    }

    @Test
    fun malformedKeysAndLimits() = runBlocking {
        suspend fun query(keys: List<ModSideQuery.Key>) =
            ModpackSideQueryService.query(ModSideQuery(McVersion.V201, ModLoader.forge, keys))
        assertEquals(emptyList(), query(emptyList()))
        assertFailsWith<ParamError> { query(List(513) { exact }) }
        for (invalid in listOf(exact.copy(platform = "other"), exact.copy(projectId = null), project.copy(hash = "h"), slug.copy(slug = " "))) {
            assertFailsWith<ParamError> { query(listOf(invalid)) }
        }
    }

    @Test
    @EnabledIfEnvironmentVariable(named = "RDI_SIDE_TEST_LOCAL_MONGO", matches = "1")
    fun localAggregation() = runBlocking {
        MongoClient.create("mongodb://127.0.0.1:27017/?serverSelectionTimeoutMS=3000").use { mongo ->
            val db = mongo.getDatabase("side_test_${ObjectId().toHexString()}").withCodecRegistry(productionMongoCodecRegistry())
            val collection = db.getCollection<Modpack>("modpack")
            ModpackService.testDbcl = collection
            try {
                fun pack(loader: ModLoader = ModLoader.forge, mc: McVersion = McVersion.V201): Modpack {
                    val p = Modpack(name = "pack", authorId = ObjectId(), modloader = loader, mcVer = mc)
                    val mods = (0 until 300).map { ModpackServiceTestFixtures.mod("mod$it") }.toMutableList()
                    mods.add(Mod("mr", "p", "Demo", "f", "h", Mod.Side.CLIENT))
                    p.versions += ModpackServiceTestFixtures.version(p, mods = mods)
                    p.versions += ModpackServiceTestFixtures.version(p, status = Modpack.Status.FAIL,
                        mods = mutableListOf(mods.last().copy(side = Mod.Side.BOTH)))
                    return p
                }
                collection.insertMany(List(10) { pack() } + pack(ModLoader.Fabric) + pack(mc = McVersion.V211))
                val request = ModSideQuery(McVersion.V201, ModLoader.forge, listOf(exact, exact.copy(platform = "cf"),
                    exact, slug, exact.copy(hash = "other"), exact.copy(projectId = "mismatch", slug = "demo"),
                    slug.copy(fileId = "f"), slug.copy(fileId = "other", hash = "h")))
                val result = ModpackSideQueryService.query(request)
                val count = ModSideCounts(10, 0, 0)
                assertEquals(listOf(ModSideResult(count, count), null, ModSideResult(count, count),
                    ModSideResult(slug = count), ModSideResult(project = count), null,
                    ModSideResult(file = count, slug = count), ModSideResult(slug = count)), result)
                assertEquals(1, ModpackSideQueryService.query(request.copy(modLoader = ModLoader.Fabric)).first()?.file?.client)
                val batch = request.copy(mods = (0 until 300).map { ModSideQuery.Key("mr", "project-mod$it", "file-mod$it") })
                val samples = List(20) { measureTime { assertTrue(ModpackSideQueryService.query(batch).all { it?.file == ModSideCounts(0, 0, 10) }) } }
                println("300 mods, 10 packs, p95=${samples.sorted()[18]}")
            } finally {
                ModpackService.testDbcl = null
                db.drop()
            }
        }
    }
}

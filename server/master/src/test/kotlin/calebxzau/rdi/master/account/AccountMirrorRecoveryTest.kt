package calebxzau.rdi.master.account

import calebxzau.rdi.server.account.AccountMirrorService
import calebxzau.rdi.server.account.AccountRecord
import calebxzau.rdi.server.account.PgAccountRepo
import calebxzhou.rdi.common.model.RAccount
import calebxzhou.rdi.master.PostgresConfig
import calebxzhou.rdi.master.infra.postgres.DatabaseProvider
import com.mongodb.kotlin.client.coroutine.MongoClient
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.runBlocking
import org.bson.Document
import org.bson.types.ObjectId
import org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable
import java.sql.DriverManager
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class AccountMirrorRecoveryTest {
    @Test
    @EnabledIfEnvironmentVariable(named = "RDI_MIRROR_TEST_PORT", matches = "[0-9]+")
    fun recoversQueuedChangesAndRepairsDriftWithoutOverwritingAnotherPlayer() = runBlocking {
        val port = System.getenv("RDI_MIRROR_TEST_PORT").toInt()
        val password = requireNotNull(System.getenv("RDI_MIRROR_TEST_PASSWORD"))
        val url = "jdbc:postgresql://127.0.0.1:$port"
        val name = "mirror_test_${ObjectId().toHexString()}"
        val config = PostgresConfig("$url/$name", "postgres", password, 2)
        val repo = PgAccountRepo()
        val player = RAccount(ObjectId(), "player", "123456", "1234567")
        val changed = player.copy(name = "changed", pwd = "654321")
        MongoClient.create("mongodb://127.0.0.1:27017/?serverSelectionTimeoutMS=3000").use { mongo ->
            val jobs = mongo.getDatabase(name).getCollection<Document>("account_mirror_pending")
            DriverManager.getConnection("$url/postgres", "postgres", password).use { admin ->
                var created = false
                try {
                    DatabaseProvider(config).use { db ->
                        fun service() = AccountMirrorService(db, repo) { jobs }
                        val first = service()
                        first.ensureQueueIndex()
                        first.enqueue(player._id).getOrThrow()
                        // The target does not exist yet. Startup and durable writes still work.
                        assertTrue(runCatching { db.checkReady() }.isFailure)
                        admin.createStatement().use { it.execute("CREATE DATABASE $name") }
                        created = true
                        db.checkReady()
                        val restarted = service()
                        restarted.retryPending {
                            restarted.enqueue(it).getOrThrow()
                            player
                        }
                        assertEquals(1L, jobs.countDocuments())
                        restarted.retryPending { changed }
                        assertEquals(0L, jobs.countDocuments())
                        assertEquals(AccountRecord.from(changed), db.transaction { repo.findById(player.uuid) })
                        val other = RAccount(ObjectId(), "other", "123456", "7654321")
                        val summary = restarted.scan(flowOf(player, other, player.copy(qq = other.qq))).getOrThrow()
                        assertEquals(1, summary.updated)
                        assertEquals(1, summary.inserted)
                        assertEquals(1, summary.conflicts)
                        assertEquals(AccountRecord.from(player), db.transaction { repo.findById(player.uuid) })
                        assertEquals(AccountRecord.from(other), db.transaction { repo.findById(other.uuid) })
                    }
                } finally {
                    if (created) admin.createStatement().use { it.execute("DROP DATABASE $name") }
                    mongo.getDatabase(name).drop()
                }
            }
        }
    }
}

package calebxzau.rdi.server.service.baseworld

import calebxzhou.rdi.common.model.RAccount
import calebxzhou.rdi.master.PostgresConfig
import calebxzhou.rdi.master.infra.postgres.DatabaseProvider
import calebxzau.rdi.server.account.PgAccountRepo
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.Dispatchers
import org.testcontainers.junit.jupiter.Container
import org.testcontainers.junit.jupiter.Testcontainers
import org.testcontainers.postgresql.PostgreSQLContainer
import java.util.UUID
import java.sql.DriverManager
import org.bson.types.ObjectId
import calebxzau.rdi.server.account.AccountPrincipal
import calebxzau.rdi.server.account.TestAccountJwt
import calebxzau.rdi.common.util.uuid7j
import java.nio.file.Files
import org.flywaydb.core.Flyway
import kotlin.test.assertFailsWith
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

@Testcontainers
class BaseWorldServiceIntegrationTest {
    private lateinit var database: DatabaseProvider
    private val accounts = PgAccountRepo()
    private val repository = PgBaseWorldRepo()
    private lateinit var service: BaseWorldService
    private val root = Files.createTempDirectory("baseworld-restricted").toFile()
    private val ownerIds = mutableMapOf<UUID, ObjectId>()

    @BeforeTest
    fun setUp() {
        database = DatabaseProvider(
            PostgresConfig(
                jdbcUrl = postgres.jdbcUrl,
                username = "master_test",
                password = "master_test",
                maximumPoolSize = 4,
            )
        )
        service = BaseWorldService(database, repository, worldDestination = { root.resolve(it.id.toString()) })
    }

    @AfterTest
    fun tearDown() {
        database.close()
        root.deleteRecursively()
    }

    @Test
    fun `create round trips fields and database generates UUIDv7`() = runTest {
        val ownerId = createAccount()

        val created = service.create(
            ownerId,
            "Skyblock",
            "skyblockbuilder:skyblock",
            generatorSettings = null,
            size = 1234, owner = owner(ownerId),
        ).getOrThrow()

        assertEquals(7, created.id.version())
        assertEquals(ownerId, created.ownerId)
        assertEquals("Skyblock", created.name)
        assertEquals("skyblockbuilder:skyblock", created.levelType)
        assertEquals(null, created.generatorSettings)
        assertEquals(1234, created.size)
        assertEquals(created, service.findById(ownerId, created.id).getOrThrow())

        val configured = service.create(
            ownerId,
            "Configured",
            "custom",
            generatorSettings = "{\"seed\":123}",
            size = 5, owner = owner(ownerId),
        ).getOrThrow()
        assertEquals("{\"seed\":123}", configured.generatorSettings)
        assertEquals(configured, service.findById(ownerId, configured.id).getOrThrow())

        val otherOwner = createAccount()
        assertNull(database.transaction { repository.updateSize(otherOwner, created.id, 999) })
        assertEquals(1234, service.findById(ownerId, created.id).getOrThrow()?.size)
        val resized = database.transaction { repository.updateSize(ownerId, created.id, 2048) }
        assertEquals(2048, resized?.size)
        assertEquals(2048, service.findById(ownerId, created.id).getOrThrow()?.size)
    }

    @Test
    fun `find list and delete remain owner scoped`() = runTest {
        val ownerId = createAccount()
        val otherOwnerId = createAccount()
        val first = service.create(ownerId, "First", "normal", null, 1, owner = owner(ownerId)).getOrThrow()
        val second = service.create(ownerId, "Second", "flat", "", 2, owner = owner(ownerId)).getOrThrow()
        val other = service.create(otherOwnerId, "Other", "normal", null, 3, owner = owner(otherOwnerId)).getOrThrow()

        assertNull(service.findById(otherOwnerId, first.id).getOrThrow())
        val worlds = service.listByOwner(ownerId).getOrThrow()
        assertEquals(listOf(second.id, first.id), worlds.map { it.id })
        assertEquals(setOf(first.id, second.id), worlds.map { it.id }.toSet())
        assertEquals("", worlds.single { it.id == second.id }.generatorSettings)
        assertTrue(service.listByOwner(otherOwnerId).getOrThrow().single().id == other.id)

        assertFalse(service.delete(otherOwnerId, first.id).getOrThrow())
        assertTrue(service.findById(ownerId, first.id).getOrThrow() != null)
        assertTrue(service.delete(ownerId, first.id).getOrThrow())
        assertFalse(service.delete(ownerId, first.id).getOrThrow())
        assertNull(service.findById(ownerId, first.id).getOrThrow())
    }

    @Test
    fun `empty owner list and database constraints are surfaced`() = runTest {
        val ownerId = createAccount()
        assertTrue(service.listByOwner(ownerId).getOrThrow().isEmpty())

        assertTrue(
            service.create(UUID.randomUUID(), "Missing owner", "normal", null, 1, owner = owner(ownerId)).isFailure
        )
        assertTrue(service.create(ownerId, "Negative", "normal", null, -1, owner = owner(ownerId)).isFailure)
    }

    @Test
    fun `owner quota is transactional across service instances and deletion frees a slot`() = runTest {
        val ownerId = createAccount()
        service.create(ownerId, "One", "normal", null, 1, owner = owner(ownerId)).getOrThrow()
        service.create(ownerId, "Two", "normal", null, 1, owner = owner(ownerId)).getOrThrow()
        val secondService = BaseWorldService(database, repository, accounts = accounts, worldDestination = { root.resolve(it.id.toString()) })
        val results = listOf(service, secondService).mapIndexed { index, instance ->
            async(Dispatchers.IO) { instance.create(ownerId, "Concurrent$index", "normal", null, index.toLong(), generated = index == 0, owner = owner(ownerId)) }
        }.awaitAll()
        assertEquals(1, results.count { it.isSuccess })
        assertEquals(3, service.listByOwner(ownerId).getOrThrow().size)

        val deleted = service.listByOwner(ownerId).getOrThrow().first()
        assertTrue(service.delete(ownerId, deleted.id).getOrThrow())
        assertTrue(service.create(ownerId, "AfterDelete", "normal", null, 1, owner = owner(ownerId)).isSuccess)
        val otherId = createAccount()
        assertTrue(service.create(otherId, "OtherOwner", "normal", null, 1, owner = owner(otherId)).isSuccess)
    }

    @Test
    fun `restricted role reads both identities without password access`() = runTest {
        val id = createAccount(TestAccountJwt.uuid, TestAccountJwt.oid, "New_1")
        val oldOid = ObjectId("66a000000000000000000001")
        val oldId = createAccount(UUID.fromString("66a00000-0000-0000-0000-000100000000"), oldOid, "Old_1")
        val oid = ownerIds.getValue(id)
        val mapped = database.transaction { accounts.findByIds(listOf(id, oldId)) }
        assertEquals(mapOf(id to oid, oldId to oldOid), mapped.associate { requireNotNull(it.uuid) to it._id })
        assertNull(database.transaction { accounts.findById(UUID.fromString("6b36ec80-c080-4a2b-d500-000100000000")) })
        val profile = database.transaction { accounts.findByLegacyId(oid) }!!
        assertEquals(id, profile.uuid)
        assertEquals("", profile.pwd)
        assertEquals("", profile.qq)
        assertEquals(profile, database.transaction { accounts.findById(id) })
        assertTrue(database.transaction { accounts.matches(AccountPrincipal(id, oid)) })
        assertFalse(database.transaction { accounts.matches(AccountPrincipal(id, ObjectId())) })
        assertEquals("42501", assertFailsWith<java.sql.SQLException> {
            database.transaction { exec("SELECT pwd FROM account") }
        }.sqlState)
        assertEquals("42501", assertFailsWith<java.sql.SQLException> {
            database.transaction { exec("UPDATE account SET name = name") }
        }.sqlState)
        assertFailsWith<IllegalStateException> {
            database.transaction {
                assertEquals(profile, accounts.lockForBaseWorldCreate(id))
                error("Rollback")
            }
        }
        assertTrue(service.create(id, "AfterRollback", "normal", null, 1, owner = owner(id)).isSuccess)
    }

    @Test
    fun `administrator exception requires the stored account and both IDs`() = runTest {
        val adminId = createAccount(name = "davickk")
        val ownerId = createAccount()
        repeat(4) { index ->
            service.create(adminId, "Admin$index", "normal", null, 1, owner = owner(adminId)).getOrThrow()
        }
        repeat(3) { index ->
            service.create(ownerId, "User$index", "normal", null, 1, owner = owner(ownerId)).getOrThrow()
        }
        val forged = owner(ownerId).copy(name = "davickk")
        assertTrue(service.create(ownerId, "Forged", "normal", null, 1, owner = forged).isFailure)
        assertTrue(service.create(adminId, "Other", "normal", null, 1, owner = forged).isFailure)
    }

    private fun owner(id: UUID) = RAccount(ownerIds.getValue(id), "tester", "", "", uuid = id)

    private fun createAccount(
        id: UUID = uuid7j(),
        oid: ObjectId = ObjectId(),
        name: String = "base-world-${id.toString().takeLast(8)}",
    ): UUID {
        ownerIds[id] = oid
        DriverManager.getConnection(postgres.jdbcUrl, postgres.username, postgres.password).use { connection ->
            connection.prepareStatement(
                "INSERT INTO account (id, legacy_oid, name, pwd, qq) VALUES (?, ?, ?, 'testonly', ?)"
            ).use { statement ->
                statement.setObject(1, id)
                statement.setString(2, oid.toHexString())
                statement.setString(3, name)
                statement.setString(4, accountSequence.incrementAndGet().toString())
                statement.executeUpdate()
            }
        }
        return id
    }

    companion object {
        private val accountSequence = AtomicInteger(10000)

        @JvmStatic
        @org.junit.jupiter.api.BeforeAll
        fun setupDatabase() {
            Flyway.configure().dataSource(postgres.jdbcUrl, postgres.username, postgres.password).load().migrate()
            DriverManager.getConnection(postgres.jdbcUrl, postgres.username, postgres.password).use { connection ->
                connection.createStatement().use { sql ->
                    sql.execute("ALTER TABLE account ADD COLUMN legacy_oid varchar(24) NOT NULL UNIQUE")
                    sql.execute("CREATE ROLE master_test LOGIN PASSWORD 'master_test'")
                    sql.execute("GRANT SELECT (id, legacy_oid, name, qq, msid, is_slim, skin, cape) ON account TO master_test")
                    sql.execute("GRANT SELECT, INSERT, UPDATE, DELETE ON base_world TO master_test")
                    sql.execute("GRANT SELECT ON flyway_schema_history TO master_test")
                }
            }
        }

        @Container
        @JvmField
        val postgres = PostgreSQLContainer("postgres:18")
            .withDatabaseName("rdi")
            .withUsername("rdi")
            .withPassword("rdi")
    }
}

package calebxzhou.rdi.master.infra.postgres

import calebxzhou.rdi.master.PostgresConfig
import com.zaxxer.hikari.HikariConfig
import com.zaxxer.hikari.HikariDataSource
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.withContext
import org.flywaydb.core.Flyway
import org.jetbrains.exposed.v1.jdbc.Database
import org.jetbrains.exposed.v1.jdbc.JdbcTransaction
import org.jetbrains.exposed.v1.jdbc.transactions.transaction as exposedTransaction
import java.sql.Connection
import java.util.concurrent.Executors

class DatabaseProvider(private val config: PostgresConfig) : AutoCloseable {
    private val dispatcher = Executors
        .newFixedThreadPool(config.maximumPoolSize)
        .asCoroutineDispatcher()
    private var pool: HikariDataSource? = null
    private var connected: Database? = null
    private var closed = false

    // Never connect on the Ktor startup thread. Publish only a migrated database.
    @Synchronized
    private fun connect(): Database {
        check(!closed)
        connected?.let { return it }
        val dataSource = HikariDataSource(
            HikariConfig().apply {
                jdbcUrl = config.jdbcUrl
                username = config.username
                password = config.password
                maximumPoolSize = config.maximumPoolSize
                connectionTimeout = 3000
                poolName = "rdi-master-postgres"
                transactionIsolation = "TRANSACTION_READ_COMMITTED"
                connectionInitSql = "SET TIME ZONE 'UTC'"
            }
        )
        try {
            Flyway.configure()
                .dataSource(dataSource)
                .locations("classpath:db/migration")
                .load().migrate()
            return Database.connect(dataSource).also {
                pool = dataSource
                connected = it
            }
        } catch (error: Throwable) {
            dataSource.close()
            throw error
        }
    }

    suspend fun checkReady() = transaction { exec("SELECT 1") { check(it.next()) } }

    suspend fun <T> transaction(block: JdbcTransaction.() -> T): T =
        withContext(dispatcher) {
            exposedTransaction(
                db = connect(),
                transactionIsolation = Connection.TRANSACTION_READ_COMMITTED,
                readOnly = false
            ) {
                maxAttempts = 1
                block()
            }
    }

    @Synchronized
    override fun close() {
        closed = true
        dispatcher.close()
        pool?.close()
    }
}

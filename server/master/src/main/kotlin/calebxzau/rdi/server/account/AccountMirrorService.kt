package calebxzau.rdi.server.account

import calebxzau.rdi.common.logging.Loggers
import calebxzhou.rdi.common.model.RAccount
import calebxzhou.rdi.common.util.toUUID
import calebxzhou.rdi.master.infra.postgres.DatabaseProvider
import com.mongodb.client.model.Filters
import com.mongodb.client.model.UpdateOptions
import com.mongodb.client.model.Updates
import com.mongodb.kotlin.client.coroutine.MongoCollection
import java.util.Date
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.Flow
import org.bson.Document
import org.bson.types.ObjectId

data class AccountMirrorScanSummary(
    val inserted: Int,
    val existing: Int,
    val conflicts: Int,
    val failed: Int,
    val updated: Int = 0
)

class AccountMirrorService(
    private val database: DatabaseProvider,
    private val repository: PgAccountRepo,
    queue: () -> MongoCollection<Document>
) {
    private val lgr by Loggers

    private val pending by lazy(queue)

    // The queue contains no account data beyond IDs. A later write replaces the revision, so an older retry cannot clear it.
    suspend fun enqueue(id: ObjectId): Result<Unit> = runCatching {
        pending.updateOne(
            Filters.eq("_id", id),
            Updates.combine(Updates.set("revision", ObjectId()), Updates.set("due", Date())),
            UpdateOptions().upsert(true)
        )
    }

    suspend fun ensureQueueIndex() {
        pending.createIndex(Document("due", 1))
    }

    suspend fun retryPending(load: suspend (ObjectId) -> RAccount?) {
        pending.find(Filters.lte("due", Date())).sort(Document("due", 1)).limit(100).collect { job ->
            val id = job.getObjectId("_id")
            val match = Filters.and(Filters.eq("_id", id), Filters.eq("revision", job.getObjectId("revision")))
            val account = load(id)
            if (account == null) {
                lgr.warn { "Account mirror source missing id=$id" }
                pending.updateOne(match, Updates.set("due", Date(System.currentTimeMillis() + 60000)))
                return@collect
            }
            val success = reconcile(account).fold(
                onSuccess = {
                    if (it is InsertIfMissingResult.CONFLICT) logConflict("retry", account, it)
                    it !is InsertIfMissingResult.CONFLICT
                },
                onFailure = {
                    if (it is CancellationException) throw it
                    logFailure("retry", id, it)
                    database.checkReady() // Stop this batch if the connection was lost.
                    false
                }
            )
            if (success) pending.deleteOne(match)
            else pending.updateOne(match, Updates.set("due", Date(System.currentTimeMillis() + 60000)))
        }
    }

    private suspend fun reconcile(account: RAccount) = runCatching {
        database.transaction { repository.reconcile(AccountRecord.from(account)) }
    }

    suspend fun upsert(account: RAccount): Result<Unit> = runCatching {
        database.transaction {
            repository.upsert(AccountRecord.from(account))
        }
    }

    suspend fun insertIfMissing(account: RAccount): Result<InsertIfMissingResult> = runCatching {
        database.transaction {
            repository.insertIfMissing(AccountRecord.from(account))
        }
    }

    suspend fun scan(accounts: Flow<RAccount>): Result<AccountMirrorScanSummary> = runCatching {
        var inserted = 0
        var existing = 0
        var updated = 0
        var conflicts = 0
        var failed = 0
        accounts.collect { account ->
            val result = reconcile(account)
            result.fold(
                onSuccess = { outcome ->
                    when (outcome) {
                        InsertIfMissingResult.INSERTED -> inserted++
                        InsertIfMissingResult.EXISTING -> existing++
                        InsertIfMissingResult.UPDATED -> updated++
                        is InsertIfMissingResult.CONFLICT -> {
                            conflicts++
                            logConflict("full-scan", account, outcome)
                        }
                    }
                },
                onFailure = { error ->
                    if (error is CancellationException) throw error
                    failed++
                    logFailure("full-scan", account._id, error)
                    if (error is java.sql.SQLException) database.checkReady()
                }
            )
        }
        AccountMirrorScanSummary(inserted, existing, conflicts, failed, updated)
    }

    private fun logConflict(
        source: String,
        account: RAccount,
        conflict: InsertIfMissingResult.CONFLICT
    ) {
        lgr.warn {
            "account mirror conflict source=$source objectId=${account._id} uuid=${account._id.toUUID()} " +
                "conflictField=${conflict.field} conflictingAccountId=${conflict.conflictingAccountId}"
        }
    }

    private fun logFailure(source: String, accountId: ObjectId, error: Throwable) {
        lgr.error(error) {
            "account mirror failed source=$source objectId=$accountId uuid=${accountId.toUUID()}"
        }
    }
}

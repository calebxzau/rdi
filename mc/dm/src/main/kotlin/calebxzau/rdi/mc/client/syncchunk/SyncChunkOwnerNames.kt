package calebxzau.rdi.mc.client.syncchunk

import org.slf4j.LoggerFactory
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * Names of sync chunk owners that the server cannot name itself (not online, not in its user cache).
 * [fetch] blocks on the network, so it runs on [executor], never on the caller's thread. A lookup waits
 * at most [timeoutMillis]; one request per owner is in flight at a time, names found are kept, and an
 * owner whose name could not be fetched is not asked again for [failureRetryMillis].
 */
internal class SyncChunkOwnerNames(
    private val executor: Executor = Executors.newVirtualThreadPerTaskExecutor(),
    private val clock: () -> Long = System::currentTimeMillis,
    private val timeoutMillis: Long = 8_000L,
    private val failureRetryMillis: Long = 5 * 60_000L,
) {
    private val logger = LoggerFactory.getLogger(SyncChunkOwnerNames::class.java)
    private val known = ConcurrentHashMap<UUID, String>()
    private val failedAt = ConcurrentHashMap<UUID, Long>()
    private val inFlight = ConcurrentHashMap<UUID, CompletableFuture<String?>>()

    /** Completes with the names found within the time limit; owners left out show as their UUID. */
    fun lookup(ids: Collection<UUID>, fetch: (UUID) -> Result<String>): CompletableFuture<Map<UUID, String>> {
        val now = clock()
        val found = HashMap<UUID, String>()
        val pending = HashMap<UUID, CompletableFuture<String?>>()
        for (id in ids.distinct()) {
            val name = known[id]
            when {
                name != null -> found[id] = name
                failedAt[id]?.let { now - it < failureRetryMillis } == true -> {}
                // A finished future stays in the map; it is replaced rather than removed, so a request
                // that finishes before it is stored cannot leave a stale entry behind.
                else -> pending[id] = inFlight.compute(id) { _, running -> running?.takeUnless { it.isDone } ?: start(id, fetch) }!!
            }
        }
        if (pending.isEmpty()) return CompletableFuture.completedFuture(found)
        // Copies, so that the time limit of this page does not cut short a request others share.
        val limited = pending.mapValues { (_, future) -> future.copy().completeOnTimeout(null, timeoutMillis, TimeUnit.MILLISECONDS) }
        return CompletableFuture.allOf(*limited.values.toTypedArray()).thenApply {
            limited.forEach { (id, future) -> future.getNow(null)?.let { found[id] = it } }
            found
        }
    }

    private fun start(id: UUID, fetch: (UUID) -> Result<String>): CompletableFuture<String?> =
        CompletableFuture.supplyAsync({
            // A fetch that throws counts as a failed one, so that it cannot fail the whole page.
            val result = try {
                fetch(id)
            } catch (error: Exception) {
                Result.failure(error)
            }
            result.fold(
                onSuccess = { name ->
                    known[id] = name
                    failedAt.remove(id)
                    name
                },
                onFailure = { error ->
                    logger.warn("Cannot look up the name of sync chunk owner {}", id, error)
                    failedAt[id] = clock()
                    null
                },
            )
        }, executor)
}

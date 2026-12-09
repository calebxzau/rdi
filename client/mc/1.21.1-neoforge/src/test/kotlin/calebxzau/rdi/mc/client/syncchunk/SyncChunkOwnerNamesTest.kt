package calebxzau.rdi.mc.client.syncchunk

import java.io.IOException
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

class SyncChunkOwnerNamesTest {
    private val owner = UUID.fromString("68fdb0c1-c7cb-3124-e689-ebe500000000")
    private val executor = Executors.newVirtualThreadPerTaskExecutor()

    @Test
    fun aNameIsFetchedOffTheCallingThreadAndKept(): Unit {
        val names = SyncChunkOwnerNames(executor)
        val caller = Thread.currentThread()
        val calls = AtomicInteger()
        val fetch = { _: UUID ->
            assertNotEquals(caller, Thread.currentThread())
            calls.incrementAndGet()
            Result.success("davickk")
        }

        assertEquals(mapOf(owner to "davickk"), names.lookup(listOf(owner), fetch).get(5, TimeUnit.SECONDS))
        assertEquals(mapOf(owner to "davickk"), names.lookup(listOf(owner), fetch).get(5, TimeUnit.SECONDS))
        assertEquals(1, calls.get())
    }

    @Test
    fun aFailedOwnerIsNotAskedAgainUntilTheRetryTime(): Unit {
        val now = AtomicLong(1_000L)
        val names = SyncChunkOwnerNames(executor, clock = now::get, failureRetryMillis = 60_000L)
        val calls = AtomicInteger()
        val failing = { _: UUID -> calls.incrementAndGet(); Result.failure<String>(IOException("master unreachable")) }

        assertEquals(emptyMap(), names.lookup(listOf(owner), failing).get(5, TimeUnit.SECONDS))
        now.addAndGet(59_000L)
        assertEquals(emptyMap(), names.lookup(listOf(owner), failing).get(5, TimeUnit.SECONDS))
        assertEquals(1, calls.get())

        now.addAndGet(1_000L)
        assertEquals(mapOf(owner to "davickk"), names.lookup(listOf(owner)) { Result.success("davickk") }.get(5, TimeUnit.SECONDS))
    }

    @Test
    fun aFetchThatThrowsCountsAsFailed(): Unit {
        val names = SyncChunkOwnerNames(executor)
        val other = UUID.fromString("69f34f02-b8d1-b4db-e9de-a74e00000000")
        val fetch = { id: UUID -> if (id == owner) throw IllegalStateException("bad profile") else Result.success("28257") }

        assertEquals(mapOf(other to "28257"), names.lookup(listOf(owner, other), fetch).get(5, TimeUnit.SECONDS))
    }

    @Test
    fun aSlowFetchIsCutOffButStillRemembered(): Unit {
        val names = SyncChunkOwnerNames(executor, timeoutMillis = 200L)
        val release = CountDownLatch(1)
        val fetched = CountDownLatch(1)
        val slow = { _: UUID ->
            release.await()
            Result.success("davickk").also { fetched.countDown() }
        }

        val started = System.nanoTime()
        assertEquals(emptyMap(), names.lookup(listOf(owner), slow).get(5, TimeUnit.SECONDS))
        assertTrue(TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - started) < 3_000L)

        release.countDown()
        assertTrue(fetched.await(5, TimeUnit.SECONDS))
        val again = names.lookup(listOf(owner)) { error("not asked again") }.get(5, TimeUnit.SECONDS)
        assertEquals(mapOf(owner to "davickk"), again)
    }

    @Test
    fun lookupsOfTheSameOwnerShareOneRequest(): Unit {
        val names = SyncChunkOwnerNames(executor)
        val release = CountDownLatch(1)
        val calls = AtomicInteger()
        val fetch = { _: UUID ->
            calls.incrementAndGet()
            release.await()
            Result.success("davickk")
        }

        val first = names.lookup(listOf(owner), fetch)
        val second = names.lookup(listOf(owner, owner), fetch)
        release.countDown()

        assertEquals(mapOf(owner to "davickk"), first.get(5, TimeUnit.SECONDS))
        assertEquals(mapOf(owner to "davickk"), second.get(5, TimeUnit.SECONDS))
        assertEquals(1, calls.get())
    }
}

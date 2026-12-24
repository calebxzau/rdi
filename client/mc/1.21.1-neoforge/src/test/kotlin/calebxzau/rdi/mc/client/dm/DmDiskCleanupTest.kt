package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.dm.v3.Manifest
import calebxzau.rdi.mc.client.dm.v3.Records
import calebxzau.rdi.mc.client.dm.v3.deleteTree
import net.minecraft.util.DirectoryLock
import java.net.URI
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardOpenOption.WRITE
import kotlin.test.*

class DmDiskCleanupTest {
    private val config = DmConfig(URI("https://example.test/"))
    private val account = newCycle()

    private fun sandbox(run: (DmWorldCache) -> Unit) {
        val game = Files.createTempDirectory("dm-cleanup")
        try {
            val cache = DmWorldCache(game, newCycle(), config, account)
            Files.createDirectories(cache.world)
            cache.access { pool ->
                val base = Manifest(cache.hostId, 1u, newCycle(), Records())
                pool.publish(base)
                cache.session.open(base.version())
            }
            run(cache)
        } finally {
            deleteTree(game)
        }
    }

    private fun sweep(cache: DmWorldCache) = DmDiskCleanup.sweep(cache.dm, config, account)

    @Test
    fun onlyIdleManagedWorkspacesAreRemoved() = sandbox { cache ->
        val original = Files.createDirectories(cache.dm.parent.parent.resolve("saves/create-123"))
        val legacy = Files.createDirectories(cache.dm.resolve("create-legacy"))
        val unknown = DmDiskCleanup.create(cache.dm).use {
            it.beforeUpload()
            it.path
        }
        val abandoned = Files.createDirectories(cache.dm.resolve("create-abandoned"))
        Files.copy(unknown.resolve("create.lock"), abandoned.resolve("create.lock"))
        Files.writeString(abandoned.resolve("initial.dmin"), "staging")
        val closed = DmDiskCleanup.create(cache.dm).use { current ->
            sweep(cache)
            assertTrue(Files.exists(current.path))
            assertFalse(Files.exists(abandoned))
            assertTrue(Files.exists(unknown))
            assertTrue(Files.exists(legacy))
            assertTrue(Files.exists(original))
            current.beforeUpload()
            current.installed()
            current.path
        }
        assertFalse(Files.exists(closed))
        assertTrue(Files.exists(cache.world))
        assertTrue(Files.exists(cache.root.resolve("current.bin")))
    }

    @Test
    fun cleanSessionNeedsIdleWorldAndBothLocks() = sandbox { cache ->
        val metadata = cache.directory.resolve("session-meta.json")
        Files.writeString(metadata, Files.readString(metadata).replace("Hosting", "Clean"))
        val pending = Files.createDirectories(cache.directory.resolve("pending-upload"))
        sweep(cache)
        assertTrue(Files.exists(cache.world))
        Files.delete(pending)
        DirectoryLock.create(cache.world).use {
            sweep(cache)
            assertTrue(Files.exists(cache.world))
        }
        fun locked(path: Path) {
            FileChannel.open(path, WRITE).use { channel ->
                channel.lock().use {
                    sweep(cache)
                    assertTrue(Files.exists(cache.world))
                }
            }
        }
        locked(cache.root.resolve("lock"))
        locked(cache.dm.resolve("locks/${cache.hostId}/lock"))
        sweep(cache)
        assertFalse(Files.exists(cache.directory))
        assertTrue(Files.exists(cache.root.resolve("current.bin")))
    }

    @Test
    fun keepsUnconfirmedAndUnreadableSessions() = sandbox { cache ->
        cache.session.failed()
        sweep(cache)
        assertTrue(Files.exists(cache.world))
        Files.writeString(cache.directory.resolve("session-meta.json"), "invalid")
        sweep(cache)
        assertTrue(Files.exists(cache.world))
    }
}

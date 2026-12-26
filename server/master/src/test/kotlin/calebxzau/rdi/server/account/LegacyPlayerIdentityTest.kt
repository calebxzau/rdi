package calebxzau.rdi.server.account

import calebxzhou.rdi.common.model.RAccount
import calebxzhou.rdi.master.service.PlayerService
import calebxzhou.rdi.master.service.host.HostPlayerDataBackupService
import calebxzhou.rdi.master.service.host.HostPresenceService
import calebxzhou.rdi.master.ygg.YggdrasilService.gameProfile
import io.mockk.coEvery
import io.mockk.mockkObject
import io.mockk.unmockkObject
import kotlinx.coroutines.runBlocking
import org.bson.types.ObjectId
import java.nio.file.Files
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals

class LegacyPlayerIdentityTest {
    private val old = RAccount(ObjectId("66a000000000000000000001"), "Old_1", "", "",
        uuid = UUID.fromString("66a00000-0000-0000-0000-000100000000"))
    private val new = RAccount(TestAccountJwt.oid, "New_1", "", "", uuid = TestAccountJwt.uuid)

    @Test
    fun `unknown samples do not remove known players from the host`() = runBlocking {
        val unknown = UUID.fromString("6b36ec80-c080-4a2b-d500-000100000000")
        mockkObject(PlayerService)
        try {
            coEvery { PlayerService.getByUuids(listOf(new.uuid!!, unknown, old.uuid!!)) } returns listOf(old, new)
            val ids = HostPresenceService.resolveOnlinePlayers(listOf(new.uuid.toString(), "bad", unknown.toString(), old.uuid.toString()))
            assertEquals(listOf(new._id, old._id), ids)
        } finally {
            unmockkObject(PlayerService)
        }
    }

    @Test
    fun `game profiles and backups use the stored UUID and legacy directory`() {
        val root = Files.createTempDirectory("legacy-player").toFile()
        try {
            val level = root.resolve("level")
            val playerData = level.resolve("playerdata").apply { mkdirs() }
            val backups = root.resolve("backups")
            playerData.resolve("6b36ec80-c080-4a2b-d500-000100000000.dat").writeText("wrong player")
            for (account in listOf(old, new)) {
                val uuid = requireNotNull(account.uuid)
                assertEquals(uuid.toString().replace("-", ""), account.gameProfile.id)
                playerData.resolve("$uuid.dat").writeText(account.name)
                HostPlayerDataBackupService.backupPlayerData(ObjectId(), account._id, uuid, level, backups).getOrThrow()
                val saved = backups.resolve("playerdata/${account._id}").listFiles()!!.single()
                assertEquals(account.name, saved.readText())
            }
        } finally {
            root.deleteRecursively()
        }
    }
}

package calebxzhou.rdi.master.service.host

import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.model.*
import calebxzhou.rdi.master.service.modpack.ManagedKotlin
import org.bson.types.ObjectId
import kotlin.test.*

class HostControlServiceTest {
    private val pack = Modpack(name = "pack", authorId = ObjectId(), modloader = ModLoader.forge, mcVer = McVersion.V201)
    private val old = Mod("cf", "351264", "renamed", "1", "123", Mod.Side.CLIENT)
    private val other = Mod("mr", "other", "kotlin-for-forge-addon", "1", "123")

    @Test
    fun replacesBothPlatformsAndPreservesUnrelatedMods() {
        val target = ManagedKotlin.target(pack.mcVer, pack.modloader)!!
        val result = ManagedKotlin.normalize(pack, listOf(old, other, target.copy(side = Mod.Side.CLIENT)))
        assertEquals(listOf(other, target), result)
        assertEquals(result, ManagedKotlin.normalize(pack, result))
        assertEquals(Mod.Side.BOTH, target.side)
        assertEquals("mgARHmaN", target.fileId)
        assertEquals(listOf(target), ManagedKotlin.normalize(pack, emptyList()))
        assertEquals("9ZlVvei8", ManagedKotlin.target(McVersion.V211, ModLoader.neoforge)?.fileId)
        val fabric = Modpack(name = "Fabric", authorId = ObjectId(), modloader = ModLoader.Fabric, mcVer = McVersion.V201)
        val flk = ManagedKotlin.target(McVersion.V201, ModLoader.Fabric)!!
        assertEquals("fabric-language-kotlin", flk.slug)
        assertEquals(listOf(other, flk), ManagedKotlin.normalize(fabric, listOf(other, old, flk.copy(side = Mod.Side.CLIENT))))
        assertFailsWith<RequestError> { ManagedKotlin.rejectChanges(fabric, listOf(flk)) }
        assertNull(ManagedKotlin.target(McVersion.V071, ModLoader.forge))
    }

    @Test
    fun rejectsManagedChangesOnly() {
        ManagedKotlin.rejectChanges(pack, listOf(other))
        assertFailsWith<RequestError> { ManagedKotlin.rejectChanges(pack, listOf(old)) }
    }
}

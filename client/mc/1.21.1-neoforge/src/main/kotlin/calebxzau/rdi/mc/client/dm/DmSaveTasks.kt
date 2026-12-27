package calebxzau.rdi.mc.client.dm

import calebxzau.rdi.mc.client.mixin.AccessorIOUtilities
import net.minecraft.client.server.IntegratedServer
import java.util.concurrent.CompletableFuture

internal object DmSaveTasks {
    @Suppress("UNUSED_PARAMETER")
    fun pending(server: IntegratedServer): CompletableFuture<Void> =
        AccessorIOUtilities.`rdi$getSaveDataTasks`()
}

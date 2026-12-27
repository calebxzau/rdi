package calebxzau.rdi.mc.client.dm

import net.minecraft.client.server.IntegratedServer
import java.util.concurrent.CompletableFuture

internal object DmSaveTasks {
    // SavedData writes synchronously on 1.20.1. The pending IOWorker generations
    // are the asynchronous boundary for this capture.
    fun pending(server: IntegratedServer): CompletableFuture<Void> =
        checkNotNull(DmStrictCaptureGuard.session(server)).health.pendingWrites()
}

package calebxzau.rdi.mc.client.dm

import net.minecraft.client.Minecraft
import net.minecraft.client.gui.components.toasts.SystemToast
import net.minecraft.network.chat.Component

internal fun showDmWorldSaveFailure(title: Component, description: Component) {
    val client = Minecraft.getInstance()
    client.execute {
        SystemToast.add(client.toasts, SystemToast.SystemToastIds.WORLD_ACCESS_FAILURE, title, description)
    }
}

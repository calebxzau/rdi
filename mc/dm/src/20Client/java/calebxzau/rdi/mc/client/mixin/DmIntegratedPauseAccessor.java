package calebxzau.rdi.mc.client.mixin;

import net.minecraft.client.server.IntegratedServer;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(IntegratedServer.class)
public interface DmIntegratedPauseAccessor {
    @Accessor("paused")
    boolean rdi$isPaused();
}

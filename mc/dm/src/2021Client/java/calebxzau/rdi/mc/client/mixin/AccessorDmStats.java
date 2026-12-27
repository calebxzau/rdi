package calebxzau.rdi.mc.client.mixin;

import net.minecraft.stats.ServerStatsCounter;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Invoker;

@Mixin(ServerStatsCounter.class)
public interface AccessorDmStats {
    @Invoker("toJson")
    String rdi$toJson();
}

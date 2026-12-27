package calebxzau.rdi.mc.client.mixin;

import com.google.gson.Gson;
import java.util.Map;
import net.minecraft.advancements.Advancement;
import net.minecraft.advancements.AdvancementProgress;
import net.minecraft.server.PlayerAdvancements;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(PlayerAdvancements.class)
public interface AccessorDmAdvancements {
    @Accessor("progress")
    Map<Advancement, AdvancementProgress> rdi$progress();

    @Accessor("GSON")
    static Gson rdi$gson() {
        throw new AssertionError("PlayerAdvancements accessor missing");
    }
}

package calebxzau.rdi.mc.client.mixin;

import com.google.gson.Gson;
import com.mojang.serialization.Codec;
import net.minecraft.server.PlayerAdvancements;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;
import org.spongepowered.asm.mixin.gen.Invoker;

@Mixin(PlayerAdvancements.class)
public interface AccessorDmAdvancements {
    @Invoker("asData")
    PlayerAdvancements.Data rdi$asData();

    @Accessor("codec")
    Codec<PlayerAdvancements.Data> rdi$codec();

    @Accessor("GSON")
    static Gson rdi$gson() {
        throw new AssertionError("PlayerAdvancements accessor missing");
    }
}

package calebxzhou.rdi.mc.client.mixin;

import io.netty.channel.Channel;
import net.minecraft.network.Connection;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(Connection.class)
public interface mDmChannel20 {
    @Accessor("channel")
    Channel rdi$channel();
}

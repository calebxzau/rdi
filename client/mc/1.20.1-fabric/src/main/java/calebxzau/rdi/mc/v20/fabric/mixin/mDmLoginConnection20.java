package calebxzau.rdi.mc.v20.fabric.mixin;

import net.minecraft.network.Connection;
import net.minecraft.server.network.ServerLoginPacketListenerImpl;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(ServerLoginPacketListenerImpl.class)
public interface mDmLoginConnection20 {
    @Accessor("connection")
    Connection rdi$connection();
}

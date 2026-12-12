package calebxzhou.rdi.mc.client.mixin;

import net.minecraft.client.multiplayer.ClientHandshakePacketListenerImpl;
import net.minecraft.client.multiplayer.ServerData;
import org.spongepowered.asm.mixin.gen.Accessor;
import org.spongepowered.asm.mixin.Mixin;

@Mixin(ClientHandshakePacketListenerImpl.class)
public interface DmLoginServerAccessor {
    @Accessor("serverData")
    ServerData rdi$getServerData();
}

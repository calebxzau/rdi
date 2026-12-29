package calebxzau.rdi.mc.client.mixin;

import calebxzau.rdi.mc.client.dm.DmJoinResolution;
import net.minecraft.client.multiplayer.resolver.ServerAddress;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Unique;

@Mixin(ServerAddress.class)
public abstract class mDmJoinAddress implements DmJoinResolution {
    @Unique private volatile boolean rdi$dnsFailure;

    @Override
    public boolean getDnsFailure() {
        return rdi$dnsFailure;
    }

    @Override
    public void setDnsFailure(boolean failed) {
        rdi$dnsFailure = failed;
    }
}

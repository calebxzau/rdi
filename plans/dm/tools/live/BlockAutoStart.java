package ipcprobe.mixin;

import calebxzau.rdi.mc.client.dm.DmHostService;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(DmHostService.class)
public class BlockAutoStart {
    @Inject(method="autoStartIfAssociated", at=@At("HEAD"), cancellable=true)
    private void preventHosting(CallbackInfo ci) {
        if ("takeover".equals(System.getProperty("probe.role"))) {
            System.out.println("IPC_PROBE blocked automatic hosting");
            ci.cancel();
        }
    }
}

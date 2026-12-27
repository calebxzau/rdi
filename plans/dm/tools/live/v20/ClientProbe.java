package ipcprobe.mixin;

import ipcprobe.WorldProbe;
import net.minecraft.client.Minecraft;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Minecraft.class)
public abstract class ClientProbe {
    @Unique private Class<?> probe$screen;

    @Inject(method = "tick", at = @At("RETURN"))
    private void probe$tick(CallbackInfo ci) throws java.io.IOException {
        var screen = ((Minecraft) (Object) this).screen;
        Class<?> current = screen == null ? null : screen.getClass();
        if (probe$screen != current) {
            probe$screen = current;
            java.nio.file.Files.writeString(java.nio.file.Path.of("screens.log"),
                    java.time.Instant.now() + " " + (current == null ? "game" : current.getName()) + "\n",
                    java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND);
        }
        WorldProbe.onTick();
    }
}

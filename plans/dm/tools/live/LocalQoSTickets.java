package ipcprobe.mixin;

import java.net.URI;
import java.security.KeyFactory;
import java.security.PublicKey;
import java.security.spec.X509EncodedKeySpec;
import java.util.Base64;
import java.util.HexFormat;
import java.util.List;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/** Only the isolated QoS fixture uses a temporary issuer with the HTTPS service policy. */
@Mixin(targets = "calebxzau.rdi.mc.client.dm.DmJoinGate", remap = false)
public class LocalQoSTickets {
    @Inject(method = "loadKeys", at = @At("RETURN"), cancellable = true)
    private void localKeys(CallbackInfoReturnable<List<PublicKey>> result) throws Exception {
        URI origin = URI.create(System.getProperty("rdi.dm.server"));
        if (!"https".equals(origin.getScheme()) || !"127.0.0.2".equals(origin.getHost())) {
            throw new IllegalStateException("Expected a loopback QoS origin");
        }
        byte[] raw = Base64.getDecoder().decode(System.getProperty("probe.qosPublicKey"));
        if (raw.length != 32) throw new IllegalArgumentException("Invalid fixture key");
        byte[] header = HexFormat.of().parseHex("302a300506032b6570032100");
        byte[] der = java.util.Arrays.copyOf(header, header.length + raw.length);
        System.arraycopy(raw, 0, der, header.length, raw.length);
        result.setReturnValue(List.of(KeyFactory.getInstance("Ed25519").generatePublic(new X509EncodedKeySpec(der))));
    }
}

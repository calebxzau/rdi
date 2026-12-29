package ipcprobe.mixin;

import calebxzau.rdi.mc.client.dm.DmCapturedRegions;
import calebxzau.rdi.mc.client.dm.DmFrozenCaptureKt;
import calebxzau.rdi.mc.client.dm.DmSaveHealthTracker;
import calebxzau.rdi.mc.client.dm.DmTickCapture;
import calebxzau.rdi.mc.client.dm.DmWorldBuilder;
import calebxzau.rdi.mc.client.dm.DmWorldBuilderKt;
import calebxzau.rdi.mc.client.dm.DmWorldDataCapture;
import calebxzau.rdi.mc.client.dm.v3.Envelope;
import calebxzau.rdi.mc.client.dm.v3.Key;
import calebxzau.rdi.mc.client.dm.v3.Manifest;
import calebxzau.rdi.mc.client.dm.v3.Records;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.Map;
import java.util.Set;
import kotlin.Unit;
import kotlin.jvm.functions.Function0;
import kotlin.jvm.functions.Function1;
import org.spongepowered.asm.mixin.Final;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.Unique;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;
import org.spongepowered.asm.mixin.injection.callback.LocalCapture;

import static java.nio.file.LinkOption.NOFOLLOW_LINKS;
import static java.nio.file.StandardCopyOption.ATOMIC_MOVE;
import static java.nio.file.StandardOpenOption.CREATE_NEW;
import static java.nio.file.StandardOpenOption.WRITE;

/** Private live fixture. Each builder instance owns one operation from capture through archive write. */
@Mixin(value = DmWorldBuilder.class, remap = false)
public abstract class CaptureProbe {
    @Shadow @Final private Manifest base;
    @Shadow @Final private DmCapturedRegions chunks;
    @Shadow @Final private Function0<Unit> active;
    @Unique private Path probe$operation;

    // The local slots before ArrayList.clear are old, occupiedSlots, world and capture.
    // The private world copy is complete and the original change list still contains every raw slot.
    @Inject(method = "capture", at = @At(value = "INVOKE", target = "Ljava/util/ArrayList;clear()V"),
            locals = LocalCapture.CAPTURE_FAILHARD, require = 1, allow = 1)
    private void probe$freeze(Path root, Set<?> keep, DmTickCapture tick, Map<?, ?> confirmed,
                              DmSaveHealthTracker health, CallbackInfo callback, Records old,
                              Map<?, ?> occupiedSlots, Path world, DmWorldDataCapture.Capture capture) {
        if (!Boolean.getBoolean("probe.capture")) return;
        probe$operation = null;
        try {
            var id = DmWorldBuilderKt.newCycle();
            var captures = Files.createDirectories(Path.of("captures").toAbsolutePath().normalize());
            if (!Files.isDirectory(captures, NOFOLLOW_LINKS)) throw new IOException("invalid capture directory");
            var directory = Files.createDirectory(captures.resolve(id.toString()));
            var incoming = Files.createDirectory(directory.resolve("incoming"));
            var batches = Files.createDirectory(directory.resolve("batches"));
            if (base != null) Files.write(directory.resolve("base.dmmf"), base.encode(), CREATE_NEW, WRITE);
            int[] sequence = {0};
            var seal = DmFrozenCaptureKt.freezeDmCapture(incoming, id, base, world, capture, chunks,
                    descriptor -> probe$acknowledge(incoming, batches, sequence[0]++, descriptor), active);
            Files.delete(incoming);
            Files.write(directory.resolve("seal.json"), seal, CREATE_NEW, WRITE);
            probe$operation = directory;
        } catch (Exception | LinkageError error) {
            System.err.println("IPC_PROBE capture export failed");
            error.printStackTrace(System.err);
        }
    }

    @Unique
    private static int probe$acknowledge(Path incoming, Path batches, int sequence, byte[] descriptor) {
        try {
            var marker = incoming.resolve(sequence + ".ready");
            if (!Arrays.equals(Files.readAllBytes(marker), descriptor)) {
                throw new IOException("capture marker mismatch");
            }
            var saved = Files.createDirectory(batches.resolve(Integer.toString(sequence)));
            try (var files = Files.newDirectoryStream(incoming, "*.bin")) {
                for (var file : files) {
                    if (!Files.isRegularFile(file, NOFOLLOW_LINKS)) throw new IOException("invalid frozen file");
                    Files.copy(file, saved.resolve(file.getFileName()), NOFOLLOW_LINKS);
                }
            }
            Files.copy(marker, saved.resolve(marker.getFileName()), NOFOLLOW_LINKS);
            return sequence;
        } catch (IOException error) {
            throw new UncheckedIOException(error);
        }
    }

    // Both initial and upload delegate to write. Its return point follows the close of the original stream.
    @Inject(method = "write", at = @At("RETURN"), require = 1, allow = 1)
    private void probe$archive(Path path, Envelope envelope, Function1<Key, byte[]> dictionary,
                               CallbackInfoReturnable<String> callback) {
        var directory = probe$operation;
        if (directory == null || !Boolean.getBoolean("probe.capture")) return;
        probe$operation = null;
        try {
            if (dictionary != null) Files.createFile(directory.resolve("upload-dictionary"));
            var copy = Files.copy(path, directory.resolve("archive.tmp"), NOFOLLOW_LINKS);
            Files.move(copy, directory.resolve("archive.bin"), ATOMIC_MOVE);
            System.out.println("IPC_PROBE capture " + directory.getFileName());
        } catch (IOException error) {
            System.err.println("IPC_PROBE capture archive failed");
            error.printStackTrace(System.err);
        }
    }
}

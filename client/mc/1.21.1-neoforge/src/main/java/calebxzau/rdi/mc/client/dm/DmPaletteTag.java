package calebxzau.rdi.mc.client.dm;

import com.google.common.collect.ForwardingMap;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.Tag;

import java.io.ByteArrayInputStream;
import java.io.DataInputStream;
import java.io.DataOutput;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.util.HashMap;
import java.util.Map;

/**
 * One fresh view per save. Any map access exposes mutable NBT (even a getter may
 * return an array), so it permanently retires the byte shortcut for this view.
 */
final class DmPaletteTag extends CompoundTag {
    private final Contents contents;

    DmPaletteTag(byte[] encoded) {
        this(new Contents(encoded));
    }

    private DmPaletteTag(Contents contents) {
        super(contents);
        this.contents = contents;
    }

    @Override
    public void write(DataOutput output) throws IOException {
        byte[] bytes = contents.encoded;
        if (bytes == null) {
            super.write(output);
        } else {
            // NbtIo.writeUnnamedTag includes the root type and a two-byte empty
            // name. The enclosing tag already wrote this child's type and name.
            output.write(bytes, 3, bytes.length - 3);
        }
    }

    private static final class Contents extends ForwardingMap<String, Tag> {
        private byte[] encoded;
        private Map<String, Tag> decoded;

        Contents(byte[] encoded) {
            this.encoded = encoded;
        }

        @Override
        protected Map<String, Tag> delegate() {
            if (decoded == null) {
                try (var input = new DataInputStream(new ByteArrayInputStream(encoded))) {
                    CompoundTag tag = NbtIo.read(input, NbtAccounter.create(64L << 20));
                    Map<String, Tag> entries = new HashMap<>();
                    for (String key : tag.getAllKeys()) entries.put(key, tag.get(key));
                    decoded = entries;
                    encoded = null;
                } catch (IOException failure) {
                    throw new UncheckedIOException("Invalid prepared DM palette", failure);
                }
            }
            return decoded;
        }
    }
}

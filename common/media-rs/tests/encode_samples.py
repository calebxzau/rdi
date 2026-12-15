from ctypes import CDLL, Structure, POINTER, byref, c_size_t, c_uint, c_int, c_void_p, string_at
from pathlib import Path
import sys


class Buffer(Structure):
    _fields_ = [("data", c_void_p), ("len", c_size_t)]


def encode(library):
    # Separate process so Windows can remove the library after the Java tests.
    dll = CDLL(str(library))
    dll.rdi_buffer_free.argtypes = [POINTER(Buffer)]
    dll.rdi_buffer_free.restype = None

    def write(name, fn, source, *args):
        fn.argtypes = [c_void_p, c_size_t, *([c_uint] * len(args)), POINTER(Buffer)]
        fn.restype = c_int
        result = Buffer()
        code = fn(source, len(source), *args, byref(result))
        if code != 0:
            raise RuntimeError(f"{name} failed ({code})")
        try:
            library.with_name(name).write_bytes(string_at(result.data, result.len))
        finally:
            dll.rdi_buffer_free(byref(result))

    legacy = Path("../../client/mediaproc/src/test/resources/legacy")
    rgba = (legacy / "alpha-gradient-high.rgba").read_bytes()
    write("new.avif", dll.rdi_avif_encode, rgba, 64, 64, 0, 2)
    write("new.ogg", dll.rdi_ogg_transcode, (legacy / "vorbis-tone.ogg").read_bytes())


if __name__ == "__main__":
    encode(Path(sys.argv[1]))

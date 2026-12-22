"""Build the pinned static media libraries for the native Rust host, outside Cargo."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
BUILD = HERE.parent / "build"
CACHE = BUILD / "downloads"


def unpack(url, sha256, root, archive_name=None):
    name = archive_name or url.rsplit("/", 1)[1]
    archive = CACHE / name
    if not archive.exists():
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
            part = Path(tmp) / name
            subprocess.run(["curl", "-fLSs", "--retry", "3", "--max-time", "180",
                            "--output", part, url], check=True)
            if hashlib.sha256(part.read_bytes()).hexdigest() != sha256:
                raise ValueError(f"SHA-256 mismatch for {url}")
            part.replace(archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != sha256:
        raise ValueError(f"SHA-256 mismatch for {archive}")
    dest = root / sha256
    if not dest.exists():
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            with tarfile.open(archive) as source:
                source.extractall(tmp, filter="data")
            (Path(tmp) / name.split(".tar.")[0]).rename(dest)
    return dest


def compatible_opusfile(src, out):
    # Old RDI uploads from Lavf62 encode 24 kHz with 20 ms frames, but
    # their first non-final page can be half a frame early on the 48 kHz
    # Ogg timeline. Preserve those samples, without weakening other checks.
    code = (src / "src/opusfile.c").read_text()
    old = """      return OP_EBADTIMESTAMP;
    }
  }
  else{
    /*The first page with completed packets was also the last.*/"""
    if code.count(old) != 1:
        raise RuntimeError("Review first-page compatibility for the new opusfile version")
    fix = """      if(_link->head.input_sample_rate!=24000 || _link->head.pre_skip!=312
       || _link->head.channel_count!=2 || cur_page_gp!=total_duration-480
       || total_duration!=op_count*960 || _link->tags.vendor==NULL
       || strncmp(_link->tags.vendor,"Lavf62.",7)!=0)return OP_EBADTIMESTAMP;
      pcm_start=0;"""
    code = code.replace(old, old.replace("      return OP_EBADTIMESTAMP;", fix))
    target = out / "opusfile.c"
    if not target.exists() or target.read_text() != code:
        target.write_text(code, newline="\n")


def compatible_vorbis(src, out):
    # Lavc62's native Vorbis encoder and the old x86 SIMD decoder use the
    # positive branch for a zero magnitude. Upstream libvorbis and FFmpeg's
    # scalar path disagree on those packets. Keep the exception per link.
    dest = out / ("vorbis-" + src.name[:12])
    if not dest.exists():
        shutil.copytree(src / "lib", dest / "lib")
        shutil.copytree(src / "include", dest / "include")
    edits = {
        "codec_internal.h": ("} codec_setup_info;", "  int lavc62_coupling;\n} codec_setup_info;"),
        "info.c": ("        return(_vorbis_unpack_books(vi,&opb));", """        {
          const char *enc=vorbis_comment_query(vc,"encoder",0);
          codec_setup_info *setup=vi->codec_setup;
          setup->lavc62_coupling=(vi->channels==2 && !strncmp(vc->vendor,"Lavf62.",7)
            && enc && !strncmp(enc,"Lavc62.",7) && strstr(enc," vorbis")!=NULL);
        }
        return(_vorbis_unpack_books(vi,&opb));"""),
        "mapping0.c": ("if(mag>0)", "if(mag>0 || (mag==0 && ci->lavc62_coupling))"),
    }
    for file, (before, after) in edits.items():
        code = (src / "lib" / file).read_text()
        if code.count(before) != 1:
            raise RuntimeError(f"Review Lavc62 compatibility in {file}")
        target = dest / "lib" / file
        patched = code.replace(before, after)
        if target.read_text() != patched:
            target.write_text(patched, newline="\n")
    return dest


def build_dav1d(src, out, host):
    # Meson activates the MSVC environment on Windows. The Meson build
    # directory is keyed by source hash to avoid reusing a different source.
    dest = out / "dav1d"
    build = out / ("meson-" + src.name[:12] + ("-mt" if host.endswith("msvc") else ""))
    setup = ["meson", "setup", build, src, "--buildtype=release", "--default-library=static",
             "--prefix", dest, "--libdir", "lib", "-Denable_tools=false",
             "-Denable_tests=false", "-Dlogging=false"]
    if host.endswith("msvc"):
        # MSVC's conforming preprocessor parses both sides of dav1d's clang-only
        # __has_include_next probe. Supply a fallback only for this dependency.
        header = src / "include/compat/msvc/stdatomic.h"
        probe = "#if defined(__clang__) && __has_include_next(<stdatomic.h>)"
        fallback = "#ifndef __has_include_next\n#define __has_include_next(header) 0\n#endif\n"
        text = header.read_text()
        if probe not in text:
            raise RuntimeError("Review stdatomic.h compatibility for the new dav1d version")
        if fallback not in text:
            header.write_text(text.replace(probe, fallback + probe), newline="\n")
        setup += ["--vsenv", "-Db_vscrt=mt"]
    subprocess.run(setup, check=True)
    subprocess.run(["meson", "compile", "-C", build, "-j", "8"], check=True)
    subprocess.run(["meson", "install", "-C", build, "--no-rebuild"], check=True)
    # Meson uses libdav1d.a even with MSVC. Use the platform name for Rust.
    if host.endswith("msvc") and (dest / "lib/libdav1d.a").exists():
        shutil.copyfile(dest / "lib/libdav1d.a", dest / "lib/dav1d.lib")
    return dest


def use_local_windows_tools():
    # pip --target puts the command wrappers in bin and their Python modules in the parent.
    tools = BUILD / "win-tools"
    if not all((tools / "bin" / exe).is_file() for exe in ("meson.exe", "ninja.exe")):
        return
    for key, path in (("PATH", tools / "bin"), ("PYTHONPATH", tools)):
        current = os.environ.get(key)
        os.environ[key] = str(path) + (os.pathsep + current if current else "")


def main():
    if os.name == "nt":
        use_local_windows_tools()
    host = next(line.split()[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True).splitlines() if line.startswith("host:"))
    if host.endswith("msvc") and not shutil.which("perl"):
        git_tools = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Git/usr/bin"
        if (git_tools / "perl.exe").is_file():
            os.environ["PATH"] += os.pathsep + str(git_tools)
    out = BUILD / host
    CACHE.mkdir(parents=True, exist_ok=True)
    (out / "licenses").mkdir(parents=True, exist_ok=True)
    args = ["cmake", "-S", HERE, "-B", out, "-DCMAKE_BUILD_TYPE=Release"]
    if host == "x86_64-pc-windows-msvc":
        args += ["-A", "x64"]
    for name, spec in tomllib.loads((HERE / "dependencies.toml").read_text()).items():
        license_file = spec.pop("license_file", "COPYING")
        src = unpack(**spec, root=out)
        if name == "aom":
            shutil.copyfile(src / "PATENTS", out / "licenses/aom-patents.txt")
            build = out / ("aom-" + src.name[:12])
            subprocess.run(["cmake", "-S", src, "-B", build,
                            "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_POSITION_INDEPENDENT_CODE=ON",
                            f"-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY_RELEASE={out.as_posix()}/lib",
                            "-DCONFIG_AV1_DECODER=0", "-DCONFIG_RUNTIME_CPU_DETECT=1",
                            "-DCONFIG_WEBM_IO=0", "-DCONFIG_LIBYUV=0", "-DENABLE_DOCS=OFF",
                            "-DENABLE_EXAMPLES=OFF", "-DENABLE_TESTS=OFF", "-DENABLE_TOOLS=OFF",
                            "-DENABLE_NASM=ON", "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded"], check=True)
            subprocess.run(["cmake", "--build", build, "--config", "Release",
                            "--target", "aom", "--parallel", "8"], check=True)
        if name == "opusfile":
            compatible_opusfile(src, out)
        shutil.copyfile(src / license_file, out / "licenses" / f"{name}.txt")
        if name == "vorbis":
            src = compatible_vorbis(src, out)
        if name == "dav1d":
            src = build_dav1d(src, out, host)
        args.append(f"-D{name}_SRC={src.as_posix()}")
    subprocess.run(args, check=True)
    subprocess.run(["cmake", "--build", out, "--config", "Release", "--target",
                    "rdi_codecs", "--parallel", "8"], check=True)
    (out / "recipe").mkdir(exist_ok=True)
    for filename in ["dependencies.toml", "CMakeLists.txt", "build.py", "aom.cmake", "encode.c"]:
        shutil.copyfile(HERE / filename, out / "recipe" / filename)


if __name__ == "__main__":
    main()

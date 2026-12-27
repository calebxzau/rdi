"""Content-addressed media JARs shared by clean release worktrees."""
import hashlib
import json
import shutil
import tempfile
from pathlib import Path

from .artifact import digest
from .config import WIN, output, require, win

JAR = f"rdi-media-{WIN}.jar"


def toolchain(source):
    # Resolve rustup overrides from the media crate, just like the actual build.
    directory = win(source).replace("'", "''")
    return output("pwsh.exe", "-NoProfile", "-NonInteractive", "-Command",
                  f"$ErrorActionPreference='Stop'; Set-Location -LiteralPath '{directory}'; "
                  "rustc -vV && cargo -V && cmake --version; if ($LASTEXITCODE) {exit $LASTEXITCODE}; "
                  "Get-ChildItem Env: | Where-Object Name -In 'RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS',"
                  "'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS','CL','CFLAGS','CXXFLAGS','LDFLAGS' "
                  "| Sort-Object Name | Select-Object Name,Value | ConvertTo-Json -Compress; "
                  '$vs = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"; '
                  "if (Test-Path $vs) {& $vs -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationVersion}")


def key(source, compiler, platform=WIN):
    files = [source / name for name in ("Cargo.toml", "Cargo.lock", "build.rs")]
    for name in (".cargo", "src", "native", "include"):
        files.extend(p for p in (source / name).rglob("*") if p.is_file() and "__pycache__" not in p.parts)
    inputs = [(p.relative_to(source).as_posix(), hashlib.sha256(p.read_bytes()).hexdigest()) for p in sorted(files)]
    return hashlib.sha256(json.dumps([platform, compiler, inputs]).encode()).hexdigest()


def ensure_jar(source, cache, compile_media):
    compiler = toolchain(source)
    fingerprint = key(source, compiler)
    folder = cache / fingerprint
    jar = source / "build" / JAR
    jar.parent.mkdir(parents=True, exist_ok=True)
    cached = folder / JAR
    checksum = folder / "sha256"
    if cached.is_file() and checksum.is_file():
        with tempfile.TemporaryDirectory(dir=jar.parent) as tmp:
            copy = Path(tmp) / JAR
            shutil.copyfile(cached, copy)
            if copy.stat().st_size and digest(copy).encode() == checksum.read_bytes():
                copy.replace(jar)
                print(f"[{WIN}] 复用媒体库 {fingerprint[:12]}")
                return
        print(f"[{WIN}] 媒体库缓存校验失败，重新构建")

    compile_media()
    require(key(source, compiler) == fingerprint, "构建期间媒体库输入发生变化")
    folder.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        copy = Path(tmp) / JAR
        shutil.copyfile(jar, copy)
        stamp = Path(tmp) / "sha256"
        stamp.write_bytes(digest(copy).encode())
        copy.replace(cached)
        stamp.replace(checksum)
    print(f"[{WIN}] 已缓存媒体库 {fingerprint[:12]}")


# Approved native inputs. The existing "unix" fingerprint is shared by all
# targets so that the original Unix caches remain valid.
UNIX_INPUT = "3d2ecddbb01a20779a76be587453366d496fc2d4b6107ff4593e0e14c5564efa"
UNIX_SHA256 = {
    "linux-x64": "9399a3702e077544e539c5135ed5b096a8b69a467ea42e35327f7785f4dc5906",
    "macos-arm64": "6e3488c668a40d6e7681c67ee3694597f77f378ac4840b46dfea909dfec5b3ad",
}


WINDOWS_SHA256 = "00288c4acd70dc1da40cad1871ab70bcc9203befd96eec40ae04f0e5318c6053"


def media_jar(source, cache, platform):
    fingerprint = key(source, "v1", "unix")
    require(fingerprint == UNIX_INPUT, f"媒体库输入已变更 {fingerprint}，请按N3手册更新媒体库及校验值")
    name = f"rdi-media-{platform}.jar"
    folder = cache / fingerprint
    cached = folder / name
    expected = WINDOWS_SHA256 if platform == WIN else UNIX_SHA256[platform]
    if cached.is_file() and cached.stat().st_size and digest(cached) == expected:
        print(f"[{platform}] 复用媒体库 {fingerprint[:12]}")
        return cached

    jar = source / "build" / name
    require(jar.is_file(), f"缺少有效的媒体库缓存，请放入 {jar} (SHA-256 {expected})")
    folder.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        copy = Path(tmp) / name
        shutil.copyfile(jar, copy)
        require(digest(copy) == expected, f"{jar}的SHA-256不匹配")
        copy.replace(cached)
    print(f"[{platform}] 已缓存媒体库 {fingerprint[:12]}")
    return cached


def unix_jar(source, cache, platform):
    return media_jar(source, cache, platform)

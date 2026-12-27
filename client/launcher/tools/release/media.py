"""Content-addressed Windows media JARs shared by clean release worktrees."""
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


def key(source, compiler):
    files = [source / name for name in ("Cargo.toml", "Cargo.lock", "build.rs")]
    for name in (".cargo", "src", "native", "include"):
        files.extend(p for p in (source / name).rglob("*") if p.is_file() and "__pycache__" not in p.parts)
    inputs = [(p.relative_to(source).as_posix(), hashlib.sha256(p.read_bytes()).hexdigest()) for p in sorted(files)]
    return hashlib.sha256(json.dumps([WIN, compiler, inputs]).encode()).hexdigest()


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

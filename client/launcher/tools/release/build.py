"""Windows native builds. All PowerShell arguments derived from paths are literals."""
import shutil

from . import media
from .config import APP, INSTALLER, PACKAGE, REPO, SHIP, TOOL, WIN, run, win


def literal(path):
    return "'" + win(path).replace("'", "''") + "'"


def powershell(directory, script):
    run("pwsh.exe", "-NoProfile", "-NonInteractive", "-Command",
        f"$ErrorActionPreference='Stop'; Set-Location -LiteralPath {literal(directory)}; "
        f"{script}; exit $LASTEXITCODE")


def release_tool():
    powershell(APP, "cargo build --locked --release --target-dir target/ship -p rdi-release")


def windows(out, cache):
    triple = "x86_64-pc-windows-msvc"
    powershell(APP, "$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'; "
               f"cargo build --release --locked --features release-layout --bin start --target {triple} --target-dir target/ship")
    source = REPO / "common/media-rs"
    media.ensure_jar(source, cache / "media", lambda: powershell(
        source, "python native/build.py && cargo build --locked --release && python native/package.py"))
    runtime = SHIP / "game-runtime"
    run(TOOL, "runtime", "--platform", WIN, "--media-dir", win(REPO / "common/media-rs/build"),
        "--cache", win(cache / "zstd"), "--out", win(runtime))
    run(TOOL, "pack", "--platform", WIN, "--cargo-toml", win(APP / "Cargo.toml"),
        "--launcher", win(SHIP / triple / "release/start.exe"),
        "--dxcompiler", win(APP / "third_party/dxc/x64/dxcompiler.dll"),
        "--dxc-license", win(APP / "third_party/dxc/LICENSE-LLVM.txt"),
        "--license", win(REPO / "LICENSE"), "--game-runtime", win(runtime),
        "--out", win(out / PACKAGE))
    powershell(APP.parent / "installer", f"$env:RDI_INSTALLER_PACKAGE={literal(out / PACKAGE)}; "
               f"cargo build --release --locked --target-dir {literal(SHIP / 'installer')}")
    shutil.copyfile(SHIP / "installer/release" / INSTALLER, out / INSTALLER)

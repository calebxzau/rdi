"""Local native and cross builds. All PowerShell arguments derived from paths are literals."""
import hashlib
import os
import re
import shutil
import tomllib

from . import media, portable
from .artifact import digest
from .config import APP, INSTALLER, PACKAGE, REPO, SHIP, TOOL, WIN, git, local, output, require, run, win


def literal(path):
    return "'" + win(path).replace("'", "''") + "'"


def powershell(directory, script):
    run("pwsh.exe", "-NoProfile", "-NonInteractive", "-Command",
        f"$ErrorActionPreference='Stop'; Set-Location -LiteralPath {literal(directory)}; "
        f"{script}; exit $LASTEXITCODE")


def cargo_script(directory, cache, target_dir, args="", target=""):
    # Share only compilation intermediates. Rebuild path packages even if the
    # other checkout has older mtimes. Final executables stay in this worktree.
    packages = tomllib.loads((directory / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    names = [p["name"] for p in packages if "source" not in p]
    if not names or not all(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]*", name) for name in names):
        raise ValueError(f"{directory}的本地Cargo包列表为空或包名无效")
    local = " ".join("-p " + name for name in names)
    flags = f"--locked --release --target-dir {literal(target_dir)}"
    if target:
        flags += f" --target {target}"
    clean = f"--locked --release --target-dir {literal(cache)}"
    if target:
        clean += f" --target {target}"
    return (f"$env:CARGO_BUILD_BUILD_DIR={literal(cache)}; "
            f"if (Test-Path -LiteralPath {literal(cache)}) {{ "
            f"cargo clean {clean} {local}; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }} }}; "
            f"cargo build {flags} {args}")


def release_tool(cache):
    # prepare() already checked that all inputs are committed. Fingerprint only
    # the native verifier and its workspace inputs, independent of UI edits.
    sources = git("ls-tree", "-r", "HEAD", "--", "client/launcher/Cargo.toml",
                  "client/launcher/Cargo.lock", "client/launcher/.cargo", "client/launcher/crates/rdi-release",
                  "client/launcher/crates/rdi-update-format", "client/launcher/tools/release/build.py")
    compiler = output("pwsh.exe", "-NoProfile", "-NonInteractive", "-Command",
                      "rustc -vV && cargo -V; if ($LASTEXITCODE) {exit $LASTEXITCODE}; "
                      "Get-ChildItem Env: | Where-Object Name -In 'RUSTFLAGS','CARGO_ENCODED_RUSTFLAGS',"
                      "'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS','CL','CFLAGS','LDFLAGS' "
                      "| Sort-Object Name | Select-Object Name,Value | ConvertTo-Json -Compress")
    key = hashlib.sha256((sources + "\n" + compiler).encode()).hexdigest()
    stamp = TOOL.with_suffix(".sha256")
    if stamp.is_file() and TOOL.is_file() and TOOL.stat().st_size:
        if stamp.read_bytes() == f"{key} {digest(TOOL)}".encode():
            print("复用Windows原生校验工具")
            return
    powershell(APP, cargo_script(APP, cache / "release-tool", SHIP, "-p rdi-release"))
    stamp.write_bytes(f"{key} {digest(TOOL)}".encode())


def windows_media(cache):
    source = REPO / "common/media-rs"
    target = SHIP / "media"

    def compile_media():
        powershell(source, "python native/build.py")
        powershell(source, cargo_script(source, cache / "media-rs", target))
        powershell(source, f"$env:CARGO_TARGET_DIR={literal(target)}; python native/package.py")

    media.ensure_jar(source, cache / "media", compile_media)


def windows(out, cache):
    triple = "x86_64-pc-windows-msvc"
    powershell(APP, "$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'; "
               + cargo_script(APP, cache / "launcher", SHIP, "--features release-layout --bin start", triple))
    windows_media(cache)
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
               + cargo_script(APP.parent / "installer", cache / "installer", SHIP / "installer"))
    shutil.copyfile(SHIP / "installer/release" / INSTALLER, out / INSTALLER)


TARGETS = {"linux-x64": "x86_64-unknown-linux-gnu.2.35", "macos-arm64": "aarch64-apple-darwin"}


def unix(platform, sha, out, cache):
    target = TARGETS[platform]
    jar = media.unix_jar(REPO / "common/media-rs", cache / "media", platform)
    env = ""
    if platform == "macos-arm64":
        sdk = local(os.environ["RDI_MACOS_SDK"]) if "RDI_MACOS_SDK" in os.environ else cache / "MacOSX.sdk"
        require((sdk / "usr/lib/libobjc.tbd").is_file() and
                (sdk / "System/Library/Frameworks/AppKit.framework/Versions/C/AppKit.tbd").is_file(),
                f"缺少macOS SDK或Framework版本目录，请设置RDI_MACOS_SDK或检查 {sdk}")
        # Zig compiles the C dependencies. Use Rust's Mach-O linker for the
        # final executable, with search paths relative to the SDK sysroot.
        linker = literal(APP / "tools/release/darwin-link.cmd")
        env = (f"$env:SDKROOT={literal(sdk)}; "
               "$env:MACOSX_DEPLOYMENT_TARGET='11.0'; "
               f"$env:CARGO_ENCODED_RUSTFLAGS=@(('-Clinker=' + {linker}), "
               "'-Clinker-flavor=ld64.lld', '-Clink-arg=-L/usr/lib', "
               "'-Clink-arg=-F/System/Library/Frameworks') -join [char]31; ")
    runtime = SHIP / platform / "game-runtime"
    run(TOOL, "runtime", "--platform", platform, "--media-dir", win(jar.parent),
        "--cache", win(cache / "zstd"), "--out", win(runtime))
    powershell(APP, env + "cargo zigbuild --locked --release --features release-layout --bin start "
               f"--target {target} --target-dir target/zig-check")
    launcher = APP / "target/zig-check" / target.split(".")[0] / "release/start"
    portable.package(platform, sha, out, launcher, runtime)

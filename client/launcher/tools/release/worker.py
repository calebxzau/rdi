"""Build release candidates on the Debian build host from an isolated snapshot."""
import argparse
import fcntl
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from . import media, portable
from .artifact import Candidate, check_tree, digest
from .build import TARGETS
from .config import APP, INSTALLER, PACKAGE, PLATFORMS, REPO, WIN, Build, require, run, version

WINDOWS_TARGET = "x86_64-pc-windows-msvc"


def build_env(platform, cache):
    home = Path.home()
    env = os.environ.copy()
    env["PATH"] = f"{home}/.cargo/bin:{home}/.local/bin:{env['PATH']}"
    env["CARGO_BUILD_JOBS"] = subprocess.check_output("nproc", text=True).strip()
    if platform == WIN:
        tools = home / ".local/opt/win-cross/usr"
        env["PATH"] = f"{tools}/lib/llvm-19/bin:{tools}/bin:{env['PATH']}"
        env["PYTHONPATH"] = str(tools / "lib/python3/dist-packages")
        env["XWIN_CACHE_DIR"] = str(cache / "xwin")
        tmp = cache / "tmp"
        tmp.mkdir(parents=True, exist_ok=True)
        env["TMPDIR"] = str(tmp)
        env["CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS"] = "-C target-feature=+crt-static"
    elif platform == "macos-arm64":
        sdk = cache / "MacOSX.sdk"
        require((sdk / "usr/lib/libobjc.tbd").is_file() and
                (sdk / "System/Library/Frameworks/AppKit.framework/Versions/C/AppKit.tbd").is_file(),
                f"缺少完整的macOS SDK {sdk}")
        env["SDKROOT"] = str(sdk)
        env["MACOSX_DEPLOYMENT_TARGET"] = "11.0"
        env["CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS"] = (
            "-Clinker=rust-lld -Clinker-flavor=ld64.lld -Clink-arg=-L/usr/lib "
            "-Clink-arg=-F/System/Library/Frameworks"
        )
    return env


def cargo(directory, cache, env, target=None, *args):
    # A Git snapshot can have older mtimes than the previous build. Keep only
    # registry and git dependencies across snapshots, including for build scripts.
    flags = ["--locked", "--release", "--target-dir", cache]
    triple = target.split(".")[0] if target else None
    if cache.exists() and any(cache.iterdir()):
        require((cache / "CACHEDIR.TAG").is_file(), f"缺少Cargo缓存标记 {cache}")
        packages = tomllib.loads((directory / "Cargo.lock").read_text(encoding="utf-8"))["package"]
        local = [p["name"] for p in packages if "source" not in p]
        require(local, f"{directory}缺少本地Cargo包")
        clean = ["cargo", "clean", *flags]
        if triple:
            clean.extend(["--target", triple])
        for name in local:
            clean.extend(["-p", name])
        subprocess.run(clean, cwd=directory, env=env, check=True)
    if target:
        command = ["cargo", "xwin", "build"] if target == WINDOWS_TARGET else ["cargo", "zigbuild"]
        command.extend(["--target", target])
    else:
        command = ["cargo", "build"]
    subprocess.run([*command, *flags, *args], cwd=directory, env=env, check=True)
    return cache / (triple or "") / "release"


def verify_windows(launcher, installer, package, pythonpath):
    # Native rdi-release checks RCDATA with Windows APIs. On Debian read the
    # same resource directly and validate the cross-compiled PE headers.
    sys.path.append(pythonpath)
    import pefile

    for path in (launcher, installer):
        with pefile.PE(str(path), fast_load=True) as pe:
            pe.parse_data_directories(directories=[1, 2, 13])
            require(pe.FILE_HEADER.Machine == 0x8664 and pe.OPTIONAL_HEADER.Magic == 0x20b,
                    f"{path}不是x64 PE32+")
            dlls = {entry.dll.decode().lower() for table in ("DIRECTORY_ENTRY_IMPORT", "DIRECTORY_ENTRY_DELAY_IMPORT")
                    for entry in getattr(pe, table, [])}
            require(dlls and not any(dll.startswith(("vcruntime", "msvcp1", "ucrtbase", "api-ms-win-crt-"))
                                     for dll in dlls), f"{path}的CRT依赖异常 {sorted(dlls)}")
            resources = {r.id: r for r in pe.DIRECTORY_ENTRY_RESOURCE.entries}
            require({14, 16} <= resources.keys(), f"{path}缺少图标或版本资源")
            if path == launcher:
                require(pe.OPTIONAL_HEADER.Subsystem == 2, f"{path}应为GUI程序")
                continue
            require(24 in resources, f"{path}缺少应用清单")
            data = [lang.data.struct for item in resources[10].directory.entries if item.id == 101
                    for lang in item.directory.entries]
            require(len(data) == 1, f"{path}内嵌标准包数量错误")
            entry = data[0]
            require(entry.Size == package.stat().st_size and
                    pe.get_data(entry.OffsetToData, entry.Size) == package.read_bytes(),
                    f"{path}内嵌标准包校验失败")


def package(tool, identity, platform, cache, env, launcher, folder):
    jar = media.media_jar(REPO / "common/media-rs", cache / "media", platform)
    runtime = launcher.parent / "game-runtime"
    run(tool, "runtime", "--platform", platform, "--media-dir", jar.parent,
        "--cache", cache / "zstd", "--out", runtime)
    if platform == WIN:
        standard = folder / PACKAGE
        run(tool, "pack", "--platform", WIN, "--cargo-toml", APP / "Cargo.toml",
            "--launcher", launcher, "--dxcompiler", APP / "third_party/dxc/x64/dxcompiler.dll",
            "--dxc-license", APP / "third_party/dxc/LICENSE-LLVM.txt", "--license", REPO / "LICENSE",
            "--game-runtime", runtime, "--out", standard)
        env["RDI_INSTALLER_PACKAGE"] = str(standard)
        binaries = cargo(APP.parent / "installer", cache / "installer", env, WINDOWS_TARGET)
        installer = folder / INSTALLER
        shutil.copyfile(binaries / INSTALLER, installer)
        verify_windows(launcher, installer, standard, env["PYTHONPATH"])
    else:
        portable.package(platform, identity.sha, folder, launcher, runtime, native_tool=tool)
    Candidate(None, identity, platform).hashes(folder)


def package_key(identity, platform, env):
    # The Git SHA pins the media and Zstd checksums, build flags and packaging scripts.
    commands = [["rustc", "-vV"], ["cargo", "-V"]]
    if platform == WIN:
        commands += [["cargo-xwin", "--version"], ["clang-cl", "--version"], ["lld-link", "--version"]]
        sdk = Path(env["XWIN_CACHE_DIR"]) / "xwin/DONE"
    else:
        commands += [["cargo-zigbuild", "--version"], ["zig", "version"]]
        sdk = Path(env["SDKROOT"]) / "SDKSettings.json" if "SDKROOT" in env else None
    versions = [subprocess.check_output(cmd, env=env, text=True).strip() for cmd in commands]
    return dict(sha=identity.sha, version=identity.version, platform=platform, tools=versions,
                sdk=digest(sdk) if sdk and sdk.is_file() else None)


def restore_package(cache, folder, candidate, key):
    stamp = cache / "inputs.json"
    if not stamp.is_file():
        return False
    try:
        index = json.loads(stamp.read_bytes())
        if index["key"] != key:
            return False
        stored = cache / "files"
        require(candidate.hashes(stored) == index["hashes"], "缓存摘要不符")
        require(all(p.is_file() for p in stored.iterdir()), "缓存包含子目录")
        shutil.copytree(stored, folder)
        return True
    except (ValueError, KeyError, TypeError, OSError) as error:
        print(f"[{candidate.platform}] 安装包缓存不可用 {error}", file=sys.stderr)
        if folder.exists():
            shutil.rmtree(folder)
        return False


def save_package(cache, folder, candidate, key):
    # The worker lock covers replacement. An interrupted write leaves a cache
    # miss. Never cache prepared/ because it belongs to a specific mirror.
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache) as tmp:
        staged = Path(tmp) / "files"
        shutil.copytree(folder, staged)
        hashes = candidate.hashes(folder)
        require(candidate.hashes(staged) == hashes, "复制安装包缓存校验失败")
        (cache / "inputs.json").unlink(missing_ok=True)
        if (cache / "files").exists():
            (cache / "files").rename(Path(tmp) / "old")
        staged.rename(cache / "files")
        (cache / "inputs.json").write_text(json.dumps(dict(key=key, hashes=hashes)))


def build_packages(tool, identity, platforms, cache, work):
    jobs, ready = {}, []
    with ThreadPoolExecutor(max_workers=1) as packer:
        for platform in platforms:
            try:
                env = build_env(platform, cache / platform)
                folder = work / "packages" / platform
                candidate = Candidate(None, identity, platform)
                stored = cache / platform / "last-package"
                key = package_key(identity, platform, env)
                if restore_package(stored, folder, candidate, key):
                    print(f"[{platform}] 复用已校验安装包，按当前基准生成差分", flush=True)
                    ready.append(platform)
                    continue
                print(f"[{platform}] 构建启动器", flush=True)
                target = WINDOWS_TARGET if platform == WIN else TARGETS[platform]
                binaries = cargo(APP, cache / "launcher", env, target,
                                 "--features", "release-layout", "--bin", "start")
                # The next cargo clean can remove the executable during packaging.
                launcher = work / platform / ("start.exe" if platform == WIN else "start")
                launcher.parent.mkdir()
                shutil.copyfile(binaries / launcher.name, launcher)
                folder.mkdir(parents=True)
                job = packer.submit(package, tool, identity, platform, cache / platform, env, launcher, folder)
                jobs[platform] = job, stored, folder, candidate, key
            except Exception as error:
                print(f"[{platform}] 构建失败 {error}", file=sys.stderr)
    for platform, (job, stored, folder, candidate, key) in jobs.items():
        try:
            job.result()
            save_package(stored, folder, candidate, key)
            ready.append(platform)
        except Exception as error:
            print(f"[{platform}] 打包失败 {error}", file=sys.stderr)
    return [p for p in platforms if p in ready]


def prepare(tool, identity, platforms, mirror, work, root):
    if not platforms:
        return False
    command = [tool, "prepare-batch", "--mirror", mirror, "--version", identity.version,
               "--root", work, *platforms]
    success = subprocess.run(command, cwd=APP).returncode == 0
    for platform in platforms:
        folder = work / platform
        try:
            check_tree(folder / "prepared")
            for name in ("manifest.json", "baseline.txt"):
                digest(folder / "prepared" / name)
            folder.rename(root / platform)
            print(f"[{platform}] 候选已校验 {root / platform}", flush=True)
        except (OSError, ValueError) as error:
            print(f"[{platform}] 准备失败 {error}", file=sys.stderr)
            success = False
    return success


def worker(root, mirror, identity, platforms, cache):
    require(root.is_absolute() and mirror.is_absolute() and mirror.is_dir(), "输出和镜像须为绝对路径，镜像须已存在")
    require(not root.resolve().is_relative_to(mirror.resolve()), "输出目录不能位于镜像内")
    require(len(set(platforms)) == len(platforms), "重复平台")
    require(re.fullmatch("[a-f0-9]{40}", identity.sha), "需要完整Git提交哈希")
    manifest = tomllib.loads((APP / "Cargo.toml").read_text(encoding="utf-8"))
    require(manifest["package"]["version"] == identity.version, "启动器版本与构建请求不一致")
    cache.mkdir(parents=True, exist_ok=True)
    with (cache / "launcher-build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        root.mkdir(parents=True, exist_ok=True)
        require(not any(root.iterdir()), f"输出目录非空 {root}")
        native = cargo(APP, cache / "launcher-native", build_env(None, cache), None, "-p", "rdi-release")
        tool = native / "rdi-release"
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            work = Path(tmp)
            ready = build_packages(tool, identity, platforms, cache, work)
            success = prepare(tool, identity, ready, mirror, work / "packages", root)
            return 0 if success and len(ready) == len(platforms) else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--mirror", type=Path, required=True)
    parser.add_argument("--version", type=version, required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("platforms", choices=PLATFORMS, nargs="+")
    args = parser.parse_args()
    identity = Build(args.version, args.sha, "detached")
    return worker(args.root, args.mirror, identity, args.platforms, Path.home() / "cache")


if __name__ == "__main__":
    sys.exit(main())

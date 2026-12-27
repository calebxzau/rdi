"""Synchronize immutable build inputs. The build account never opens the production mirror."""
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path

from . import media
from .artifact import digest
from .config import PLATFORMS, REPO, WIN, require, version

# Only slots still produced by rdi-release can be patch bases. A new launcher
# has a new hash, so old launcher-to-launcher patches are not build inputs.
SLOTS = {"launcher", "license", "dxcompiler", "dxcompiler-license", "game-runtime-manifest",
         "rdi-media", "zstd-jni"}
RECEIVER = "PYTHONPATH=src/client/launcher python3 -B -m tools.release.build_inputs"


def history(mirror, platform):
    folder = mirror / platform
    result = {}
    if not folder.exists():
        return result
    require(folder.is_dir() and not folder.is_symlink(), f"历史目录无效 {folder}")
    latest = folder / "latest.txt"
    if latest.exists():
        result[f"mirror/{platform}/latest.txt"] = latest
    for path in folder.glob("*.json"):
        v = version(path.stem)
        require(not path.is_symlink(), f"拒绝历史清单链接 {path}")
        manifest = json.loads(path.read_bytes())
        require(manifest["version"] == v and manifest["platform"] == platform, f"历史清单身份不匹配 {path}")
        result[f"mirror/{platform}/{path.name}"] = path
        for item in manifest["files"]:
            if item["slot"] not in SLOTS:
                continue
            target = item["sha1"]
            require(re.fullmatch("[0-9a-f]{40}", target), f"历史文件哈希错误 {path}")
            files = [f"blobs/{target}.zst"]
            if item["slot"] != "launcher":
                for patch in item["patches"]:
                    base = patch["from"]
                    require(re.fullmatch("[0-9a-f]{40}", base), f"历史补丁哈希错误 {path}")
                    files.append(f"patches/{base}-{target}.zst")
            for rel in files:
                candidate = mirror / rel
                if candidate.is_file():
                    require(not candidate.parent.is_symlink(), f"拒绝历史缓存链接 {candidate.parent}")
                    result["mirror/" + rel] = candidate
    return result


def inputs(paths, platforms):
    files = {}
    for platform in platforms:
        require(platform in PLATFORMS, "无效构建平台")
        files.update(history(paths.mirror, platform))
        cache = paths.root / "build-cache" / platform
        src = REPO / "common/media-rs"
        name = f"rdi-media-{platform}.jar"
        expected = media.WINDOWS_SHA256 if platform == WIN else media.UNIX_SHA256[platform]
        for jar in (cache / "media" / media.UNIX_INPUT / name, src / "build" / name):
            if jar.is_file() and jar.stat().st_size and digest(jar) == expected:
                files[f"cache/{platform}/media/{media.UNIX_INPUT}/{name}"] = jar
                break
        # The worker checks the pinned digest and downloads on a cache miss.
        for jar in (cache / "zstd").glob("zstd-jni-*.jar"):
            if re.fullmatch(r"zstd-jni-[0-9.-]+-[a-z0-9_]+\.jar", jar.name):
                files[f"cache/{platform}/zstd/{jar.name}"] = jar
    return files


def sync(paths, platforms, remote):
    files = inputs(paths, platforms)
    index = {name: [digest(path), path.stat().st_size] for name, path in files.items()}
    with tempfile.TemporaryFile() as plan:
        plan.write(json.dumps(index).encode())
        plan.seek(0)
        missing = json.loads(remote.run(RECEIVER + " plan", stdin=plan, capture=True))
    require(isinstance(missing, list) and all(isinstance(n, str) and n in index for n in missing)
            and len(set(missing)) == len(missing), "构建机请求的缓存文件无效")
    size = sum(index[name][1] for name in missing)
    print(f"同步构建输入 {len(missing)}/{len(files)}，{size / 1e6:.1f}MB", flush=True)
    if missing:
        # Keep the temporary stream on the release volume, not in WSL's small /tmp.
        with tempfile.TemporaryFile(dir=paths.root) as stream:
            for name in missing:
                with files[name].open("rb") as src:
                    shutil.copyfileobj(src, stream)
            stream.seek(0)
            remote.run(RECEIVER + " receive", stdin=stream)


def target(name):
    parts = Path(name).parts
    require(len(parts) >= 3 and ".." not in parts and parts[0] in ("mirror", "cache"), "缓存路径无效")
    if parts[0] == "mirror":
        return Path.home() / "cache/update" / Path(*parts[1:]), Path(name)
    require(parts[1] in PLATFORMS and parts[2] in ("media", "zstd"), "构建缓存类型无效")
    return Path.home() / name, None


def attach(name, checksum, size):
    cached, dest = target(name)
    if not cached.is_file() or cached.is_symlink() or cached.stat().st_size != size or digest(cached) != checksum:
        return False
    if dest is not None:
        dest.parent.mkdir(parents=True, exist_ok=True)
        os.link(cached, dest)
        require(digest(dest) == checksum, "同步期间历史文件发生变化")
    return True


def plan(stream):
    Path("mirror").mkdir(exist_ok=True)
    missing = {name: values for name, values in json.load(stream).items() if not attach(name, *values)}
    Path("missing.json").write_text(json.dumps(missing))
    print(json.dumps(list(missing)))


def receive(stream):
    for name, (checksum, size) in json.loads(Path("missing.json").read_text()).items():
        cached, _ = target(name)
        cached.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=cached.parent) as tmp:
            path = Path(tmp) / "input"
            with path.open("wb") as out:
                left = size
                while left:
                    block = stream.read(min(left, 1024 * 1024))
                    require(block, f"输入传输中断 {name}")
                    out.write(block)
                    left -= len(block)
            require(digest(path) == checksum, f"输入校验失败 {name}")
            path.replace(cached)
        require(attach(name, checksum, size), f"无法连接缓存 {name}")
    require(not stream.read(1), "构建输入有多余数据")


if __name__ == "__main__":
    {"plan": plan, "receive": receive}[sys.argv[1]](sys.stdin.buffer)

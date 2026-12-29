"""Reclaim verified local release copies. Never modify a mirror or a server."""
import hashlib
import json
import os
import re
import sys

from .artifact import Candidate, archive
from .config import Build, INSTALLER, PACKAGE, WIN, require, version
from .remote_build import required_files


def _published(paths, platform):
    folder = paths.mirror / platform
    pointer = folder / "latest.txt"
    require(folder.resolve() == folder and not pointer.is_symlink(), f"镜像路径包含链接 {folder}")
    current = version(pointer.read_text(encoding="ascii").strip())
    releases = {}
    for path in folder.glob("*.json"):
        require(not path.is_symlink(), f"清单为链接 {path}")
        value = version(path.stem)
        data = path.read_bytes()
        manifest = json.loads(data)
        require(manifest["version"] == value and manifest["platform"] == platform
                and manifest["schema"] == 1 and manifest["files"], f"发布清单无效 {path}")
        # Rust compares dotted versions with missing trailing components set to zero.
        parts = list(map(int, value.split(".")))
        while parts and not parts[-1]:
            parts.pop()
        key = tuple(parts)
        require(key not in releases, f"版本号重复 {value}")
        releases[key] = (value, data, manifest)
    ordered = [releases[k] for k in sorted(releases, reverse=True)]
    # After rollback, leave all newer releases alone, as well as current and its predecessor.
    index = next((i for i, row in enumerate(ordered) if row[0] == current), None)
    require(index is not None, f"缺少当前清单 {current}")
    return pointer, current, ordered[index + 2:]


def _files(folder, required, optional):
    require(folder.resolve() == folder and folder.is_dir(), f"目录无效或包含链接 {folder}")
    files = []
    for path in folder.rglob("*"):
        name = path.relative_to(folder).as_posix()
        require(not path.is_symlink(), f"拒绝链接 {path}")
        if path.is_dir():
            require(name in {"prepared", "prepared/blobs", "prepared/patches"}, f"未知目录 {path}")
            continue
        require(path.is_file() and (name in required or name in optional), f"未知文件 {path}")
        files.append(path)
    require(required <= {p.relative_to(folder).as_posix() for p in files}, f"产物不完整 {folder}")
    return files


def _inspect(item, data, manifest):
    folder = item.folder
    optional = set()
    for entry in manifest["files"]:
        target = entry["sha1"]
        require(re.fullmatch("[0-9a-f]{40}", target), "完整文件摘要无效")
        optional.add(f"prepared/blobs/{target}.zst")
        for patch in entry["patches"]:
            require(re.fullmatch("[0-9a-f]{40}", patch["from"]), "补丁摘要无效")
            optional.add(f"prepared/patches/{patch['from']}-{target}.zst")
    required = required_files(item.platform, item.build.version) | {"source.txt"}
    files = _files(folder, required, optional)
    require((folder / "prepared/manifest.json").read_bytes() == data, "暂存清单与已发布清单不一致")
    hashes = item.verify()
    if item.platform == WIN:
        dest = item.paths.root / "installers" / item.build.version
        if dest.exists() or dest.is_symlink():
            files += _files(dest, {INSTALLER, PACKAGE}, set())
            archive(folder, dest, hashes, False)
    receipt = dict(**item.identity(), **hashes, manifest_sha256=hashlib.sha256(data).hexdigest(),
                   source=(folder / "source.txt").read_text(encoding="utf-8"))
    return files, receipt


def _record(item, receipt):
    folder = item.paths.root / "release-history" / item.build.version / item.build.sha
    path = folder / (item.platform + ".json")
    require(path.resolve() == path and not path.is_symlink(), f"记录路径包含链接 {path}")
    folder.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        with path.open("x", encoding="utf-8") as f:
            json.dump(receipt, f, indent=2)
            f.flush()
            os.fsync(f.fileno())
    require(json.loads(path.read_bytes()) == receipt, f"清理记录冲突 {path}")


def clean(paths, platform, confirm):
    pointer, current, old = _published(paths, platform)
    total = 0
    for value, data, manifest in old:
        if platform != WIN and value == "6.8.5":  # N4 bootstrap pinned in nix/rdi.sh
            continue
        parent = paths.root / "staging" / value
        if not parent.exists():
            continue
        require(parent.resolve() == parent, f"暂存路径包含链接 {parent}")
        builds = [p for p in parent.iterdir() if re.fullmatch("[0-9a-f]{40}", p.name)
                  and (p / platform).exists()]
        if not builds:
            continue
        try:
            require(len(builds) == 1, "同平台有多个候选")
            item = Candidate(paths, Build(value, builds[0].name, ""), platform)
            files, receipt = _inspect(item, data, manifest)
        except (ValueError, KeyError, TypeError, OSError) as error:
            print(f"[{platform} {value}] 保留，无法确认产物 {error}", file=sys.stderr)
            continue
        size = sum(p.stat().st_size for p in files)
        if confirm:
            _record(item, receipt)
            require(pointer.read_text(encoding="ascii").strip() == current, "清理期间当前版本发生变化")
            # Remove only verified names. Never recursively delete an entire staging tree.
            for path in files:
                path.unlink()
            dirs = {p.parent for p in files} | {item.folder, item.folder / "prepared", builds[0], parent}
            dirs.update(p for p in (item.folder / "prepared").iterdir() if p.name in ("blobs", "patches")
                        and p.is_dir() and not p.is_symlink())
            for folder in sorted(dirs, key=lambda p: len(p.parts), reverse=True):
                if not any(folder.iterdir()):
                    folder.rmdir()
        total += size
        print(f"[{platform} {value}] {'已清理' if confirm else '预计清理'}{len(files)}个文件，{size}字节")
    print(f"[{platform}] 本地{'已清理' if confirm else '预计清理'}{total / 1024**3:.3f}GiB")
    return total

"""Stage the pinned Unix bootstrap and migration script locally. No network or deployment."""
import argparse
import re
import shutil
import tarfile
import tempfile
from pathlib import Path

from release.artifact import Candidate, digest
from release.config import APP, Build, Paths, require


def prepare(source, output):
    build = Build(source.parent.name, source.name, "")
    require(re.fullmatch("[0-9a-f]{40}", build.sha), "需要staging/<版本>/<完整提交SHA>目录")
    script = APP.parent / "ui/nix/rdi.sh"
    script_text = script.read_text(encoding="utf-8")
    require(not output.exists(), "输出目录已存在")
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        tree = Path(tmp) / "client-libs"
        for platform in ("linux-x64", "macos-arm64"):
            folder = source / platform
            candidate = Candidate(Paths(source.parents[2], None, None), build, platform)
            sha = candidate.hashes(folder)["portable_sha256"]
            require(f"{platform}) BOOTSTRAP_SHA={sha} " in script_text, f"{platform}脚本与安装包不匹配")
            archive = folder / f"rdi-{build.version}-{platform}.tar.gz"
            target = tree / "launcher/bootstrap" / platform / f"{sha}.tar.gz"
            target.parent.mkdir(parents=True)
            shutil.copyfile(archive, target)
            require(digest(target) == sha, "复制后校验失败")
            with tarfile.open(target) as tar:
                names = set()
                for item in tar:
                    require(item.isfile() and item.name not in names and ".." not in item.name.split("/")
                            and (item.name == "rdi/start" or item.name.startswith("rdi/runtime/")),
                            f"安装包内路径异常 {item.name}")
                    names.add(item.name)
                require({"rdi/start", "rdi/runtime/installed.json", "rdi/runtime/game-runtime/manifest.json"} <= names
                        and tar.getmember("rdi/start").mode & 0o111, "安装包不完整")
            target.with_suffix(".gz.sha256").write_text(f"{sha}  {target.name}\n", encoding="ascii")
            print(platform, sha)
        (tree / "scripts").mkdir()
        shutil.copyfile(script, tree / "scripts/rdi.sh")
        tree.rename(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    prepare(args.source.resolve(), args.output.resolve())

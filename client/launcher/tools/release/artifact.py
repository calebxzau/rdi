"""Staged artifacts and local installer archives. Rust verifies the package contents."""
import hashlib
import json
import os
import re
import shutil
import tempfile
from dataclasses import dataclass
from pathlib import Path

from .config import Build, Paths, INSTALLER, PACKAGE, TOOL, WIN, require, run, win


def digest(path):
    require(not path.is_symlink() and path.is_file() and path.stat().st_size, f"文件为空、缺失或为链接 {path}")
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def check_tree(folder):
    require(folder.is_dir() and not folder.is_symlink(), f"产物目录无效 {folder}")
    for path in folder.rglob("*"):
        require(not path.is_symlink(), f"拒绝产物内的链接 {path}")


def archive(folder, target, hashes, write):
    require(not target.is_symlink() and not target.parent.is_symlink(), "安装器归档路径包含链接")
    for name, key in [(PACKAGE, "package_sha256"), (INSTALLER, "installer_sha256")]:
        dest = target / name
        if not dest.exists() and write:
            target.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(dir=target) as tmp:
                staged = Path(tmp) / name
                shutil.copyfile(folder / name, staged)
                require(digest(staged) == hashes[key], f"归档复制校验失败 {name}")
                # Install without replacing an existing file, even if another publisher raced us.
                os.link(staged, dest)
        if write or dest.exists() or dest.is_symlink():
            require(digest(dest) == hashes[key], f"归档内容冲突 {dest}")


@dataclass(frozen=True)
class Candidate:
    paths: Paths
    build: Build
    platform: str

    @property
    def folder(self):
        return self.paths.root / "staging" / self.build.version / self.build.sha / self.platform

    def hashes(self, folder):
        check_tree(folder)
        package = digest(folder / PACKAGE)
        if self.platform == WIN:
            return dict(package_sha256=package, installer_sha256=digest(folder / INSTALLER))
        portable = f"rdi-{self.build.version}-{self.platform}.tar.gz"
        meta = json.loads((folder / "package-meta.json").read_text(encoding="utf-8"))
        expected = dict(platform=self.platform, version=self.build.version, gitSha=self.build.sha,
                        standardPackage=PACKAGE, portableArchive=portable)
        require(isinstance(meta, dict) and expected.items() <= meta.items(), "产物身份或文件名错误")
        other = digest(folder / portable)
        for name, key, actual in [(PACKAGE, "standardSha256", package), (portable, "portableSha256", other)]:
            parts = (folder / (name + ".sha256")).read_text(encoding="ascii").split()
            require(meta[key] == actual and parts in ([actual, name], [actual, "*" + name]), f"{name}的SHA-256不匹配")
        return dict(package_sha256=package, portable_sha256=other)

    def identity(self):
        return dict(format="1", platform=self.platform, version=self.build.version, git_sha=self.build.sha)

    def verify(self):
        folder = self.folder
        hashes = self.hashes(folder)
        source = {}
        for line in (folder / "source.txt").read_text(encoding="utf-8").splitlines():
            key, value = line.split("=", 1)
            require(key and key not in source, "来源记录重复或为空")
            source[key] = value
        require((self.identity() | hashes).items() <= source.items(), "来源记录与当前提交或产物不一致")
        if source.get("source") == "rdi6":
            for name in ("manifest.json", "baseline.txt"):
                require(digest(folder / "prepared" / name) == source.get(name + "_sha256"),
                        f"远端候选文件已变化 {name}")
        elif self.platform != WIN:
            if source["source"] == "github-actions":
                require(re.fullmatch("[1-9][0-9]*", source["run_id"]), "旧候选run ID无效")
            else:
                require(source["source"] == "local-zigbuild", "Unix构建来源无效")
        for name in ("manifest.json", "baseline.txt"):
            require((folder / "prepared" / name).is_file(), f"候选缺少{name}")
        return hashes

    def package_args(self, folder):
        args = ["--package", win(folder / PACKAGE)]
        if self.platform == WIN:
            args.extend(["--installer", win(folder / INSTALLER)])
        return args

    def prepare(self, folder):
        run(TOOL, "prepare", *self.package_args(folder), "--mirror", win(self.paths.mirror),
            "--out", win(folder / "prepared"), "--platform", self.platform, "--version", self.build.version)

    def quarantine(self):
        folder = self.folder
        if folder.exists() or folder.is_symlink():
            backup = Path(tempfile.mkdtemp(prefix=".invalid-", dir=folder.parent)) / self.platform
            folder.rename(backup)
            require(not folder.exists(), f"无法隔离旧候选 {folder}")
            print(f"旧候选已隔离到{backup}")

    def stage(self, produce, remote=False):
        dest = self.folder
        with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".partial-") as tmp:
            folder = Path(tmp) / self.platform
            folder.mkdir()
            produce(folder)
            hashes = self.hashes(folder)
            prepared = folder / "prepared"
            extra = {}
            if remote:
                # The native verifier reuses this candidate. Missing files must never
                # trigger an implicit local delta build.
                for name in ("manifest.json", "baseline.txt"):
                    extra[name + "_sha256"] = digest(prepared / name)
            else:
                require(not prepared.exists(), "本机构建产物不应包含候选目录")
            self.prepare(folder)
            source = dict(**self.identity(), branch=self.build.branch, **hashes, **extra,
                          source="rdi6" if remote else ("local-windows-build" if self.platform == WIN else "local-zigbuild"))
            with (folder / "source.txt").open("x", encoding="utf-8") as f:
                for key, value in source.items():
                    f.write(f"{key}={value}\n")
            self.build.check()
            folder.rename(dest)
            try:
                require(self.verify() == hashes, "候选落盘校验失败")
            except Exception:
                self.quarantine()
                raise

    def deploy(self, args, confirm):
        hashes = self.verify()
        dest = self.paths.root / "installers" / self.build.version
        if self.platform == WIN:
            archive(self.folder, dest, hashes, False)
        run(TOOL, "deploy", "--prepared", win(self.folder / "prepared"), *self.package_args(self.folder), *args)
        if confirm and self.platform == WIN:
            try:
                archive(self.folder, dest, hashes, True)
            except (OSError, ValueError) as e:
                raise RuntimeError(f"服务器已发布，安装器归档未完成，请重试原发布命令。{e}") from e

"""WSL paths, process boundaries and build identity."""
import os
import re
import subprocess
import tomllib
from dataclasses import dataclass
from itertools import combinations
from pathlib import Path, PureWindowsPath

APP = Path(__file__).resolve().parents[2]
REPO = APP.parents[1]
SHIP = APP / "target/ship"
TOOL = SHIP / "release/rdi-release.exe"
WIN = "windows-x64"
PLATFORMS = (WIN, "linux-x64", "macos-arm64")
PACKAGE = "client.tar.zst"
INSTALLER = "rdi-installer.exe"
PRODUCTION = PureWindowsPath(r"\\rdi6\rdi\master\client-libs")
INPUTS = """
LICENSE .github/workflows/launcher-release.yml .github/scripts/package-launcher.py
client/launcher/Cargo.toml client/launcher/Cargo.lock client/launcher/.cargo
client/launcher/build.rs client/launcher/src client/launcher/ui client/launcher/assets
client/launcher/crates client/launcher/third_party client/launcher/tools/release
client/launcher/release.py client/launcher/release.sh client/installer client/local-proxy-rs
common/media-rs .github/actions/build-media common/session-resume-rs common/anvilrw-rs common/misc common/model common/net common/archive
mc/forgeguard client/mediaproc client/ui/assets client/ui/ui-service client/ui/client-core
client/ui/mod-catalog client/ui/build.gradle.kts client/ui/settings.gradle.kts
client/ui/gradle.properties client/ui/gradle client/ui/gradlew client/ui/gradlew.bat
""".split()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def output(*args):
    return subprocess.check_output(args, cwd=APP, stdin=subprocess.DEVNULL, text=True).strip()


def run(*args):
    subprocess.run(args, cwd=APP, stdin=subprocess.DEVNULL, check=True)


def git(*args):
    return output("git", "-C", REPO, *args)


def win(path):
    if isinstance(path, PureWindowsPath):
        return str(path)
    parent = next(p for p in (path, *path.parents) if p.exists())
    converted = output("wslpath", "-w", "--", parent)
    require(converted, f"无法转换Windows路径 {path}")
    return str(PureWindowsPath(converted, *path.relative_to(parent).parts))


def local(raw):
    require(raw.strip() and not raw.replace("\\", "/").startswith("//"), "隔离路径必须是非空本地路径")
    if PureWindowsPath(raw).drive:
        require(PureWindowsPath(raw).is_absolute(), f"Windows路径应为绝对路径 {raw}")
        raw = output("wslpath", "-u", "--", raw)
    require(raw and "\\" not in raw, f"本地路径无效 {raw}")
    return Path(raw).resolve()


@dataclass(frozen=True)
class Paths:
    root: Path | None
    server: Path | PureWindowsPath | None
    updater: Path | PureWindowsPath | None

    @property
    def mirror(self):
        return self.root / "launcher"

    @classmethod
    def load(cls, command, platforms):
        names = ("ISOLATED_ROOT", "ROOT", "SERVER", "UPDATER")
        overrides = {k: local(os.environ["RDI_RELEASE_" + k]) for k in names if "RDI_RELEASE_" + k in os.environ}
        if not overrides:
            root = None
            if command != "cleanup":
                docs = output("pwsh.exe", "-NoProfile", "-NonInteractive", "-Command",
                              "[Console]::OutputEncoding = [Text.Encoding]::UTF8; [Environment]::GetFolderPath('MyDocuments')")
                root = local(docs) / "rdi-release"
            return cls(root, PRODUCTION / "launcher", PRODUCTION / "updaters")

        if base := overrides.pop("ISOLATED_ROOT", None):
            for key, name in zip(names[1:], ("local", "server", "updater")):
                if key not in overrides:
                    child = base / name
                    require(not child.is_symlink(), f"隔离子目录不能是链接 {child}")
                    overrides[key] = child
        needed = set()
        if command != "cleanup":
            needed.add("ROOT")
        if command != "prepare":
            needed.add("SERVER")
            if WIN in platforms:
                needed.add("UPDATER")
        missing = sorted(needed - overrides.keys())
        require(not missing, "隔离环境缺少" + "、".join("RDI_RELEASE_" + k for k in missing))
        paths = [PureWindowsPath(win(p)) for p in overrides.values()]
        distro = os.getenv("WSL_DISTRO_NAME", "").lower()
        local_shares = {rf"\\wsl.localhost\{distro}", rf"\\wsl$\{distro}"}
        for p in paths:
            require(not p.drive.startswith("\\\\") or p.drive.lower() in local_shares, f"拒绝网络隔离目录 {p}")
        for a, b in combinations(paths, 2):
            require(not a.is_relative_to(b) and not b.is_relative_to(a), f"隔离路径不能重叠 {a} 和 {b}")
        return cls(*(overrides.get(key) for key in names[1:]))


def version(value):
    require(re.fullmatch(r"[0-9]+(?:\.[0-9]+)*", value), f"版本无效 {value}")
    return value


@dataclass(frozen=True)
class Build:
    version: str
    sha: str
    branch: str

    @classmethod
    def current(cls):
        sha = git("rev-parse", "HEAD")
        require(re.fullmatch("[a-f0-9]{40}", sha), "无法确定Git提交")
        with (APP / "Cargo.toml").open("rb") as f:
            v = version(tomllib.load(f)["package"]["version"])
        return cls(v, sha, git("branch", "--show-current") or "detached")

    def check(self):
        head = git("rev-parse", "HEAD")
        require(head == self.sha, f"HEAD从{self.sha}变更为{head}")
        dirty = git("status", "--porcelain", "--untracked-files=all", "--", *INPUTS)
        require(not dirty, f"构建输入有未提交改动\n{dirty}")

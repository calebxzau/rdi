"""Transport verified candidates over the restricted rdi-deploy SSH command."""
import os
import re
from pathlib import Path
import shutil
import subprocess
import tempfile

from .artifact import Candidate, archive, digest
from .config import PACKAGE, TOOL, WIN, require, run, version, win


def remote(*args, stream=None):
    key = os.environ.get("RDI_DEPLOY_KEY", str(Path.home() / ".ssh/rdi-deploy"))
    host = os.environ.get("RDI_DEPLOY_HOST", "rdi-deploy@rdi6")
    require(re.fullmatch(r"rdi-deploy@[A-Za-z0-9._:-]+", host), "发布账号必须是rdi-deploy")
    cmd = ["ssh", "-T", "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=yes",
           "-i", key, "--", host, *args]
    subprocess.run(cmd, check=True, stdin=stream if stream is not None else subprocess.DEVNULL)


def baseline(folder):
    latest = folder / "latest.txt"
    if not latest.exists():
        return "-"
    current = version(latest.read_text(encoding="ascii").strip())
    return current + "-" + digest(folder / (current + ".json"))


def send(item, args):
    folder = item.folder
    with tempfile.TemporaryFile() as stream:
        for path in [folder / PACKAGE, *sorted((folder / "prepared").rglob("*"))]:
            if path.is_dir():
                continue
            name = path.relative_to(folder).as_posix()
            stream.write(f"{name} {path.stat().st_size} {digest(path)}\n".encode("ascii"))
            with path.open("rb") as f:
                shutil.copyfileobj(f, stream)
        stream.write(b"\n")
        stream.seek(0)
        remote(*args, stream=stream)


def switch(paths, build, platform, target, mode):
    local = paths.mirror / platform
    base = baseline(local)
    confirm = mode == "--confirm"
    if not build:
        manifest = local / (target + ".json")
        expected = digest(manifest)
        remote("launcher-rollback", mode, platform, target, base, expected)
        if confirm:
            require(baseline(local) == base and digest(manifest) == expected, "本地基准发生变化，请复核回滚")
            with tempfile.TemporaryDirectory(dir=local) as tmp:
                path = Path(tmp) / "latest.txt"
                path.write_text(target + "\n", encoding="ascii")
                path.replace(local / "latest.txt")
        return

    item = Candidate(paths, build, platform)
    hashes = item.verify()
    prepared = item.folder / "prepared"
    expected = digest(prepared / "manifest.json")
    dest = paths.root / "installers" / target
    if platform == WIN:
        archive(item.folder, dest, hashes, False)
    if base == target + "-" + expected:
        # Retry after the remote switch and local mirror promotion.
        run(TOOL, "verify", "--platform", platform, *item.package_args(item.folder))
    else:
        item.prepare(item.folder)
    require(item.verify() == hashes and digest(prepared / "manifest.json") == expected, "发布前候选已变化")
    send(item, ["launcher-release", mode, platform, target, base, expected])
    if confirm:
        require(digest(prepared / "manifest.json") == expected, "远端已发布，本地候选已变化")
        run(TOOL, "publish", "--prepared", win(prepared), "--mirror", win(paths.mirror),
            "--platform", platform, "--version", target)
        require(baseline(local) == target + "-" + expected, "远端已发布，本地镜像回读失败")
        if platform == WIN:
            archive(item.folder, dest, hashes, True)

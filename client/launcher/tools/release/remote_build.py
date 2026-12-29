"""Transfer a committed launcher snapshot and retrieve verified build outputs over SSH."""
import hashlib
import os
import re
import shlex
import subprocess
import tarfile
import tempfile
import uuid
from contextlib import contextmanager
from pathlib import Path, PurePosixPath

from . import config
from .config import INSTALLER, PACKAGE, PLATFORMS, WIN, require, version

_PREPARED = r"prepared/(?:blobs/[a-f0-9]{40}|patches/[a-f0-9]{40}-[a-f0-9]{40})\.zst"


def _ssh():
    host = os.getenv("RDI_BUILD_HOST", "rdi-build@rdi6")
    key = os.getenv("RDI_BUILD_KEY", str(Path.home() / ".ssh/rdi-build"))
    require(re.fullmatch(r"rdi-build@[A-Za-z0-9._:-]+", host), "构建账号必须是rdi-build")
    require(key.strip(), "构建密钥路径为空")
    return ["ssh", "-T", "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "StrictHostKeyChecking=yes", "-i", key, "--", host]


def _snapshot(identity, stream):
    require(re.fullmatch(r"[a-f0-9]{40}", identity.sha), "构建提交无效")
    subprocess.run(["git", "archive", "--format=tar", identity.sha, "--", *config.INPUTS],
                   cwd=config.REPO, stdin=subprocess.DEVNULL, stdout=stream, check=True)
    stream.seek(0)
    with tarfile.open(fileobj=stream, mode="r:") as archive:
        require(archive.pax_headers.get("comment") == identity.sha, "源码快照提交不匹配")
        for member in archive:
            path = PurePosixPath(member.name)
            name = path.name.lower()
            require((member.isfile() or member.isdir()) and not path.is_absolute()
                    and not {".git", ".ssh", ".."}.intersection(part.lower() for part in path.parts)
                    and not name.endswith((".key", ".pem", ".p12", ".pfx"))
                    and not name.startswith((".env", "id_rsa", "id_ed25519")),
                    f"源码快照包含不安全的路径 {path}")
    stream.seek(0)
    digest = hashlib.file_digest(stream, "sha256").hexdigest()
    stream.seek(0)
    return digest


def required_files(platform, release):
    names = {PACKAGE, "prepared/manifest.json", "prepared/baseline.txt"}
    if platform == WIN:
        return names | {INSTALLER}
    portable = f"rdi-{release}-{platform}.tar.gz"
    return names | {"package-meta.json", portable, portable + ".sha256", PACKAGE + ".sha256"}


# The builder sends only regular files. Each header binds a relative name to
# an exact byte count and SHA-256. A blank line marks a complete transfer.
_SEND = """
import hashlib
import re
import shutil
import sys
from pathlib import Path

root = Path("out") / sys.argv[1]
prepared = re.compile(sys.argv[2])
required = set(sys.argv[3:])
if root.parent.is_symlink() or root.is_symlink() or not root.is_dir():
    raise ValueError(f"构建产物目录无效 {root}")
output = sys.stdout.buffer
for path in sorted(root.rglob("*")):
    if path.is_symlink():
        raise ValueError(f"构建产物包含链接 {path}")
    if path.is_dir():
        continue
    name = path.relative_to(root).as_posix()
    if not path.is_file() or (name not in required and not prepared.fullmatch(name)):
        raise ValueError(f"构建产物路径无效 {path}")
    size = path.stat().st_size
    with path.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
        file.seek(0)
        output.write(f"{name} {size} {digest}\\n".encode("ascii"))
        shutil.copyfileobj(file, output)
output.write(b"\\n")
"""


def _receive(stream, folder, required):
    seen = set()
    while (header := stream.readline(256)) != b"\n":
        match = re.fullmatch(rb"([a-z0-9./-]+) ([1-9][0-9]{0,18}) ([a-f0-9]{64})\n", header)
        require(match, "构建产物传输头无效或传输中断")
        name = match[1].decode("ascii")
        allowed = name in required or re.fullmatch(_PREPARED, name)
        require(allowed and name not in seen, f"构建产物路径无效或重复 {name}")
        seen.add(name)
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        remaining = int(match[2])
        digest = hashlib.sha256()
        with path.open("xb") as file:
            while remaining:
                data = stream.read(min(remaining, 1024 * 1024))
                require(data, f"构建产物传输中断 {name}")
                digest.update(data)
                file.write(data)
                remaining -= len(data)
        require(digest.hexdigest().encode() == match[3], f"构建产物SHA-256不匹配 {name}")
    require(not stream.read(1) and required <= seen, f"构建产物不完整，缺少 {sorted(required - seen)}")


class Remote:
    def __init__(self, identity, platforms):
        self.identity = identity
        self.platforms = tuple(platforms)
        self.ssh = _ssh()
        self.job_dir = None
        self.worker_status = None

    def _invoke(self, script, stdin=None, stdout=None):
        if self.job_dir:
            script = f"cd -- {shlex.quote(self.job_dir)}\n" + script
        command = "bash -euo pipefail -c " + shlex.quote("umask 077\n" + script)
        return subprocess.run([*self.ssh, command], check=True, stdout=stdout,
                              stdin=stdin if stdin is not None else subprocess.DEVNULL)

    def run(self, script, stdin=None, capture=False):
        result = self._invoke(script, stdin, subprocess.PIPE if capture else None)
        if capture:
            return result.stdout.decode("utf-8").strip()

    def fetch(self, platform, folder):
        require(platform in self.platforms, f"未请求构建 {platform}")
        require(folder.is_dir() and not folder.is_symlink() and not any(folder.iterdir()),
                f"产物目标必须是空目录 {folder}")
        required = required_files(platform, self.identity.version)
        script = shlex.join(["python3", "-B", "-c", _SEND, platform, _PREPARED, *sorted(required)])
        with tempfile.TemporaryFile(dir=folder.parent) as stream:
            self._invoke(script, stdout=stream)
            stream.seek(0)
            _receive(stream, folder, required)

    def build(self):
        args = ["python3", "-B", "-m", "tools.release.worker", "--root", self.job_dir + "/out",
                "--mirror", self.job_dir + "/mirror", "--version", self.identity.version,
                "--sha", self.identity.sha, *self.platforms]
        try:
            self.run("cd src/client/launcher\n" + shlex.join(args))
        except subprocess.CalledProcessError as error:
            if error.returncode == 255:
                raise
            # The worker publishes each completed platform independently.
            self.worker_status = error.returncode
        else:
            self.worker_status = 0


@contextmanager
def session(paths, identity, platforms):
    from .build_inputs import sync

    remote = Remote(identity, platforms)
    version(identity.version)
    require(remote.platforms and set(remote.platforms) <= set(PLATFORMS)
            and len(set(remote.platforms)) == len(remote.platforms), "构建平台无效或重复")
    name = "launcher-" + uuid.uuid4().hex
    with tempfile.TemporaryFile(dir=paths.root) as stream:
        digest = _snapshot(identity, stream)
        job = remote.run(f"""
            umask 077
            mkdir -p -- "$HOME/work"
            test ! -L "$HOME/work"
            cd -- "$HOME/work"
            mkdir -- {name}
            cd -- {name}
            pwd -P
        """, capture=True)
        require(re.fullmatch(r"/(?:[A-Za-z0-9_-]+/)+work/" + name, job), "远端构建目录无效")
        remote.job_dir = job
        try:
            remote.run(f"""
                cat > source.tar
                echo '{digest}  source.tar' | sha256sum --check
                mkdir src mirror out
                tar --no-same-owner --no-same-permissions -xf source.tar -C src
                rm -- source.tar
            """, stdin=stream)
            sync(paths, remote.platforms, remote)
            remote.build()
            yield remote
        finally:
            remote.run(f'cd -- "$HOME/work"\ntest ! -L "$HOME/work"\nrm -rf -- ./{name}')

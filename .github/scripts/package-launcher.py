"""Build a portable Slint archive from client/launcher and the native gameRuntime export."""

import hashlib
import json
import subprocess
import sys
import tarfile
from pathlib import Path
from tempfile import TemporaryDirectory


CLASSIFIERS = {
    "linux-x64": ("linux-x86_64-gpl", "linux_amd64"),
    "macos-arm64": ("macosx-arm64-gpl", "darwin_aarch64"),
}
UI = Path("../ui")
RUNTIME = UI / "ui-service/build/game-runtime"


def runtime_files(platform):
    media, zstd = CLASSIFIERS[platform]
    manifest = RUNTIME / "manifest.json"
    data = json.loads(manifest.read_text(encoding="utf-8"))
    if data["schema"] != 1 or len(data["kotlin"]) != 5:
        raise ValueError("Unsupported game runtime manifest")
    if data["mediaPlatform"] != media or data["mediaNative"] not in data["media"]:
        raise ValueError(f"Missing FFmpeg runtime for {media}")
    if not data["zstd"] or not all(name.endswith(f"-{zstd}.jar") for name in data["zstd"]):
        raise ValueError(f"Expected zstd-jni for {zstd}")
    yield manifest
    for name in data["kotlin"] + data["media"] + data["zstd"] + [data["forgeguard"]]:
        if Path(name).name != name or not name.endswith(".jar"):
            raise ValueError(f"Invalid runtime jar name {name!r}")
        yield RUNTIME / name


def package(platform, version):
    output = Path("target/portable")
    output.mkdir(parents=True, exist_ok=True)
    archive = output / f"rdi-{version}-{platform}.tar.gz"
    with TemporaryDirectory() as work:
        # The Compose rdi.sh updates lib/ and launches Java. Slint runs directly.
        script = Path(work) / "rdi.sh"
        script.write_text(
            '#!/bin/sh\ncd "$(dirname "$0")" || exit 1\nexec ./rdi-launcher "$@"\n',
            encoding="utf-8",
        )
        files = {
            "rdi.sh": script,
            "rdi-launcher": Path("target/release/rdi-launcher"),
            "runtime/LICENSE.txt": Path("../../LICENSE"),
            "runtime/mod_catalog.db": UI / "mod-catalog/src/main/resources/mod_catalog.db",
        }
        if platform == "macos-arm64":
            files["RDI.command"] = UI / "nix/RDI.command"
        for path in runtime_files(platform):
            files[f"runtime/game-runtime/{path.name}"] = path
        with tarfile.open(archive, "w:gz") as tar:
            for name, path in files.items():
                info = tar.gettarinfo(str(path), arcname=f"rdi/{name}")
                if not info.isfile() or not info.size:
                    raise ValueError(f"Missing or empty file {path}")
                info.mode = 0o644 if name.startswith("runtime/") else 0o755
                with path.open("rb") as source:
                    tar.addfile(info, source)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    archive.with_suffix(".gz.sha256").write_text(f"{digest}  {archive.name}\n", encoding="ascii")


if __name__ == "__main__":
    metadata = subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"])
    launcher = next(p for p in json.loads(metadata)["packages"] if p["name"] == "rdi-launcher")
    package(sys.argv[1], launcher["version"])

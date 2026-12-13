"""Build and verify Unix Slint packages from client/launcher using rdi-release.

Rust (`rdi-release pack` and `rdi-release extract`) is the single source of truth for file
selection, binary architecture validation, platform game-runtime verification, sha1 jar folders,
and `runtime/installed.json`. This script wraps the verified files into the outer portable
`rdi-<version>-<platform>.tar.gz`, keeps the standard `client.tar.zst`, writes SHA-256 files for
both, and records `package-meta.json` for release orchestration.
"""

import hashlib
import json
import os
import subprocess
import sys
import tarfile
from pathlib import Path
from tempfile import TemporaryDirectory


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_sha256(path: Path) -> str:
    digest = sha256_file(path)
    path.with_name(f"{path.name}.sha256").write_text(f"{digest}  {path.name}\n", encoding="ascii")
    return digest


def package(platform: str) -> None:
    if platform not in ("linux-x64", "macos-arm64"):
        raise ValueError(f"Unsupported Unix platform {platform!r}")

    output = Path("target/portable")
    output.mkdir(parents=True, exist_ok=True)
    standard = output / "client.tar.zst"

    subprocess.run(
        [
            "cargo",
            "run",
            "--release",
            "--locked",
            "-p",
            "rdi-release",
            "--",
            "pack",
            "--platform",
            platform,
            "--cargo-toml",
            "Cargo.toml",
            "--launcher",
            "target/release/start",
            "--license",
            "../../LICENSE",
            "--game-runtime",
            "../ui/ui-service/build/game-runtime",
            "--mod-catalog",
            "../ui/mod-catalog/src/main/resources/mod_catalog.db",
            "--out",
            str(standard),
        ],
        check=True,
    )

    with TemporaryDirectory(prefix=f"rdi-portable-{platform}-") as work:
        root = Path(work) / "rdi"
        subprocess.run(
            [
                "cargo",
                "run",
                "--release",
                "--locked",
                "-p",
                "rdi-release",
                "--",
                "extract",
                "--platform",
                platform,
                "--package",
                str(standard),
                "--out",
                str(root),
            ],
            check=True,
        )

        installed_path = root / "runtime/installed.json"
        installed = json.loads(installed_path.read_text(encoding="utf-8"))
        if installed["platform"] != platform:
            raise ValueError(f"installed.json platform mismatch: {installed['platform']!r} != {platform!r}")
        version = installed["version"]

        expected_rel = sorted([entry["path"] for entry in installed["files"]] + ["runtime/installed.json"])
        actual_rel = sorted(
            p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()
        )
        if actual_rel != expected_rel:
            raise ValueError(f"Extracted files mismatch: actual={actual_rel} expected={expected_rel}")

        archive = output / f"rdi-{version}-{platform}.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            for rel in expected_rel:
                path = root / rel
                info = tar.gettarinfo(str(path), arcname=f"rdi/{rel}")
                if not info.isfile() or not info.size:
                    raise ValueError(f"Missing or empty file {path}")
                info.mode = 0o755 if rel == "start" else 0o644
                with path.open("rb") as source:
                    tar.addfile(info, source)

        standard_sha256 = write_sha256(standard)
        portable_sha256 = write_sha256(archive)
        meta = {
            "platform": platform,
            "version": version,
            "gitSha": os.environ.get("GITHUB_SHA", ""),
            "standardPackage": standard.name,
            "standardSha256": standard_sha256,
            "portableArchive": archive.name,
            "portableSha256": portable_sha256,
            "files": len(installed["files"]),
        }
        (output / "package-meta.json").write_text(
            json.dumps(meta, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )


if __name__ == "__main__":
    package(sys.argv[1])

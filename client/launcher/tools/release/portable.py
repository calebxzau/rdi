"""Create the portable archive from the exact files validated by rdi-release."""
import json
import tarfile
from pathlib import Path
from tempfile import TemporaryDirectory

from .artifact import digest
from .config import APP, PACKAGE, REPO, TOOL, run, win


def write_sha256(path):
    checksum = digest(path)
    path.with_name(path.name + ".sha256").write_text(f"{checksum}  {path.name}\n", encoding="ascii")
    return checksum


def package(platform, sha, output, launcher, runtime, *, native_tool=None):
    tool = native_tool or TOOL
    convert = str if native_tool else win
    standard = output / PACKAGE
    run(tool, "pack", "--platform", platform, "--cargo-toml", convert(APP / "Cargo.toml"),
        "--launcher", convert(launcher), "--license", convert(REPO / "LICENSE"),
        "--game-runtime", convert(runtime), "--out", convert(standard))

    with TemporaryDirectory(dir=output) as work:
        root = Path(work) / "rdi"
        run(tool, "extract", "--platform", platform, "--package", convert(standard), "--out", convert(root))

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
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mode = 0o755 if rel == "start" else 0o644
                with path.open("rb") as source:
                    tar.addfile(info, source)

        standard_sha256 = write_sha256(standard)
        portable_sha256 = write_sha256(archive)
        meta = {
            "platform": platform,
            "version": version,
            "gitSha": sha,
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

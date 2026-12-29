"""Run the legacy and current DM codecs locally, with optional read-only captures."""
import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile

TOOLS = Path(__file__).resolve().parent
REPO = TOOLS.parents[3]
BASELINE = "68afc4dc944adf7ed6ef7b2202cf911a303eadc0"


def captures(root):
    checksums = {}
    for line in (root / "SHA256SUMS").read_text().splitlines():
        digest, name = line.split("  ", 1)
        checksums[name] = digest
    for case in ("dm9", "dm14"):
        files = sorted((root / "replay" / case / "host/captures").glob("*/archive.bin"))
        if len(files) != 3:
            raise ValueError(f"{case}: expected three captures")
        for path in files:
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            if checksums[path.relative_to(root).as_posix()] != digest:
                raise ValueError(f"{case}: digest mismatch")
            yield path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--archive", type=Path)
    parser.add_argument("--source", type=Path, default=REPO)
    parser.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    files = list(captures(args.archive.resolve())) if args.archive else []
    build = REPO / "build" / "codec-replay"
    build.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=build) as temp:
        common = Path(temp) / "common"
        dm = common / "dm-rs"
        for crate in ("anvilrw-rs", "dm-rs"):
            source = args.source.resolve() / "common" / crate
            dest = common / crate
            shutil.copytree(source / "src", dest / "src")
            shutil.copy2(source / "Cargo.toml", dest)
        shutil.copy2(args.source.resolve() / "common/dm-rs/Cargo.lock", dm)
        probe = dm / "src/bin/codec"
        probe.mkdir(parents=True)
        for file in TOOLS.glob("*.rs"):
            shutil.copy2(file, probe)
        legacy = subprocess.check_output([
            "git", "archive", BASELINE, "common/dm-rs/src/wire"
        ], cwd=REPO)
        subprocess.run(["tar", "-xf", "-", "--strip-components=3"], input=legacy,
                       cwd=probe, check=True)
        command = ["cargo", "run", "--quiet", "--offline", "--locked", "--bin", "codec",
                   "--target-dir", build / "target"]
        if not args.baseline:
            command.extend(["--features", "client"])
        subprocess.run([*command, "--", *files], cwd=dm, check=True)


if __name__ == "__main__":
    main()

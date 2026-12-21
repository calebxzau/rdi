"""Package the host cdylib and its pinned third-party licenses for client/game-runtime."""
from pathlib import Path
import os
import subprocess
from zipfile import ZipFile, ZipInfo, ZIP_STORED

ROOT = Path(__file__).resolve().parents[1]
TARGETS = {
    "x86_64-pc-windows-msvc": ("windows-x64", "rdi_media.dll"),
    "x86_64-unknown-linux-gnu": ("linux-x64", "librdi_media.so"),
    "aarch64-apple-darwin": ("macos-arm64", "librdi_media.dylib"),
}


def main():
    host = next(line.split()[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True).splitlines() if line.startswith("host:"))
    platform, filename = TARGETS[host]
    output = ROOT / f"build/rdi-media-{platform}.jar"
    library = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release" / filename
    licenses = ROOT / "build" / host / "licenses"
    if not (licenses / "aom-patents.txt").is_file():
        raise RuntimeError("Run python native/build.py first")
    with ZipFile(output.with_suffix(".tmp"), "w") as archive:
        def add(name, path):
            # Keep unchanged byte ranges visible to the launcher's outer Zstd patches.
            archive.writestr(ZipInfo(name), path.read_bytes(), compress_type=ZIP_STORED)
        add(f"media/{platform}/{filename}", library)
        for path in sorted(licenses.glob("*.txt")):
            add("META-INF/licenses/" + path.name, path)
        add("META-INF/dependencies.toml", ROOT / "native/dependencies.toml")
    output.with_suffix(".tmp").replace(output)
    print(output)


if __name__ == "__main__":
    main()

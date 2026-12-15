"""Run JNI against the exported native archive and real MC jars, without a game install."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
CLIENT = ROOT.parents[1] / "client"
RUNTIME = CLIENT / "ui/ui-service/build/game-runtime"


def main():
    manifest = json.loads((RUNTIME / "manifest.json").read_text())
    assert manifest["schema"] == 3 and manifest["mediaAbi"] == 2
    assert manifest["media"] == [manifest["mediaNative"]]
    platform = manifest["mediaPlatform"]
    filename = {"windows-x64": "rdi_media.dll", "linux-x64": "librdi_media.so",
                "macos-arm64": "librdi_media.dylib"}[platform]
    with tempfile.TemporaryDirectory(dir=ROOT / "build", prefix="游戏 媒体-") as work:
        with ZipFile(RUNTIME / manifest["mediaNative"]) as package:
            binaries = [p for p in package.namelist() if p.endswith((".dll", ".so", ".dylib"))]
            assert binaries == [f"media/{platform}/{filename}"]
            library = Path(work) / filename
            library.write_bytes(package.read(binaries[0]))
        subprocess.run([sys.executable, "tests/encode_samples.py", library], cwd=ROOT, check=True)
        for mod in ("1.20.1-forge", "1.20.1-fabric", "1.21.1-neoforge"):
            jar = CLIENT / f"mc/{mod}/build/libs/rdi-5-mc-client-{mod}.jar"
            print(jar.name, flush=True)
            with ZipFile(jar) as core:
                names = core.namelist()
                assert "calebxzau/rdi/media/MediaLibrary.class" in names
                assert not any("mediaproc" in n.lower() or "bytedeco" in n.lower() or
                               "ffmpeg" in n.lower() for n in names)
            tests = ("AvifTest", "OpusStreamTest", "UploadTest")
            subprocess.run(["javac", "-cp", jar, "-d", work, *(f"tests/{t}.java" for t in tests)],
                           cwd=ROOT, check=True)
            for test in tests:
                subprocess.run(["java", "--enable-native-access=ALL-UNNAMED", "-Xcheck:jni",
                                "-cp", str(jar) + os.pathsep + work, test, library], cwd=ROOT, check=True)


if __name__ == "__main__":
    main()

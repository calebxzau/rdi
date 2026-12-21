"""Local integration test. Pass a Linux rdi-release binary and the four packCore output directories."""
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile


def compare(original, stored, depth=0):
    with zipfile.ZipFile(original) as before, zipfile.ZipFile(stored) as after:
        assert before.namelist() == after.namelist()
        for entry in after.infolist():
            assert entry.compress_type == zipfile.ZIP_STORED
            name = entry.filename
            left, right = before.read(name), after.read(name)
            if depth < 2 and name.startswith(("META-INF/jars/", "META-INF/jarjar/")) and name.endswith(".jar"):
                with zipfile.ZipFile(io.BytesIO(left)) as nested:
                    if not any(n.upper().endswith((".SF", ".RSA", ".DSA", ".EC")) for n in nested.namelist()):
                        compare(io.BytesIO(left), io.BytesIO(right), depth + 1)
                        continue
            assert left == right, name


def test(root, tool, outputs):
    receiver = root / "usr/local/libexec/rdi-release"
    receiver.parent.mkdir(parents=True)
    receiver.symlink_to(tool.resolve())
    script = Path(__file__).with_name("rdi-deploy")
    live = root / "opt/rdi/master/client-libs/mc-core"

    def run(*args, data=b"", success=True):
        env = dict(os.environ, RDI_DEPLOY_ROOT=str(root), SSH_ORIGINAL_COMMAND=" ".join(args))
        env.pop("SSH_CONNECTION", None)
        result = subprocess.run(["bash", script], input=data, capture_output=True, env=env)
        assert (result.returncode == 0) == success, (args, result.stderr)
        return result.stdout

    run("core-status", "../bad", success=False)
    for output in outputs:
        path, = output.glob("*.json")
        current = json.loads(path.read_bytes())
        slug = current["slug"]
        digest = current["compressedSha1"]
        jar = output / f"rdi-core-{slug}.jar"
        old = output.parent / f"libs/rdi-5-mc-client-{slug}.jar"
        compare(old, jar)
        blob = jar.with_suffix(".jar.zst").read_bytes()
        assert hashlib.sha1(jar.read_bytes()).hexdigest() == current["sha1"]
        command = ["core-zst", slug, digest, current["sha1"], str(current["size"])]
        run(*command, data=blob)
        active = live / path.name
        assert active.read_bytes() == path.read_bytes()
        assert (live / f"blobs/{digest}.jar.zst").read_bytes() == blob
        assert digest.encode() in run("core-status", slug)
        run(*command, data=blob[:-1], success=False)
        run(*command[:-1], "1", data=blob, success=False)
        run("core-rollback", slug, "0"*40, success=False)
        assert active.read_bytes() == path.read_bytes()
        active.unlink()
        run("core-rollback", slug, digest)
        assert active.read_bytes() == path.read_bytes()
        print(slug, old.stat().st_size, len(blob), f"{1-len(blob)/old.stat().st_size:.2%}")


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit("usage: core-zst-test.py <rdi-release> <build/core-release>...")
    with tempfile.TemporaryDirectory() as tmp:
        test(Path(tmp), Path(sys.argv[1]), map(Path, sys.argv[2:]))

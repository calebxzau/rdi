"""Unix migration faults, with no network, real credentials or desktop session."""
import hashlib
import os
from pathlib import Path
import platform
import subprocess
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[3] / "ui/nix/rdi.sh"


def executable(path, body):
    path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
    path.chmod(0o755)


@unittest.skipUnless((platform.system(), platform.machine()) in
                     [("Linux", "x86_64"), ("Darwin", "arm64")], "native Unix launcher")
class Migration(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="迁移 test ")
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name).resolve()
        os_id = "linux-x64" if platform.system() == "Linux" else "macos-arm64"
        arch = "amd64" if os_id == "linux-x64" else "aarch64"
        (root / "lib").mkdir()
        (root / "lib/rdi-ui.jar").write_text("legacy")
        (root / "bin").mkdir()
        (root / ".rdi-java").write_text(str(root) + "\n")
        executable(root / "bin/java", f"""
case "$1" in
    -XshowSettings:properties) echo "java.specification.version = 25"; echo "os.arch = {arch}" ;;
    *) echo old >>calls ;;
esac
""")
        executable(root / "bin/javac", "echo 'javac 25'")
        executable(root / "bin/curl", """
echo fetch >>requests
[ ! -f offline ] || exit 7
while [ "$1" != -o ]; do shift; done
cp payload "$2"
""")
        (root / "rdi/runtime").mkdir(parents=True)
        (root / "rdi/runtime/installed.json").write_text("{}")
        executable(root / "rdi/start", """
if [ "${1:-}" = --self-check ]; then
    [ "$2" = --require-runtime ] && [ ! -f check-fail ] || exit 1
    exit 0
fi
echo new >>calls
[ ! -f crash ] || exit 1
[ "$JAVA_HOME" = "$PWD" ] || exit 1
mkdir -p logs
sleep 0.1
echo ' INFO First frame' >logs/launcher.log
""")
        with tarfile.open(root / "payload", "w:gz") as tar:
            tar.add(root / "rdi", "rdi")
        sha = hashlib.sha256((root / "payload").read_bytes()).hexdigest()
        script = SCRIPT.read_text()
        pin = script.split(f"{os_id}) BOOTSTRAP_SHA=")[1].split()[0]
        (root / "rdi.sh").write_text(script.replace(pin, sha))
        self.env = dict(os.environ, PATH=f"{root}/bin:" + os.environ["PATH"], HOME=str(root),
                        RDI_SCRIPT_UPDATED="1", RDI_JAVA_HOME="", JAVA_HOME="")

    def launch(self, *args):
        p = subprocess.run(["sh", "rdi.sh", "--app-logs", *args], cwd=self.root, env=self.env,
                           capture_output=True, timeout=15)
        self.assertEqual(p.returncode, 0, (p.stdout, p.stderr))
        self.assertFalse((self.root / ".rdi-update.lock").exists())
        self.assertEqual((self.root / "lib/rdi-ui.jar").read_text(), "legacy")
        self.assertTrue((self.root / "calls").exists(), (p.stdout.decode(errors="replace"), p.stderr.decode(errors="replace")))
        return (self.root / "calls").read_text().splitlines()

    def test_bad_download(self):
        (self.root / "payload").write_text("corrupt")
        self.assertEqual(self.launch(), ["old"])
        self.assertFalse((self.root / "runtime").exists())

    def test_failure_then_retry(self):
        offline = self.root / "offline"
        offline.touch()
        self.assertEqual(self.launch(), ["old"])
        offline.unlink()
        (self.root / "check-fail").touch()
        self.assertEqual(self.launch(), ["old", "old"])
        self.assertFalse((self.root / "start").exists())
        (self.root / "check-fail").unlink()
        self.assertEqual(self.launch(), ["old", "old", "new"])

    def test_preserve_collision(self):
        (self.root / "start").write_text("unrelated")
        self.assertEqual(self.launch(), ["old"])
        self.assertEqual((self.root / "start").read_text(), "unrelated")

    def test_resume_after_rename(self):
        executable(self.root / "bin/mv", """
if [ "$1" = runtime/.n4-start ]; then exit 1; fi
exec /bin/mv "$@"
""")
        self.assertEqual(self.launch(), ["old"])
        (self.root / "bin/mv").unlink()
        self.assertEqual(self.launch(), ["old", "new"])
        self.assertEqual((self.root / "requests").read_text(), "fetch\n")

    def test_failed_first_launch_needs_explicit_retry(self):
        (self.root / "crash").touch()
        self.assertEqual(self.launch(), ["new", "old"])
        (self.root / "crash").unlink()
        self.assertEqual(self.launch(), ["new", "old", "old"])
        self.assertEqual(self.launch("--retry-migration")[-1], "new")
        self.assertEqual(self.launch()[-1], "new")
        self.assertEqual(self.launch("--legacy")[-1], "old")
        self.assertEqual((self.root / "requests").read_text(), "fetch\n")

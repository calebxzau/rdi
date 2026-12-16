"""Unix migration faults, with no network, real credentials or desktop session."""
import hashlib
import os
from pathlib import Path
import platform
import subprocess
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[2] / "nix/rdi.sh"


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
        (root / "lib").mkdir()
        (root / "lib/rdi-ui.jar").write_text("legacy")
        (root / "bin").mkdir()
        (root / ".rdi-java").write_text(str(root) + "\n")
        executable(root / "bin/java", "echo old >>calls")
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
echo "$*" >args
echo "${RDI_PROTO_SERVER:-}" >server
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

    def launch(self, *args, fail=False):
        p = subprocess.run(["sh", "rdi.sh", "--app-logs", *args], cwd=self.root, env=self.env,
                           capture_output=True, timeout=15)
        if fail:
            self.assertNotEqual(p.returncode, 0)
            self.assertIn("错误", p.stderr.decode())
        else:
            self.assertEqual(p.returncode, 0, (p.stdout, p.stderr))
        self.assertFalse((self.root / ".rdi-update.lock").exists())
        calls = self.root / "calls"
        return calls.read_text().splitlines() if calls.exists() else []

    def test_shortcuts_offline_without_lib(self):
        (self.root / "lib").rename(self.root / "saved")
        old_args = ["--legacy", "--no-update", "--select-java", "--jvmArg=-Dfoo='a b'"]
        self.assertEqual(self.launch(*old_args), ["new"])
        (self.root / "offline").touch()
        (self.root / "runtime/.n4-installed").unlink()
        self.env.pop("RDI_SCRIPT_UPDATED")
        self.env["RDI_DEBUG_URL"] = "http://127.0.0.1:12345"
        self.assertEqual(self.launch(*old_args, "--debug", "--solid-window"), ["new", "new"])
        self.assertEqual((self.root / "requests").read_text(), "fetch\n")
        self.assertEqual((self.root / "args").read_text().strip(), "--solid-window")
        self.assertEqual((self.root / "server").read_text().strip(), self.env["RDI_DEBUG_URL"])

    def test_bad_download(self):
        (self.root / "payload").write_text("corrupt")
        self.assertEqual(self.launch(fail=True), [])
        self.assertFalse((self.root / "runtime").exists())

    def test_failure_then_retry(self):
        offline = self.root / "offline"
        offline.touch()
        self.assertEqual(self.launch(fail=True), [])
        offline.unlink()
        (self.root / "check-fail").touch()
        self.assertEqual(self.launch(fail=True), [])
        self.assertFalse((self.root / "start").exists())
        (self.root / "check-fail").unlink()
        self.assertEqual(self.launch(), ["new"])
        self.assertEqual((self.root / "lib/rdi-ui.jar").read_text(), "legacy")

    def test_preserve_collision(self):
        (self.root / "start").write_text("unrelated")
        self.assertEqual(self.launch(fail=True), [])
        self.assertEqual((self.root / "start").read_text(), "unrelated")

    def test_resume_after_rename(self):
        executable(self.root / "bin/mv", """
if [ "$1" = runtime/.n4-start ]; then exit 1; fi
exec /bin/mv "$@"
""")
        self.assertEqual(self.launch(fail=True), [])
        (self.root / "bin/mv").unlink()
        self.assertEqual(self.launch(), ["new"])
        self.assertEqual((self.root / "requests").read_text(), "fetch\n")

    def test_failed_first_launch_needs_explicit_retry(self):
        (self.root / "crash").touch()
        self.assertEqual(self.launch(fail=True), ["new"])
        (self.root / "crash").unlink()
        self.assertEqual(self.launch(fail=True), ["new"])
        self.assertEqual(self.launch("--retry-migration")[-1], "new")
        self.assertEqual(self.launch()[-1], "new")
        self.assertEqual(self.launch("--legacy"), ["new"] * 4)
        self.assertEqual((self.root / "requests").read_text(), "fetch\n")

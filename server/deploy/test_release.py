"""Receiver tests. Never call production SSH or sudo."""
from contextlib import redirect_stdout
import hashlib
from io import BytesIO, StringIO
from pathlib import Path
import runpy
import shutil
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

here = Path(__file__).parent
master = runpy.run_path(str(here / "master-release"))
launcher = runpy.run_path(str(here / "launcher-release"))


def jar(payload):
    buf = BytesIO()
    with ZipFile(buf, "w") as archive:
        archive.writestr("META-INF/MANIFEST.MF", "Main-Class: calebxzhou.rdi.master.RDIKt\n")
        archive.writestr("calebxzhou/rdi/master/RDIKt.class", payload)
    return buf.getvalue()


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Receiver(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.state = self.root / "state"
        self.live = self.root / "master" / "ihq.jar"
        self.live.parent.mkdir()
        self.live.write_bytes(jar("old"))
        self.live.parent.chmod(0o555)
        self.addCleanup(self.live.parent.chmod, 0o755)
        self.old = sha(self.live.read_bytes())
        self.data = jar("new")
        self.new = sha(self.data)

    def invoke(self, *args):
        with patch("sys.stdin") as stdin, redirect_stdout(StringIO()):
            stdin.buffer = BytesIO(self.data)
            master["run"](self.live.parent, self.state, args)

    def test_release_and_rollback(self):
        inode = self.live.stat().st_ino
        self.invoke("master-stage", self.new)
        self.assertEqual(self.old, sha(self.live.read_bytes()))
        self.invoke("master-release", self.new, self.old)
        self.assertEqual(self.data, self.live.read_bytes())
        backup = self.state / "archive" / (self.old + ".jar")
        self.assertNotEqual(inode, backup.stat().st_ino)
        self.assertEqual(self.old, sha(backup.read_bytes()))
        self.assertEqual(inode, self.live.stat().st_ino)
        self.invoke("master-release", self.new, self.old)
        self.invoke("master-rollback", self.old, self.new)
        self.assertEqual(self.old, sha(self.live.read_bytes()))
        self.assertEqual(inode, self.live.stat().st_ino)
        self.assertEqual([self.live], list(self.live.parent.iterdir()))

    def test_write_failure_restores_backup(self):
        self.invoke("master-stage", self.new)
        copy = shutil.copyfileobj

        def partial_write(src, dest):
            if src.name == str(self.state / "ihq.candidate.jar"):
                dest.write(src.read(10))
                raise OSError("interrupted")
            copy(src, dest)

        with patch("shutil.copyfileobj", partial_write), self.assertRaisesRegex(OSError, "restored"):
            self.invoke("master-release", self.new, self.old)
        self.assertEqual(self.old, sha(self.live.read_bytes()))

    def test_rollback_after_interruption(self):
        self.invoke("master-stage", self.new)
        self.invoke("master-release", self.new, self.old)
        self.live.write_bytes(b"partial")
        self.invoke("master-rollback", self.old, sha(b"partial"))
        self.assertEqual(self.old, sha(self.live.read_bytes()))

    def test_refuses_linked_live_file(self):
        self.invoke("master-stage", self.new)
        self.live.parent.chmod(0o755)
        other = self.root / "other.jar"
        self.live.rename(other)
        self.live.symlink_to(other)
        with self.assertRaises(ValueError):
            self.invoke("master-release", self.new, self.old)
        self.live.unlink()
        self.live.hardlink_to(other)
        with self.assertRaises(ValueError):
            self.invoke("master-release", self.new, self.old)
        self.assertEqual(self.old, sha(other.read_bytes()))

    def test_corruption_and_stale_baseline(self):
        self.invoke("master-stage", self.new)
        with self.assertRaises(ValueError):
            self.invoke("master-stage", self.old)
        with self.assertRaises(ValueError):
            self.invoke("master-release", self.new, "a" * 64)
        self.assertEqual(self.old, sha(self.live.read_bytes()))
        self.assertEqual(self.data, (self.state / "ihq.candidate.jar").read_bytes())

    def test_unknown_commands_and_paths(self):
        for args in [("bash",), ("master-status", "x"), ("master-stage", "../x"),
                     ("master-rollback", "../../ihq.jar", self.old)]:
            with self.assertRaises(ValueError):
                self.invoke(*args)

    def test_invalid_frame(self):
        for n, body in enumerate([b"../x 1 ", b"prepared/manifest.json 8 ", b"client.tar.zst 536870913 ",
                                  b"client.tar.zst 1 ", b"prepared/blobs/something.zst 1 "]):
            folder = self.root / str(n)
            with self.assertRaises(ValueError):
                launcher["receive"](folder, BytesIO(body + b"0" * 64 + b"\nx\n"))
        self.assertFalse((self.root / "x").exists())

    def test_bad_arguments(self):
        (self.root / "launcher").mkdir()
        (self.root / "updaters").mkdir()
        for args in [["launcher-release", "--confirm", "other", "1", "-", self.new],
                     ["launcher-rollback", "--confirm", "linux-x64", "../../etc", "-", self.old],
                     ["launcher-cleanup", "--confirm", "extra"], ["launcher-cleanup", "--force"]]:
            with self.assertRaises(ValueError):
                launcher["run"](self.root, "/nonexistent", args)


if __name__ == "__main__":
    unittest.main()

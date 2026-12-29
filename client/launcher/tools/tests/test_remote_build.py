"""Offline builder tests. Replace SSH with a shell rooted in a temporary home."""
import hashlib
import io
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from tools.release import build_inputs, config, remote_build
from tools.release.config import Build, Paths, PLATFORMS, WIN


class RemoteBuildTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.paths = Paths(self.root, None, None)
        self.enterContext(patch.dict(os.environ, {"HOME": str(self.root)}, clear=True))
        self.enterContext(patch.object(config, "REPO", self.root))
        self.enterContext(patch.object(config, "INPUTS", ["client/launcher"]))
        self.launcher = self.root / "client/launcher"
        self.launcher.mkdir(parents=True)
        (self.launcher / "source").write_text("committed")
        (self.root / "outside").write_text("excluded")
        self.git("init", "-q")
        self.identity = self.commit()
        self.commands = []
        run = subprocess.run

        def ssh(args, **kwargs):
            if args[0] == "ssh":
                self.commands.append(args[-1])
                self.assertEqual(args[-2], "rdi-build@rdi6")
                args = ["bash", "-c", args[-1]]
                kwargs["cwd"] = self.root
                kwargs["stderr"] = subprocess.PIPE
                if kwargs["stdout"] is None:
                    kwargs["stdout"] = subprocess.PIPE
            return run(args, **kwargs)

        self.enterContext(patch.object(subprocess, "run", side_effect=ssh))

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self):
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "fixture")
        return Build("6.8.4", self.git("rev-parse", "HEAD"), "test")

    def test_account(self):
        self.assertIn("StrictHostKeyChecking=yes", remote_build._ssh())
        self.assertIn(str(self.root / ".ssh/rdi-build"), remote_build._ssh())
        for host in ("root@rdi6", "rdi-deploy@rdi6", "rdi-build@rdi6 -o ProxyCommand=bad"):
            with patch.dict(os.environ, RDI_BUILD_HOST=host), self.assertRaises(ValueError):
                remote_build._ssh()

    def test_snapshot_rejects_links_and_private_keys(self):
        for name in ("link", "secret.key"):
            with self.subTest(name=name):
                path = self.launcher / name
                if name == "link":
                    path.symlink_to(self.root / "outside")
                else:
                    path.write_text("secret")
                identity = self.commit()
                with tempfile.TemporaryFile() as stream, self.assertRaises(ValueError):
                    remote_build._snapshot(identity, stream)
                path.unlink()

    def test_partial_worker_and_scoped_cleanup(self):
        worker = self.launcher / "tools/release/worker.py"
        worker.parent.mkdir(parents=True)
        worker.write_text("""
import sys
from pathlib import Path
root = Path(sys.argv[2])
assert root.is_absolute() and root.name == "out"
assert Path(sys.argv[4]) == root.parent / "mirror"
assert sys.argv[5:7] == ["--version", "6.8.4"]
assert sys.argv[7] == "--sha" and len(sys.argv[8]) == 40
assert sys.argv[9:] == ["windows-x64", "linux-x64", "macos-arm64"]
assert Path("source").read_text() == "committed"
assert not (root.parent / "src/outside").exists()
assert not (root.parent / "src/.git").exists()
sys.exit(2)
""")
        identity = self.commit()
        (self.launcher / "source").write_text("dirty")
        keep = self.root / "work/other"
        keep.mkdir(parents=True)
        with patch.object(build_inputs, "sync") as sync:
            with remote_build.session(self.paths, identity, PLATFORMS) as remote:
                sync.assert_called_once_with(self.paths, PLATFORMS, remote)
                self.assertEqual(remote.worker_status, 2)
                job = Path(remote.job_dir)
                self.assertEqual(remote.run("pwd", capture=True), str(job))
                for platform in (WIN, PLATFORMS[-1]):
                    names = remote_build.required_files(platform, identity.version)
                    names.add("prepared/blobs/" + "a" * 40 + ".zst")
                    names.add("prepared/patches/" + "a" * 40 + "-" + "b" * 40 + ".zst")
                    for name in names:
                        path = job / "out" / platform / name
                        path.parent.mkdir(parents=True, exist_ok=True)
                        path.write_bytes(b"\x00\n" + name.encode())
                    folder = self.root / platform
                    folder.mkdir()
                    remote.fetch(platform, folder)
                    for name in names:
                        self.assertEqual((folder / name).read_bytes(), b"\x00\n" + name.encode())
                    with self.assertRaises(ValueError):
                        remote.fetch(platform, folder)
                missing = self.root / PLATFORMS[1]
                missing.mkdir()
                with self.assertRaises(subprocess.CalledProcessError):
                    remote.fetch(PLATFORMS[1], missing)
        self.assertFalse(job.exists())
        self.assertTrue(keep.exists())
        self.assertEqual(sum("tools.release.worker" in cmd for cmd in self.commands), 1)

    def test_bad_snapshot_never_runs_worker(self):
        with patch.object(remote_build, "_snapshot", return_value="0" * 64):
            with self.assertRaises(subprocess.CalledProcessError):
                with remote_build.session(self.paths, self.identity, [WIN]):
                    self.fail("构建应在快照校验时中止")
        self.assertEqual(list((self.root / "work").iterdir()), [])
        self.assertFalse(any("tools.release.worker" in cmd for cmd in self.commands))

    def test_reject_invalid_outputs(self):
        checksum = hashlib.sha256(b"a").hexdigest().encode()
        header = b"client.tar.zst 1 " + checksum + b"\n"
        for payload in (header + b"b\n", header + b"a", header + b"a\nextra",
                        (header + b"a") * 2 + b"\n", b"\n",
                        b"../outside 1 " + checksum + b"\na\n",
                        b"source.txt 1 " + checksum + b"\na\n",
                        b"prepared/../outside 1 " + checksum + b"\na\n"):
            with self.subTest(payload=payload), tempfile.TemporaryDirectory() as tmp:
                with self.assertRaises(ValueError):
                    remote_build._receive(io.BytesIO(payload), Path(tmp), {config.PACKAGE})

    def test_invalid_remote_files(self):
        remote = remote_build.Remote(self.identity, [WIN])
        remote.job_dir = str(self.root)
        out = self.root / "out" / WIN
        out.mkdir(parents=True)
        folder = self.root / "download"
        folder.mkdir()
        link = out / config.PACKAGE
        link.symlink_to(self.root / "outside")
        with self.assertRaises(subprocess.CalledProcessError):
            remote.fetch(WIN, folder)
        link.unlink()
        (out / "source.txt").write_text("untrusted")
        with self.assertRaises(subprocess.CalledProcessError):
            remote.fetch(WIN, folder)
        self.assertEqual(list(folder.iterdir()), [])

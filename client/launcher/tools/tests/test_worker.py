import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from tools.release import worker
from tools.release.config import INSTALLER, PACKAGE, PLATFORMS, WIN, Build


class WorkerTest(unittest.TestCase):
    def setUp(self):
        self.base = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.output = self.base / "out"
        self.mirror = self.base / "mirror"
        self.mirror.mkdir()
        self.cache = self.base / "cache"
        self.identity = Build("6.10.0", "a" * 40, "detached")
        self.app = self.base / "client/launcher"
        self.app.mkdir(parents=True)
        (self.app / "Cargo.toml").write_text('[package]\nversion = "6.10.0"\n')
        self.enterContext(patch.object(worker, "APP", self.app))
        self.enterContext(patch.object(worker, "package_key", side_effect=lambda i, p, env: [i.sha, p]))
        self.enterContext(patch.object(worker, "build_env", return_value={"PYTHONPATH": "win-cross"}))
        self.enterContext(patch.object(worker.media, "media_jar", return_value=self.cache / "media.jar"))
        self.enterContext(patch.object(worker.portable, "win", side_effect=AssertionError("WSL path conversion")))

    def cargo(self, directory, cache, env, target=None, *args):
        binaries = cache / "release"
        binaries.mkdir(parents=True, exist_ok=True)
        if target is None:
            (binaries / "rdi-release").write_bytes(b"native")
        elif directory.name == "installer":
            self.assertEqual(Path(env["RDI_INSTALLER_PACKAGE"]).read_bytes(), WIN.encode())
            (binaries / INSTALLER).write_bytes(b"installer")
        else:
            name = "start.exe" if target == worker.WINDOWS_TARGET else "start"
            (binaries / name).write_bytes(target.encode())
        return binaries

    def rust(self, tool, operation, *args):
        self.assertEqual(tool, self.cache / "launcher-native/release/rdi-release")
        dest = Path(args[args.index("--out") + 1])
        platform = args[args.index("--platform") + 1]
        if operation == "runtime":
            dest.mkdir()
        elif operation == "pack":
            launcher = Path(args[args.index("--launcher") + 1])
            expected = worker.WINDOWS_TARGET if platform == WIN else worker.TARGETS[platform]
            self.assertEqual(launcher.read_bytes(), expected.encode())
            dest.write_bytes(platform.encode())
        elif operation == "extract":
            (dest / "runtime").mkdir(parents=True)
            (dest / "start").write_bytes(b"launcher")
            installed = dict(platform=platform, version=self.identity.version, files=[dict(path="start")])
            (dest / "runtime/installed.json").write_text(json.dumps(installed))
        else:
            self.fail(operation)

    def prepare(self, command, **kwargs):
        self.assertEqual(command[1:7], ["prepare-batch", "--mirror", self.mirror, "--version",
                                        self.identity.version, "--root"])
        for platform in command[8:]:
            prepared = command[7] / platform / "prepared"
            prepared.mkdir()
            (prepared / "manifest.json").write_bytes(b"manifest")
            if platform != self.failed:
                (prepared / "baseline.txt").write_bytes(b"base")
        return subprocess.CompletedProcess(command, int(self.failed is not None))

    def build(self, failed=None):
        self.failed = failed
        with patch.object(worker, "cargo", side_effect=self.cargo), \
                patch.object(worker, "verify_windows") as verify, \
                patch.object(worker, "run", side_effect=self.rust), \
                patch.object(worker.portable, "run", side_effect=self.rust), \
                patch.object(worker.subprocess, "run", side_effect=self.prepare):
            status = worker.worker(self.output, self.mirror, self.identity, PLATFORMS, self.cache)
        verify.assert_called_once()
        return status

    def test_builds_all_platforms_with_native_tool(self):
        self.assertEqual(self.build(), 0)
        self.assertEqual({p.name for p in self.output.iterdir()}, set(PLATFORMS))
        self.assertTrue((self.output / WIN / INSTALLER).is_file())
        for platform in PLATFORMS:
            folder = self.output / platform
            self.assertEqual((folder / PACKAGE).read_bytes(), platform.encode())
            self.assertTrue((folder / "prepared/baseline.txt").is_file())
            if platform != WIN:
                self.assertTrue((folder / f"rdi-{self.identity.version}-{platform}.tar.gz").is_file())

    def test_new_baseline_reuses_packages_but_runs_preparation_again(self):
        self.assertEqual(self.build(), 0)
        self.output = self.base / "retry"
        self.failed = None
        with patch.object(worker, "cargo", side_effect=self.cargo) as cargo, \
                patch.object(worker.subprocess, "run", side_effect=self.prepare) as prepare:
            status = worker.worker(self.output, self.mirror, self.identity, PLATFORMS, self.cache)
        self.assertEqual(status, 0)
        cargo.assert_called_once()
        prepare.assert_called_once()
        self.assertEqual(prepare.call_args.args[0][8:], list(PLATFORMS))

    def test_partial_prepare_keeps_only_verified_candidates(self):
        self.assertEqual(self.build(failed="linux-x64"), 1)
        self.assertEqual({p.name for p in self.output.iterdir()}, {WIN, "macos-arm64"})

    def test_rejects_stale_output(self):
        self.output.mkdir()
        (self.output / WIN).mkdir()
        with self.assertRaisesRegex(ValueError, "非空"):
            worker.worker(self.output, self.mirror, self.identity, PLATFORMS, self.cache)

    def test_cross_build_cleans_local_packages_only(self):
        (self.app / "Cargo.lock").write_text(
            '[[package]]\nname="local"\n[[package]]\nname="registry"\nsource="registry+example"\n'
        )
        self.cache.mkdir()
        (self.cache / "CACHEDIR.TAG").touch()
        with patch.object(worker.subprocess, "run") as run:
            binary = worker.cargo(self.app, self.cache, os.environ, worker.TARGETS["linux-x64"])
        clean, build = (call.args[0] for call in run.call_args_list)
        self.assertEqual(clean[-4:], ["--target", "x86_64-unknown-linux-gnu", "-p", "local"])
        self.assertEqual(build[:4], ["cargo", "zigbuild", "--target", "x86_64-unknown-linux-gnu.2.35"])
        self.assertEqual(binary, self.cache / "x86_64-unknown-linux-gnu/release")

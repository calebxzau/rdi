"""Simulate the two build accounts with separate local directories, without SSH."""
import contextlib
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from types import SimpleNamespace

from tools.release import build_inputs as inputs
from tools.release.artifact import digest
from tools.release.config import Paths, WIN


class BuildInputsTest(unittest.TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, HOME=str(self.home)))
        self.paths = Paths(self.home / "local", None, None)
        self.enterContext(patch.object(inputs, "REPO", self.home / "src"))
        self.files = self.paths.mirror / WIN
        self.files.mkdir(parents=True)
        self.blob = self.paths.mirror / "blobs" / ("a" * 40 + ".zst")
        self.blob.parent.mkdir()
        self.blob.write_bytes(b"old")
        (self.files / "latest.txt").write_text("1")
        self.manifest = self.files / "1.json"
        self.manifest.write_text(json.dumps(dict(platform=WIN, version="1", files=[
            dict(slot="launcher", sha1="a"*40, patches=[{"from": "b"*40}]),
            dict(slot="retired", sha1="c"*40)])))

    def run_sync(self):
        with tempfile.TemporaryDirectory(dir=self.home) as job, contextlib.chdir(job):
            Path("mirror").mkdir()
            inputs.sync(self.paths, [WIN], SimpleNamespace(run=self.run_remote))
            self.assertEqual((Path("mirror") / self.blob.relative_to(self.paths.mirror)).read_bytes(), b"old")
            return json.loads(Path("missing.json").read_text())

    def run_remote(self, cmd, stdin, capture=False):
        if capture:
            with contextlib.redirect_stdout(io.StringIO()) as out:
                inputs.plan(stdin)
            return out.getvalue()
        inputs.receive(stdin)

    def test_selected_history_cache_repair_and_roll_forward(self):
        self.assertEqual(len(self.run_sync()), 3)
        self.assertEqual(self.run_sync(), {})
        (self.home / "cache/update/blobs" / self.blob.name).write_bytes(b"BAD")
        self.assertEqual(list(self.run_sync()), ["mirror/blobs/" + self.blob.name])
        (self.files / "latest.txt").write_text("2")
        self.assertEqual(list(self.run_sync()), [f"mirror/{WIN}/latest.txt"])

    def test_corrupt_stream_cannot_replace_cache(self):
        with contextlib.chdir(self.home):
            inputs.plan(io.BytesIO(json.dumps({"mirror/blobs/example": [digest(self.blob), 3]}).encode()))
            for stream in (b"BAD", b"no"):
                with self.assertRaises(ValueError):
                    inputs.receive(io.BytesIO(stream))
                self.assertFalse(Path("cache/update/blobs/example").exists())

    def test_reject_invalid_manifest_and_traversal(self):
        self.manifest.write_text(json.dumps(dict(platform=WIN, version="1",
                                                files=[dict(slot="launcher", sha1="../bad")])))
        with self.assertRaises(ValueError):
            inputs.history(self.paths.mirror, WIN)
        for name in ("/tmp/test", "mirror/../test", "cache/unrelated/path"):
            with self.assertRaises(ValueError):
                inputs.target(name)

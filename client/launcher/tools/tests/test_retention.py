"""Local retention tests with real candidate files and no external processes."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import release
from tools.release import retention
from tools.release.artifact import Candidate, archive, digest
from tools.release.config import Build, Paths, INSTALLER, PACKAGE, UNIX, WIN


class RetentionTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.paths = Paths(self.root, None, None)
        self.enterContext(patch.object(Paths, "load", return_value=self.paths))

    def publish(self, version, platform=WIN):
        item = Candidate(self.paths, Build(version, "a" * 40, "dev"), platform)
        folder = item.folder
        mirror = self.paths.mirror / platform
        mirror.mkdir(parents=True, exist_ok=True)
        manifest = dict(version=version, platform=platform, schema=1, files=[dict(sha1="b"*40, patches=[])])
        data = json.dumps(manifest)
        (mirror / (version + ".json")).write_text(data)
        (mirror / "latest.txt").write_text(version)
        prepared = folder / "prepared"
        prepared.mkdir(parents=True)
        (prepared / "manifest.json").write_text(data)
        (prepared / "baseline.txt").write_text("baseline")
        (folder / PACKAGE).write_bytes(b"package")
        if platform == WIN:
            (folder / INSTALLER).write_bytes(b"installer")
            archive(folder, self.root / "installers" / version, item.hashes(folder), True)
        else:
            portable = f"rdi-{version}-{platform}.tar.gz"
            (folder / portable).write_bytes(b"portable")
            meta = dict(platform=platform, version=version, gitSha=item.build.sha,
                        standardPackage=PACKAGE, portableArchive=portable,
                        standardSha256=digest(folder / PACKAGE), portableSha256=digest(folder / portable))
            (folder / "package-meta.json").write_text(json.dumps(meta))
            for name in (PACKAGE, portable):
                (folder / (name + ".sha256")).write_text(f"{digest(folder / name)}  {name}")
        source = item.identity() | item.hashes(folder) | dict(source="local-zigbuild")
        (folder / "source.txt").write_text("".join(f"{k}={v}\n" for k, v in source.items()))
        return folder

    def test_numeric_history_and_receipt(self):
        old, prev, latest = map(self.publish, ("6.9.9", "6.10.0", "6.10.1"))
        history = self.root / "release-history"
        self.assertEqual(release.main(["cleanup-local", WIN, "--dry-run"]), 0)
        self.assertTrue(old.exists())
        self.assertFalse(history.exists())
        expected = digest(old / INSTALLER)
        self.assertEqual(release.main(["cleanup-local", WIN, "--confirm"]), 0)
        self.assertFalse(old.exists())
        self.assertFalse((self.root / "installers/6.9.9").exists())
        self.assertTrue(prev.exists() and latest.exists())
        record = json.loads(next(history.rglob("*.json")).read_bytes())
        self.assertEqual((record["version"], record["git_sha"], record["installer_sha256"]), ("6.9.9", "a"*40, expected))
        self.assertEqual(retention.clean(self.paths, WIN, True), 0)

    def test_bootstrap_platform_and_rollback(self):
        for platform in UNIX:
            bootstrap, old, prev, current, newer = [self.publish(v, platform) for v in
                                                     ("6.8.5", "6.9.0", "6.9.1", "6.9.2", "6.9.3")]
            (self.paths.mirror / platform / "latest.txt").write_text("6.9.2")
            self.assertGreater(retention.clean(self.paths, platform, True), 0)
            self.assertTrue(all(f.exists() for f in (bootstrap, prev, current, newer)))
            self.assertFalse(old.exists())

    def test_unpublished_changed_and_unknown_files_survive(self):
        folders = [self.publish(f"6.9.{n}") for n in range(9)]
        (self.paths.mirror / WIN / "6.9.0.json").unlink()
        (folders[1] / "prepared/manifest.json").write_text("{}")
        (folders[2] / "other").write_text("mine")
        (folders[3] / PACKAGE).write_text("changed")
        (folders[4] / "link").symlink_to(folders[3] / PACKAGE)
        (self.root / "installers/6.9.5" / INSTALLER).write_bytes(b"other")
        (folders[6].parents[1] / ("b"*40) / WIN).mkdir(parents=True)
        self.assertEqual(retention.clean(self.paths, WIN, True), 0)
        self.assertTrue(all(f.exists() for f in folders))
        self.assertFalse((self.root / "release-history").exists())

    def test_auto_cleanup_only_after_confirmed_success(self):
        with patch.object(Build, "current", return_value=Build("6.10.1", "a"*40, "dev")), \
                patch.object(release.ssh, "switch") as switch, patch.object(retention, "clean") as clean:
            self.assertEqual(release.main(["publish", WIN, "--dry-run"]), 0)
            self.assertEqual(release.main(["rollback", WIN, "6.9.9", "--confirm"]), 0)
            clean.assert_not_called()
            switch.side_effect = [ValueError("publish failed"), None]
            clean.side_effect = OSError("history unavailable")
            self.assertEqual(release.main(["publish", WIN, UNIX[0], "--confirm"]), 2)
            clean.assert_called_once_with(self.paths, UNIX[0], True)

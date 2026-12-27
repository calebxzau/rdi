"""Verify Windows draft assets and dispatch inputs without contacting GitHub."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from tools.release import github
from tools.release.artifact import Candidate
from tools.release.config import Build, INSTALLER, PACKAGE, Paths, WIN


class WindowsActionsTest(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.paths = Paths(root, None, None)
        self.build = Build("6.8.4", "a" * 40, "dev")
        self.item = Candidate(self.paths, self.build, WIN)
        folder = self.item.folder
        (folder / "prepared").mkdir(parents=True)
        (folder / "prepared/manifest.json").write_text("{}")
        (folder / "prepared/baseline.txt").write_text("baseline")
        (folder / PACKAGE).write_bytes(b"package")
        self.installer = folder / INSTALLER
        self.installer.write_bytes(b"installer")
        self.hashes = self.item.hashes(folder)
        source = self.item.identity() | self.hashes
        (folder / "source.txt").write_text("".join(f"{key}={value}\n" for key, value in source.items()))

    def test_only_installer_uploaded_and_dispatched_with_its_hash(self):
        token = "b" * 32
        draft = dict(id=19, draft=True, tag_name=f"launcher-test-{token}", assets=[dict(name=INSTALLER)])
        entry = dict(databaseId=9, headSha=self.build.sha, headBranch=self.build.branch,
                     event="workflow_dispatch", displayTitle=f"tests [{token}]")
        view = dict(entry, workflowName=github.TITLE, status="completed", conclusion="success",
                    url="https://github.com/owner/repo/actions/runs/9",
                    jobs=[dict(name=f"test {WIN}", conclusion="success")])
        with patch.object(github.secrets, "token_hex", return_value=token), \
                patch.object(github, "git", side_effect=["https://github.com/owner/repo.git", self.build.sha]), \
                patch.object(github, "output", side_effect=map(json.dumps, [draft, [entry], view, draft])), \
                patch.object(github, "run") as run:
            results = github.test_candidates(self.paths, self.build, [WIN])
        self.assertEqual(results, {WIN: True})
        upload, dispatch, cleanup = run.call_args_list
        self.assertEqual(upload.args, ("gh", "release", "upload", draft["tag_name"], "-R", "owner/repo", self.installer))
        self.assertIn(f"{WIN}={self.hashes['installer_sha256']}", dispatch.args)
        self.assertNotIn(self.hashes["package_sha256"], str(dispatch.args))
        self.assertEqual(cleanup.args[-2:], ("DELETE", "repos/owner/repo/releases/19"))

    def test_changed_installer_rejected_before_upload(self):
        self.installer.write_bytes(b"changed")
        with patch.object(github, "git") as git, patch.object(github, "run") as run:
            with self.assertRaises(ValueError):
                github.test_candidates(self.paths, self.build, [WIN])
            git.assert_not_called()
            run.assert_not_called()

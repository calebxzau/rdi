"""Offline regression tests. All release paths and external services are isolated."""
import contextlib
import io
import json
import os
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

import release
from tools.release import artifact, config, github, media, ssh
from tools.release.config import Build, Paths, INSTALLER, PACKAGE, WIN

LINUX, MAC = config.PLATFORMS[1:]
IDENTITY = Build("6.8.4", "a" * 40, "dev")


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="隔离 测试")
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.enterContext(patch.dict(os.environ, {"RDI_RELEASE_ISOLATED_ROOT": str(self.base)}, clear=True))
        self.enterContext(patch.object(config, "win", lambda p: "W:" + str(p)))
        self.enterContext(patch.object(artifact, "win", str))
        self.enterContext(patch.object(release, "win", str))
        self.messages = io.StringIO()
        self.enterContext(contextlib.redirect_stdout(self.messages))
        self.enterContext(contextlib.redirect_stderr(self.messages))
        self.paths = Paths.load("publish", [WIN])
        self.enterContext(patch.object(release, "TOOL", Path(__file__)))
        self.enterContext(patch.object(Build, "current", return_value=IDENTITY))
        self.enterContext(patch.object(config, "git", side_effect=lambda *a: IDENTITY.sha if a[0] == "rev-parse" else ""))
        self.tool = self.enterContext(patch.object(release.build, "release_tool"))
        self.original_windows = release.build.windows
        self.windows = self.enterContext(patch.object(release.build, "windows", side_effect=self.local))
        self.command = self.enterContext(patch.object(release, "run"))
        self.rust = self.enterContext(patch.object(artifact, "run", side_effect=self.native))
        self.ci = self.enterContext(patch.object(release, "Workflow"))
        self.ci.return_value.id = "10"
        self.ci.return_value.url = "https://example.invalid/10"
        self.ci.return_value.download.side_effect = self.download

    def test_deploy_account(self):
        with patch("subprocess.run") as command:
            for host in ("admin@rdi6", "rdi6", "rdi-deploy@admin@rdi6"):
                with patch.dict(os.environ, RDI_DEPLOY_HOST=host), self.assertRaises(ValueError):
                    ssh.remote("launcher-status")
            command.assert_not_called()
            ssh.remote("launcher-status")
            self.assertIn("rdi-deploy@rdi6", command.call_args.args[0])

    def item(self, platform=WIN):
        return artifact.Candidate(self.paths, IDENTITY, platform)

    def cli(self, args, expected=0):
        self.assertEqual(release.main(args.split()), expected, self.messages.getvalue())

    @staticmethod
    def native(tool, command, *args):
        if command == "prepare":
            out = Path(args[args.index("--out") + 1])
            out.mkdir(exist_ok=True)
            (out / "manifest.json").write_text("{}")
            (out / "baseline.txt").write_text("baseline")

    @staticmethod
    def local(folder, cache=None):
        (folder / PACKAGE).write_bytes(b"package")
        (folder / INSTALLER).write_bytes(b"installer")

    @staticmethod
    def download(platform, sha, folder):
        portable = f"rdi-{IDENTITY.version}-{platform}.tar.gz"
        meta = dict(platform=platform, gitSha=sha, version=IDENTITY.version,
                    standardPackage=PACKAGE, portableArchive=portable)
        for name, field in [(PACKAGE, "standardSha256"), (portable, "portableSha256")]:
            (folder / name).write_bytes(name.encode())
            meta[field] = artifact.digest(folder / name)
            (folder / (name + ".sha256")).write_text(f"{meta[field]}  {name}\n")
        (folder / "package-meta.json").write_text(json.dumps(meta))

    def test_cli_errors(self):
        for args in ["", "nope", "prepare freebsd", f"prepare {WIN} {WIN}", "prepare --confirm",
                     "prepare --dry-run", f"prepare {WIN} --run-id 2", "prepare --run-id bad",
                     "publish", "publish --confirm --dry-run", "publish --dry-run --dry-run",
                     f"rollback {WIN} --confirm", f"rollback {WIN} 6.8.x --confirm",
                     "cleanup", f"cleanup {MAC} --dry-run"]:
            with self.subTest(args=args), self.assertRaises((ValueError, SystemExit)):
                release.parse(args.split())
        self.tool.assert_not_called()

    def test_overrides_never_fall_back_to_production(self):
        for values in [dict(ROOT="local"), dict(UPDATER="updater"), dict(SERVER=""),
                       dict(ROOT="local", SERVER="server"), dict(ROOT="local", UPDATER="updater"),
                       dict(ROOT="local", SERVER="LOCAL/server", UPDATER="other"),
                       dict(ISOLATED_ROOT="test", SERVER=r"\\example\share\launcher")]:
            env = {"RDI_RELEASE_" + k: v for k, v in values.items()}
            with self.subTest(env=env), patch.dict(os.environ, env, clear=True):
                for command in ["publish", "rollback"]:
                    with self.assertRaises(ValueError):
                        Paths.load(command, [WIN])
        with patch.dict(os.environ, {"RDI_RELEASE_ROOT": "/tmp/test/local"}, clear=True):
            with self.assertRaises(ValueError):
                Paths.load("cleanup", [])
        self.rust.assert_not_called()

    def test_asset_is_a_build_input(self):
        with patch.dict(os.environ, {"PATH": os.defpath}), tempfile.TemporaryDirectory() as repo:
            subprocess.run(["git", "init", "-q", repo], check=True)
            icon = Path(repo) / "client/launcher/assets/icon.ico"
            icon.parent.mkdir(parents=True)
            icon.write_bytes(b"dirty")
            slug_map = icon.with_name("mod_slug_map.tsv.zst")
            slug_map.write_bytes(b"dirty")
            database = Path(repo) / "client/mod-catalog/src/main/resources/mod_catalog.db"
            database.parent.mkdir(parents=True)
            database.write_bytes(b"retired input")
            script = Path(repo) / "client/launcher/nix/rdi.sh"
            script.parent.mkdir(parents=True)
            script.write_bytes(b"dirty")
            dirty = subprocess.check_output(["git", "-C", repo, "status", "--porcelain",
                                             "--untracked-files=all", "--", *config.INPUTS], text=True)
            self.assertIn("icon.ico", dirty)
            self.assertIn("nix/rdi.sh", dirty)
            self.assertIn(slug_map.name, dirty)
            self.assertNotIn(database.name, dirty)
            with patch.object(config, "git", side_effect=[IDENTITY.sha, dirty]), self.assertRaises(ValueError):
                self.cli("prepare windows-x64")
            self.tool.assert_not_called()

    def test_head_change_rejects_build(self):
        with patch.object(config, "git", side_effect=[IDENTITY.sha, "", "b"*40, "b"*40]):
            with self.assertRaisesRegex(ValueError, "变更为"):
                self.cli("prepare windows-x64")
        self.assertFalse(self.item().folder.exists())

    def test_candidate_rename_failure(self):
        with patch.object(Path, "rename", side_effect=OSError("move failed")):
            self.cli("prepare windows-x64", 1)
        self.assertFalse(self.item().folder.exists())
        self.assertNotIn("READY", self.messages.getvalue())

    def test_archive_failure_and_retry(self):
        self.cli("prepare windows-x64")
        self.ci.assert_not_called()
        self.assertFalse(self.paths.server.exists())
        with patch("os.link", side_effect=OSError("archive failed")):
            self.cli("publish windows-x64 --confirm", 1)
        self.assertIn("归档未完成", self.messages.getvalue())
        archive = self.paths.root / "installers" / IDENTITY.version
        self.assertEqual(list(archive.iterdir()), [])
        self.cli("publish windows-x64 --confirm")
        self.cli("publish windows-x64 --confirm")
        self.assertEqual((archive / INSTALLER).read_bytes(), b"installer")
        self.assertEqual((archive / PACKAGE).read_bytes(), b"package")
        (archive / INSTALLER).write_bytes(b"conflict")
        self.rust.reset_mock()
        self.cli("publish windows-x64 --confirm", 1)
        self.rust.assert_not_called()
        self.assertEqual((archive / INSTALLER).read_bytes(), b"conflict")

    def test_cache_dispatch_and_deployment(self):
        self.cli("prepare")
        self.cli("prepare")
        self.ci.assert_called_once_with(IDENTITY, [LINUX, MAC], None)
        self.windows.assert_called_once()
        self.assertIn("REUSED", self.messages.getvalue())
        self.rust.reset_mock()
        self.cli("publish --dry-run")
        self.assertFalse((self.paths.root / "installers").exists())
        self.assertEqual(self.rust.call_count, 3)
        for call, platform in zip(self.rust.call_args_list, config.PLATFORMS):
            self.assertEqual(call.args[1], "deploy")
            for flag in ("--package", "--prepared", "--dry-run", platform):
                self.assertIn(flag, call.args)
            for flag in ("--updater", "--installer"):
                self.assertEqual(flag in call.args, platform == WIN)
        self.ci.return_value.id = "11"
        self.cli("prepare linux-x64 --run-id 11")
        self.item(LINUX).verify("11")
        self.assertEqual(self.ci.call_count, 2)

    def test_builds_overlap_and_only_one_workflow_runs(self):
        barrier = threading.Barrier(2, timeout=5)

        def windows(folder, cache):
            barrier.wait()
            self.local(folder)

        def workflow(*args):
            barrier.wait()
            return self.ci.return_value

        self.windows.side_effect = windows
        self.ci.side_effect = workflow
        self.cli("prepare")
        self.ci.assert_called_once_with(IDENTITY, [LINUX, MAC], None)

    def test_windows_build_arguments(self):
        with patch.object(release.build, "win", str), patch.object(release.build, "run") as call, \
                patch.object(release.build.media, "ensure_jar", side_effect=lambda src, cache, compile: compile()), \
                patch.object(release.build.shutil, "copyfile"):
            self.original_windows(self.base, self.base / "cache")
        commands = [args.args[-1] for args in call.call_args_list if args.args[0] == "pwsh.exe"]
        self.assertIn("target-feature=+crt-static", commands[0])
        self.assertIn("python native/package.py", commands[1])
        self.assertFalse(any("gradlew" in command for command in commands))
        runtime = next(args.args for args in call.call_args_list if args.args[1] == "runtime")
        self.assertEqual(runtime[runtime.index("--cache") + 1], str(self.base / "cache/zstd"))
        self.assertIn("RDI_INSTALLER_PACKAGE", commands[2])
        self.assertIn(str(self.base / PACKAGE), commands[2])
        pack = next(args.args for args in call.call_args_list if args.args[1] == "pack")
        self.assertEqual(pack[pack.index("--game-runtime") + 1], runtime[runtime.index("--out") + 1])
        self.assertIn("--license", pack)
        self.assertNotIn("--mod-catalog", pack)

    def test_shared_media_cache_validates_content_and_inputs(self):
        cache = self.base / "cache"
        builds = []
        first, second = self.base / "a", self.base / "b"
        for root in (first, second):
            for name in ("Cargo.toml", "Cargo.lock", "build.rs", ".cargo/config.toml",
                         "src/lib.rs", "native/build.py", "native/dependencies.toml", "include/api.h"):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"same")

        def prepare(root, compiler="rustc-1"):
            jar = root / "build" / media.JAR

            def compile_media():
                builds.append(root)
                jar.write_bytes(b"media")

            with patch.object(media, "toolchain", return_value=compiler):
                media.ensure_jar(root, cache, compile_media)
            self.assertEqual(jar.read_bytes(), b"media")

        prepare(first)
        prepare(second)
        self.assertEqual(builds, [first])
        next(cache.glob("*/" + media.JAR)).write_bytes(b"broken")
        prepare(second)
        prepare(second)
        self.assertEqual(builds, [first, second])
        for name in ("src/lib.rs", "native/dependencies.toml", "Cargo.lock", ".cargo/config.toml"):
            count = len(builds)
            (second / name).write_bytes(b"changed")
            prepare(second)
            self.assertEqual(len(builds), count + 1)
        prepare(second, "rustc-2")
        self.assertEqual(len(builds), 7)

    def test_media_input_change_during_build_does_not_seed_cache(self):
        source, cache = self.base / "source", self.base / "cache"
        source.mkdir()
        for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
            (source / name).write_bytes(b"old")

        def compile_media():
            (source / "build" / media.JAR).write_bytes(b"stale")
            (source / "build.rs").write_bytes(b"new")

        with patch.object(media, "toolchain", return_value="rustc"), self.assertRaises(ValueError):
            media.ensure_jar(source, cache, compile_media)
        self.assertFalse(cache.exists())

    def test_partial_failures_and_recovery(self):
        self.ci.return_value.download.side_effect = OSError("CI failure")
        self.cli("prepare", 2)
        self.item().verify()
        self.ci.return_value.download.side_effect = self.download
        self.cli("prepare linux-x64 macos-arm64")
        self.rust.side_effect = [None, RuntimeError("服务器已切换，后续步骤未完成"), None]
        self.cli("publish --confirm", 2)
        self.assertIn("服务器已切换", self.messages.getvalue())
        self.assertIn("publish linux-x64 --confirm", self.messages.getvalue())

    def test_wrong_run_does_not_leave_stale_candidate(self):
        self.cli("prepare linux-x64")
        self.ci.return_value.download.side_effect = OSError("download failed")
        self.cli("prepare linux-x64 --run-id 99", 1)
        self.assertFalse(self.item(LINUX).folder.exists())
        self.cli("publish linux-x64 --dry-run", 1)

    def test_tampering(self):
        self.cli("prepare linux-x64")
        folder = self.item(LINUX).folder
        metadata = folder / "package-meta.json"
        original = json.loads(metadata.read_text())
        for field in original:
            with self.subTest(field=field):
                metadata.write_text(json.dumps(original | {field: "../bad"}))
                self.cli("publish linux-x64 --dry-run", 1)
        metadata.write_text(json.dumps(original))
        (folder / "other").symlink_to(metadata)
        self.cli("publish linux-x64 --dry-run", 1)
        (folder / "other").unlink()
        (folder / PACKAGE).unlink()
        self.cli("publish linux-x64 --dry-run", 1)

    def test_rollback_cleanup(self):
        self.cli("rollback windows-x64 6.8.3 --dry-run")
        self.assertIn("--updater", self.command.call_args.args)
        self.cli("rollback linux-x64 6.8.3 --confirm")
        self.assertNotIn("--updater", self.command.call_args.args)
        self.cli("cleanup --dry-run")
        self.assertEqual(self.command.call_args.args[1:], ("cleanup", "--server", str(self.paths.server), "--dry-run"))


class WorkflowTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))

    @patch.object(github, "git", return_value="b" * 40)
    @patch.object(github, "run")
    def test_remote_must_match(self, run, git):
        with self.assertRaisesRegex(ValueError, "禁止自动推送"):
            github.dispatch("owner/repo", IDENTITY, [MAC], 1)
        run.assert_not_called()

    @patch.object(github, "git", return_value=IDENTITY.sha)
    @patch.object(github, "run", side_effect=subprocess.CalledProcessError(1, "gh"))
    @patch.object(github, "output")
    def test_no_legacy_retry(self, output, dispatch, git):
        with self.assertRaisesRegex(ValueError, "--run-id"):
            github.dispatch("owner/repo", IDENTITY, [LINUX], 1)
        dispatch.assert_called_once()
        output.assert_not_called()

    @patch.object(github, "git", return_value=IDENTITY.sha)
    @patch.object(github, "run")
    @patch.object(github.secrets, "token_hex", return_value="token")
    def test_select_by_token_only(self, token, run, git):
        old = dict(headSha=IDENTITY.sha, headBranch="dev", event="workflow_dispatch",
                   displayTitle="old [other]", databaseId=8)
        new = old | dict(displayTitle="new [token]", databaseId=9)
        with patch.object(github, "output", side_effect=[json.dumps([old]), json.dumps([old, new])]):
            self.assertEqual(github.dispatch("owner/repo", IDENTITY, [LINUX], 0), "9")
        with patch.object(github, "output", return_value=json.dumps([new, new])), self.assertRaises(ValueError):
            github.dispatch("owner/repo", IDENTITY, [LINUX], 0)

    @patch.object(github, "git", return_value="https://github.com/owner/repo.git")
    @patch.object(github, "run")
    def test_explicit_run_and_artifacts(self, run, git):
        view = dict(databaseId=7, workflowName=github.TITLE, status="completed", event="workflow_dispatch",
                    headSha=IDENTITY.sha, url="https://github.com/owner/repo/actions/runs/7",
                    jobs=[dict(name=LINUX, conclusion="success")])
        good = dict(name=f"rdi-{LINUX}-{IDENTITY.sha}", expired=False)
        for items in ([], [good, good], [good | {"expired": True}]):
            with patch.object(github, "output", side_effect=[json.dumps(view), json.dumps(dict(artifacts=items))]):
                ci = github.Workflow(IDENTITY, [LINUX], "7")
                with self.assertRaises(ValueError):
                    ci.download(LINUX, IDENTITY.sha, "never")
        for field in ("databaseId", "workflowName", "event", "headSha", "url"):
            with patch.object(github, "output", return_value=json.dumps(view | {field: "wrong"})):
                with self.assertRaises(ValueError):
                    github.Workflow(IDENTITY, [LINUX], "7")
        run.assert_not_called()

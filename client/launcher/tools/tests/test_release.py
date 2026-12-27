"""Offline regression tests. All release paths and external services are isolated."""
import contextlib
import io
import json
import os
import subprocess
import tarfile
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
        self.original_tool = release.build.release_tool
        self.tool = self.enterContext(patch.object(release.build, "release_tool"))
        self.original_windows = release.build.windows
        self.windows = self.enterContext(patch.object(release.build, "windows", side_effect=self.local))
        self.command = self.enterContext(patch.object(release, "run"))
        self.rust = self.enterContext(patch.object(artifact, "run", side_effect=self.native))
        self.original_unix = release.build.unix
        self.unix = self.enterContext(patch.object(release.build, "unix", side_effect=self.portable))
        self.ci = self.enterContext(patch.object(github, "test_candidates", wraps=github.test_candidates))

    def test_default_remote_one_session_and_cached_retry(self):
        with patch.object(release.remote_build, "session") as session:
            worker = session.return_value.__enter__.return_value
            worker.worker_status = 0

            def fetch(platform, folder):
                if platform == WIN:
                    self.local(folder)
                else:
                    self.portable(platform, IDENTITY.sha, folder, None)
                self.native(None, "prepare", "--out", folder / "prepared")

            worker.fetch.side_effect = fetch
            self.assertEqual(release.main(["prepare"]), 0)
            self.assertEqual(release.main(["prepare"]), 0)
            self.assertEqual(session.call_count, 1)
            self.assertEqual(worker.fetch.call_count, 3)
            self.assertEqual(release.parse(["test", "--confirm"]).platforms, list(config.PLATFORMS))
            self.windows.assert_not_called()
            self.unix.assert_not_called()
            for platform in config.PLATFORMS:
                item = self.item(platform)
                self.assertIn("source=rdi6", (item.folder / "source.txt").read_text())
                (item.folder / "prepared/manifest.json").write_text("changed")
                with self.assertRaises(ValueError):
                    item.verify()

    def test_remote_missing_candidate_never_builds_locally(self):
        with patch.object(release.remote_build, "session") as session:
            worker = session.return_value.__enter__.return_value
            worker.worker_status = 1
            worker.fetch.side_effect = lambda platform, folder: self.local(folder)
            self.assertEqual(release.main(["prepare", WIN]), 1)
            self.rust.assert_not_called()
            self.windows.assert_not_called()
            self.assertFalse(self.item().folder.exists())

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
        if args.split()[0] == "prepare" and "--builder" not in args:
            args += " --builder local"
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
    def portable(platform, sha, folder, cache):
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
                     "test", "prepare --builder other", "prepare --dry-run", f"prepare {WIN} --run-id 2", "prepare --run-id bad",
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
            fixture = Path(repo) / "client/launcher/protocol/fixtures/game_rules.json"
            fixture.parent.mkdir(parents=True)
            fixture.write_bytes(b"dirty")
            script = Path(repo) / "client/launcher/nix/rdi.sh"
            script.parent.mkdir(parents=True)
            script.write_bytes(b"dirty")
            dirty = subprocess.check_output(["git", "-C", repo, "status", "--porcelain",
                                             "--untracked-files=all", "--", *config.INPUTS], text=True)
            self.assertIn("icon.ico", dirty)
            self.assertIn("nix/rdi.sh", dirty)
            self.assertIn("protocol/fixtures/game_rules.json", dirty)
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

    def test_cache_and_deployment(self):
        self.cli("prepare")
        self.cli("prepare")
        self.ci.assert_not_called()
        self.assertEqual(self.unix.call_count, 2)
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
        for p in (LINUX, MAC):
            self.assertIn("source=local-zigbuild", (self.item(p).folder / "source.txt").read_text())

    def test_builds_overlap_without_github(self):
        barrier = threading.Barrier(2, timeout=5)

        def windows(folder, cache):
            barrier.wait()
            self.local(folder)

        def unix(*args):
            if args[0] == LINUX:
                barrier.wait()
            self.portable(*args)

        self.windows.side_effect = windows
        self.unix.side_effect = unix
        self.cli("prepare")
        self.ci.assert_not_called()
        self.assertEqual(self.unix.call_count, 2)

    def test_verifier_cache_rechecks_exe_sources_and_compiler(self):
        target = self.base / "tool.exe"
        with patch.object(release.build, "git", return_value="source") as git, \
                patch.object(release.build, "output", return_value="compiler") as compiler, \
                patch.object(release.build, "TOOL", target), \
                patch.object(release.build, "cargo_script", return_value="cargo"), \
                patch.object(release.build, "powershell", side_effect=lambda *a: target.write_bytes(b"tool")) as build:
            self.original_tool(self.base)
            self.original_tool(self.base)
            build.assert_called_once()
            target.write_bytes(b"bad")
            self.original_tool(self.base)
            git.return_value = "new source"
            self.original_tool(self.base)
            compiler.return_value = "new compiler"
            self.original_tool(self.base)
            self.assertEqual(build.call_count, 4)

    def test_windows_build_arguments(self):
        with patch.object(release.build, "win", str), patch.object(release.build, "run") as call, \
                patch.object(release.build.media, "ensure_jar", side_effect=lambda src, cache, compile: compile()), \
                patch.object(release.build.shutil, "copyfile"):
            self.original_windows(self.base, self.base / "cache")
        commands = [args.args[-1] for args in call.call_args_list if args.args[0] == "pwsh.exe"]
        self.assertIn("target-feature=+crt-static", commands[0])
        self.assertIn("python native/build.py", commands[1])
        self.assertIn("python native/package.py", commands[3])
        for command in [commands[0], commands[2], commands[4]]:
            self.assertIn("CARGO_BUILD_BUILD_DIR", command)
            self.assertIn("cargo clean --locked --release", command)
            self.assertIn("cargo build --locked --release", command)
            self.assertIn(str(self.base / "cache"), command.split("cargo clean")[1].split(";")[0])
        self.assertIn("-p rdi-pixel-art", commands[0])
        self.assertIn("-p rdi-installer", commands[4])
        self.assertIn("-p rdi-media", commands[2])
        self.assertFalse(any("gradlew" in command for command in commands))
        runtime = next(args.args for args in call.call_args_list if args.args[1] == "runtime")
        self.assertEqual(runtime[runtime.index("--cache") + 1], str(self.base / "cache/zstd"))
        self.assertIn("RDI_INSTALLER_PACKAGE", commands[4])
        self.assertIn(str(self.base / PACKAGE), commands[4])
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
        self.unix.side_effect = OSError("cross build failed")
        self.cli("prepare", 2)
        self.item().verify()
        self.unix.side_effect = self.portable
        self.cli("prepare linux-x64 macos-arm64")
        self.rust.side_effect = [None, RuntimeError("服务器已切换，后续步骤未完成"), None]
        self.cli("publish --confirm", 2)
        self.assertIn("服务器已切换", self.messages.getvalue())
        self.assertIn("publish linux-x64 --confirm", self.messages.getvalue())

    def test_corrupt_candidate_is_quarantined_before_retry(self):
        self.cli("prepare linux-x64")
        (self.item(LINUX).folder / PACKAGE).write_bytes(b"bad")
        self.unix.side_effect = OSError("build failed")
        self.cli("prepare linux-x64", 1)
        self.assertFalse(self.item(LINUX).folder.exists())
        self.cli("publish linux-x64 --dry-run", 1)

    def test_unix_media_checks_source_platform_and_contents(self):
        cache = self.base / "media"
        src = self.base / "src"
        (src / "build").mkdir(parents=True)
        for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
            (src / name).write_bytes(b"initial")
        jar = src / "build" / f"rdi-media-{MAC}.jar"
        jar.write_bytes(b"mac")
        with patch.object(media, "UNIX_INPUT", media.key(src, "v1", "unix")), \
                patch.dict(media.UNIX_SHA256, {MAC: artifact.digest(jar)}):
            cached = media.unix_jar(src, cache, MAC)
            jar.unlink()
            self.assertEqual(media.unix_jar(src, cache, MAC).read_bytes(), b"mac")
            with self.assertRaises(ValueError):
                media.unix_jar(src, cache, LINUX)
            cached.write_bytes(b"bad")
            jar.write_bytes(b"bad")
            with self.assertRaises(ValueError):
                media.unix_jar(src, cache, MAC)
            jar.write_bytes(b"mac")
            self.assertEqual(media.unix_jar(src, cache, MAC).read_bytes(), b"mac")
            (src / "Cargo.lock").write_bytes(b"new")
            with self.assertRaisesRegex(ValueError, "输入已变更"):
                media.unix_jar(src, cache, MAC)

    def test_unix_build_arguments(self):
        cache = self.base / "cache"
        with patch.object(release.build, "win", str), patch.object(release.build, "run") as call, \
                patch.object(media, "unix_jar", return_value=self.base / "media.jar"), \
                patch.object(release.build.portable, "package") as package:
            with self.assertRaisesRegex(ValueError, "SDK"):
                self.original_unix(MAC, IDENTITY.sha, self.base, cache)
            sdk = cache / "MacOSX.sdk/usr/lib/libobjc.tbd"
            sdk.parent.mkdir(parents=True)
            sdk.touch()
            with self.assertRaisesRegex(ValueError, "Framework"):
                self.original_unix(MAC, IDENTITY.sha, self.base, cache)
            appkit = cache / "MacOSX.sdk/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit.tbd"
            appkit.parent.mkdir(parents=True)
            appkit.touch()
            for platform, triple in release.build.TARGETS.items():
                self.original_unix(platform, IDENTITY.sha, self.base, cache)
                runtime, cargo = call.call_args_list[-2:]
                self.assertIn(platform, runtime.args)
                self.assertIn(str(cache / "zstd"), runtime.args)
                self.assertIn("cargo zigbuild --locked --release", cargo.args[-1])
                self.assertIn(triple, cargo.args[-1])
                self.assertEqual("SDKROOT" in cargo.args[-1], platform == MAC)
                self.assertEqual("darwin-link.cmd" in cargo.args[-1], platform == MAC)
                self.assertEqual("linker-flavor=ld64.lld" in cargo.args[-1], platform == MAC)
                self.assertEqual(package.call_args.args[0:3], (platform, IDENTITY.sha, self.base))
                self.assertEqual(str(package.call_args.args[-1]), runtime.args[-1])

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

    @patch.object(github, "git", side_effect=["https://github.com/owner/repo.git", "b" * 40])
    @patch.object(github, "run")
    @patch.object(github, "output")
    def test_remote_must_match_before_upload(self, output, run, git):
        self.cli("prepare")
        with self.assertRaisesRegex(ValueError, "禁止自动推送"):
            self.cli("test --confirm")
        output.assert_not_called()
        run.assert_not_called()

    @patch.object(github, "git", return_value="unused")
    def test_invalid_archive_never_uploaded(self, git):
        self.cli("prepare linux-x64")
        next(self.item(LINUX).folder.glob("*.tar.gz")).write_bytes(b"bad")
        with self.assertRaises(ValueError):
            self.cli("test linux-x64 --confirm")
        git.assert_not_called()

    @patch.object(github, "git", side_effect=["git@github.com:owner/repo.git", IDENTITY.sha])
    @patch.object(github, "run")
    @patch.object(github.secrets, "token_hex", return_value="token")
    def test_only_selected_candidates_and_correlated_run(self, token, run, git):
        self.cli("prepare")
        draft = dict(id=19, draft=True, tag_name="launcher-test-token", assets=[])
        old = dict(headSha=IDENTITY.sha, headBranch="dev", event="workflow_dispatch",
                   displayTitle="old [other]", databaseId=8)
        new = old | dict(displayTitle="new [token]", databaseId=9)
        view = dict(databaseId=9, workflowName=github.TITLE, status="completed", event="workflow_dispatch",
                    headSha=IDENTITY.sha, url="https://github.com/owner/repo/actions/runs/9",
                    jobs=[dict(name=f"test {MAC}", conclusion="success")], conclusion="success")
        with patch.object(github, "output", side_effect=map(json.dumps, [draft, [old, new], view, draft])):
            self.cli("test macos-arm64 --confirm")
        upload, dispatch, cleanup = run.call_args_list
        self.assertEqual(upload.args[-1], next(self.item(MAC).folder.glob("*.tar.gz")))
        self.assertIn(f"{MAC}=" + self.item(MAC).verify()["portable_sha256"], dispatch.args)
        self.assertNotIn(LINUX, str(dispatch))
        self.assertEqual(cleanup.args[-2:], ("DELETE", "repos/owner/repo/releases/19"))

    @patch.object(github, "git", side_effect=["https://github.com/owner/repo.git", IDENTITY.sha])
    @patch.object(github, "run")
    @patch.object(github.secrets, "token_hex", return_value="token")
    def test_failed_dispatch_never_deletes_changed_draft(self, token, run, git):
        self.cli("prepare")
        draft = dict(id=19, draft=True, tag_name="launcher-test-token", assets=[])
        with patch.object(github, "output", side_effect=[json.dumps(draft), json.dumps(draft | {"draft": False})]), \
                patch.object(github, "dispatch", side_effect=RuntimeError("failed")), \
                self.assertRaisesRegex(ValueError, "已保留"):
            self.cli("test --confirm")
        run.assert_called_once()

    def test_portable_contents_permissions_and_checksums(self):
        def rust(tool, operation, *args):
            dest = Path(args[args.index("--out") + 1])
            if operation == "pack":
                dest.write_bytes(b"standard")
                return
            self.assertEqual(operation, "extract")
            (dest / "runtime").mkdir(parents=True)
            (dest / "start").write_bytes(b"executable")
            installed = dict(platform=LINUX, version=IDENTITY.version, files=[dict(path="start")])
            (dest / "runtime/installed.json").write_text(json.dumps(installed))

        portable = release.build.portable
        with patch.object(portable, "run", side_effect=rust), patch.object(portable, "win", str):
            portable.package(LINUX, IDENTITY.sha, self.base, self.base / "start", self.base / "runtime")
        hashes = self.item(LINUX).hashes(self.base)
        archive = next(self.base.glob("*.tar.gz"))
        self.assertEqual(artifact.digest(archive), hashes["portable_sha256"])
        with tarfile.open(archive, "r:gz") as tar:
            self.assertEqual(tar.getnames(), ["rdi/runtime/installed.json", "rdi/start"])
            self.assertEqual(tar.getmember("rdi/start").mode, 0o755)
            self.assertEqual(tar.getmember("rdi/runtime/installed.json").mode, 0o644)
            self.assertEqual(tar.extractfile("rdi/start").read(), b"executable")

    def test_unix_candidate_origin(self):
        self.cli("prepare linux-x64")
        item = self.item(LINUX)
        path = item.folder / "source.txt"
        local = path.read_text()
        path.write_text(local.replace("local-zigbuild", "unknown"))
        with self.assertRaises(ValueError):
            item.verify()
        legacy = local.replace("local-zigbuild", "github-actions")
        path.write_text(legacy + "run_id=0\n")
        with self.assertRaises(ValueError):
            item.verify()
        path.write_text(legacy + "run_id=42\n")
        item.verify()

    @patch.object(github, "run")
    def test_failed_or_mismatched_workflow(self, run):
        entry = dict(headSha=IDENTITY.sha, headBranch="dev", event="workflow_dispatch",
                     displayTitle="checks [token]", databaseId=8)
        view = dict(databaseId=8, workflowName=github.TITLE, status="completed", event="workflow_dispatch",
                    headSha=IDENTITY.sha, url="https://github.com/owner/repo/actions/runs/8",
                    jobs=[dict(name=f"test {MAC}", conclusion="failure"),
                          dict(name=f"test {LINUX}", conclusion="success")], conclusion="failure")

        def dispatch():
            return github.dispatch("owner/repo", IDENTITY, "19", "token", {MAC: "b" * 64, LINUX: "a" * 64})

        with patch.object(github, "output", side_effect=[json.dumps([entry]), json.dumps(view)]):
            self.assertEqual(dispatch(), {MAC: False, LINUX: True})
        for field in ("databaseId", "workflowName", "event", "headSha", "url"):
            with self.subTest(field=field), self.assertRaises(ValueError), \
                    patch.object(github, "output", side_effect=[json.dumps([entry]), json.dumps(view | {field: "bad"})]):
                dispatch()
        with patch.object(github, "output", return_value=json.dumps([entry, entry])), self.assertRaises(ValueError):
            dispatch()

    def test_darwin_linker_converts_only_the_temporary_response_file(self):
        from tools.release import darwin_link
        original = self.base / "input.rsp"
        raw = '"C:\\build path\\start.o"\n-arch\narm64\n'
        original.write_text(raw)

        def link(command):
            self.assertEqual(command[:3], ["rust-lld", "-flavor", "darwin"])
            self.assertEqual(command[3], "-dead_strip")
            self.assertTrue(command[4].startswith("@"))
            temporary = Path(command[4][1:])
            self.assertNotEqual(temporary, original)
            self.assertEqual(temporary.read_text(), raw.replace("\\", "/"))
            return 7

        with patch.object(darwin_link.subprocess, "call", side_effect=link):
            self.assertEqual(darwin_link.main(["-flavor", "darwin", "-dead_strip", "@" + str(original)]), 7)
        self.assertEqual(original.read_text(), raw)

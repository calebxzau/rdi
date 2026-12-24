"""End-to-end Release self-update and fault-recovery regression suite (N3d).

Runs two real compiled release-layout launcher builds (A and B) against a loopback-only
`/update2` mirror server, using isolated temp directories (including spaces and Chinese
characters in the install path). Never accesses production servers, player accounts, or tokens.

Usage:
    python3 tools/ci/update_e2e.py \
        --platform <linux-x64|macos-arm64|windows-x64> \
        --pkg-a <client-A.tar.zst> \
        --pkg-b <client-B.tar.zst> \
        --rdi-release <path/to/rdi-release> \
        --out <output-dir>
"""
from __future__ import annotations

import argparse
import hashlib
import http.server
import json
import os
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path


LEGACY_CATALOG = "runtime/mod_catalog.db"
RUNTIME_LICENSE = "runtime/LICENSE.txt"


def sha1_file(path: Path) -> str:
    h = hashlib.sha1()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


class MirrorServer:
    """Loopback-only `/update2` server backed by a real `rdi-release publish` mirror."""

    def __init__(self, mirror: Path) -> None:
        self.mirror = mirror
        self.lock = threading.Lock()
        self.requests: list[dict] = []
        self.override_latest: dict[str, bytes] = {}
        self.override_patch: dict[str, bytes] = {}
        self.override_blob: dict[str, bytes] = {}
        self.offline = False

        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def _send_bytes(self, status: int, content_type: str, body: bytes) -> None:
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def _record(self, status: int, size: int) -> None:
                with outer.lock:
                    outer.requests.append({
                        "method": self.command,
                        "path": self.path,
                        "status": status,
                        "bytes": size,
                    })

            def do_GET(self) -> None:  # noqa: N802
                if outer.offline:
                    self._record(503, 0)
                    self._send_bytes(503, "text/plain", b"offline")
                    return
                path = self.path.split("?", 1)[0]
                parts = [p for p in path.split("/") if p]
                if len(parts) == 3 and parts[0] == "update2" and parts[2] == "latest":
                    platform = parts[1]
                    if platform in outer.override_latest:
                        body = outer.override_latest[platform]
                        self._record(200, len(body))
                        self._send_bytes(200, "application/json; charset=utf-8", body)
                        return
                    latest_file = outer.mirror / platform / "latest.txt"
                    if not latest_file.is_file():
                        body = json.dumps({"code": -1, "msg": "该平台暂无启动器版本", "data": None}, ensure_ascii=False).encode()
                        self._record(200, len(body))
                        self._send_bytes(200, "application/json; charset=utf-8", body)
                        return
                    version = latest_file.read_text(encoding="utf-8").strip()
                    manifest = json.loads((outer.mirror / platform / f"{version}.json").read_text(encoding="utf-8"))
                    body = json.dumps({"code": 0, "msg": "", "data": manifest}, ensure_ascii=False).encode()
                    self._record(200, len(body))
                    self._send_bytes(200, "application/json; charset=utf-8", body)
                    return
                if len(parts) == 3 and parts[0] == "update2" and parts[1] == "blob":
                    sha = parts[2]
                    if sha in outer.override_blob:
                        body = outer.override_blob[sha]
                        self._record(200, len(body))
                        self._send_bytes(200, "application/octet-stream", body)
                        return
                    blob = outer.mirror / "blobs" / f"{sha}.zst"
                    if not blob.is_file():
                        self._record(404, 0)
                        self._send_bytes(404, "text/plain", b"not found")
                        return
                    body = blob.read_bytes()
                    self._record(200, len(body))
                    self._send_bytes(200, "application/octet-stream", body)
                    return
                if len(parts) == 3 and parts[0] == "update2" and parts[1] == "patch":
                    pair = parts[2]
                    if pair in outer.override_patch:
                        body = outer.override_patch[pair]
                        self._record(200, len(body))
                        self._send_bytes(200, "application/octet-stream", body)
                        return
                    patch = outer.mirror / "patches" / f"{pair}.zst"
                    if not patch.is_file():
                        self._record(404, 0)
                        self._send_bytes(404, "text/plain", b"not found")
                        return
                    body = patch.read_bytes()
                    self._record(200, len(body))
                    self._send_bytes(200, "application/octet-stream", body)
                    return
                body = json.dumps({"code": -404, "msg": "not found", "data": None}).encode()
                self._record(404, len(body))
                self._send_bytes(404, "application/json; charset=utf-8", body)

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("Content-Length") or 0)
                if length:
                    self.rfile.read(length)
                body = json.dumps({"code": -401, "msg": "unauthorized", "data": None}).encode()
                self._record(401, len(body))
                self._send_bytes(401, "application/json; charset=utf-8", body)

            def log_message(self, *args) -> None:
                pass

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.httpd.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def clear_overrides(self) -> None:
        with self.lock:
            self.override_latest.clear()
            self.override_patch.clear()
            self.override_blob.clear()
            self.offline = False

    def take_requests(self) -> list[dict]:
        with self.lock:
            reqs = list(self.requests)
            self.requests.clear()
            return reqs

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


def entry_name(platform: str) -> str:
    return "start.exe" if platform == "windows-x64" else "start"


def extract_pkg(rdi_release: Path, platform: str, pkg: Path, dest: Path) -> dict:
    if dest.exists():
        shutil.rmtree(dest)
    subprocess.run(
        [str(rdi_release), "extract", "--platform", platform, "--package", str(pkg), "--out", str(dest)],
        check=True,
    )
    return json.loads((dest / "runtime/installed.json").read_text(encoding="utf-8"))


def publish_pkg(rdi_release: Path, pkg: Path, mirror: Path) -> None:
    subprocess.run(
        [str(rdi_release), "publish", "--package", str(pkg), "--mirror", str(mirror)],
        check=True,
    )


def read_log(install: Path) -> str:
    log = install / "logs/launcher.log"
    if not log.is_file():
        return ""
    return log.read_text(encoding="utf-8", errors="replace")


def spawn_launcher(
    install: Path,
    platform: str,
    server_url: str,
    cwd: Path,
    extra_args: list[str] | None = None,
    data_dir: Path | None = None,
) -> subprocess.Popen:
    env = dict(os.environ)
    for secret in ("RDI_PROTO_USR", "RDI_PROTO_PWD"):
        env.pop(secret, None)
    env["RDI_PROTO_SERVER"] = server_url
    if data_dir is not None:
        env["RDI_DATA_DIR"] = str(data_dir)
    else:
        env.pop("RDI_DATA_DIR", None)  # Release-layout uses the install folder next to `start`.
    exe = install / entry_name(platform)
    cmd = [str(exe), "--log", "debug", *(extra_args or [])]
    kwargs = {"start_new_session": True} if os.name != "nt" else {}
    return subprocess.Popen(cmd, cwd=str(cwd), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs)


def stop_proc(proc: subprocess.Popen) -> None:
    if os.name != "nt":
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    elif proc.poll() is None:
        proc.terminate()
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        if os.name != "nt":
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        else:
            proc.kill()
        proc.wait(timeout=5)
    for pipe in (proc.stdout, proc.stderr):
        if pipe is not None:
            pipe.close()


def wait_for(predicate, timeout: float, label: str) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if predicate():
            return
        time.sleep(0.25)
    raise RuntimeError(f"Timed out after {timeout}s waiting for: {label}")


def verify_all_files(install: Path, manifest: dict) -> None:
    for entry in manifest["files"]:
        path = install / entry["path"]
        if not path.is_file():
            raise RuntimeError(f"Missing expected file {entry['path']}")
        actual = sha1_file(path)
        if actual != entry["sha1"]:
            raise RuntimeError(f"Hash mismatch for {entry['path']}: got {actual}, want {entry['sha1']}")


def self_check(install: Path, entry: str, cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [str(install / entry), "--self-check", "--require-runtime"],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=60,
    )


def stop_relaunched_windows_launcher(launcher: Path) -> None:
    if os.name != "nt":
        return
    # The rollback parent has exited. Match the absolute path of this isolated copy.
    subprocess.run(
        [
            "powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
            "Get-CimInstance Win32_Process -Filter \"Name='start.exe'\" | "
            "Where-Object { $_.ExecutablePath -eq $env:RDI_UPDATE_E2E_ROLLBACK_ENTRY } | "
            "ForEach-Object { Stop-Process -Id $_.ProcessId }",
        ],
        env={**os.environ, "RDI_UPDATE_E2E_ROLLBACK_ENTRY": str(launcher)},
        check=True,
        timeout=30,
    )


def write_player_sentinels(install: Path) -> tuple[bytes, bytes]:
    cfg = b"# player config sentinel\n"
    db = b"sqlite-player-sentinel-bytes"
    (install / "config.toml").write_bytes(cfg)
    (install / "data.db").write_bytes(db)
    return cfg, db


def assert_player_sentinels(install: Path, cfg: bytes, db: bytes) -> None:
    if (install / "config.toml").read_bytes() != cfg:
        raise RuntimeError("Player config.toml was modified!")
    if (install / "data.db").read_bytes() != db:
        raise RuntimeError("Player data.db was modified!")


def git_head_sha() -> str:
    try:
        return subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    except Exception:
        return os.environ.get("GITHUB_SHA", "")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--platform", required=True, choices=["linux-x64", "macos-arm64", "windows-x64"])
    parser.add_argument("--pkg-a", required=True, type=Path)
    parser.add_argument("--pkg-b", required=True, type=Path)
    parser.add_argument("--rdi-release", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    platform = args.platform
    entry = entry_name(platform)
    args.out.mkdir(parents=True, exist_ok=True)
    report: dict = {
        "platform": platform,
        "gitSha": git_head_sha(),
        "checks": [],
    }

    def run_check(name: str, fn) -> None:
        started = time.time()
        try:
            detail = fn()
            report["checks"].append({
                "check": name,
                "result": "pass",
                "detail": detail,
                "seconds": round(time.time() - started, 2),
            })
            print(f"PASS  {name}: {detail}")
        except Exception as err:  # noqa: BLE001
            report["checks"].append({
                "check": name,
                "result": "fail",
                "detail": f"{type(err).__name__}: {err}",
                "seconds": round(time.time() - started, 2),
            })
            print(f"FAIL  {name}: {type(err).__name__}: {err}")

    with tempfile.TemporaryDirectory(prefix="rdi-update-e2e-") as work_str:
        work = Path(work_str)
        mirror = work / "mirror"
        publish_pkg(args.rdi_release, args.pkg_a, mirror)
        publish_pkg(args.rdi_release, args.pkg_b, mirror)

        ver_b = (mirror / platform / "latest.txt").read_text(encoding="utf-8").strip()
        manifests = sorted(p.stem for p in (mirror / platform).glob("*.json"))
        ver_a = [v for v in manifests if v != ver_b][0]
        manifest_a = json.loads((mirror / platform / f"{ver_a}.json").read_text(encoding="utf-8"))
        manifest_b = json.loads((mirror / platform / f"{ver_b}.json").read_text(encoding="utf-8"))
        sha_a = next(f["sha1"] for f in manifest_a["files"] if f["path"] == entry)
        launcher_b = next(f for f in manifest_b["files"] if f["path"] == entry)
        sha_b = launcher_b["sha1"]
        launcher_patch = next((patch for patch in launcher_b["patches"] if patch["from"] == sha_a), None)
        catalog_a = next((f for f in manifest_a["files"] if f["path"] == LEGACY_CATALOG), None)
        catalog_b = next((f for f in manifest_b["files"] if f["path"] == LEGACY_CATALOG), None)
        retiring_catalog = catalog_a is not None and catalog_b is None
        report["versionA"] = ver_a
        report["versionB"] = ver_b
        report["launcherSha1A"] = sha_a
        report["launcherSha1B"] = sha_b
        report["retiresCatalog"] = retiring_catalog

        server = MirrorServer(mirror)
        install_unicode = work / "RDI 测试安装 空格" / "rdi"
        unrelated_cwd = work / "unrelated-cwd"
        unrelated_cwd.mkdir(parents=True, exist_ok=True)

        def upgrade_applied(install: Path) -> bool:
            installed = install / "runtime/installed.json"
            return (
                installed.is_file()
                and json.loads(installed.read_text(encoding="utf-8")).get("version") == ver_b
                and (install / "runtime/update-pending.json").is_file()
            )

        try:
            # 1. Self-check from unrelated CWD + A -> B delta upgrade + first-frame confirmation.
            def scenario_a_to_b():
                extract_pkg(args.rdi_release, platform, args.pkg_a, install_unicode)
                cfg, db = write_player_sentinels(install_unicode)

                # Verify CWD-independent --self-check --require-runtime before any network call.
                sc = self_check(install_unicode, entry, unrelated_cwd)
                if sc.returncode != 0:
                    raise RuntimeError(f"self-check failed ({sc.returncode}): {sc.stderr}")
                assert_player_sentinels(install_unicode, cfg, db)

                server.clear_overrides()
                server.take_requests()
                proc_a = spawn_launcher(install_unicode, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: upgrade_applied(install_unicode), timeout=180, label="A -> B update applied")
                finally:
                    stop_proc(proc_a)
                    shutil.copy2(install_unicode / "logs/launcher.log", args.out / "01-a-to-b.log")

                reqs = server.take_requests()
                patch_reqs = [r for r in reqs if r["path"].startswith("/update2/patch/")]
                blob_reqs = [r for r in reqs if r["path"].startswith("/update2/blob/")]
                downloaded_bytes = sum(r["bytes"] for r in patch_reqs + blob_reqs)
                whole_launcher_bytes = launcher_b["zstSize"]
                if launcher_patch is not None:
                    patch_path = f"/update2/patch/{sha_a}-{sha_b}"
                    if not any(r["path"] == patch_path and r["status"] == 200 for r in patch_reqs):
                        raise RuntimeError(f"Expected launcher patch download, got requests: {reqs}")
                elif not retiring_catalog or not any(r["path"] == f"/update2/blob/{sha_b}" for r in blob_reqs):
                    raise RuntimeError(f"Expected launcher patch or catalog retirement blob, got requests: {reqs}")
                verify_all_files(install_unicode, manifest_b)
                if retiring_catalog and sha1_file(install_unicode / LEGACY_CATALOG) != catalog_a["sha1"]:
                    raise RuntimeError("Legacy catalog changed before the new launcher was confirmed")
                if sha1_file(install_unicode / f"{entry}.old") != sha_a:
                    raise RuntimeError("Backup .old hash does not match version A")
                if platform != "windows-x64":
                    mode = stat.S_IMODE((install_unicode / entry).stat().st_mode)
                    if mode != 0o755:
                        raise RuntimeError(f"Expected 0755 on {entry}, got {oct(mode)}")
                assert_player_sentinels(install_unicode, cfg, db)

                # Launch B from unrelated CWD and wait for first-frame confirmation to clear backup + pending.
                proc_b = spawn_launcher(install_unicode, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(
                        lambda: not (install_unicode / "runtime/update-pending.json").exists()
                        and not (install_unicode / f"{entry}.old").exists(),
                        timeout=90,
                        label="B first-frame confirmation",
                    )
                finally:
                    stop_proc(proc_b)
                    shutil.copy2(install_unicode / "logs/launcher.log", args.out / "02-b-confirm.log")

                assert_player_sentinels(install_unicode, cfg, db)
                return {
                    "requests": [r["path"] for r in reqs],
                    "patchHits": len(patch_reqs),
                    "blobDownloads": len(blob_reqs),
                    "downloadedBytes": downloaded_bytes,
                    "wholeLauncherZstBytes": whole_launcher_bytes,
                }

            run_check("A -> B upgrade, CWD independence, spaces/Chinese path and first-frame confirm", scenario_a_to_b)

            # 2. Repeat check on B (zero downloads) + damaged file repair on B.
            def scenario_repeat_and_repair():
                if not (install_unicode / entry).is_file():
                    extract_pkg(args.rdi_release, platform, args.pkg_b, install_unicode)
                server.clear_overrides()
                server.take_requests()
                (install_unicode / "logs/launcher.log").unlink(missing_ok=True)
                proc = spawn_launcher(install_unicode, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: "启动器更新检查结束" in read_log(install_unicode), timeout=90, label="repeat check settled")
                finally:
                    stop_proc(proc)
                reqs = server.take_requests()
                if not any(r["path"] == f"/update2/{platform}/latest" for r in reqs):
                    raise RuntimeError(f"Expected repeat check to query /update2/{platform}/latest, got: {reqs}")
                dl = [r for r in reqs if r["path"].startswith(("/update2/blob/", "/update2/patch/"))]
                if dl:
                    raise RuntimeError(f"Repeat check on B downloaded unexpectedly: {dl}")
                if retiring_catalog and (install_unicode / LEGACY_CATALOG).exists():
                    raise RuntimeError("Obsolete catalog still present after confirmation and another start")

                # Corrupt a managed runtime license and verify the updater restores its published hash.
                license_file = install_unicode / RUNTIME_LICENSE
                expected_sha = next(f["sha1"] for f in manifest_b["files"] if f["path"] == RUNTIME_LICENSE)
                license_file.write_bytes(b"corrupted license")
                (install_unicode / "logs/launcher.log").unlink(missing_ok=True)
                proc2 = spawn_launcher(install_unicode, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: "启动器更新检查结束" in read_log(install_unicode), timeout=120, label="license repair settled")
                finally:
                    stop_proc(proc2)
                if sha1_file(license_file) != expected_sha:
                    raise RuntimeError("runtime/LICENSE.txt was not restored to its published hash")
                return {"repeatRequests": [r["path"] for r in reqs], "repaired": True}

            run_check("Repeat check on B downloads nothing and damaged file is repaired", scenario_repeat_and_repair)

            # 3. Corrupt patch falls back to full blob.
            def scenario_corrupt_patch_fallback():
                inst = work / "case-corrupt-patch"
                extract_pkg(args.rdi_release, platform, args.pkg_a, inst)
                cfg, db = write_player_sentinels(inst)
                server.clear_overrides()
                server.take_requests()
                if launcher_patch is None:
                    raise RuntimeError("No launcher patch from A to B to corrupt")
                pair = f"{sha_a}-{sha_b}"
                # Same length as advertised patch so download finishes and zstd decode fails.
                server.override_patch[pair] = b"X" * int(launcher_patch["size"])
                proc = spawn_launcher(inst, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: upgrade_applied(inst), timeout=180, label="fallback blob applied")
                finally:
                    stop_proc(proc)
                reqs = server.take_requests()
                paths = [r["path"] for r in reqs]
                if f"/update2/patch/{pair}" not in paths or f"/update2/blob/{sha_b}" not in paths:
                    raise RuntimeError(f"Expected patch then blob fallback, got {paths}")
                verify_all_files(inst, manifest_b)
                assert_player_sentinels(inst, cfg, db)
                return {"requests": paths}

            if retiring_catalog and launcher_patch is None:
                print("SKIP  Corrupt patch fallback: no launcher patch for this legacy catalog transition")
                report["checks"].append({
                    "check": "Corrupt patch falls back to full blob",
                    "result": "skip",
                    "detail": "No launcher patch published for this legacy catalog transition",
                })
            else:
                run_check("Corrupt patch falls back to full blob", scenario_corrupt_patch_fallback)

            # 4. Corrupt full blob & wrong-platform manifest keep original binary & player data intact.
            def scenario_corrupt_blob_and_wrong_platform():
                inst = work / "case-faults"
                extract_pkg(args.rdi_release, platform, args.pkg_a, inst)
                cfg, db = write_player_sentinels(inst)

                # 4a: corrupt full blob (disable patches in served manifest so full blob is forced).
                server.clear_overrides()
                no_patch = json.loads(json.dumps(manifest_b))
                for f in no_patch["files"]:
                    f["patches"] = []
                b_entry = next(f for f in no_patch["files"] if f["path"] == entry)
                server.override_latest[platform] = json.dumps({"code": 0, "msg": "", "data": no_patch}).encode()
                server.override_blob[sha_b] = b"Z" * int(b_entry["zstSize"])
                proc = spawn_launcher(inst, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: "启动器更新检查结束" in read_log(inst), timeout=90, label="corrupt blob rejected")
                finally:
                    stop_proc(proc)
                if sha1_file(inst / entry) != sha_a:
                    raise RuntimeError("Corrupt blob modified launcher entry")
                assert_player_sentinels(inst, cfg, db)

                # 4b: wrong-platform manifest.
                server.clear_overrides()
                wrong = json.loads(json.dumps(manifest_b))
                wrong["platform"] = "windows-x64" if platform != "windows-x64" else "linux-x64"
                server.override_latest[platform] = json.dumps({"code": 0, "msg": "", "data": wrong}).encode()
                (inst / "logs/launcher.log").unlink(missing_ok=True)
                proc2 = spawn_launcher(inst, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: "启动器更新检查结束" in read_log(inst), timeout=90, label="wrong platform rejected")
                finally:
                    stop_proc(proc2)
                if sha1_file(inst / entry) != sha_a:
                    raise RuntimeError("Wrong-platform manifest modified launcher entry")
                assert_player_sentinels(inst, cfg, db)
                return "original binary and player data intact"

            run_check("Corrupt full blob and wrong-platform manifest do not touch install", scenario_corrupt_blob_and_wrong_platform)

            def scenario_staged_self_check_failure():
                inst = work / "case-self-check-failure"
                extract_pkg(args.rdi_release, platform, args.pkg_a, inst)
                cfg, db = write_player_sentinels(inst)
                server.clear_overrides()
                missing_license = {**manifest_b, "files": [f for f in manifest_b["files"] if f["path"] != RUNTIME_LICENSE]}
                server.override_latest[platform] = json.dumps({"code": 0, "msg": "", "data": missing_license}).encode()
                proc = spawn_launcher(inst, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: "启动器更新检查结束" in read_log(inst), timeout=180, label="staged self-check rejected")
                finally:
                    stop_proc(proc)
                log = read_log(inst)
                if "新版启动器自检没有通过" not in log or RUNTIME_LICENSE not in log:
                    raise RuntimeError(f"Expected missing-license self-check failure, got:\n{log[-1500:]}")
                if (inst / "runtime/update-pending.json").exists():
                    raise RuntimeError("Staged self-check failure left a pending install")
                verify_all_files(inst, manifest_a)
                assert_player_sentinels(inst, cfg, db)
                return "A remains intact after staged B rejected a missing license"

            run_check("Staged self-check protects A when B lacks a required file", scenario_staged_self_check_failure)

            def scenario_fresh_b_self_check():
                inst = work / "case-fresh-b"
                extract_pkg(args.rdi_release, platform, args.pkg_b, inst)
                verify_all_files(inst, manifest_b)
                if catalog_b is None and (inst / LEGACY_CATALOG).exists():
                    raise RuntimeError("Fresh B unexpectedly contains the legacy catalog")
                sc = self_check(inst, entry, unrelated_cwd)
                if sc.returncode != 0:
                    raise RuntimeError(f"Fresh B self-check failed ({sc.returncode}): {sc.stderr}")
                runtime = inst / "runtime/game-runtime"
                runtime_manifest = json.loads((runtime / "manifest.json").read_text(encoding="utf-8"))
                (runtime / runtime_manifest["mediaNative"]).unlink()
                sc = self_check(inst, entry, unrelated_cwd)
                if sc.returncode == 0:
                    raise RuntimeError("B self-check accepted a missing required runtime JAR")
                return {"hasLegacyCatalog": catalog_b is not None, "missingJarRejected": True}

            run_check("Fresh B passes self-check and rejects a missing runtime JAR", scenario_fresh_b_self_check)

            # Start B with two previous failed starts recorded in the pending update from A.
            def scenario_rollback():
                inst = work / "case-rollback"
                extract_pkg(args.rdi_release, platform, args.pkg_a, inst)
                cfg, db = write_player_sentinels(inst)
                server.clear_overrides()
                proc_a = spawn_launcher(inst, platform, server.base_url, unrelated_cwd)
                try:
                    wait_for(lambda: upgrade_applied(inst), timeout=180, label="A -> B applied before rollback")
                finally:
                    stop_proc(proc_a)
                if retiring_catalog and sha1_file(inst / LEGACY_CATALOG) != catalog_a["sha1"]:
                    raise RuntimeError("A's legacy catalog did not survive the upgrade")

                pending_path = inst / "runtime/update-pending.json"
                pending = json.loads(pending_path.read_text(encoding="utf-8"))
                pending["starts"] = 2
                pending_path.write_text(json.dumps(pending), encoding="utf-8")
                # Also plant a stale ready.json for B to prove rollback clears it and does not loop!
                ready = inst / "runtime/.staging/ready.json"
                ready.parent.mkdir(parents=True, exist_ok=True)
                ready.write_text(json.dumps(manifest_b), encoding="utf-8")

                (inst / "logs/launcher.log").unlink(missing_ok=True)
                proc = spawn_launcher(inst, platform, server.base_url, unrelated_cwd)
                try:
                    def rolled_back():
                        try:
                            if sha1_file(inst / entry) != sha_a:
                                return False
                        except FileNotFoundError:
                            return False
                        p = json.loads(pending_path.read_text(encoding="utf-8"))
                        return p.get("rolledBack") is True and not ready.exists()

                    wait_for(rolled_back, timeout=90, label="3rd start rollback completed")
                    wait_for(lambda: "上次没能打开或没通过自检，不再安装" in read_log(inst), timeout=90, label="restored A skipped B")
                finally:
                    stop_proc(proc)
                    stop_relaunched_windows_launcher(inst / entry)
                    if (inst / "logs/launcher.log").is_file():
                        shutil.copy2(inst / "logs/launcher.log", args.out / "03-rollback.log")

                installed_after = json.loads((inst / "runtime/installed.json").read_text(encoding="utf-8"))
                if installed_after["version"] != ver_a:
                    raise RuntimeError(f"Expected reconciled installed.json version {ver_a}, got {installed_after['version']}")
                if sha1_file(inst / entry) != sha_a:
                    raise RuntimeError("Rolled back binary did not stay on version A")
                manifest_path = "runtime/game-runtime/manifest.json"
                runtime_sha_a = next(f["sha1"] for f in manifest_a["files"] if f["path"] == manifest_path)
                if sha1_file(inst / manifest_path) != runtime_sha_a:
                    raise RuntimeError("Previous game runtime manifest was not restored")
                if retiring_catalog:
                    if sha1_file(inst / LEGACY_CATALOG) != catalog_a["sha1"]:
                        raise RuntimeError("Rollback changed the previous catalog")
                    if catalog_a["sha1"] != next(f["sha1"] for f in installed_after["files"] if f["path"] == LEGACY_CATALOG):
                        raise RuntimeError("Rollback did not reconcile the catalog in installed.json")
                    sc = self_check(inst, entry, unrelated_cwd)
                    if sc.returncode != 0:
                        raise RuntimeError(f"Restored A self-check failed ({sc.returncode}): {sc.stderr}")
                assert_player_sentinels(inst, cfg, db)
                return f"rolled back to {ver_a}, skipped {ver_b}, ready.json cleared"

            run_check("Third failed start rolls back to A, clears ready.json and skips B", scenario_rollback)

            # 6. Unix read-only install directory produces explicit permission error and keeps A intact.
            if platform != "windows-x64":
                def scenario_readonly_root():
                    inst = work / "case-readonly"
                    ro_data = work / "case-readonly-data"
                    ro_data.mkdir(parents=True, exist_ok=True)
                    extract_pkg(args.rdi_release, platform, args.pkg_a, inst)
                    cfg, db = write_player_sentinels(inst)
                    (inst / "runtime/.staging").mkdir(parents=True, exist_ok=True)
                    server.clear_overrides()
                    os.chmod(inst, 0o555)
                    try:
                        # Separate writable RDI_DATA_DIR (like /opt/rdi install with user data dir)
                        # so startup lock & logs succeed while atomic swap in `inst` hits EACCES.
                        proc = spawn_launcher(inst, platform, server.base_url, unrelated_cwd, data_dir=ro_data)
                        try:
                            wait_for(lambda: "启动器更新检查结束" in read_log(ro_data), timeout=120, label="readonly update settled")
                        finally:
                            stop_proc(proc)
                    finally:
                        os.chmod(inst, 0o755)
                    log_text = read_log(ro_data)
                    if sha1_file(inst / entry) != sha_a:
                        raise RuntimeError("Read-only root unexpectedly modified start")
                    if "权限不足" not in log_text and "Permission denied" not in log_text:
                        raise RuntimeError(f"Expected explicit permission error in launcher.log, got:\n{log_text[-1500:]}")
                    assert_player_sentinels(inst, cfg, db)
                    return "permission error reported cleanly, A and player data intact"

                run_check("Read-only install root reports explicit error and preserves A", scenario_readonly_root)

        finally:
            server.close()

    (args.out / "update-e2e-report.json").write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    failed = [c for c in report["checks"] if c["result"] == "fail"]
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

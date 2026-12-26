"""Windows-only Slint UI smoke test. Run from client/launcher with python.exe."""
import argparse
import base64
from contextlib import ExitStack
import ctypes
import hashlib
import http.server
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zipfile

LAUNCHER = Path.cwd()
REPO = LAUNCHER.parents[1]
sys.path.insert(0, str(LAUNCHER / "tools/ci"))
from ui_smoke import Mcp, free_port

PACK = "0123456789abcdef01234568"
VERSION = PACK + "_1.0"
UID = "0123456789abcdef01234567"
ACCOUNT = "01234567-89ab-cdef-0123-456700000000"
HOST = "018f1234-5678-7abc-8000-0123456789ab"
SLUG = "1.21.1-neoforge"
LOADER = "neoforge-21.1.265"
CORE = REPO / "client/mc/1.21.1-neoforge/build/core-release"
IPC = REPO / "client/mc/common/src/ipc/java/calebxzau/rdi/mc/ipc"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(path, algorithm="sha1"):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, algorithm).hexdigest()


def copy(source, target, expected=None):
    if expected:
        require(digest(source) == expected, f"cache mismatch: {source}")
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)


def prepare(root, cache, case):
    mc = root / "data/mc"
    game = mc / "versions" / VERSION
    mods = game / "mods"
    mods.mkdir(parents=True)
    core = CORE / ("rdi-core-" + SLUG + ".jar")
    copy(core, mods / "rdi-core.jar")
    manifest = json.loads((CORE / (SLUG + ".json")).read_text())
    require(manifest["sha1"] == digest(core), "Core manifest mismatch")
    kotlin = next((cache / "versions").glob("*/mods/kotlin-for-forge_mr_b1d5563f4e3db9ec4a4a2b371560aa171d6de237.jar"))
    copy(kotlin, mods / kotlin.name, kotlin.stem.rsplit("_", 1)[1])
    mod = dict(slug="kotlin-for-forge", projectId="ordsPcFz", fileId="fixture",
               platform="mr", side="BOTH", hash=digest(kotlin))
    vanilla = json.loads((LAUNCHER / "assets/mcmeta/1.21.1.json").read_text())
    jar = "versions/1.21.1/1.21.1.jar"
    copy(cache / jar, mc / jar, vanilla["downloads"]["client"]["sha1"])
    installer = SLUG + "-installer.jar"
    version = f"versions/{LOADER}/{LOADER}.json"
    copy(cache / version, mc / version)
    libraries = vanilla["libraries"]
    if case == "game":
        copy(cache / installer, mc / installer, "25ce1d35d619ccfd3080076fa5758c18e11a9778")
        with zipfile.ZipFile(mc / installer) as archive:
            libraries.extend(json.loads(archive.read("version.json"))["libraries"])
            profile = json.loads(archive.read("install_profile.json"))
            libraries.extend(lib for lib in profile["libraries"] if ":universal" in lib["name"])
            for key in ("MC_SRG", "MC_EXTRA", "PATCHED"):
                group, artifact, version, kind = profile["data"][key]["client"].strip("[]").split(":")
                path = Path("libraries") / group.replace(".", "/") / artifact / version / f"{artifact}-{version}-{kind}.jar"
                copy(cache / path, mc / path)
    else:
        classes = root / "classes"
        classes.mkdir()
        source = (REPO / "common/ipc-vectors/interop/Interop.java").read_text()
        require("fixture.game(args[0]);" in source and "shutdown.get(15, TimeUnit.SECONDS);" in source,
                "Interop fixture changed")
        source = source.replace("fixture.game(args[0]);", 'fixture.game(System.getProperty("probe.outcome"));')
        source = source.replace("shutdown.get(15, TimeUnit.SECONDS);", """
            java.nio.file.Files.writeString(java.nio.file.Path.of("ready"), "ready");
            shutdown.get(90, TimeUnit.SECONDS);
            java.nio.file.Files.writeString(java.nio.file.Path.of("shutdown"), "accepted");
            if (outcome.equals("stall")) Thread.sleep(90000);
        """).replace("Thread.sleep(100);", "Thread.sleep(900);")
        (root / "Interop.java").write_text(source)
        sources = [root / "Interop.java", *IPC.glob("*.java")]
        subprocess.run(["javac.exe", "--release", "25", "-encoding", "UTF-8", "-d", classes, *sources], check=True)
        with zipfile.ZipFile(mc / installer, "w") as archive:
            archive.writestr("install_profile.json", "{}")
            archive.writestr("version.json", json.dumps({
                "mainClass": "Interop", "arguments": {"jvm": ["-Xbootclasspath/a:" + str(classes),
                                                           "-Dprobe.outcome=" + case]}
            }))
    for lib in libraries:
        if any(rule["action"] == "allow" and rule.get("os", {}).get("name") in ("linux", "osx")
               for rule in lib.get("rules", [])):
            continue
        artifact = lib["downloads"]["artifact"]
        path = Path("libraries") / artifact["path"]
        if not (mc / path).exists():
            copy(cache / path, mc / path, artifact["sha1"])
    index = json.loads((LAUNCHER / "assets/mcmeta/assets-index/17.json").read_text())
    for item in index["objects"].values():
        key = item["hash"]
        path = Path("assets/objects") / key[:2] / key
        if (cache / path).is_file() and not (mc / path).exists():
            copy(cache / path, mc / path)
    return manifest, mod, game


class Server(http.server.ThreadingHTTPServer):
    allow_reuse_address = False
    allow_reuse_port = False

    def server_bind(self):
        self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        super().server_bind()


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self):
        path = urllib.parse.urlsplit(self.path).path
        request = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.server.requests.append(self.command + " " + path)
        data = self.server.routes.get(path)
        if callable(data):
            data = data(request, self.headers["Content-Type"])
        payload = data if path.startswith("/update/mc/") else dict(code=0 if data is not None else -404, msg="", data=data)
        body = json.dumps(payload, ensure_ascii=False).encode()
        self.send_response(200 if data is not None else 404)
        if path == "/player/login":
            self.send_header("jwt", "local-test-only")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = answer
    do_POST = answer


def start_server(port, routes, requests):
    server = Server(("127.0.0.1", port), Handler)
    server.routes = routes
    server.requests = requests
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def wait_for(predicate, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.2)
    raise RuntimeError(f"timeout waiting for {predicate}")


def watch_game(stack, pid):
    # Keep a process handle, so a recycled PID cannot be mistaken for the game.
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = ctypes.c_void_p
    process = ctypes.c_void_p(kernel.OpenProcess(0x00100000, False, pid))
    require(process.value, "could not open game process")
    stack.callback(kernel.CloseHandle, process)
    return lambda: kernel.WaitForSingleObject(process, 0) == 0


def run(root, args, stack):
    case, cache, preview = args.case, args.cache, args.preview
    manifest, mod, game = prepare(root, cache, case)
    core = game / "mods/rdi-core.jar"
    with zipfile.ZipFile(core) as archive:
        managed = "META-INF/rdi-dm-launcher-v1" in archive.namelist()
    print("CORE", digest(core, "sha256"), "managed", managed, flush=True)
    require(case != "game" or managed, "game case requires the new Core")
    host = dict(id=HOST, name="回环实验", state="Offline", creatorId=ACCOUNT, role="OWNER",
                modpackId="01234567-89ab-cdef-0123-456800000000", packVer="1.0", memberCount=1)
    requests = []
    if case == "game":
        import services
        services.prepare(root, game, core, args.classpath)
        signer, key, sql = stack.enter_context(services.local_services(root, args.services, ACCOUNT))
        def issue(body, content_type):
            return services.ticket(signer, body, content_type)
    else:
        dm = start_server(15566, {
            "/hosts": [host], "/hosts/" + HOST: host,
            "/hosts/" + HOST + "/members": [dict(id=ACCOUNT, name="Loopback", role="OWNER", skin="", isSlim=False)],
        }, requests)
        stack.callback(dm.server_close)
        stack.callback(dm.shutdown)
        issue = "mock-ticket"
    master = start_server(0, {
        "/player/login": dict(_id=UID, qq="10001", name="LocalProbe", pwd="preview-test"),
        "/player/" + UID + "/info": dict(name="LocalProbe"),
        "/host/my": [],
        "/player/dm-ticket": issue,
        "/modpack/infos": [dict(id=PACK, name="测试包", mcVer="V211", modloader="neoforge")],
        "/modpack/" + PACK + "/version/1.0": dict(name="1.0", mods=[mod], totalSize=12345),
        "/update/mc/" + SLUG + "/manifest": manifest,
    }, requests)
    stack.callback(master.server_close)
    stack.callback(master.shutdown)
    port = free_port()
    env = {k: v for k, v in os.environ.items() if not k.startswith(("RDI_", "SLINT_"))
           and k not in ("JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH", "MOD_CLASSES")}
    env.update(RDI_PROTO_SERVER=f"http://127.0.0.1:{master.server_port}", RDI_DATA_DIR=str(root / "data"),
               RDI_PROTO_USR="10001", RDI_PROTO_PWD="preview-test", RDI_LOCAL_PROXY_NODES="127.0.0.1:1",
               SLINT_MCP_PORT=str(port), PYTHONIOENCODING="utf-8", NO_PROXY="127.0.0.1,localhost",
               HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1", ALL_PROXY="http://127.0.0.1:1",
               SLINT_EMIT_DEBUG_INFO="1", SLINT_LIVE_PREVIEW="1", CARGO_BUILD_JOBS="2")
    command = [str(preview)] if preview else [
        "cargo.exe", "preview-run", "--locked", "--offline", "--config",
        "profile.preview.package.rdi-launcher.opt-level=0", "--"]
    command.extend(["--no-scene", "--renderer", "software", "--scene-memory-probe", "--scene-probe-unfocused"])
    log = (root / "preview.log").open("w", encoding="utf-8")
    process = subprocess.Popen(command, env=env, stdout=log, stderr=subprocess.STDOUT)
    mcp = Mcp(port)

    def shot(name):
        result = mcp.call("take_screenshot", windowHandle=window, imageMimeType="image/png")
        data = next(part["data"] for part in result["content"] if part["type"] == "image")
        (root / (name + ".png")).write_bytes(base64.b64decode(data))

    def elements(kind, value):
        return mcp.call_json("query_element_descendants", elementHandle=ui_root, findAll=True,
                             queryStack=[{"matchDescendants": True}, {kind: value}]).get("elementHandles", [])

    def click(label):
        handles = wait_for(lambda: elements("matchElementAccessibleLabel", label))
        print("CLICK", label, flush=True)
        mcp.call("click_element", elementHandle=handles[0])

    def journal():
        path = root / "data/running_games.json"
        return json.loads(path.read_text(encoding="utf-8"))["games"] if path.exists() else []

    try:
        mcp.connect(time.time() + 300)
        window = wait_for(lambda: mcp.call_json("list_windows").get("windowHandles"))[0]
        ui_root = mcp.call_json("get_window_properties", windowHandle=window)["rootElementHandle"]
        wait_for(lambda: "POST /modpack/infos" in requests and (case == "game" or "GET /hosts" in requests))
        time.sleep(2.5)
        shot("01-home")
        if case == "game":
            services.options(root, VERSION, game, key)
            click("整合包")
            time.sleep(1)
            shot("01-pack")
        tile = wait_for(lambda: elements("matchElementId", "HostTile::touch") or
                                  elements("matchElementTypeNameOrBase", "HostTile"))[0]
        mcp.call("click_element", elementHandle=tile, button="Right")
        if case != "game":
            wait_for(lambda: "GET /hosts/" + HOST + "/members" in requests)
        time.sleep(1)
        shot("02-detail")
        click("单人游玩" if case == "game" else "开始游玩")
        wait_for(lambda: "GET /modpack/" + PACK + "/version/1.0" in requests)
        entry = wait_for(lambda: [entry for entry in journal() if entry["pid"] > 0], 60)[0]
        require(entry["versionId"] == VERSION, "unexpected instance")
        print("GAME", json.dumps(entry), flush=True)
        exited = watch_game(stack, entry["pid"])

        def game_marker(name):
            require(not exited(), "game exited before " + name)
            require(not (game / "failed").exists(), "probe failed")
            require(not any((game / "crash-reports").glob("*.txt")), "game crashed")
            return (game / name).exists()

        text = (root / "preview.log").read_text(encoding="utf-8")
        for key in ("writer", "tunnel"):
            require((f"-Drdi.dm.{key}=launcher" in text) == managed, f"unexpected {key} backend")
        require("-Drdi.dm.managedNetwork=service" not in text, "unexpected network")
        if case == "game":
            wait_for(lambda: game_marker("saved-marker"), 180)
            (game / "do-create").touch()
            wait_for(lambda: game_marker("published"), 180)
            print("HOST_READY", flush=True)
        else:
            wait_for(lambda: game_marker("ready"))
        time.sleep(1)
        shot("03-running")
        if args.close_game:
            (game / "do-close-window").touch()
            wait_for(lambda: (game / "closing-window").exists())
            wait_for(lambda: exited() and not journal(), 80)
            require(process.poll() is None, "launcher exited with the game")
            services.check_world(root, game, ACCOUNT, sql)
            shot("04-game-closed")
            click("关闭")
            # The first click can dismiss the activity panel.
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                shot("05-after-close")
                click("关闭")
        else:
            click("关闭")
            time.sleep(0.5)
            if not elements("matchElementAccessibleLabel", "关闭并退出"):
                click("关闭")
                time.sleep(0.5)
            shot("04-confirm")
            click("关闭并退出")
        if case != "game":
            wait_for(lambda: (game / "shutdown").exists())
        if case == "stall":
            start = time.monotonic()
            wait_for(lambda: elements("matchElementAccessibleLabel", "继续等待"))
            delay = time.monotonic() - start
            require(delay >= 14 and not exited(), "early timeout")
            shot("05-stalled")
            click("继续等待")
            start = time.monotonic()
            time.sleep(1)
            require(not elements("matchElementAccessibleLabel", "强制结束") and journal(), "wait failed")
            wait_for(lambda: elements("matchElementAccessibleLabel", "强制结束"))
            again = time.monotonic() - start
            require(again >= 14 and not exited(), "retry timeout")
            print("WAIT_SECONDS", round(delay, 2), round(again, 2), flush=True)
            click("强制结束")
        elif case == "confirmed":
            time.sleep(1.3)
            shot("05-sync")
        require(process.wait(timeout=80) == 0, "launcher failed to exit")
        require(exited() and not journal(), "game process or lease remained")
        text = (root / "preview.log").read_text(encoding="utf-8")
        result = "房间存档同步未确认" if case == "stall" else "房间存档同步完成"
        require("Launcher lock released" in text, "launcher did not release its lock")
        if not args.close_game:
            require(result in text, "missing exit status")
        if case == "game" and not args.close_game:
            services.check_world(root, game, ACCOUNT, sql)
        print("EXIT_OK", flush=True)
    finally:
        if process.poll() is None:
            subprocess.run(["taskkill.exe", "/pid", str(process.pid), "/t", "/f"], capture_output=True)
            process.wait(timeout=10)
        log.close()
        (root / "requests.json").write_text(json.dumps(requests, ensure_ascii=False), encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=["confirmed", "stall", "game"])
    parser.add_argument("--cache", type=Path, default=LAUNCHER / "run/mc")
    parser.add_argument("--preview", type=Path, help="already built cargo preview-run binary")
    parser.add_argument("--services", type=Path, help="live.py prepare workspace with loopback service binaries")
    parser.add_argument("--classpath", type=Path, help="live.py classpath export")
    parser.add_argument("--close-game", action="store_true", help="request GLFW window close in the real game")
    args = parser.parse_args()
    require(not args.close_game or args.case == "game", "--close-game requires game")
    if args.case == "game":
        require(args.services and args.classpath, "game requires --services and --classpath")
    require(os.name == "nt" and (LAUNCHER / "tools/ci/ui_smoke.py").is_file(), "use Windows Python in client/launcher")
    root = Path(tempfile.mkdtemp(prefix="rdi-dm-desktop-"))
    print("TEST_ROOT", root, flush=True)
    with ExitStack() as stack:
        run(root, args, stack)

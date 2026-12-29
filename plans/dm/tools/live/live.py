"""Isolated Windows integration fixture. Preparation compiles probes only."""
import argparse
import base64
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import threading
import time
import uuid
import zipfile
import measure
from traffic import Traffic

TOOLS = Path(__file__).resolve().parent
REPO = TOOLS.parents[3]
MODDEV = REPO / "client/mc/1.21.1-neoforge/build/moddev"
ACCOUNT_SQL = REPO / "server/master/src/main/resources/db/migration/V1__create_account_schema.sql"
SERVICES = ("dm-master", "dm-gateway")
ROLES = {"host": ("LocalProbe", "12345678"), "guest": ("GuestProbe", "12345679")}
IPC_PREFIXES = ("-Drdi.ipc.", "-Drdi.dm.", "-Drdi.host.", "-Drdi.play=")


def command(*args, **options):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, **options).stdout.decode().strip()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def sha1(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha1").hexdigest()


def read_classpath(path, embedded, loader="neoforge"):
    lines = path.read_text().splitlines()
    require(len(lines) == 2 and lines[0] == "-classpath", "unexpected Java classpath file")
    entries = []
    for value in lines[1].strip('"').split(";"):
        item = Path(value)
        if item.suffix.lower() != ".jar" or item.name in embedded or "/build/shared/" in item.as_posix():
            continue
        entries.append(item.resolve(strict=True).as_posix())
    if loader == "neoforge":
        require(any("create-6." in entry for entry in entries), "missing Create dependency")
        require(any(Path(entry).name.startswith("neoforge-21.1.") for entry in entries), "missing NeoForge")
    else:
        require(any(Path(item).name.startswith("hash4j-") for item in entries), "missing hash4j")
    return entries


def build_services(root):
    # The normal binaries bind all interfaces. Only private source copies are patched.
    source = root / "source"
    modules = (
        "server/account-store", "server/dm-master", "server/dm-gateway", "server/dm-config", "server/proxy-rs",
        "common/dm-rs", "common/anvilrw-rs", "common/session-resume-rs",
        "common/modpack-rs", "common/modpack-archive-rs",
    )
    for module in modules:
        directory = source / module
        directory.mkdir(parents=True)
        for name in ("Cargo.toml", "Cargo.lock", "build.rs", "ip2region_v4.xdb", "check-dm-role.sql", "upgrade.sql", "finalize.sql"):
            file = REPO / module / name
            if file.is_file():
                shutil.copyfile(file, directory / name)
        for name in ("src", "migrations"):
            folder = REPO / module / name
            if folder.is_dir():
                shutil.copytree(folder, directory / name)
    fixture = source / "server/dm-master/src/bin"
    fixture.mkdir(exist_ok=True)
    shutil.copyfile(TOOLS / "live-accounts.rs", fixture / "live-accounts.rs")
    shutil.copyfile(ACCOUNT_SQL, fixture / "account.sql")
    for service in SERVICES:
        # A fixture under client/launcher/target must not inherit that Cargo workspace.
        with (source / "server" / service / "Cargo.toml").open("a", encoding="utf-8") as file:
            file.write("\n[workspace]\n")
        config = source / "server" / service / "src/config.rs"
        text = config.read_text(encoding="utf-8")
        require(text.count("[0, 0, 0, 0]") == 1, "unexpected listener configuration")
        config.write_text(text.replace("[0, 0, 0, 0]", "[127, 0, 0, 1]"), encoding="utf-8")
    env = {**os.environ, "CARGO_TARGET_DIR": str(root / "target"), "CARGO_PROFILE_DEV_DEBUG": "0"}
    for service in SERVICES:
        subprocess.run(["cargo.exe", "build", "--locked", "--offline", "-j", "4"],
                       cwd=source / "server" / service, env=env, check=True)
    return root / "target/debug"


def prepare(options):
    root = options.workspace.resolve()
    marker_race = os.environ.get("RDI_DM_LIVE_CHUNK_RACE") == "1"
    if marker_race:
        require(os.environ.get("RDI_DM_LIVE_CASE") == "rust-fault-restart", "marker race needs gateway restart")
    root.mkdir(parents=True, exist_ok=False)
    core = root / "core"
    loader = getattr(options, "loader", "neoforge")
    legacy_mc = loader != "neoforge"
    mc = "1.20.1" if legacy_mc else "1.21.1"
    if legacy_mc:
        require(os.environ.get("RDI_DM_LIVE_DEFAULT") == os.environ.get("RDI_DM_LIVE_TUNNEL") == "1",
                "1.20.1 requires the managed writer and tunnel")
        require(not (options.capture or options.inspect or os.environ.get("RDI_DM_LIVE_ROLLBACK_CORE")
                     or os.environ.get("RDI_DM_LIVE_MODPACK_V2")),
                "requested probe needs NeoForge")
    module = REPO / f"client/mc/{mc}-{loader}"
    descriptor = {"neoforge": "META-INF/neoforge.mods.toml", "forge": "META-INF/mods.toml",
                  "fabric": "fabric.mod.json"}[loader]
    if os.environ.get("RDI_DM_LIVE_DEFAULT") == "1":
        shutil.copyfile(options.core, root / "core.jar")
    with zipfile.ZipFile(options.core) as archive:
        require(descriptor in archive.namelist(), "missing Core metadata")
        require("calebxzau/rdi/mc/client/dm/DmHostCreationService.class" in archive.namelist(), "missing DM host service")
        embedded = {Path(name).name for name in archive.namelist()
                    if name.startswith("META-INF/jarjar/") and name.endswith(".jar")}
        # Older production Core bundles the FusionAuth HTTP classes directly.
        if any(name.startswith("io/fusionauth/http/") for name in archive.namelist()):
            embedded.add("java-http-1.4.0.jar")
        archive.extractall(core)
    if loader == "neoforge":
        with (core / descriptor).open("a", encoding="utf-8") as file:
            file.write('\n[[mixins]]\nconfig="ipcprobe.mixins.json"\n')
    elif loader == "fabric":
        manifest = json.loads((core / descriptor).read_text(encoding="utf-8"))
        manifest["mixins"].append("ipcprobe.mixins.json")
        (core / descriptor).write_text(json.dumps(manifest), encoding="utf-8")
    else:
        # Gradle puts development dependencies (including MixinExtras) on the classpath.
        shutil.rmtree(core / "META-INF/jarjar", ignore_errors=False)
    if legacy_mc:
        embedded = set()
    (core / "ipcprobe.mixins.json").write_text(json.dumps({
        "required": True, "minVersion": "0.8", "package": "ipcprobe.mixin",
        "compatibilityLevel": "JAVA_17" if legacy_mc else "JAVA_21",
        "client": ["LocalBind", "NoLanBroadcast", "BlockAutoStart"] +
        (["ClientProbe", "ServerProbe"] if legacy_mc else []) +
        (["LocalQoSTickets"] if os.environ.get("RDI_DM_LIVE_QOS") else []) +
        (["CaptureProbe"] if options.capture else []) + (["InspectProbe"] if options.inspect else []) +
        (["CaptureMarker", "DelayedMarker"] if marker_race else []),
        "injectors": {"defaultRequire": 1},
    }))
    cp = [core.as_posix(), *read_classpath(options.classpath, embedded, loader)]
    # Keep the private JNI library separate even when testing installed loaders.
    zstd = Path(str(options.classpath) + ".zstd").read_text(encoding="utf-8")
    require(Path(zstd).is_absolute() and Path(zstd).is_file() and zstd not in cp, "re-export the private Zstd path")
    (root / "zstd.txt").write_text(zstd, encoding="utf-8")
    if loader == "forge":
        # Forge reads fields.csv and methods.csv as resources to remap access transformers and coremods.
        cp.append((module / "build/moddev/artifacts/intermediateToNamed.zip").resolve(strict=True).as_posix())
    properties = dict(line.split("=", 1) for line in (module / "gradle.properties").read_text().splitlines()
                      if "=" in line and not line.startswith("#"))
    version = properties[{"neoforge": "neo_version", "forge": "forge_version", "fabric": "fabric_loader_version"}[loader]].strip()
    jar = {"neoforge": f"neoforge-{version}.jar", "forge": f"forge-{mc}-{version}.jar",
           "fabric": f"fabric-loader-{version}.jar"}[loader]
    require(any(Path(item).name == jar for item in cp), f"re-export {loader} {version} classpath")
    rollback = os.environ.get("RDI_DM_LIVE_ROLLBACK_CORE")
    if rollback:
        legacy = root / "rollback-core"
        if os.environ.get("RDI_DM_LIVE_DEFAULT") == "1":
            shutil.copyfile(rollback, root / "rollback-core.jar")
        with zipfile.ZipFile(rollback) as archive:
            require("calebxzau/rdi/mc/client/dm/DmHostService.class" in archive.namelist(), "missing legacy DM host")
            archive.extractall(legacy)
        with (legacy / "META-INF/neoforge.mods.toml").open("a", encoding="utf-8") as file:
            file.write('\n[[mixins]]\nconfig="ipcprobe.mixins.json"\n')
        shutil.copyfile(core / "ipcprobe.mixins.json", legacy / "ipcprobe.mixins.json")
        (root / "rollback-sha256.txt").write_text(sha256(Path(rollback)))
    (root / "classpath.txt").write_text("-classpath\n" + ";".join(cp) + "\n", encoding="utf-8")
    (root / "classes").mkdir()
    subprocess.run(["javac.exe", "-proc:none", "-encoding", "UTF-8", "@classpath.txt",
                    "-d", "classes", TOOLS / "LocalBind.java", TOOLS / "WorldProbe.java", TOOLS / "GroupProbe.java",
                    TOOLS / "RecoveryProbe.java", TOOLS / "ChunkProbe.java",
                    *([TOOLS / "v20" / name for name in ("ClientProbe.java", "ServerProbe.java", "ProbePlatform.java")]
                      if legacy_mc else [TOOLS / "FrameProbe.java", TOOLS / "ProbePlatform.java"]),
                    TOOLS / "PayloadCodec.java", TOOLS / "NoLanBroadcast.java", TOOLS / "IdleProbe.java",
                    TOOLS / "BlockAutoStart.java", TOOLS / "LocalTickets.java",
                    *([TOOLS / "LocalQoSTickets.java"] if os.environ.get("RDI_DM_LIVE_QOS") else []),
                    *([TOOLS / "CaptureMarker.java", TOOLS / "DelayedMarker.java"] if marker_race else []),
                    *([TOOLS / "CaptureProbe.java"] if options.capture else []),
                    *([TOOLS / "InspectProbe.java"] if options.inspect else [])], cwd=root, check=True)

    if legacy_mc:
        shutil.copytree(root / "classes/ipcprobe", core / "ipcprobe")
    if loader == "fabric":
        # Loom's launch configuration supplies a remapped development classpath and native libraries.
        cfg = (module / ".gradle/loom-cache/launch.cfg").read_text().splitlines()
        keys = [line.strip() for line in cfg[1:cfg.index("clientArgs")]]
        vm = ["-D" + line.replace("\\", "/") for line in keys
              if not line.startswith(("fabric.classPathGroups=", "log4j.configurationFile="))]
        vm.append("-Dlog4j.configurationFile=" + (module / ".gradle/loom-cache/log4j.xml").as_uri())
        vm += ["--enable-native-access=ALL-UNNAMED", "-Drdi.media.path=" + (REPO / "common/media-rs/target/release/rdi_media.dll").as_posix()]
        args = ["net.fabricmc.loader.impl.launch.knot.KnotClient", "--version", mc, "--gameDir", ".",
                "--width", "960", "--height", "540"]
        args.extend(line.strip().replace("\\", "/") for line in cfg[cfg.index("clientArgs") + 1:])
    else:
        run = module / "build/moddev" / ("client" if legacy_mc else "client2")
        vm = Path(str(run) + "RunVmArgs.txt").read_text().splitlines()
        ignored = IPC_PREFIXES + ("-DlegacyClassPath.file=", "-Dforge.logging.markers=", "-Dmixin.hotSwap=", "-Drdi.debug=", "-Drdi.zstd.path=")
        vm = [item for item in vm if not item.startswith(ignored)]
        legacy = Path(str(run) + "LegacyClasspath.txt").read_text().splitlines()
        excluded = ("\\build\\classes\\", "\\build\\shared\\", "\\build\\resources\\")
        legacy = [item for item in legacy if not any(part in item for part in excluded)
                  and Path(item).name not in embedded]
        (root / "legacy.txt").write_text("\n".join(legacy) + "\n", encoding="utf-8")
        vm.append("-DlegacyClassPath.file=" + (root / "legacy.txt").as_posix())
        args = Path(str(run) + "RunProgramArgs.txt").read_text().splitlines()
        key = "--fml.forgeVersion" if legacy_mc else "--fml.neoForgeVersion"
        require(args[args.index(key) + 1] == version, "re-run Gradle client preparation")
        if legacy_mc:
            args = args[:args.index("--username")]
            args.append("-mixin.config=ipcprobe.mixins.json")
    require(not any("http://" in item or "https://" in item for item in vm), "unexpected URL in development JVM settings")
    (root / "vm.txt").write_text("\n".join(vm) + "\n", encoding="utf-8")
    require(args[args.index("--gameDir") + 1] == ".", "game directory must be relative")
    require(not any(arg.startswith(("--quickPlay", "--accessToken", "--username", "--uuid")) for arg in args),
            "unexpected login or quick-play option")
    args[args.index("--width") + 1] = "960"
    args[args.index("--height") + 1] = "540"
    (root / "program.txt").write_text("\n".join(args) + "\n", encoding="utf-8")
    services = build_services(root) if options.build_services else options.services
    binaries = {}
    for service in (*SERVICES, "live-accounts"):
        path = (services / (service + ".exe")).resolve(strict=True)
        binaries[service] = {"path": str(path), "sha256": sha256(path)}
    metadata = {"runtime": [mc, loader], "loaderVersion": version, "coreSha256": sha256(options.core), "services": binaries, "capture": options.capture,
                "inspect": options.inspect}
    (root / "prepared.json").write_text(json.dumps(metadata, indent=2))
    print("prepared", root, "core SHA256", metadata["coreSha256"])


def initialize_accounts(metadata, pg_port, password, players, key):
    binary = metadata["services"]["live-accounts"]
    require(sha256(Path(binary["path"])) == binary["sha256"], "fixture binary changed since preparation")
    data = {"port": pg_port, "password": password, "players": players, "signer": key}
    return command(binary["path"], input=json.dumps(data).encode(), timeout=30)


def identity():
    return str(uuid.UUID(bytes=secrets.token_bytes(12) + bytes(4)))

def players(case):
    count = {"rotation": 3, "pressure": 9}.get(case.removeprefix("rust-"), 2)
    return {**ROLES, **{f"guest{i}": (f"GuestProbe{i}", str(12345678 + i)) for i in range(2, count)}}


def game_config(root, role, account, legacy_oid, origin, ticket_port, public_key, players_by_role, tls_issuer=None):
    game = root / role
    runtime = json.loads((root / "prepared.json").read_text()).get("runtime", ["1.21.1", "neoforge"])
    game.mkdir()
    player, qq = players_by_role["guest" if role == "takeover" else role]
    ticket_base = tls_issuer or f"http://127.0.0.1:{ticket_port}"
    context = f"{ticket_base}\n127.0.0.1:1\nLocal\n1\n{account}\n{player}"
    play = base64.b64encode(context.encode()).decode()
    pack = base64.b64encode(json.dumps({
        "modpackId": "01900000-0000-7000-8000-000000000000",
        "packVer": "1", "modpackName": "Local",
    }).encode()).decode()
    args = (root / "program.txt").read_text().splitlines()
    args.extend(["--username", player, "--uuid", account, "--accessToken", "0", "--userType", "legacy"])
    (game / "program.txt").write_text("\n".join(args) + "\n", encoding="utf-8")
    pressure = len(players_by_role) == 9
    if pressure or runtime[1] == "forge":
        # Skip FML's optional splash renderer when starting nine windows on one GPU.
        (game / "config").mkdir(exist_ok=True)
        (game / "config/fml.toml").write_text("earlyWindowControl = false\n", encoding="utf-8")
    small_guest = pressure and role != "host"
    fps = 15 if pressure else 30
    (game / "options.txt").write_text(f"renderDistance:5\nsimulationDistance:5\nenableVsync:false\nmaxFps:{fps}\n")
    jvm = [
        "-Xms256m", "-Xmx1408m" if small_guest else "-Xmx2500m",
        "-XX:ActiveProcessorCount=2" if small_guest else "-XX:ActiveProcessorCount=4",
        "-Dfile.encoding=UTF-8",
        "-Duser.home=" + str(game), "-Djava.io.tmpdir=" + str(game),
        "-Dhttp.proxyHost=127.0.0.1", "-Dhttp.proxyPort=1",
        "-Dhttps.proxyHost=127.0.0.1", "-Dhttps.proxyPort=1", "-Dhttp.nonProxyHosts=127.0.0.1|localhost",
        "@" + str(root / "classpath.txt"), "@" + str(root / "vm.txt"),
        "-Drdi.zstd.path=" + (root / "zstd.txt").read_text(encoding="utf-8"),
        "-Dfml.modFolders=rdi%%" + str(root / "core") + ";rdi%%" + str(root / "classes"),
        "-Drdi.play=" + play, "-Drdi.debug=true", "-Drdi.dev.window=background",
        "-Dprobe.role=" + role, "-Drdi.dm.server=" + origin,
        "-Drdi.dm.ticketPublicKey=" + public_key, "-Drdi.dm.pack=" + pack, "@program.txt",
    ]
    if runtime[0] == "1.20.1":
        jvm = [arg for arg in jvm if not arg.startswith("-Dfml.modFolders=")]
    if tls_issuer:
        if os.environ.get("RDI_DM_LIVE_QOS"):
            jvm.insert(-1, "-Dprobe.qosPublicKey=" + public_key)
            if role == "guest" and os.environ.get("RDI_DM_LIVE_QOS_FAULT") == "guest-refusal":
                jvm.insert(-1, "-Dprobe.loginRefusal=true")
        jvm = [arg for arg in jvm if not arg.startswith("-Drdi.dm.ticketPublicKey=")]
        jvm.insert(-1, "-Djavax.net.ssl.trustStore=" + str(root / "test.p12"))
        jvm.insert(-1, "-Djavax.net.ssl.trustStorePassword=isolated")
        jvm.insert(-1, "-Dhttp.nonProxyHosts=127.0.0.1|127.0.0.2|localhost")
    if role == "host" and (root / "classes/ipcprobe/mixin/CaptureProbe.class").is_file():
        jvm.insert(-1, "-Dprobe.capture=true")
    if role == "host" and (root / "classes/ipcprobe/mixin/InspectProbe.class").is_file():
        jvm.insert(-1, "-Dprobe.inspect=true")
    case = os.environ.get("RDI_DM_LIVE_CASE")
    if os.environ.get("RDI_DM_LIVE_VERIFY_PUBLICATION") == "1":
        jvm.insert(-1, "-Dprobe.verifyPublication=true")
    if os.environ.get("RDI_DM_LIVE_IDLE") == "1" and role in ("guest", "host"):
        require(case in ("rotation", "rust-rotation") and os.environ.get("RDI_DM_LIVE_ROUNDS") == "1",
                "idle probe requires a single rotation")
        jvm.insert(-1, "-Dprobe.idle=true")
    if role == "host" and os.environ.get("RDI_DM_LIVE_MANUAL_REJOIN") == "1":
        require(case == "rust-title", "manual rejoin requires rust-title")
        jvm.insert(-1, "-Dprobe.checkLan=true")
    if role == "host" and os.environ.get("RDI_DM_LIVE_ACTIVE_DOWNLOAD") == "1":
        jvm.insert(-1, "-Dprobe.activeDownload=true")
    if role == "host" and os.environ.get("RDI_DM_LIVE_CHUNKS") == "1":
        require(case == "rust-takeover", "chunk probe needs one host and one guest")
        jvm.insert(-1, "-Dprobe.chunks=true")
    if role == "host" and (case == "rust-fault-wait" or
                           (case == "rust-host" and os.environ.get("RDI_DM_LIVE_SLOW_SAVE") == "1")):
        jvm.insert(-1, "-Dprobe.slowSave=true")
    if case in ("rust-force", "rust-esc") and role == "host":
        jvm.insert(-1, "-Dprobe.slowSave=true")
        jvm.insert(-1, "-Dprobe.stall=true")
    if case in ("rust-takeover", "rust-esc") or (role == "host" and case == "takeover") or len(players_by_role) > 2:
        jvm.insert(-1, "-Dprobe.case=" + case)
    if len(players_by_role) > 2:
        jvm.insert(-1, "-Dprobe.count=" + str(len(players_by_role)))
    if os.environ.get("RDI_DM_LIVE_MEASURE") == "1":
        (game / "recordings").mkdir()
        jvm.insert(-1, "-Dprobe.measure=true")
        jvm.insert(-1, "-XX:StartFlightRecording=settings=" + str(root / "metrics.jfc") + ",dumponexit=true")
    config = {"runtime": runtime, "program": "java.exe", "args": jvm, "cwd": str(game), "accountId": account,
              "legacyOid": legacy_oid, "qq": qq, "origin": origin,
              "ticketUrl": ticket_base + "/player/dm-ticket"}
    (root / (role + ".json")).write_text(json.dumps(config, indent=2), encoding="utf-8")


def isolated_environment(root):
    profile = root / "profile"
    profile.mkdir()
    env = os.environ.copy()
    for name in ("USERPROFILE", "HOME", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP"):
        env[name] = str(profile)
    for name in ("JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "MOD_CLASSES",
                 "CLASSPATH", "POSTGRES_PASSWORD", "DATABASE_URL"):
        env.pop(name, None)
    env["RDI_DM_LIVE_DIR"] = str(root)
    if json.loads((root / "prepared.json").read_text()).get("runtime") == ["1.20.1", "forge"]:
        env["MOD_CLASSES"] = "rdi%%" + str(root / "core")
    if env.get("RDI_DM_LIVE_DEFAULT") == "1":
        for key in ("RDI_DM_PREFETCH_GAME_DIR", "RDI_DM_MANAGED_GAME_DIR", "RDI_DM_TUNNEL", "RDI_DM_BACKEND"):
            env.pop(key, None)
    else:
        env["RDI_DM_PREFETCH_GAME_DIR"] = str(root / "guest")
    return env


def port():
    with socket.socket() as test:
        test.bind(("127.0.0.1", 0))
        return test.getsockname()[1]


def wait_until(predicate, processes):
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        for process in processes:
            require(process.poll() is None, "local service exited during startup")
        if predicate():
            return
        time.sleep(0.25)
    raise TimeoutError("local service failed to start")


def start(root, label, args):
    with (root / (label + ".log")).open("wb") as log:
        return subprocess.Popen(args, cwd=root, stdout=log, stderr=subprocess.STDOUT)


def listening(process, expected):
    lines = command("netstat.exe", "-ano", "-p", "tcp").splitlines()
    endpoints = [line.split()[1] for line in lines if line.split()[-1:] == [str(process.pid)]
                 and "LISTENING" in line]
    require(all(addr.startswith("127.0.0.1:") for addr in endpoints), "service opened a non-loopback listener")
    return f"127.0.0.1:{expected}" in endpoints


def restart_gateway(root, processes, gateway, stop, errors):
    try:
        while not stop.wait(0.1):
            marker = root / "restart-gateway"
            if not marker.exists():
                continue
            marker.unlink()
            old = processes[-1]
            old.terminate()
            old.wait(timeout=10)
            if stop.wait(2):
                return
            new = start(root, "dm-gateway-restarted", old.args)
            processes.append(new)
            wait_until(lambda: listening(new, gateway), [new])
            (root / "gateway-restarted").write_text(str(new.pid))
            return
    except Exception as error:
        errors.append(error)


def check_receipt(root, case, final, account, capture):
    host_id, sequence, cycle, manifest, upload = final.split("|")
    require(str(uuid.UUID(host_id)) == host_id and str(uuid.UUID(cycle)) == cycle,
            "unexpected checkpoint identity")
    confirmed = {"sequence": int(sequence), "cycleId": cycle, "manifestSha1": manifest}
    if (root / "rollback-core").is_dir():
        require(case == "rust-host", "unexpected rollback case")
        previous = json.loads((root / "rust-final.json").read_text())
        require(previous["accountId"] == account["host"] and previous["hostId"] == host_id and
                previous["state"] == "Clean" and previous["lastConfirmed"]["sequence"] < int(sequence),
                "Rust final checkpoint missing before rollback")
        require(json.loads((root / "legacy-final.json").read_text()) == confirmed,
                "Kotlin did not confirm the same version as PostgreSQL")
        return
    if len(account) > 2:
        owner = (root / "last-owner").read_text()
        path = root / owner / "rdi/dm/hosting" / host_id / "session-meta.json"
        if case in ("rotation", "pressure") and not path.exists():
            # The legacy game removes a clean host copy after uploading it.
            require(not path.parent.exists(), "incomplete legacy host cleanup")
            require(json.loads((root / "last-confirmed.json").read_text()) == confirmed,
                    "legacy cache and PG disagree")
        else:
            meta = json.loads(path.read_text(encoding="utf-8"))
            require(meta["accountId"] == account[owner] and meta["hostId"] == host_id and
                    meta["lastConfirmed"] == confirmed and meta["state"] == "Clean", "wrong final group receipt")
        rounds = 0 if case.endswith("pressure") else int(os.environ.get("RDI_DM_LIVE_ROUNDS", "10"))
        require(len(list(root.glob("round-*.json"))) == rounds, "incomplete handoffs")
        current = account["host"]
        for number in range(1, rounds + 1):
            report = json.loads((root / f"round-{number}.json").read_text())
            require(report["host"] == current and report["next"] != current, "incorrect owner chain")
            current = report["next"]
        require(current == account[owner], "owner chain and final owner disagree")
        if not rounds:
            require((root / "pressure.json").exists(), "missing pressure result")
            if case == "rust-pressure":
                require((root / "host/player-limit").exists(), "nine-player limit not checked")
        else:
            require((root / "host/slot-cleared").is_file(), "temporary slot was not observed")
        require((root / "host/fixture").is_file(), "missing group fixture")
        if os.environ.get("RDI_DM_LIVE_IDLE") == "1":
            events = [int((root / path).read_text()) for path in
                      ("guest/away-start", "host/away-changed", "guest/away-end", "guest/away-restored")]
            require(events == sorted(events), "idle restore out of order")
            log = (root / "host/logs/latest.log").read_text(encoding="utf-8", errors="replace")
            require("Player GuestProbe stepped away" in log and "Player GuestProbe is back" in log,
                    "missing server idle reports")
    if case in ("writer", "force", "rust-host", "rust-takeover", "rust-title", "rust-force", "rust-esc",
                "rust-fault-restart", "rust-fault-wait", "rust-fault-timeout"):
        role = "guest" if case == "rust-takeover" else "host"
        hosting = root / role / "rdi/dm/hosting" / host_id
        meta = json.loads((hosting / "session-meta.json").read_text(encoding="utf-8"))
        require(meta["accountId"] == account[role] and meta["hostId"] == host_id and
                meta["lastConfirmed"] == confirmed, "local host metadata and PostgreSQL disagree")
        expected = {"force": "Hosting", "rust-force": "FinalSaveFailed", "rust-esc": "FinalSaveFailed",
                    "rust-fault-timeout": "FinalUploadTimedOut"}.get(case, "Clean")
        if case in ("rust-force", "rust-fault-timeout") and os.environ.get("RDI_DM_LIVE_RECOVERY") and not os.environ.get("RDI_DM_LIVE_RECOVERY_FAULT"):
            expected = "Clean"
            require((root / "host/recovery-selected").is_file(), "missing recovery choice")
        require(meta["state"] == expected, "unexpected local state")
        if expected == "FinalUploadTimedOut":
            pending = meta["pendingUpload"]
            require(pending["final"] and pending["target"]["sequence"] == int(sequence) + 1 and
                    sha1(hosting / "pending-upload/upload.dmup") == pending["sha1"], "invalid pending final packet")
        require((hosting / "world/level.dat").is_file(), "missing local host world")
    if case == "rust-fault-wait" or (case == "rust-host" and os.environ.get("RDI_DM_LIVE_SLOW_SAVE") == "1"):
        require(int((root / "host/local-delay-ms").read_text()) >= 15_000, "save delay did not run")
    if os.environ.get("RDI_DM_LIVE_MANUAL_REJOIN") == "1":
        require((root / "host/lan-limit").is_file() and (root / "host/takeover-pressed").is_file(),
                "missing LAN check or manual takeover")
        require(int(sequence) > meta["openedBase"]["sequence"] >= 3, "missing second final save")
    if case == "rust-takeover":
        require(all((root / "host" / marker).is_file()
                    for marker in ("guest-marker", "guest-75s", "guest-saved")), "incomplete visitor session")
        require(all((root / "guest" / marker).is_file()
                    for marker in ("joined", "saved-marker", "takeover-published")), "missing takeover checks")
        require(int(sequence) > meta["openedBase"]["sequence"], "missing checkpoint after takeover")
    if case in ("writer", "takeover"):
        path = root / "takeover/rdi/dm/hosting" / host_id
        meta = json.loads((path / "session-meta.json").read_text(encoding="utf-8"))
        require(meta["accountId"] == account["guest"] and meta["openedBase"] == confirmed,
                "takeover did not open the authoritative version")
    if capture:
        captures = list((root / "host/captures").glob("*/archive.bin"))
        require(len(captures) == int(sequence), "missing capture for a confirmed version")
        require(all((file.parent / "seal.json").is_file() for file in captures), "missing capture seal")
        digests = []
        for file in captures:
            with file.open("rb") as stream:
                digests.append(hashlib.file_digest(stream, "sha1").hexdigest())
        require(digests.count(upload) == 1, "final PG receipt does not identify a unique captured DMUP")


def crash_and_reopen(root, args, env):
    """Terminate only our own launcher after its final packet reaches disk."""
    import ctypes
    from ctypes import wintypes
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.OpenProcess.restype = wintypes.HANDLE
    api.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    api.CloseHandle.argtypes = [wintypes.HANDLE]
    journal = root / "running_games.json"
    with subprocess.Popen(args, cwd=root, env=env) as launcher:
        deadline = time.monotonic() + 180
        try:
            while time.monotonic() < deadline and launcher.poll() is None:
                if (root / "host/stall-final-upload").exists():
                    for path in (root / "host/rdi/dm/hosting").glob("*/session-meta.json"):
                        meta = json.loads(path.read_text(encoding="utf-8"))
                        if meta.get("pendingUpload", {}).get("final") and meta["state"] == "FinalUploadTimedOut":
                            break
                    else:
                        time.sleep(.05)
                        continue
                    break
                time.sleep(.05)
            else:
                raise RuntimeError("no staged final packet at crash point")
            game, = json.loads(journal.read_text())["games"]
            require(game["versionId"] == "host", "expected one live game")
            (root / "crashed.json").write_bytes(path.read_bytes())
            # A terminated process can still expose counters while Windows
            # retains an open handle. Wait on this specific JVM's exit signal.
            handle = api.OpenProcess(0x00100000, False, game["pid"])
            if not handle:
                raise ctypes.WinError(ctypes.get_last_error())
            try:
                require(api.WaitForSingleObject(handle, 0) == 258, "expected a running JVM")
                start = time.monotonic()
                launcher.terminate()
                launcher.wait(timeout=10)
                require(api.WaitForSingleObject(handle, 10000) == 0, "guarded JVM did not exit")
            finally:
                api.CloseHandle(handle)
        finally:
            if launcher.poll() is None:
                launcher.terminate()
                launcher.wait(timeout=10)
    require(path.read_bytes() == (root / "crashed.json").read_bytes(), "changed pending record")
    print("crash released game in", round((time.monotonic() - start) * 1000), "ms", flush=True)
    journal.rename(root / "crashed-games.json")
    return subprocess.run(args, cwd=root, env={**env, "RDI_DM_LIVE_CASE": "rust-reopen"})


def check_marker_race(requests):
    # Checkpoint scheduling also refreshes this list before periodic and final saves.
    markers = [r for r in requests if r["endpoint"] == "sync-chunks"]
    changes = [r for r in markers if r["method"] != "GET"]
    require(all(r["status"] == 200 for r in markers) and
            [(r["method"], r.get("result")) for r in changes] == [("PUT", "Added"), ("DELETE", "Removed")],
            f"unexpected marker requests {markers}")
    added, removed = changes
    reads = [r for r in markers if r["method"] == "GET"]
    uploads = [r for r in requests if r.get("type") == "DMUP"]
    require(len(uploads) >= 2 and any(r["endMs"] <= added["startMs"] for r in reads),
            "missing initial list or checkpoint uploads")
    require(added["endMs"] <= uploads[0]["startMs"] and
            any(uploads[0]["endMs"] <= r["startMs"] and r["endMs"] <= removed["startMs"] for r in reads),
            "expected the new binding to reload the marker after the first capture and before removal")
    leaving = next(r for r in requests if r["endpoint"] == "leaving")
    require(removed["endMs"] <= leaving["startMs"] and
            any(leaving["startMs"] <= r["startMs"] and r["endMs"] <= uploads[-1]["startMs"] for r in reads),
            "missing final marker refresh after removal")


def run(options):
    root = options.workspace.resolve(strict=True)
    metadata = json.loads((root / "prepared.json").read_text())
    case = os.environ.get("RDI_DM_LIVE_CASE", "launcher")
    marker_race = os.environ.get("RDI_DM_LIVE_CHUNK_RACE") == "1"
    require(marker_race == (root / "classes/ipcprobe/mixin/CaptureMarker.class").is_file(),
            "marker race configuration changed since preparation")
    if marker_race:
        require(case == "rust-fault-restart", "marker race needs gateway restart")
    if case.startswith("rust-"):
        require(not metadata.get("capture") and not metadata.get("inspect"), "use the live writer without Kotlin probes")
    if metadata.get("capture"):
        require(case in ("launcher", "takeover"), "capture requires a managed final save")
    if metadata.get("inspect"):
        require(case in ("launcher", "title", "takeover", "game"), "inspection requires a managed final save")
    for service in SERVICES:
        binary = metadata["services"][service]
        require(sha256(Path(binary["path"])) == binary["sha256"], "service binary changed since preparation")
    require(not (root / "host").exists() and not (root / "guest").exists(), "use a fresh prepared workspace")
    args = options.command[1:] if options.command[:1] == ["--"] else options.command
    require(args and Path(args[0]).is_absolute(), "use an absolute path for the Rust test executable")
    roles = players(case)
    account = {role: identity() for role in roles}
    if options.accounts_from:
        require(len(account) > 2, "account replay is limited to group scenarios")
        previous = options.accounts_from.resolve(strict=True)
        previous_run = json.loads((previous / "run.json").read_text())
        require(previous_run["case"] in ("rotation", "rust-rotation", "pressure", "rust-pressure") and
                previous_run["realClients"] == len(account) and previous_run["simulatedClients"] == 0,
                "expected a matching group run")
        for role in roles:
            player_id = uuid.UUID(json.loads((previous / (role + ".json")).read_text())["accountId"])
            require(player_id.bytes[-4:] == bytes(4), "unexpected test account ID")
            account[role] = str(player_id)
        require(account == previous_run["players"], "fixture accounts differ from run metadata")
        require(len(set(account.values())) == len(account), "duplicate account IDs")
    if case == "writer":
        require(options.replay is not None, "writer requires --replay with a completed takeover capture")
        replay = options.replay.resolve(strict=True)
        require(json.loads((replay / "prepared.json").read_text())["capture"], "not a capture run")
        require((replay / "host/guest-saved").is_file() and (replay / "takeover/saved-marker").is_file(),
                "replay requires a completed takeover capture")
        # Preserve the UUIDs referenced by playerdata, never reuse the issuer or credentials.
        for role in ROLES:
            player_id = uuid.UUID(json.loads((replay / (role + ".json")).read_text())["accountId"])
            require(player_id.bytes[-4:] == bytes(4), "unexpected test account ID")
            account[role] = str(player_id)
    else:
        require(options.replay is None, "--replay is only for the writer case")
    # Replay fixtures above use synthetic historical identities. In the two-player
    # takeover, give the guest a UUIDv7 and an independent ObjectId from the contract.
    if case == "rust-takeover":
        players_by_id = json.loads((REPO / "common/account-vectors/contract.json").read_text())["identities"]
        account = {role: row["uuid"] for role, row in zip(roles, players_by_id, strict=True)}
        legacy = {row["uuid"]: row["id"] for row in players_by_id}
    else:
        legacy = {player_id: uuid.UUID(player_id).hex[:24] for player_id in account.values()}
    name = "dm-live-" + uuid.uuid4().hex[:12]
    password = secrets.token_hex(16)
    processes = []
    meter = None
    config = root / "local.toml"
    ready = root / "signer.ready"
    def sql(statement):
        return command("docker.exe", "exec", "-i", name, "psql", "-U", "postgres", "-d", "rdi",
                       "-At", "-v", "ON_ERROR_STOP=1", input=statement.encode())
    def pg_ready():
        return subprocess.run(["docker.exe", "exec", name, "pg_isready", "-U", "postgres", "-d", "rdi",
                               "-h", "127.0.0.1"], capture_output=True).returncode == 0
    started = False
    listeners = ExitStack()
    try:
        command("docker.exe", "run", "--rm", "--detach", "--name", name, "--pull=never",
                "-e", "POSTGRES_PASSWORD", "-e", "POSTGRES_DB=rdi", "-p", "127.0.0.1::5432",
                "postgres:18", env={**os.environ, "POSTGRES_PASSWORD": password})
        started = True
        addr = command("docker.exe", "port", name, "5432/tcp")
        require(addr.startswith("127.0.0.1:"), "unexpected PostgreSQL bind")
        pg_port = int(addr.split(":")[-1])
        wait_until(pg_ready, processes)
        require(sql("SHOW server_version;").startswith("18."), "expected PostgreSQL 18")
        processes.append(start(root, "signer", ["java.exe", "-cp", "classes", "LocalTickets", *account.values()]))
        wait_until(ready.exists, processes)
        *ports, key = ready.read_text().splitlines()
        require(len(ports) == len(roles) and len(set(ports)) == len(roles), "invalid signer ports")
        require(len(base64.b64decode(key, validate=True)) == 32, "invalid ticket public key")
        auth = initialize_accounts(metadata, pg_port, password, [
            (account[role], legacy[account[role]], player, qq) for role, (player, qq) in roles.items()
        ], key)
        modpack_v2 = os.environ.get("RDI_DM_LIVE_MODPACK_V2") == "1"
        if modpack_v2:
            require(case == "rust-takeover", "Modpack V2 requires the two-client takeover scenario")
            sql("""
                UPDATE account SET msid=uuidv7();
                CREATE VIEW modpack_upload_eligibility AS SELECT id, msid IS NOT NULL AS has_msid FROM account;
            """)
        master, gateway = port(), port()
        require(master != gateway, "duplicate service port")
        chunks = os.environ.get("RDI_DM_LIVE_CHUNKS") == "1"
        admin = os.environ.get("RDI_DM_LIVE_ADMIN") == "1"
        if admin:
            require(case == "rust-takeover" and os.environ.get("RDI_DM_LIVE_PUBLIC") != "1",
                    "admin validation requires a private rust-takeover host")
        admin_config = f"host_admins=['{account['guest']}']" if admin else ""
        config.write_text(f"""[database]
host='127.0.0.1'
port={pg_port}
name='rdi'
username='postgres'
password='{password}'
[master]
port={master}
{admin_config}
max_sync_chunks={1 if chunks else 256}
data_dir='./data'
[gateway]
public_host='127.0.0.1'
port={gateway}
{auth}
""")
        for service, number in zip(SERVICES, (master, gateway)):
            process = start(root, service, [metadata["services"][service]["path"], "--config", str(config)])
            processes.append(process)
            wait_until(lambda: listening(process, number), processes)
        measured = os.environ.get("RDI_DM_LIVE_MEASURE") == "1"
        fault = os.environ.get("RDI_DM_LIVE_FINAL_FAULT")
        recovery_fault = os.environ.get("RDI_DM_LIVE_RECOVERY_FAULT")
        if recovery_fault:
            require(case == "rust-force" and recovery_fault in ("version", "lease") and
                    os.environ.get("RDI_DM_LIVE_RECOVERY") == "local", "unexpected recovery fault")
            meter = Traffic(root, master, recovery_fault=recovery_fault)
        active_download = os.environ.get("RDI_DM_LIVE_ACTIVE_DOWNLOAD") == "1"
        if active_download:
            require(case == "rust-takeover" and os.environ.get("RDI_DM_LIVE_INTERRUPT") != "1",
                    "active prefetch requires takeover without a separate interruption")
        if chunks or marker_race or active_download or case == "payload":
            meter = Traffic(root, master, interrupt_download=chunks and os.environ.get("RDI_DM_LIVE_INTERRUPT") == "1",
                            active_download=active_download)
        if fault:
            require(case == "rust-host" and fault in ("restart", "receipt"), "unexpected final fault")
            meter = Traffic(root, master, final_fault=fault)
        if measured:
            require(len(roles) > 2, "measurement requires rotation or pressure")
            command("jfr.exe", "configure", "--input", "default", "--output", str(root / "metrics.jfc"),
                    "jdk.SocketRead#threshold=0ms", "jdk.SocketWrite#threshold=0ms")
            meter = Traffic(root, master, int(os.environ.get("RDI_DM_LIVE_BYTES_PER_SEC", "0")))
        origin = f"http://127.0.0.1:{meter.port if meter else master}/"
        tls_issuer = None
        routes = {}
        openssl = os.environ.get("RDI_DM_LIVE_TLS_OPENSSL")
        if profile := os.environ.get("RDI_DM_LIVE_QOS"):
            from local_qos import HOST_FAULTS, services
            qos_fault = os.environ.get("RDI_DM_LIVE_QOS_FAULT")
            cases = ("rust-rotation", "rust-pressure", "rust-takeover")
            if case == "rust-title":
                require(profile == "Q0" and not qos_fault and
                        os.environ.get("RDI_DM_LIVE_MANUAL_REJOIN") == "1",
                        "use Q0 and manual rejoin for the title screen measurement")
                cases = ("rust-title",)
            if qos_fault in HOST_FAULTS:
                cases = ("rust-host",) if qos_fault == "control-ready" else ("rust-host", "rust-rotation")
                require(profile == "Q0" and os.environ.get("RDI_DM_LIVE_TUNNEL") == "1",
                        "one-shot host faults require Q0 and the launcher tunnel")
            require(openssl and os.environ.get("RDI_DM_LIVE_DEFAULT") == "1" and meter is None and
                    case in cases and
                    (root / "classes/ipcprobe/mixin/LocalQoSTickets.class").exists(),
                    "prepare the default TLS QoS fixture for a supported case")
            routes = listeners.enter_context(services(
                root, master, gateway, dict(zip(roles, map(int, ports))), openssl, profile, qos_fault))
        elif openssl:
            from local_tls import services
            require(os.environ.get("RDI_DM_LIVE_DEFAULT") == "1" and case in ("rust-title", "rust-host")
                    and meter is None and not (root / "rollback-core").exists(), "TLS supports single-host scenarios")
            origin, tls_issuer = listeners.enter_context(services(root, master, int(ports[0]), openssl))
        for role, number in zip(roles, ports):
            if routes:
                origin, tls_issuer = routes[role]
            game_config(root, role, account[role], legacy[account[role]], origin, int(number), key, roles, tls_issuer)
        if len(roles) > 2:
            (root / "expected-players").write_text("\n".join(
                f"{player_id} {10 + index}" for index, player_id in enumerate(account.values())))
            (root / "run.json").write_text(json.dumps({
                "case": case, "tunnel": os.environ.get("RDI_DM_LIVE_TUNNEL") == "1",
                "testSha256": sha256(Path(args[0])), "networkBytesPerSecond": int(os.environ.get("RDI_DM_LIVE_BYTES_PER_SEC", "0")),
                "coreSha256": metadata["coreSha256"], "services": metadata["services"],
                "players": account, "worldSeed": 53531, "realClients": len(roles), "simulatedClients": 0
            }, indent=2))
        if case in ("takeover", "writer"):
            game_config(root, "takeover", account["guest"], legacy[account["guest"]], origin, int(ports[1]), key, roles)
        print("local services ready", root, flush=True)
        env = isolated_environment(root)
        if case == "payload":
            env["RDI_DM_GATEWAY_PORT"] = str(gateway)
        if case == "writer":
            env["RDI_DM_REPLAY_BATCHES"] = str(replay / "host/captures")
            env["RDI_DM_GATEWAY_PORT"] = str(gateway)
        stop = threading.Event()
        errors = []
        controller = None
        if case == "rust-fault-restart" or fault == "restart":
            controller = threading.Thread(target=restart_gateway,
                                          args=(root, processes, gateway, stop, errors))
            controller.start()
        try:
            if measured:
                result = measure.run(root, roles, args, env, dict(zip(SERVICES, processes[1:])))
            elif os.environ.get("RDI_DM_LIVE_CRASH") == "1":
                require(case == "rust-fault-timeout" and env.get("RDI_DM_LIVE_RECOVERY") == "upload",
                        "crash requires the final timeout and upload recovery")
                result = crash_and_reopen(root, args, env)
            else:
                result = subprocess.run(args, cwd=root, env=env)
        finally:
            stop.set()
            if controller:
                controller.join()
        if errors:
            raise errors[0]
        if (case == "rust-fault-restart" or fault == "restart") and result.returncode == 0:
            require((root / "gateway-restarted").exists(), "missing gateway restart")
        receipt = sql("SELECT checkpoint_sequence,upload_sha1 IS NOT NULL,manifest_sha1 IS NOT NULL FROM host;")
        (root / "receipts.txt").write_text(receipt + "\n")
        print("receipt", receipt, flush=True)
        if result.returncode == 0:
            for role in (*roles, "takeover"):
                failure = root / role / "failed"
                if failure.exists():
                    raise RuntimeError(f"{role} probe failed: " + failure.read_text(encoding="utf-8"))
            if os.environ.get("RDI_DM_LIVE_VERIFY_PUBLICATION") == "1":
                require((root / "host/dm-listener").is_file(), "missing DM publication check")
                if os.environ.get("RDI_DM_LIVE_MANUAL_REJOIN") == "1":
                    require((root / "host/lan-listener").is_file(), "missing ordinary LAN check")
                if case == "rust-takeover":
                    require((root / "guest/dm-listener").is_file(), "missing new host publication check")
            sequence, upload, manifest = receipt.split("|")
            interrupted = case in ("force", "rust-force", "rust-esc", "rust-fault-timeout", "payload")
            if case in ("rust-force", "rust-fault-timeout") and os.environ.get("RDI_DM_LIVE_RECOVERY") and not recovery_fault:
                interrupted = False
            require(int(sequence) >= (2 if interrupted else 3) and upload == manifest == "t",
                    "missing periodic or final server receipt")
            final = sql("SELECT id,checkpoint_sequence,checkpoint_cycle_id,manifest_sha1,upload_sha1 FROM host;")
            (root / "final.txt").write_text(final + "\n")
            if admin:
                row = sql("""SELECT is_public,creator_id,last_host_id,
                             (SELECT count(*) FROM host_member) FROM host;""")
                require(row == f"f|{account['host']}|{account['guest']}|1",
                        "private admin takeover changed visibility, owner or membership")
                (root / "admin.txt").write_text(row + "\n")
            if modpack_v2:
                pinned = sql("""SELECT h.modpack_id,h.modpack_version_id,h.modpack_rev_id,
                                    (SELECT max(id) FROM modpack_rev WHERE version_id=h.modpack_version_id
                                     AND status='ready'),h.last_host_id FROM host h""")
                pack, version, current, latest, owner = pinned.split("|")
                require(uuid.UUID(pack).version == uuid.UUID(version).version == 7 and
                        (current, latest, owner) == ("1", "2", account["guest"]), "V2 host binding changed")
                (root / "modpack-pin.txt").write_text(pinned + "\n")
                print("verified V2 binding after takeover", pinned, flush=True)
            if case == "payload":
                evidence = json.loads((root / "payload-result.json").read_text())
                id_, sequence, cycle, manifest, sha = final.split("|")
                require(evidence["hostId"] == id_ and evidence["uploadSha1"] == sha and
                        evidence["version"] == {"sequence": int(sequence), "cycleId": cycle, "manifestSha1": manifest},
                        "payload server receipt mismatch")
            if chunks:
                if os.environ.get("RDI_DM_LIVE_INTERRUPT") == "1":
                    require((root / "download-interruption.json").is_file(), "missing interrupted download")
                require((root / "host/chunks-complete").is_file(), "missing server-side marker confirmation")
                mutations = [json.loads(line) for line in (root / "http.jsonl").read_text().splitlines()]
                mutations = [r for r in mutations if r["endpoint"] == "sync-chunks" and r["method"] != "GET"]
                # The launcher checks ownership and quota before submitting a request.
                chat = (root / "guest/logs/latest.log").read_text(encoding="utf-8")
                require("标记者和房间创建者可以取消" in chat and "已达到房间的区块标记上限" in chat,
                        "missing ownership or quota rejection in the guest game")
                public = os.environ.get("RDI_DM_LIVE_PUBLIC") == "1"
                outcomes = ["Added", "AlreadyPresent", "Removed", "Added"]
                if public:
                    outcomes += ["OwnedByOther", "Removed"]
                require([r["result"] for r in mutations] == outcomes,
                        f"unexpected marker results {mutations}")
                if public:
                    rows = sql("SELECT is_public,sync_chunk_revision,(SELECT count(*) FROM sync_chunk),(SELECT count(*) FROM host_member) FROM host;")
                    require(rows == "f|5|0|1", "privacy, marker or membership changed after takeover")
                else:
                    rows = sql("SELECT sync_chunk.owner_id,added_revision,sync_chunk_revision FROM sync_chunk JOIN host ON host.id=host_id;")
                    require(rows == account["guest"] + "|4|4", "wrong marker owner or revision after takeover")
                (root / "chunks.txt").write_text(rows)
            if marker_race:
                session = (root / "host/held-marker").read_text().strip()
                require(session in (root / "dm-gateway.log").read_text(encoding="utf-8") and
                        session not in (root / "dm-gateway-restarted.log").read_text(encoding="utf-8"),
                        "wrong original gateway session for held marker")
                require((root / "host/late-marker").is_file(), "old marker callback was not checked")
                requests = [json.loads(line) for line in (root / "http.jsonl").read_text().splitlines()]
                check_marker_race(requests)
                require(sql("SELECT sync_chunk_revision,(SELECT count(*) FROM sync_chunk) FROM host;") == "2|0",
                        "wrong marker revision or count after replacement")
            if active_download:
                cancelled = json.loads((root / "cancelled-read.json").read_text())
                requests = [json.loads(line) for line in (root / "http.jsonl").read_text().splitlines()]
                takeover = next(r for r in requests if r.get("mode") == "takeover")
                require(cancelled["startedMs"] < cancelled["cancelledMs"] <= takeover["startMs"],
                        "the old prefetch socket did not close before the takeover sync")
                print("cancelled prefetch to takeover sync (ms)", takeover["startMs"] - cancelled["cancelledMs"])
            if fault:
                pending = json.loads((root / "intercepted.json").read_text())
                _, sequence, cycle, manifest, upload = final.split("|")
                require(pending["target"] == {"sequence": int(sequence), "cycleId": cycle, "manifestSha1": manifest},
                        "final checkpoint changed during recovery")
                if fault == "restart":
                    require(upload != pending["sha1"], "old session packet was not re-encoded")
                    require("host registered" in (root / "dm-gateway-restarted.log").read_text(encoding="utf-8"),
                            "no replacement registration")
                else:
                    require(upload == pending["sha1"] and (root / "dropped-receipt").exists(),
                            "unknown final upload did not resolve to the original packet")
                print("verified final fault", fault, sequence, cycle, manifest, flush=True)
            if len(account) > 2:
                owner = (root / "last-owner").read_text()
                require(sql("SELECT last_host_id FROM host;") == account[owner], "PG final owner mismatch")
                require(sql("SELECT count(*) FROM host_member;") == str(len(account)), "PG member count mismatch")
                fingerprint = sql("SELECT overall_hash FROM host_mods;")
                require(len(fingerprint) == 40, "missing registry fingerprint")
                (root / "registry-fingerprint.txt").write_text(fingerprint)
            if metadata.get("inspect"):
                report = (root / "host/inspection").read_text(encoding="utf-8").splitlines()
                log = (root / "host/logs/latest.log").read_text(encoding="utf-8", errors="replace")
                require(report[0].startswith("unchanged=true ") and "Launcher verified frozen DM upload" in log,
                        "missing launcher verification or inspection modified game files")
                print("inspection", report[0], flush=True)
            check_receipt(root, case, final, account, metadata.get("capture"))
            if measured:
                measure.summarize(root, roles)
        if result.returncode == 0 and (root / "legacy-periodic.json").is_file():
            periodic = json.loads((root / "legacy-periodic.json").read_text())["sequence"]
            sequence, upload, manifest = receipt.split("|")
            require(int(sequence) > periodic and upload == manifest == "t", "missing final server receipt")
            print("legacy final checkpoint confirmed", sequence, flush=True)
        if routes and result.returncode == 0:
            from local_qos import verify
            listeners.close()
            verify(root, manual_rejoin=case == "rust-title")
        return result.returncode
    finally:
        try:
            listeners.close()
            if meter:
                meter.stop()
        finally:
            for process in reversed(processes):
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=10)
            config.unlink(missing_ok=True)
            ready.unlink(missing_ok=True)
            if started:
                command("docker.exe", "stop", "-t", "2", name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    setup = actions.add_parser("prepare")
    setup.add_argument("--workspace", type=Path, required=True)
    setup.add_argument("--core", type=Path, required=True)
    setup.add_argument("--classpath", type=Path, required=True)
    setup.add_argument("--loader", choices=("neoforge", "forge", "fabric"), default="neoforge")
    setup.add_argument("--capture", action="store_true", help="archive frozen batches and matching Kotlin packets")
    setup.add_argument("--inspect", action="store_true", help="verify the pending final DMUP via launcher IPC")
    services = setup.add_mutually_exclusive_group(required=True)
    services.add_argument("--services", type=Path, help="directory with loopback-only DM binaries")
    services.add_argument("--build-services", action="store_true", help="build private loopback copies offline")
    launch = actions.add_parser("run")
    launch.add_argument("--workspace", type=Path, required=True)
    launch.add_argument("--replay", type=Path, help="closed takeover fixture prepared with --capture")
    launch.add_argument("--accounts-from", type=Path, help="reuse fixture UUIDs, with fresh tickets and database")
    launch.add_argument("command", nargs=argparse.REMAINDER)
    options = parser.parse_args()
    if options.action == "prepare":
        prepare(options)
        return 0
    return run(options)


if __name__ == "__main__":
    raise SystemExit(main())

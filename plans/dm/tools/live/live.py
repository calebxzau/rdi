"""Isolated Windows integration fixture. Preparation compiles probes only."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import time
import uuid
import zipfile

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


def read_classpath(path, embedded):
    lines = path.read_text().splitlines()
    require(len(lines) == 2 and lines[0] == "-classpath", "unexpected Java classpath file")
    entries = []
    for value in lines[1].strip('"').split(";"):
        item = Path(value)
        if item.suffix.lower() != ".jar" or item.name in embedded or "/build/shared/" in item.as_posix():
            continue
        entries.append(item.resolve(strict=True).as_posix())
    require(any("create-6." in entry for entry in entries), "missing Create dependency")
    require(any("neoforge-21.1.250.jar" in entry for entry in entries), "missing NeoForge 21.1.250")
    return entries


def build_services(root):
    # The normal binaries bind all interfaces. Only private source copies are patched.
    source = root / "source"
    modules = (
        "server/dm-master", "server/dm-gateway", "server/dm-config", "server/proxy-rs",
        "common/dm-rs", "common/anvilrw-rs", "common/session-resume-rs",
    )
    for module in modules:
        directory = source / module
        directory.mkdir(parents=True)
        for name in ("Cargo.toml", "Cargo.lock", "build.rs", "ip2region_v4.xdb"):
            file = REPO / module / name
            if file.is_file():
                shutil.copyfile(file, directory / name)
        for name in ("src", "migrations"):
            folder = REPO / module / name
            if folder.is_dir():
                shutil.copytree(folder, directory / name)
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
    root.mkdir(parents=True, exist_ok=False)
    core = root / "core"
    with zipfile.ZipFile(options.core) as archive:
        require("META-INF/neoforge.mods.toml" in archive.namelist(), "missing Core metadata")
        require("calebxzau/rdi/mc/client/dm/DmHostCreationService.class" in archive.namelist(), "missing DM host service")
        embedded = {Path(name).name for name in archive.namelist()
                    if name.startswith("META-INF/jarjar/") and name.endswith(".jar")}
        # Older production Core bundles the FusionAuth HTTP classes directly.
        if any(name.startswith("io/fusionauth/http/") for name in archive.namelist()):
            embedded.add("java-http-1.4.0.jar")
        archive.extractall(core)
    with (core / "META-INF/neoforge.mods.toml").open("a", encoding="utf-8") as file:
        file.write('\n[[mixins]]\nconfig="ipcprobe.mixins.json"\n')
    (core / "ipcprobe.mixins.json").write_text(json.dumps({
        "required": True, "minVersion": "0.8", "package": "ipcprobe.mixin",
        "compatibilityLevel": "JAVA_21", "client": ["LocalBind", "BlockAutoStart"] +
        (["CaptureProbe"] if options.capture else []) + (["InspectProbe"] if options.inspect else []),
        "injectors": {"defaultRequire": 1},
    }))
    cp = [core.as_posix(), *read_classpath(options.classpath, embedded)]
    (root / "classpath.txt").write_text("-classpath\n" + ";".join(cp) + "\n", encoding="utf-8")
    (root / "classes").mkdir()
    subprocess.run(["javac.exe", "-proc:none", "-encoding", "UTF-8", "@classpath.txt",
                    "-d", "classes", TOOLS / "LocalBind.java", TOOLS / "WorldProbe.java",
                    TOOLS / "BlockAutoStart.java", TOOLS / "LocalTickets.java",
                    *([TOOLS / "CaptureProbe.java"] if options.capture else []),
                    *([TOOLS / "InspectProbe.java"] if options.inspect else [])], cwd=root, check=True)

    vm = (MODDEV / "client2RunVmArgs.txt").read_text().splitlines()
    ignored = IPC_PREFIXES + ("-DlegacyClassPath.file=", "-Dforge.logging.markers=", "-Dmixin.hotSwap=", "-Drdi.debug=")
    vm = [item for item in vm if not item.startswith(ignored)]
    require(not any("http://" in item or "https://" in item for item in vm), "unexpected URL in development JVM settings")
    legacy = (MODDEV / "client2LegacyClasspath.txt").read_text().splitlines()
    excluded = ("\\build\\classes\\", "\\build\\shared\\", "\\build\\resources\\")
    legacy = [item for item in legacy if not any(part in item for part in excluded)
              and Path(item).name not in embedded]
    (root / "legacy.txt").write_text("\n".join(legacy) + "\n", encoding="utf-8")
    vm.append("-DlegacyClassPath.file=" + (root / "legacy.txt").as_posix())
    (root / "vm.txt").write_text("\n".join(vm) + "\n", encoding="utf-8")
    args = (MODDEV / "client2RunProgramArgs.txt").read_text().splitlines()
    require(args[args.index("--gameDir") + 1] == ".", "game directory must be relative")
    require(not any(arg.startswith(("--quickPlay", "--accessToken", "--username", "--uuid")) for arg in args),
            "unexpected login or quick-play option")
    args[args.index("--width") + 1] = "960"
    args[args.index("--height") + 1] = "540"
    (root / "program.txt").write_text("\n".join(args) + "\n", encoding="utf-8")
    shutil.copyfile(ACCOUNT_SQL, root / "account.sql")
    services = build_services(root) if options.build_services else options.services
    binaries = {}
    for service in SERVICES:
        path = (services / (service + ".exe")).resolve(strict=True)
        binaries[service] = {"path": str(path), "sha256": sha256(path)}
    metadata = {"coreSha256": sha256(options.core), "services": binaries, "capture": options.capture,
                "inspect": options.inspect}
    (root / "prepared.json").write_text(json.dumps(metadata, indent=2))
    print("prepared", root, "core SHA256", metadata["coreSha256"])


def identity():
    return str(uuid.UUID(bytes=secrets.token_bytes(12) + bytes(4)))


def game_config(root, role, account, origin, ticket_port, public_key):
    game = root / role
    game.mkdir()
    player, qq = ROLES["guest" if role == "takeover" else role]
    ticket_base = f"http://127.0.0.1:{ticket_port}"
    context = f"{ticket_base}\n127.0.0.1:1\nLocal\n1\n{account}\n{player}"
    play = base64.b64encode(context.encode()).decode()
    pack = base64.b64encode(json.dumps({
        "modpackId": "01900000-0000-7000-8000-000000000000",
        "packVer": "1", "modpackName": "Local",
    }).encode()).decode()
    args = (root / "program.txt").read_text().splitlines()
    args.extend(["--username", player, "--uuid", account, "--accessToken", "0", "--userType", "legacy"])
    (game / "program.txt").write_text("\n".join(args) + "\n", encoding="utf-8")
    (game / "options.txt").write_text("renderDistance:5\nsimulationDistance:5\nenableVsync:false\nmaxFps:30\n")
    jvm = [
        "-Xms256m", "-Xmx2500m", "-XX:ActiveProcessorCount=4", "-Dfile.encoding=UTF-8",
        "-Duser.home=" + str(game), "-Djava.io.tmpdir=" + str(game),
        "-Dhttp.proxyHost=127.0.0.1", "-Dhttp.proxyPort=1",
        "-Dhttps.proxyHost=127.0.0.1", "-Dhttps.proxyPort=1", "-Dhttp.nonProxyHosts=127.0.0.1|localhost",
        "@" + str(root / "classpath.txt"), "@" + str(root / "vm.txt"),
        "-Dfml.modFolders=rdi%%" + str(root / "core") + ";rdi%%" + str(root / "classes"),
        "-Drdi.play=" + play, "-Drdi.debug=true", "-Drdi.dev.window=background",
        "-Dprobe.role=" + role, "-Drdi.dm.server=" + origin, "-Drdi.dm.devJwt=local-test-only",
        "-Drdi.dm.ticketPublicKey=" + public_key, "-Drdi.dm.pack=" + pack, "@program.txt",
    ]
    if role == "host" and (root / "classes/ipcprobe/mixin/CaptureProbe.class").is_file():
        jvm.insert(-1, "-Dprobe.capture=true")
    if role == "host" and (root / "classes/ipcprobe/mixin/InspectProbe.class").is_file():
        jvm.insert(-1, "-Dprobe.inspect=true")
    case = os.environ.get("RDI_DM_LIVE_CASE")
    if case == "rust-host" and role == "host" and os.environ.get("RDI_DM_LIVE_SLOW_SAVE") == "1":
        jvm.insert(-1, "-Dprobe.slowSave=true")
    if case == "rust-force" and role == "host":
        jvm.insert(-1, "-Dprobe.slowSave=true")
        jvm.insert(-1, "-Dprobe.stall=true")
    if case == "rust-takeover" or (role == "host" and case == "takeover"):
        jvm.insert(-1, "-Dprobe.case=" + case)
    config = {"program": "java.exe", "args": jvm, "cwd": str(game), "accountId": account,
              "qq": qq, "origin": origin, "ticketUrl": ticket_base + "/player/dm-ticket"}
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


def check_receipt(root, case, final, account, capture):
    host_id, sequence, cycle, manifest, upload = final.split("|")
    require(str(uuid.UUID(host_id)) == host_id and str(uuid.UUID(cycle)) == cycle,
            "unexpected checkpoint identity")
    confirmed = {"sequence": int(sequence), "cycleId": cycle, "manifestSha1": manifest}
    if case in ("writer", "force", "rust-host", "rust-takeover", "rust-title", "rust-force"):
        role = "guest" if case == "rust-takeover" else "host"
        hosting = root / role / "rdi/dm/hosting" / host_id
        meta = json.loads((hosting / "session-meta.json").read_text(encoding="utf-8"))
        require(meta["accountId"] == account[role] and meta["hostId"] == host_id and
                meta["lastConfirmed"] == confirmed, "local host metadata and PostgreSQL disagree")
        expected = {"force": "Hosting", "rust-force": "FinalSaveFailed"}.get(case, "Clean")
        require(meta["state"] == expected, "unexpected local state")
        require((hosting / "world/level.dat").is_file(), "missing local host world")
    if case == "rust-host" and os.environ.get("RDI_DM_LIVE_SLOW_SAVE") == "1":
        require(int((root / "host/local-delay-ms").read_text()) >= 15_000, "save delay did not run")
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


def run(options):
    root = options.workspace.resolve(strict=True)
    metadata = json.loads((root / "prepared.json").read_text())
    case = os.environ.get("RDI_DM_LIVE_CASE", "launcher")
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
    account = {role: identity() for role in ROLES}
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
    name = "dm-live-" + uuid.uuid4().hex[:12]
    password = secrets.token_hex(16)
    processes = []
    config = root / "local.toml"
    ready = root / "signer.ready"
    def sql(statement):
        return command("docker.exe", "exec", "-i", name, "psql", "-U", "postgres", "-d", "rdi",
                       "-At", "-v", "ON_ERROR_STOP=1", input=statement.encode())
    def pg_ready():
        return subprocess.run(["docker.exe", "exec", name, "pg_isready", "-U", "postgres", "-d", "rdi",
                               "-h", "127.0.0.1"], capture_output=True).returncode == 0
    started = False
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
        statement = (root / "account.sql").read_text()
        for role, (player, qq) in ROLES.items():
            statement += ("\nINSERT INTO account(id,name,pwd,qq,skin) VALUES "
                          f"('{account[role]}','{player}','isolated','{qq}','http://127.0.0.1:1/skin');")
        sql(statement)
        processes.append(start(root, "signer", ["java.exe", "-cp", "classes", "LocalTickets",
                                                account["host"], account["guest"]]))
        wait_until(ready.exists, processes)
        host_port, guest_port, key = ready.read_text().splitlines()
        require(len(base64.b64decode(key, validate=True)) == 32, "invalid ticket public key")
        master, gateway = port(), port()
        require(master != gateway, "duplicate service port")
        config.write_text(f"""[database]
host='127.0.0.1'
port={pg_port}
name='rdi'
username='postgres'
password='{password}'
[master]
port={master}
data_dir='./data'
[gateway]
public_host='127.0.0.1'
port={gateway}
[auth]
gateway_token='{secrets.token_hex(32)}'
ticket_public_keys=['{key}']
""")
        for service, number in zip(SERVICES, (master, gateway)):
            process = start(root, service, [metadata["services"][service]["path"], "--config", str(config)])
            processes.append(process)
            wait_until(lambda: listening(process, number), processes)
        origin = f"http://127.0.0.1:{master}/"
        for role, number in zip(ROLES, (host_port, guest_port)):
            game_config(root, role, account[role], origin, int(number), key)
        if case in ("takeover", "writer"):
            game_config(root, "takeover", account["guest"], origin, int(guest_port), key)
        print("local services ready", root, flush=True)
        env = isolated_environment(root)
        if case == "writer":
            env["RDI_DM_REPLAY_BATCHES"] = str(replay / "host/captures")
            env["RDI_DM_GATEWAY_PORT"] = str(gateway)
        result = subprocess.run(args, cwd=root, env=env)
        receipt = sql("SELECT checkpoint_sequence,upload_sha1 IS NOT NULL,manifest_sha1 IS NOT NULL FROM host;")
        (root / "receipts.txt").write_text(receipt + "\n")
        print("receipt", receipt, flush=True)
        if result.returncode == 0:
            for role in ("host", "guest", "takeover"):
                failure = root / role / "failed"
                if failure.exists():
                    raise RuntimeError(f"{role} probe failed: " + failure.read_text(encoding="utf-8"))
            sequence, upload, manifest = receipt.split("|")
            require(int(sequence) >= (2 if case in ("force", "rust-force") else 3) and upload == manifest == "t",
                    "missing periodic or final server receipt")
            final = sql("SELECT id,checkpoint_sequence,checkpoint_cycle_id,manifest_sha1,upload_sha1 FROM host;")
            (root / "final.txt").write_text(final + "\n")
            if metadata.get("inspect"):
                report = (root / "host/inspection").read_text(encoding="utf-8").splitlines()
                log = (root / "host/logs/latest.log").read_text(encoding="utf-8", errors="replace")
                require(report[0].startswith("unchanged=true ") and "Launcher verified frozen DM upload" in log,
                        "missing launcher verification or inspection modified game files")
                print("inspection", report[0], flush=True)
            check_receipt(root, case, final, account, metadata.get("capture"))
        if result.returncode == 0 and (root / "legacy-periodic.json").is_file():
            periodic = json.loads((root / "legacy-periodic.json").read_text())["sequence"]
            sequence, upload, manifest = receipt.split("|")
            require(int(sequence) > periodic and upload == manifest == "t", "missing final server receipt")
            print("legacy final checkpoint confirmed", sequence, flush=True)
        return result.returncode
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
    setup.add_argument("--capture", action="store_true", help="archive frozen batches and matching Kotlin packets")
    setup.add_argument("--inspect", action="store_true", help="verify the pending final DMUP via launcher IPC")
    services = setup.add_mutually_exclusive_group(required=True)
    services.add_argument("--services", type=Path, help="directory with loopback-only DM binaries")
    services.add_argument("--build-services", action="store_true", help="build private loopback copies offline")
    launch = actions.add_parser("run")
    launch.add_argument("--workspace", type=Path, required=True)
    launch.add_argument("--replay", type=Path, help="closed takeover fixture prepared with --capture")
    launch.add_argument("command", nargs=argparse.REMAINDER)
    options = parser.parse_args()
    if options.action == "prepare":
        prepare(options)
        return 0
    return run(options)


if __name__ == "__main__":
    raise SystemExit(main())

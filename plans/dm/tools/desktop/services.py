"""Reuse the loopback-only live probes with a separate NeoForge test mod."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import sys
import urllib.request
import uuid
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "live"))
import live


def prepare(root, game, core, classpath):
    classes = root / "classes"
    classes.mkdir()
    with zipfile.ZipFile(core) as archive:
        embedded = {Path(name).name for name in archive.namelist() if name.startswith("META-INF/jarjar/")}
    entries = live.read_classpath(classpath, embedded)
    cp = root / "classpath.txt"
    cp.write_text("-classpath\n" + ";".join([str(core), *entries]) + "\n", encoding="utf-8")
    files = ("LocalBind", "NoLanBroadcast", "GroupProbe", "FrameProbe", "RecoveryProbe",
             "ChunkProbe", "PayloadCodec", "IdleProbe", "LocalTickets")
    probe = (live.TOOLS / "WorldProbe.java").read_text(encoding="utf-8")
    live.require('modid="rdi"' in probe, "unexpected WorldProbe subscriber")
    (root / "WorldProbe.java").write_text(probe.replace('modid="rdi"', 'modid="ipcprobe"'), encoding="utf-8")
    subprocess.run(["javac.exe", "-proc:none", "-encoding", "UTF-8", "@" + str(cp), "-d", classes,
                    root / "WorldProbe.java", *(live.TOOLS / (name + ".java") for name in files)], check=True)
    with zipfile.ZipFile(game / "mods/desktop-probe.jar", "w") as archive:
        for path in (classes / "ipcprobe").rglob("*.class"):
            archive.write(path, path.relative_to(classes).as_posix())
        archive.writestr("META-INF/neoforge.mods.toml", """
modLoader="javafml"
loaderVersion="[1,)"
license="GPL-3.0"
[[mods]]
modId="ipcprobe"
version="1.0"
displayName="Desktop test"
[[mixins]]
config="ipcprobe.mixins.json"
""")
        archive.writestr("ipcprobe.mixins.json", json.dumps({
            "required": True, "minVersion": "0.8", "package": "ipcprobe.mixin",
            "compatibilityLevel": "JAVA_21", "client": ["LocalBind", "NoLanBroadcast"],
            "injectors": {"defaultRequire": 1},
        }))
    (game / "options.txt").write_text("renderDistance:5\nsimulationDistance:5\nenableVsync:false\nmaxFps:30\n")
    (game / "config").mkdir()
    (game / "config/fml.toml").write_text("earlyWindowControl = false\n")


def options(root, version, game, key):
    args = [
        "-Drdi.debug=true", "-Drdi.dev.window=background", "-Dprobe.role=host",
        "-Duser.home=" + str(game), "-Djava.io.tmpdir=" + str(game),
        "-Dhttp.proxyHost=127.0.0.1", "-Dhttp.proxyPort=1",
        "-Dhttps.proxyHost=127.0.0.1", "-Dhttps.proxyPort=1", "-Dhttp.nonProxyHosts=127.0.0.1|localhost",
        "-Djava.net.preferIPv4Stack=true", "-Drdi.dm.ticketPublicKey=" + key,
        "-Drdi.dm.devJwt=local-test-only", "-XX:ActiveProcessorCount=4",
    ]
    with sqlite3.connect(root / "data/data.db") as db:
        db.execute("INSERT INTO modpack_launch_options(version_id,custom_jvm_params,max_memory_mb) "
                   "VALUES(?,?,?)", (version, "\n".join(args), 4608))


@contextmanager
def local_services(root, prepared, account):
    metadata = json.loads((prepared / "prepared.json").read_text())
    for name in live.SERVICES:
        binary = metadata["services"][name]
        config = prepared / "source/server" / name / "src/config.rs"
        live.require("[127, 0, 0, 1]" in config.read_text(), "expected isolated service source")
        live.require(live.sha256(Path(binary["path"])) == binary["sha256"], "service changed")
    name = "dm-desktop-" + uuid.uuid4().hex[:12]
    password = secrets.token_hex(16)
    processes = []
    config = root / "local.toml"
    ready = root / "signer.ready"

    def sql(statement):
        return live.command("docker.exe", "exec", "-i", name, "psql", "-U", "postgres", "-d", "rdi",
                            "-At", "-v", "ON_ERROR_STOP=1", input=statement.encode())

    live.command("docker.exe", "run", "--rm", "--detach", "--name", name, "--pull=never",
                 "-e", "POSTGRES_PASSWORD", "-e", "POSTGRES_DB=rdi", "-p", "127.0.0.1::5432",
                 "postgres:18", env={**os.environ, "POSTGRES_PASSWORD": password})
    try:
        addr = live.command("docker.exe", "port", name, "5432/tcp")
        live.require(addr.startswith("127.0.0.1:"), "unexpected PostgreSQL bind")
        pg_port = int(addr.split(":")[-1])
        live.wait_until(lambda: subprocess.run(["docker.exe", "exec", name, "pg_isready", "-U", "postgres",
                                               "-d", "rdi", "-h", "127.0.0.1"], capture_output=True).returncode == 0,
                        processes)
        sql(live.ACCOUNT_SQL.read_text() + f"""
INSERT INTO account(id,name,pwd,qq,skin) VALUES
('{account}','LocalProbe','isolated','10001','http://127.0.0.1:1/skin');
""")
        processes.append(live.start(root, "signer", ["java.exe", "-cp", "classes", "LocalTickets",
                                                   account, str(uuid.uuid4())]))
        live.wait_until(ready.exists, processes)
        port, _, key = ready.read_text().splitlines()
        gateway = live.port()
        config.write_text(f"""[database]
host='127.0.0.1'
port={pg_port}
name='rdi'
username='postgres'
password='{password}'
[master]
port=15566
data_dir='./storage'
[gateway]
public_host='127.0.0.1'
port={gateway}
[auth]
gateway_token='{secrets.token_hex(32)}'
ticket_public_keys=['{key}']
""")
        for service, number in zip(live.SERVICES, (15566, gateway)):
            process = live.start(root, service, [metadata["services"][service]["path"], "--config", str(config)])
            processes.append(process)
            live.wait_until(lambda: live.listening(process, number), processes)
        yield int(port), key, sql
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)
        config.unlink(missing_ok=True)
        ready.unlink(missing_ok=True)
        live.command("docker.exe", "stop", "-t", "2", name)


def ticket(port, body, content_type):
    request = urllib.request.Request(f"http://127.0.0.1:{port}/player/dm-ticket", body, {
        "Authorization": "Bearer local-test-only", "Content-Type": content_type,
    })
    with urllib.request.urlopen(request, timeout=5) as response:
        return json.load(response)["data"]


def check_world(root, game, account, sql):
    row = sql("SELECT id,checkpoint_sequence,checkpoint_cycle_id,manifest_sha1,upload_sha1 FROM host;")
    host, sequence, cycle, manifest, upload = row.split("|")
    local = game / "rdi/dm/hosting" / host
    meta = json.loads((local / "session-meta.json").read_text(encoding="utf-8"))
    live.require(meta["accountId"] == account and meta["hostId"] == host and meta["state"] == "Clean",
                 "local metadata not clean")
    live.require(meta["lastConfirmed"] == {"sequence": int(sequence), "cycleId": cycle, "manifestSha1": manifest}
                 and int(sequence) >= 2 and (local / "world/level.dat").is_file(), "wrong final checkpoint")
    live.require("host registered" in (root / "dm-gateway.log").read_text(encoding="utf-8"),
                 "missing registration")
    print("FINAL", row, flush=True)

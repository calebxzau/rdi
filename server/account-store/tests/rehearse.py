#!/usr/bin/env python3
"""Exercise the offline importer and the running account service on disposable databases."""
import base64
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import tempfile
import time
import uuid

STORE = Path(__file__).resolve().parents[1]
SERVER = STORE.parent
MASTER = SERVER / "dm-master"
VECTORS = SERVER.parent / "common/account-vectors"
DOCKER = shutil.which("docker.exe") or "docker"
MIGRATOR = Path(os.environ.get("RDI_MIGRATOR_BIN", STORE / "target/debug/account-migration"))
DM = Path(os.environ.get("RDI_DM_BIN", MASTER / "target/debug/dm-master"))
OLD = json.loads((VECTORS / "contract.json").read_text())["identities"][0]
SKIN = "https://example.test/skin"
CAPE = "https://example.test/cape"
PWD = " testonly "
RECEIPT = "66a000000000000000000010"


def check(ok, step):
    if not ok:
        raise RuntimeError(step)


def invoke(args, *, label, data=b"", env=None, reject=False):
    result = subprocess.run(args, input=data, capture_output=True, env=env, timeout=120)
    # Driver errors, service logs and request bodies can contain credentials.
    check((result.returncode != 0) == reject, label)
    return result.stdout


@contextlib.contextmanager
def database(image, port, password=None):
    name = f"rdi-account-rehearsal-{uuid.uuid4().hex}"
    args = [DOCKER, "run", "--rm", "-d", "--name", name, "-p", f"127.0.0.1::{port}"]
    if password:
        args += ["-e", "POSTGRES_PASSWORD=" + password]
    try:
        invoke(args + [image], label=f"start {image}")
        address = invoke([DOCKER, "port", name, str(port)], label="read port").decode().strip()
        host, exposed = address.split(":")
        check(host == "127.0.0.1", "database must bind to loopback")
        ready = ["pg_isready", "-U", "postgres", "-h", "127.0.0.1"] if password else [
            "mongosh", "--quiet", "--eval", "quit(db.runCommand({ping:1}).ok ? 0 : 1)"
        ]
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            if subprocess.run([DOCKER, "exec", name, *ready], capture_output=True, timeout=10).returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise RuntimeError(f"{image} startup timeout")
        yield name, int(exposed)
    finally:
        invoke([DOCKER, "rm", "-f", name], label=f"remove {image}")


def sql(pg, statement, *, user="postgres", db="rdi", reject=False):
    return invoke(
        [DOCKER, "exec", "-i", pg, "psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-U", user, "-d", db],
        label=f"PostgreSQL check for {user}", data=statement.encode(), reject=reject,
    ).decode().strip()


def seed(pg, mongo, port, password, shared):
    migrations = SERVER / "master/src/main/resources/db/migration"
    if shared:
        sql(pg, f"""
            CREATE ROLE rdi LOGIN PASSWORD '{password}';
            CREATE DATABASE rdi OWNER rdi;
        """, db="postgres")
    else:
        sql(pg, f"""
            CREATE ROLE rdi_account_owner NOLOGIN;
            CREATE ROLE rdi_dm LOGIN PASSWORD '{password}';
            CREATE ROLE rdi_legacy LOGIN PASSWORD '{password}';
            CREATE DATABASE rdi;
        """, db="postgres")
    for filename in ["V1__create_account_schema.sql", "V2__create_base_world_schema.sql"]:
        sql(pg, (migrations / filename).read_text(), user="rdi" if shared else "postgres")
    if not shared:
        startup = (SERVER / "dm-deploy/grant-startup.sql").read_text()
        sql(pg, startup)
        sql(pg, "SELECT pwd FROM account", user="rdi_dm", reject=True)
        sql(pg, "SELECT msid FROM account", user="rdi_dm", reject=True)
        sql(pg, "GRANT SELECT(pwd) ON account TO rdi_dm")
        sql(pg, startup, reject=True)
        sql(pg, "REVOKE SELECT(pwd) ON account FROM rdi_dm")
    login = "rdi" if shared else "rdi_dm"
    invoke([DM, "migrate"], label="DM schema", env={
        **os.environ, "DM_MIGRATION_URL": f"postgres://{login}:{password}@127.0.0.1:{port}/rdi",
    })
    sql(pg, f"""
        INSERT INTO account (id,name,qq,pwd) VALUES ('{OLD["uuid"]}', 'OldMirror', '12345', 'old-mirror');
        INSERT INTO base_world(owner_id,name,level_type,size) VALUES('{OLD["uuid"]}','Test','normal',1);
        INSERT INTO host (creator_id,last_host_id,name,modpack_id,pack_ver)
            VALUES ('{OLD["uuid"]}','{OLD["uuid"]}','Migration fixture',uuidv7(),'1');
        INSERT INTO host_member(host_id,account_id,role) SELECT id,creator_id,'OWNER' FROM host;
    """)
    invoke([DOCKER, "exec", "-i", mongo, "mongosh", "--quiet", "rdi", "--file", "/dev/stdin"],
        label="MongoDB seed", data=f"""
        const id = ObjectId('{OLD["id"]}');
        db.account.insertMany([
            {{_id:id, name:'{OLD["name"]}', qq:'12345', pwd:'{PWD}', score:123,
              msid:'01900000-0000-7000-8000-000000000003',
              cloth:{{isSlim:true, skin:'{SKIN}', cape:'{CAPE}'}}}},
            {{_id:ObjectId('66a000000000000000000002'), name:'MissingMirror', qq:'12346',
              pwd:'fixture2', cloth:{{cape:'null'}}}}
        ]);
        db.host.insertOne({{ownerId:id, members:[{{id}}]}});
        db.modpack.insertOne({{authorId:id, allowUploaderIds:[id]}});
        db.receipt.insertOne({{_id:ObjectId('{RECEIPT}'), msg:'注册完成'}});
    """.encode())


def check_file_config(tool, pg, pg_port, mongo_port, password, key, shared):
    db = "rdi" if shared else "file_test"
    login = "rdi" if shared else "postgres"
    if not shared:
        # Start from the pre-cutover backup restored by the environment workflow.
        sql(pg, "CREATE DATABASE file_test TEMPLATE restored", db="postgres")
    config = tool.with_name("migration.toml")
    sample = (STORE / "migration.example.toml").read_text()
    settings = (sample.replace("port = 27017", f"port = {mongo_port}")
                .replace("port = 5432", f"port = {pg_port}")
                .replace("\nname = 'rdi'\n", f"\nname = '{db}'\n")
                .replace("\nname = 'rdi5'\n", "\nname = 'rdi'\n")
                .replace("username = 'rdi'\npassword = ''", f"username = '{login}'\npassword = '{password}'")
                .replace("__rdi__", key))
    if not shared:
        settings += """
legacy_role = 'rdi_legacy'
dm_role = 'rdi_dm'
owner_role = 'file_test_owner'
create_owner_if_missing = true
"""

    def run(*args, answer=b"", reject=False):
        result = subprocess.run([tool, *args], input=answer, cwd=tool.parent.parent, capture_output=True,
                                env={"ACCOUNT_DATABASE_URL": "unused", "ACCOUNT_WRITES_FROZEN": "yes"},
                                timeout=120)
        check((result.returncode != 0) == reject, f"TOML {' '.join(args)}")
        for secret in [password, key, PWD]:
            check(secret.encode() not in result.stdout + result.stderr, "TOML credential disclosure")
        return result.stdout

    def owner_count():
        return sql(pg, "SELECT count(*) FROM pg_roles WHERE rolname='file_test_owner' AND NOT rolcanlogin")

    config.write_text(settings + "\nmisspelled = true\n")
    config.chmod(0o600)
    run("check-config", reject=True)
    config.write_text(settings)
    run("check-config")
    run("--config", "missing.toml", "audit", reject=True)
    run("audit")
    answer = f"{db}\n".encode()
    run("migrate", "--apply", answer=b"wrong_database\n", reject=True)
    run("migrate", "--apply", reject=True)
    check(owner_count() == "0", "read-only operation created owner")
    if shared:
        # An operator may have edited just the logins in the original template.
        config.write_text(settings + """
legacy_role = 'rdi'
dm_role = 'rdi'
owner_role = 'file_test_owner'
create_owner_if_missing = true
""")
        sql(pg, "INSERT INTO account(id,name,qq,pwd) VALUES (uuidv7(),'PgOnly','12347','fixture')")
        run("migrate", "--apply", answer=answer, reject=True)
        check(sql(pg, "SELECT count(*) FROM account WHERE name='PgOnly'") == "1", "lost PG-only account")
        sql(pg, "DELETE FROM account WHERE name='PgOnly'")
    sql(pg, "ALTER TABLE account ADD CONSTRAINT forced_rollback CHECK (name <> 'MissingMirror')", db=db)
    run("migrate", "--apply", answer=answer, reject=True)
    check(owner_count() == "0", "failed migration committed owner")
    check(sql(pg, """SELECT count(*),bool_and(name='OldMirror' AND pwd='old-mirror'),
              to_regclass('public.account_crypto_meta') IS NULL FROM account""", db=db) == "1|t|t",
          "failed migration changed mirror or left metadata")
    sql(pg, "ALTER TABLE account DROP CONSTRAINT forced_rollback", db=db)
    run("migrate", "--apply", answer=answer)
    check(owner_count() == ("0" if shared else "1"), "unexpected NOLOGIN owner creation")
    if shared:
        config.write_text(settings)
        check(sql(pg, """SELECT count(*) FROM pg_class WHERE relnamespace='public'::regnamespace
                AND relname IN ('account','receipt','auth_log','account_crypto_meta')
                AND relowner='rdi'::regrole""") == "4", "changed shared ownership")
        check(sql(pg, """SELECT count(*) FROM pg_constraint WHERE conrelid='public.account'::regclass
                AND conname IN ('account_oid_format','account_oid_unique','account_pwd_format')""") == "3",
              "missing identity or password constraints")
        check(sql(pg, "SELECT id FROM modpack_upload_eligibility WHERE has_msid", user="rdi") == OLD["uuid"],
              "missing upload eligibility view")
        sql(pg, (SERVER / "dm-deploy/shared-startup.sql").read_text(), user="rdi")
        check(sql(pg, """SELECT count(*) FROM base_world b JOIN host h ON b.owner_id=h.creator_id
                        JOIN account a ON a.id=h.creator_id""", user="rdi") == "1", "lost owner reference")
    report = run("--config", str(config), "verify")
    check(b"source=2 target=2 matched=2" in report, "TOML migration counts")
    run("migrate", "--apply", answer=answer, reject=True)
    run("verify")
    print(f"TOML {login} confirmation, rollback, migration, verification and replay refusal passed", flush=True)


def race_migration(tool, pg, mongo, env):
    # Pause the real apply after its first source read using only this disposable
    # database. Let the competing importer and a late source edit run in order.
    sql(pg, """
        CREATE FUNCTION pause_import() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            PERFORM pg_advisory_xact_lock(7301);
            RETURN NEW;
        END $$;
        CREATE TRIGGER pause_import BEFORE INSERT OR UPDATE ON account
        FOR EACH ROW EXECUTE FUNCTION pause_import();
    """)
    def wait_lock(granted, process):
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            check(process.poll() is None, "lock participant quit unexpectedly")
            if sql(pg, f"""SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory'
                           AND objid=7301 AND granted={granted})""") == "t":
                return
            time.sleep(0.1)
        raise RuntimeError("migration lock timeout")

    def update_source(name):
        invoke([DOCKER, "exec", "-i", mongo, "mongosh", "--quiet", "rdi", "--file", "/dev/stdin"],
               label="simulate source change", data=f"""
            const result = db.account.updateOne({{_id:ObjectId('{OLD["id"]}')}}, {{$set:{{name:'{name}'}}}});
            if (result.modifiedCount !== 1) quit(1);
        """.encode())

    args = [tool, "migrate", "--apply"]
    holder = subprocess.Popen([DOCKER, "exec", "-i", pg, "psql", "-XAtq", "-v", "ON_ERROR_STOP=1",
                              "-U", "postgres", "-d", "rdi"], stdin=subprocess.PIPE,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    worker = None
    try:
        holder.stdin.write(b"SELECT pg_advisory_lock(7301);\n")
        holder.stdin.flush()
        wait_lock(True, holder)
        worker = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        wait_lock(False, worker)
        other = subprocess.run(args, env=env, capture_output=True, timeout=30)
        check(other.returncode != 0 and b"another migration is running" in other.stderr,
              "competing migration was not rejected by the lock")
        update_source("LateChange")
    finally:
        holder.communicate(timeout=10)
        if worker is not None:
            _, diagnostic = worker.communicate(timeout=60)
    check(worker.returncode != 0 and b"MongoDB changed during migration" in diagnostic,
          "late source mutation did not abort apply")
    update_source(OLD["name"])
    sql(pg, "DROP TRIGGER pause_import ON account; DROP FUNCTION pause_import();")


def migrate(tool, pg, mongo, env):
    def run(*args, reject=False, expected=b""):
        report = invoke([tool, *args], env=env, label=" ".join(args), reject=reject)
        check(expected in report, "unexpected migration counts")
        check(PWD.encode() not in report and env["ACCOUNT_PASSWORD_KEY"].encode() not in report,
              "migration output contained credentials")

    def snapshot(db):
        return sql(pg, """
            SELECT count(*), bool_and(name='OldMirror' AND pwd='old-mirror'),
                to_regclass('public.account_crypto_meta') IS NULL,
                to_regclass('public.receipt') IS NULL, to_regclass('public.auth_log') IS NULL,
                NOT EXISTS(SELECT FROM pg_attribute WHERE attrelid='public.account'::regclass
                    AND attname='legacy_oid' AND NOT attisdropped),
                EXISTS(SELECT FROM pg_constraint WHERE conname='account_password_length'),
                (SELECT owner_id FROM base_world) = (SELECT creator_id FROM host)
            FROM account
        """, db=db)

    baseline = snapshot("rdi")
    check(baseline == "1|t|t|t|t|t|t|t", "baseline mirror")
    run("audit", expected=b"source=2 target=1 matched=0 source_only=1 target_only=0 changed=1")
    check(snapshot("rdi") == baseline, "audit changed source schema")
    backup = invoke([DOCKER, "exec", pg, "pg_dump", "-U", "postgres", "rdi"], label="backup")
    run("migrate", reject=True)
    run("migrate", "--apply", reject=True)
    env["ACCOUNT_WRITES_FROZEN"] = "yes"
    race_migration(tool, pg, mongo, env)
    check(snapshot("rdi") == baseline, "source race leaked changes")
    print("concurrent apply refused and source drift rolled back", flush=True)
    # Fail after DDL, crypto metadata initialization and an account update.
    sql(pg, "ALTER TABLE account ADD CONSTRAINT forced_rollback CHECK (name <> 'MissingMirror')")
    run("migrate", "--apply", reject=True, expected=b"source=2 target=1")
    check(snapshot("rdi") == baseline, "failed migration leaked changes")
    sql(pg, "ALTER TABLE account DROP CONSTRAINT forced_rollback")
    print("audit, freeze guard and transaction rollback passed", flush=True)
    started = time.monotonic()
    run("migrate", "--apply", expected=b"source=2 target=2 matched=2")
    print(f"apply including validation (2 accounts) {time.monotonic() - started:.3f}s", flush=True)
    run("verify", expected=b"source=2 target=2 matched=2")
    run("migrate", "--apply", reject=True, expected=b"upgraded=true")
    run("verify", expected=b"source=2 target=2 matched=2")
    original = env["ACCOUNT_PASSWORD_KEY"]
    env["ACCOUNT_PASSWORD_KEY"] = secrets.token_hex(32)
    run("verify", reject=True, expected=b"upgraded=true")
    env["ACCOUNT_PASSWORD_KEY"] = original
    check(sql(pg, f"""
        SELECT count(*) FROM account WHERE id='{OLD["uuid"]}' AND legacy_oid='{OLD["id"]}'
            AND pwd LIKE 'v1:%' AND name='{OLD["name"]}' AND skin='{SKIN}' AND cape='{CAPE}'
    """) == "1", "migrated identity or ciphertext")
    startup = (SERVER / "dm-deploy/grant-startup.sql").read_text()
    sql(pg, startup)
    sql(pg, "GRANT UPDATE(legacy_oid) ON account TO rdi_dm")
    sql(pg, startup, reject=True)
    run("verify", reject=True)
    sql(pg, "REVOKE UPDATE(legacy_oid) ON account FROM rdi_dm")
    sql(pg, "GRANT rdi_dm TO rdi_legacy WITH INHERIT FALSE")
    run("verify", reject=True)
    sql(pg, "REVOKE rdi_dm FROM rdi_legacy")
    run("verify", expected=b"source=2 target=2 matched=2")
    for role in ["rdi_dm", "rdi_legacy"]:
        check(sql(pg, "SELECT count(id) FROM account", user=role) == "2", "restricted account reads")
        for statement in ["SET ROLE rdi_account_owner", "UPDATE account SET id=id",
                          "UPDATE account SET legacy_oid=legacy_oid", "DELETE FROM account",
                          "UPDATE account_crypto_meta SET salt=salt"]:
            sql(pg, statement, user=role, reject=True)
    for statement in ["SELECT pwd FROM account", "UPDATE account SET name=name", "SET ROLE rdi_dm",
                      "SELECT * FROM receipt", "SELECT * FROM auth_log", "SELECT * FROM account_crypto_meta"]:
        sql(pg, statement, user="rdi_legacy", reject=True)
    check(sql(pg, "SELECT count(pwd) FROM account", user="rdi_dm") == "2", "shared role password access")
    check(sql(pg, "SELECT id FROM modpack_upload_eligibility WHERE has_msid", user="rdi_dm")
          == OLD["uuid"], "only the migrated account with an MSID may create packs")
    sql(pg, "UPDATE account SET name=name", user="rdi_dm")
    print("shared DM login, legacy read-only access and pre/post-cutover grants passed", flush=True)
    started = time.monotonic()
    sql(pg, "CREATE DATABASE restored", db="postgres")
    invoke([DOCKER, "exec", "-i", pg, "psql", "-Xq", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", "restored"],
           label="restore backup", data=backup)
    check(snapshot("restored") == baseline, "pre-cutover backup restore")
    print(f"restore including database creation and check {time.monotonic() - started:.3f}s", flush=True)
    print("migration, verification, replay refusal, restricted roles and backup restore passed", flush=True)


def public_key(seed):
    # RFC 8410 PKCS#8 wrapper for a synthetic Ed25519 seed.
    der = bytes.fromhex("302e020100300506032b657004220420") + seed
    key = invoke(["openssl", "pkey", "-inform", "DER", "-pubout", "-outform", "DER"],
                 label="derive public key", data=der)
    return base64.b64encode(key[-32:]).decode()


def exercise(pg, db_port, password, key, work, db_user):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    jwt = secrets.token_bytes(32)
    ticket = secrets.token_bytes(32)
    (work / "config.toml").write_text(f"""
        [database]
        host = "127.0.0.1"
        port = {db_port}
        name = "rdi"
        username = "{db_user}"
        password = "{password}"
        [master]
        port = {port}
        data_dir = "./data"
        [gateway]
        public_host = "127.0.0.1"
        port = 15567
        [auth]
        gateway_token = "{secrets.token_hex(32)}"
        ticket_public_keys = ["{public_key(ticket)}"]
        password_key = "{key}"
        access_token_minutes = 60
        [jwt]
        kid = "fixture"
        private_key = "{base64.b64encode(jwt).decode()}"
        [ticket]
        kid = "fixture-dm"
        private_key = "{base64.b64encode(ticket).decode()}"
    """)
    (work / "config.toml").chmod(0o600)
    key_check = subprocess.run([DM, "jwt-public-key"], cwd=work, capture_output=True, timeout=15)
    check(key_check.returncode == 0 and key_check.stdout.decode().strip() ==
          f'[jwt.publicKeys]\n"fixture" = "{public_key(jwt)}"', "offline JWT public key export")

    def call(path, body=None, token=None, *, method=None, status=200):
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        client = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            client.request(method or ("POST" if body else "GET"), path, json.dumps(body) if body else None, headers)
            reply = client.getresponse()
            check(reply.status == status, f"HTTP {reply.status} at {path}")
            if status != 200:
                check(not reply.getheader("jwt"), "failed login returned JWT")
                return None, None
            result = json.loads(reply.read())
            if "code" in result:
                check(result["code"] == 0, f"operation failed at {path}")
                result = result["data"]
            return result, reply.getheader("jwt")
        finally:
            client.close()

    @contextlib.contextmanager
    def running():
        service = subprocess.Popen([DM],
                                   cwd=work, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                   env={**os.environ, "DM_LOG_DIR": str(work / "logs"), "RUST_LOG": "info"})
        try:
            deadline = time.monotonic() + 120
            while time.monotonic() < deadline:
                check(service.poll() is None, "dm-master startup failed")
                try:
                    call("/info")
                    break
                except ConnectionRefusedError:
                    time.sleep(0.25)
            else:
                raise RuntimeError("dm-master startup timeout")
            yield
        finally:
            service.terminate()
            try:
                service.wait(timeout=10)
            except subprocess.TimeoutExpired:
                service.kill()
                service.wait()

    def check_packs(ticket):
        catalog, _ = call("/modpacks?scope=mine", token=ticket)
        check(catalog["items"] == [], "legacy packs must not appear in the V2 catalog")
        target = {"target": {"operation": "new_pack", "name": "Migration fixture"}, "versionName": "1.0"}
        permission, _ = call("/modpacks/check", target, ticket)
        check(permission == "available", "migrated player lost V2 upload eligibility")

    tokens = []
    new_password = secrets.token_hex(8)
    with running():
        login = {"usr": OLD["id"], "pwd": PWD, "loginId": json.loads(
            (VECTORS / "contract.json").read_text())["login"]["loginId"]}
        renew = {"uuid": OLD["uuid"], "pwd": PWD, "renew": True}
        for payload in [login, login, renew]:
            player, token = call("/player/login", payload)
            check(token and player["_id"] == OLD["id"] and player["uuid"] == OLD["uuid"]
                  and "pwd" not in player, "login identity")
            tokens.append(token)
        check(sql(pg, "SELECT count(*) FROM auth_log") == "1", "login history deduplication")
        api, _ = call("/player/dm-ticket", {"aud": "api"}, tokens[-1])
        tokens.append(api)
        hosts, _ = call("/hosts", token=api)
        check(len(hosts) == 1 and hosts[0]["creatorId"] == OLD["uuid"], "existing host ownership")
        check_packs(api)
        receipt, _ = call("/receipt/" + RECEIPT)
        check(receipt == "注册完成", "legacy receipt")
        cloth, _ = call(f"/mc-profile/{OLD['uuid']}/clothes?authlibVer=4")
        profile, _ = call("/session/minecraft/profile/" + OLD["uuid"].replace("-", ""))
        textures = json.loads(base64.b64decode(profile["properties"][0]["value"]))["textures"]
        check(cloth == textures and cloth["SKIN"]["url"] == SKIN and cloth["CAPE"]["url"] == CAPE
              and cloth["SKIN"]["metadata"]["model"] == "slim", "legacy skin and cape")
        if launcher := os.environ.get("RDI_ACCOUNT_LAUNCHER_TEST"):
            env = {**os.environ, "RDI_REHEARSAL_PORT": str(port)}
            env["WSLENV"] = "RDI_REHEARSAL_PORT/w"
            result = subprocess.run(
                [launcher, "--ignored", "--exact", "api::server::auth::tests::migrated_launcher_without_legacy_master"],
                env=env, capture_output=True, timeout=100, cwd=work,
            )
            check(result.returncode == 0 and b"1 passed" in result.stdout, "launcher rehearsal failed")
            check(sql(pg, "SELECT count(*) FROM auth_log") == "2", "launcher renewal wrote a login record")
            print("launcher import, login, refresh, host list, UUID lookup and three game ticket audiences passed", flush=True)
        call("/player/profile", {"pwd": new_password}, tokens[0], method="PUT")
        call("/player/login", renew, status=401)
        _, token = call("/player/login", {**renew, "pwd": new_password})
        check(token, "changed password failed")
        tokens.append(token)
        # Changing a password does not revoke a signed, unexpired token.
        still_valid, _ = call("/player/dm-ticket", {"aud": "api"}, tokens[0])
        tokens.append(still_valid)

    backup = invoke([DOCKER, "exec", pg, "pg_dump", "-U", "postgres", "rdi"], label="post-write backup")
    started = time.monotonic()
    owner = sql(pg, "SELECT datdba::regrole FROM pg_database WHERE datname=current_database()")
    check(owner in {"postgres", "rdi"}, "unexpected test database owner")
    sql(pg, f"CREATE DATABASE recovered OWNER {owner}", db="postgres")
    invoke([DOCKER, "exec", "-i", pg, "psql", "-Xq", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", "recovered"],
           label="post-write restore", data=backup)
    config = work / "config.toml"
    # Match the entire setting, since the shared username and database are both "rdi".
    config.write_text(config.read_text().replace('        name = "rdi"\n', '        name = "recovered"\n'))
    check(f'username = "{db_user}"' in config.read_text(), "restore changed the login")
    with running():
        call("/player/login", renew, status=401)
        player, token = call("/player/login", {**renew, "pwd": new_password})
        check(token and player["uuid"] == OLD["uuid"] and player["_id"] == OLD["id"], "recovered identity")
        tokens.append(token)
        receipt, _ = call("/receipt/" + RECEIPT)
        check(receipt == "注册完成", "recovered receipt")
        hosts, _ = call("/hosts", token=still_valid)
        check(len(hosts) == 1 and hosts[0]["creatorId"] == OLD["uuid"], "recovered host")
        check_packs(still_valid)
    print("V2 catalog and upload eligibility with signed DM tickets before and after restore passed", flush=True)
    print(f"post-write restore, restart, password, receipt and host check {time.monotonic() - started:.3f}s",
          flush=True)
    for path in (work / "logs").glob("*.log"):
        contents = path.read_text()
        check(not any(item in contents for item in [PWD, new_password, key, password, *tokens]), "credential disclosure")
    print("dm-master login, renewal, signed host access, receipt and textures passed", flush=True)


def source_snapshot(mongo):
    return invoke([DOCKER, "exec", "-i", mongo, "mongosh", "--quiet", "rdi", "--file", "/dev/stdin"],
                  label="snapshot source collections and indexes", data=b"""
        for (const name of db.getCollectionNames().sort()) {
            const col = db.getCollection(name);
            print(EJSON.stringify([name,col.getIndexes(),col.find().sort({_id:1}).toArray()], {relaxed:false}));
        }
    """)


def rehearse(shared):
    check(MIGRATOR.is_file() and DM.is_file(), "build both binaries first")
    password = secrets.token_hex(16)
    key = secrets.token_hex(32)
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        # Never load an operator's migration.toml beside the original executable.
        tool = Path(shutil.copy(MIGRATOR, work / "account-migration"))
        os.environ["DM_LOG_DIR"] = str(work / "logs")
        with database("postgres:18", 5432, password) as (pg, pg_port):
            with database("mongo:8.0", 27017) as (mongo, mongo_port):
                seed(pg, mongo, pg_port, password, shared)
                before = source_snapshot(mongo)
                if not shared:
                    env = {
                        "ACCOUNT_LEGACY_ROLE": "rdi_legacy",
                        "ACCOUNT_PASSWORD_KEY": key,
                        "ACCOUNT_MONGO_URI": f"mongodb://127.0.0.1:{mongo_port}/rdi?directConnection=true",
                        "ACCOUNT_DATABASE_URL": f"postgres://postgres:{password}@127.0.0.1:{pg_port}/rdi",
                        "ACCOUNT_DATABASE_NAME": "rdi",
                    }
                    migrate(tool, pg, mongo, env)
                check_file_config(tool, pg, pg_port, mongo_port, password, key, shared)
                check(before and source_snapshot(mongo) == before, "MongoDB records or indexes changed")
                print("MongoDB source records and indexes unchanged", flush=True)
            exercise(pg, pg_port, password, key, work, "rdi" if shared else "rdi_dm")
    print("isolated rehearsal passed")


if __name__ == "__main__":
    try:
        rehearse(shared=True)
        rehearse(shared=False)
    except RuntimeError as error:
        raise SystemExit(str(error)) from None
    except Exception as error:
        raise SystemExit(f"rehearsal failed: {type(error).__name__}") from None

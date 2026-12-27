# Isolated account migration rehearsal

Run this from `server/account-store` on Linux or WSL with Python 3.10+, OpenSSL,
Cargo and a local Docker Engine. The script uses `docker.exe` under WSL when
available. It requires the `postgres:18` and `mongo:8.0` images.

```sh
cargo build --locked --features migration --bin account-migration
(cd ../dm-master && cargo build --locked --bin dm-master)
python3 -B tests/rehearse.py
```

Each run creates its own databases, names and randomly assigned loopback ports.
The script generates synthetic secrets, runs the actual Flyway V1 and V2 SQL
and DM migrations, and loads two synthetic MongoDB accounts. One mirror record
has stale fields and one is missing. A host and a base world reference the
historical UUID.

The harness copies the executable to a temporary directory so the operator's
own configuration cannot be loaded. It runs both layouts on separate instances.
The first uses an ordinary `rdi` login for both services, migration and table
ownership. It tests the minimal TOML template and the old template with matching
logins, verifies that a PG-only player blocks migration and checks constraints,
ownership and Modpack V2 upload eligibility. Both runs compare the synthetic
MongoDB records and indexes before and after the migration.

The second uses separate roles. After testing the environment workflow,
it uses a copy of the restored database to test the packaged TOML template,
configuration lookup from a different working directory, confirmation and
cancellation, transactional NOLOGIN owner creation and rollback, verification
and duplicate import rejection.

The rehearsal checks read-only audit, the explicit freeze flag, concurrent
apply refusal, rollback after a late source edit or a forced constraint
failure, migration, verification, repeat-write refusal,
effective role permissions and restoration of a pre-cutover dump to a separate
database. It runs the startup grants before and after the migration. The single
dm-master login gains password reads and account writes at cutover. The legacy
Master then has read-only access to non-password columns. Verification must
reject identity updates and membership of the legacy role in the dm-master
role, even with inheritance disabled. After MongoDB stops, dm-master serves
login, renewal, tickets, existing host access, a legacy receipt and game
textures over loopback HTTP.
The harness checks that login retries and renewal leave one login record.
It changes the password, tests renewal with both passwords and checks that
an existing JWT can still request a ticket. Finally, it stops dm-master,
backs up the new database, restores it into a separate test database with the
original owner and starts dm-master against that copy using the original login.
The latest password, both IDs, an issued ticket,
the original host and the receipt must survive. Timings use a monotonic clock
and apply only to this synthetic data set.

Temporary databases, files and logs are removed during teardown. The smoke test
accepts absolute binary paths in `RDI_MIGRATOR_BIN` and `RDI_DM_BIN` to reuse isolated build outputs. It uses no external mail or Microsoft
session and does not exercise a live game client.

For the optional launcher check, build the Windows launcher test executable with
`cargo test --locked --bin start --no-run` and set `RDI_ACCOUNT_LAUNCHER_TEST`
to its absolute path as seen from WSL. The harness passes only the ephemeral
loopback port via WSLENV. The test imports a synthetic JSON account into a
temporary SQLite database, signs in to the real service, advances the renewal
deadline, checks the host list and both IDs, and requests API, join and tunnel
tickets through the launcher's DM session handler. It does not start Minecraft.

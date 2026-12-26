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

The rehearsal checks read-only audit, the explicit freeze flag, rollback after
a forced constraint failure, migration, verification, repeat-write refusal,
effective role permissions and restoration of a pre-cutover dump to a separate
database. After MongoDB stops, dm-master serves login, renewal, tickets,
existing host access, a legacy receipt and game textures over loopback HTTP.
The harness checks that login retries and renewal leave one login record.

Temporary databases, files and logs are removed during teardown. The smoke test
requires the default debug binary paths. It uses no external mail or Microsoft
session and does not exercise a live game client.

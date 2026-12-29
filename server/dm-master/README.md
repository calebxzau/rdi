# dm-master

`dm-master` stores distributed multiplayer hosts and serves the authoritative
Sync Chunks（同步区块）roster and World Checkpoint API. The gateway remains the
game reverse proxy.

## Run

Use PostgreSQL 18 with the RDI master's Flyway account migration applied.
Follow the [deployment guide](../dm-deploy/README.md) to prepare `config.toml`.
Run `cargo run -- --config config.toml`. Before listening, dm-master verifies
migration checksums and applies pending SQLx migrations with the configured
database account. Any migration error aborts startup. Add new numbered SQL
files under `migrations/` and rebuild. Keep applied files unchanged.
World files stay under `master.data_dir`.

Modpack V2 stores managed files under `modpack.data_dir` (default `./modpack`).
See the [integration guide](../../plans/modpack-v2-execution.md) for the upload
eligibility view, storage settings, backup coordination and recovery checks.

Logs go to the console and to `logs/dm-master.<date>.log` in the working
directory: one file per UTC day, 14 kept. `DM_LOG_DIR` changes the directory and
`RUST_LOG` the level (default `info`).

The default host limit is 256 unique chunks across all dimensions. There is no
per-player limit. The limit must be greater than zero.

## Account service

Apply and verify the offline [account migration](../../plans/account-migration.md)
before starting dm-master. Normal startup always serves accounts and hosts
using the same PostgreSQL login and SQLx pool. SQLx migrations handle DM tables.
The default shared `rdi` login preserves existing ownership and grants. Separate
service logins retain the restricted grants workflow. Startup validates database
access and the password key against the database canary before listening.

Use a single [config.toml](../dm-deploy/config.example.toml) for both local
services. Restrict its permissions to the service account (Unix mode 0600).
Add `password_key` to the existing `[auth]` table using the value from the
importer. Never replace that key independently of the stored data.

* Set `[ticket]` fields `kid` and `private_key` from the Kotlin Master's
  `dmTicket.keyId` and `dmTicket.privateKey`. Both standard Base64 PKCS#8 DER
  and raw 32-byte Ed25519 seeds work. Keep the matching public key in
  `auth.ticket_public_keys` and in the game clients.
* For a new `[jwt]` key, run `openssl rand -base64 32` once in a private
  terminal. Set `private_key` to that value and choose a distinct `kid`.
  Run `./dm-master jwt-public-key` in the same directory to print the legacy
  Master's `[jwt.publicKeys]` table. This checks both signing keys without
  connecting to PostgreSQL. Only the public key goes to the legacy Master.
  The current public key is derived automatically. Use `[jwt.public_keys]`
  for old verification keys during rotation, keeping them on both services
  until their tokens expire.

Run `./start-dm-master.sh` and then `./start-dm-gateway.sh`. Missing or
inconsistent keys abort startup. The direct HTTPS listener serves account and
public game profile APIs. Plain HTTP account requests require a loopback TCP
peer. The local gateway listener serves gateway routes only.

For QQ collection, stop the previous consumer and reconcile in-flight mail
before enabling `[imap]`. Configure `host`, `port`, `username`, `password`
and `folder`. The receiver uses direct TLS to `imap.qq.com:993` and looks for
unread mail with subjects starting with `rdi-opr-`. It checks the single QQ
From address, any Return-Path and the operation's target QQ. The mail provider
handles sender authentication.

The three optional timing settings in `[imap]` take positive integers. DNS, TCP
and TLS share `connectionTimeoutMillis` (default 10000 ms). Each stalled read
or write has its own `timeoutMillis` (default 10000 ms). Progress resets the
timer, so the batch can run as long as needed. The receiver waits
`pollIntervalSeconds` (default 5 seconds) after each successful or failed poll.

Omit `[imap]` to suspend collection. The worker takes an advisory lock, reads
unseen messages by UID and marks them seen after the account and receipt
transaction commits. Inspect persistent failures and incomplete receipts before
resuming a stopped worker.

The launcher follows a QQ registration or password reset through
`GET /receipt/{id}/events` without a login token. Use the 24 hex digits after
`rdi-opr-` in the subject. Each connection starts with the latest snapshot.
`receiving` and `processing` carry `{}`. Once the transaction commits,
`success` or `failed` carries a JSON `message` and ends the stream. Fast
operations may skip intermediate snapshots. Reconnect with the same ID after
an interruption. Closing the stream only stops notifications. The original
`GET /receipt/{id}` remains available for manual lookup.

## Tests

Run `cargo test` for tests that do not need a database. To include PostgreSQL
integration tests, set `DATABASE_URL` to an isolated local PostgreSQL 18 instance
with a test role that can create databases and roles, and run `cargo test -- --include-ignored`.
The fixtures apply the RDI account migration and the DM migrations in test databases.
The account tests use synthetic mail and local IMAP and Minecraft profile substitutes.

## Route selection

Public `GET /server-entry` returns the independent DM master and gateway choices
inside the standard envelope. The launcher fetches it from the direct address
without credentials. For example, a peak-hour Mobile subscriber may receive

```json
{"code":0,"msg":"","data":{"master":{"url":"https://rdidmbk.calebxzhou.cn","accelerated":true},"gateway":{"id":1,"name":"联通移动加速","addr":"frp-leg.com:32847"}}}
```

`master.accelerated=false` keeps the canonical origin (the URL can be null on a
legacy configuration). Gateway ID 0 uses the existing direct address from
`/info`. The response is private and must not be cached by intermediary servers.
See [routing settings](../dm-deploy/README.md#dm独立选路) for rule order and deployment.
The binary embeds the local IPv4 XDB v3 file. To refresh it, copy the matching
`server/master/src/main/resources/ip2region_v4.xdb` to this crate root, run
the routing tests and rebuild. The Kotlin service is not queried for routing.

## HTTP contract

The master advertises world checkpoint API version 3 in `GET /info`. Ordinary
responses use the JSON envelope `{"code":0,"msg":"","data":{}}`. The binary
sync endpoints use `application/octet-stream` and return a JSON reason with a
non-success HTTP status on failure.

Player routes require an API ticket. `GET /hosts` lists the player's own and
invited hosts. `POST /hosts` accepts a DMIN stream containing creation metadata,
a complete manifest with a placeholder host ID, and the initial entries. The
master assigns the permanent host ID and returns the first confirmed version.
Retry the identical stream with its original UUIDv7 `createRequestId`. Changing
its content returns HTTP 409. A player can create one host per modpack, within
`master.max_hosts_per_player` (default 5).

Migration 0005 makes existing and new hosts private by default. Both details
and list entries include `isPublic`. The owner can change the name or
visibility with `PATCH /hosts/{hostId}`, for example `{"isPublic":true}`.
Visibility changes require an idle offline host with no registration, takeover
or upload in progress. Changing back to private cannot recall downloaded copies.

Private hosts allow the owner and invited members to play. Public hosts allow
any signed-in player to join, read the Mod fingerprint, download and edit the
world, and participate in takeover. The same election, lease and single active
writer checks apply. The master rechecks access during registration and
recovery even for the last player to run the host.

`GET /hosts/public?limit=20&before=<uuid>` lists public hosts by descending ID.
Omit `before` on the first request. The page contains `items` and an optional
`nextBefore` cursor. The limit ranges from 1 to 50. A public visitor receives
role `GUEST` without a membership row or access to the member list. Public
visitors can install a ready pinned V2 revision. A yanked revision requires
membership or host administrator access.

`GET /hosts/directory?limit=20&before=<uuid>` uses the same pagination for
all hosts. Accessible hosts have the same fields as in `GET /hosts`. A private
host that the player cannot enter returns only
`{"id":"<uuid>","name":"Example","isPublic":false,"role":"LOCKED"}`.

List RDI account UUIDs in `master.host_admins` to grant owner permissions across
all DM hosts. The default is an empty list. Both DM services parse the shared
configuration strictly. Update both binaries before adding the key, then
restart dm-master to apply changes.
An authenticated administrator receives role `OWNER` and can manage the host,
play, take over, and install its pinned V2 revision. The normal session,
checkpoint and takeover rules apply. This setting is independent of
`modpack.admins`. Cloud hosts retain their existing `isDav` rules.
The creator, membership roster, creation limits and
`GET /hosts` membership filter continue to use stored account relationships.

The owner can invite by QQ via `POST /hosts/{hostId}/members` and remove
members. A member can leave. A member currently hosting must save and exit
first. Removing a member of a public host leaves them with public guest access.
The owner can delete an idle offline host. The deletion and a pending world
cleanup task commit together. Disk cleanup runs in the background and retries
after errors or restarts.

Each guest login verifies current join access through
`GET /hosts/{hostId}/session/members/{accountId}` with the current
`X-DM-Session`. The boolean includes public guest and host administrator access.

Takeover candidates may report `downloadBps` in bytes per second from a
successful checkpoint or initial world download during this join. A cache hit
omits the field and the master estimates 1,000,000 bytes per second. There is
no dedicated download probe. Automatic candidates reuse a recent successful
request on the same route for latency, or use one `GET /info` when needed.
It reuses the most recent upload speed for up to 24 hours on the same account,
DM endpoint and network. Successful checkpoint uploads of at least 512KiB
lasting at least 100ms refresh the estimate. Without a usable estimate an
automatic candidate can send a 512KiB probe to the authenticated
`POST /speedtest/upload`. A manual offline open skips both active probes.
The launcher still registers the candidate and omits unavailable metrics. The master
counts bytes as they arrive and accepts up to 4MiB for compatibility.

The active DM session uses `X-DM-Session: UUID` for roster and checkpoint requests.
`PUT` and `DELETE /hosts/{hostId}/sync-chunks` accept:

```json
{
  "sessionId": "UUID",
  "expectedRevision": 0,
  "playerId": "UUID",
  "chunk": { "dimensionId": "minecraft:overworld", "chunkX": 0, "chunkZ": 0 }
}
```

`GET /hosts/{hostId}/sync-chunks` returns the sorted authoritative roster:
`revision`, `chunks`, and `limits: { "maxTotal": 256 }`. Every accepted
mutation increments `revision`, including no-op mutations. Results report
`Added`, `AlreadyPresent`, `Removed`, or `AlreadyAbsent`. A chunk is identified
by dimension, X, and Z. One player may fill the entire host limit. Adding
someone else's mark never changes its owner. Duplicate adds remain successful
at capacity. The persisted chunk schema uses `ownerId`.

The ordinary session route trusts the running game to identify the player
making each request and only removes marks registered to that player. The
creator and DM system admins can list and remove anyone's marks using an API ticket
with `GET` and `DELETE /hosts/{hostId}/owner/sync-chunks`. This works offline
and while someone else runs the game. The DELETE body carries only
`expectedRevision` and `chunk` from the example above. On revision conflict,
reload the roster and check the intended registration before retrying.
Removal cancels synchronization for that chunk. It does not erase the world
on the active player's computer. Future edits may be lost.

Only the active routes above are accepted. Section-shaped requests, `ownerUuid`,
and the former section-based routes are invalid.

## World synchronization v3

The [wire specification](../../plans/dm-world-prefetch-and-delta-sync-v3.md) and
[shared test vectors](../../common/dm-v3-vectors/README.md) cover both codecs.
Update the NeoForge client, gateway and master together. Migration 0002 adds
the v3 receipt fields. It does not import historical ZIP worlds. Use a fresh
test host for v3.

All paths in this table are under `/hosts/{hostId}/world-checkpoint`.

| Request | Credential | Purpose |
| --- | --- | --- |
| `POST /upload` | `X-DM-Session` and `X-DM-Upload-Sha1` | Submit one DMUP against the last confirmed version. Repeating the same successful upload returns its receipt. |
| `GET /status` | `X-DM-Session` | Resolve an uncertain upload and advertise support for dictionary uploads. |
| `POST /sync` | API ticket | PREFETCH follows a distribution anchor. TAKEOVER requires offline hosting rights or the winning lease and follows the latest version. |
| `POST /entries` | API ticket | Fetch up to 256 missing entries totaling at most 64MiB uncompressed. HTTP 410 requires fresh negotiation. |

The status response advertises `data.uploadDictionary: true` when the service
can accept DMUP codec 3. Without this explicit flag, send full frames or base
references. Only non-Raw entries can use a dictionary from the same key and
kind in the confirmed base. A frozen upload keeps its encoding across retries.
After a downgrade, settle an existing receipt first and keep any unconfirmed
dictionary upload locally if the service no longer supports it.

`GET /hosts/{hostId}` includes the latest sequence, cycle UUID and manifest
SHA-1. The gateway must submit all three during registration. A stale base is
refused. Players with no cache receive a streaming DMWD. A returning player
can use a shared DMPT chain or a manifest followed by missing entries.
The master schedules an anchor on a commit at least 180 seconds after the
previous anchor and keeps up to 32MiB of patches per host on disk. A patch
that exceeds the limit after compression advances the anchor with a manifest
fallback. The in-memory index holds metadata. Each transfer checks the chain
before streaming it and uses the manifest if a patch is missing or damaged.
Anchor updates verify new objects and check stored lengths for reused objects.

Under `master.data_dir/hosts/<hostId>/`, `objects/` stores independent immutable
entries in 16 buckets. `manifests/` contains compressed manifests, `anchor.bin`
selects the distribution version, and `history/` contains reusable patches.
The PostgreSQL receipt identifies the authoritative version. During startup
the master replays validated `journal/<sequence>.bin` uploads before garbage
collection. Hosts without pending uploads load on demand. The first read
of a cold world verifies the stored objects. Back up the database and host
data together while writes are stopped.

The protocol caps uploads at 512MiB and expanded worlds at 8192MiB. Operators
can lower these with `master.max_upload_mib` and `master.max_world_mib`.
A single pending upload must also fit `master.max_journal_mib` (default 1024).

Host creation and checkpoint uploads share 128 receive slots and 32 processing
slots per dm-master process. Creation is limited to 32 receivers and 8 processors
within these totals. Uploads time out after 30 seconds without progress or 10
minutes overall. Processing admission waits at most 15 seconds. A completed upload keeps its receive slot while
waiting for processing capacity, then releases it before decoding and committing.
When all receive slots are occupied, new uploads receive HTTP 503 `Busy`.
Each host still allows only one checkpoint writer at a time.

Player routes need `Authorization: Bearer <api ticket>` from the
account service's `POST /player/dm-ticket`. dm-master verifies tickets against
`auth.ticket_public_keys` (standard Base64 of raw 32-byte Ed25519 keys). Routes that check `X-DM-Session` need no ticket: only a host that passed
registration knows its session. `/gateway/*` needs `Authorization: Bearer
<auth.gateway_token>`. dm-master and dm-gateway refuse to start without these. One
player may create `master.max_hosts_per_player` hosts (default 5).

Gateway routes are `POST /gateway/heartbeat`, `PUT` and `DELETE
/gateway/hosts/{hostId}`, and `PUT /gateway/sessions`. Presence is in memory;
session checks require a healthy synchronized gateway session.

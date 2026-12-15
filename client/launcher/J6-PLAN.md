# J6 plan: Slint launcher install and update

> **Note (2026-12-15):** This document is preserved as the historical design and 2026-12-08/09 production switch record. Current cross-platform release, rollback, and cleanup operations use the WSL entry `client/launcher/release.sh` (forwards to Python 3.11+ `release.py`, backed by Windows native `rdi-release.exe`); see `client/launcher/N3-RUNBOOK.md`. Legacy PowerShell sync/prepare/rollback scripts have been archived.

Written 2026-11-25 for an agent with no prior context. **The owner approved the design on
2026-11-25** (decisions below). Draft v1 was reviewed by a second agent session the same day
(1 blocker, 3 high, 5 medium, 1 low); every finding is taken in here.

Read first: `JVM-REMOVAL-PLAN.md`, section "Phase J6: release layout" (single exe shipped as
`start.exe`, self-update, no Compose fallback, zstd `--patch-from` deltas). This file is the
detailed design and the step list. The owner reviews at every gate.

## 1. Owner decisions (2026-11-25)

| # | Decision |
|---|---|
| D1 | Fresh installs keep `rdi-installer.exe` (`client/installer`): pick a folder, choose desktop / start menu shortcuts, extract the embedded `client.tar.zst`. Only the package contents change. |
| D2 | A new route tree `/update2` on the master. `/update` stays untouched, so Compose updates are not affected. |
| D3 | Slint files live in a new top-level folder `runtime/`, not in `lib/`. |
| D4 | Every file may be patched. Per slot, patches from the last 3 distinct sha1s; a patch is kept only if it is under 80% of the full `.zst`. This replaces "patch only the launcher exe and `mod_catalog.db`". |
| D5 | Existing Compose players move by replacing what `/update/updater` serves; the Slint exe fills `runtime/` on its first start. |
| D6 | The design in sections 3-6, including all review fixes. |

Later the same day, before J6b started:

| # | Decision |
|---|---|
| D7 | Patch history lives in a local mirror of `client-libs/launcher/` on the owner's machine. `rdi-release publish` reads and writes it; publishing is syncing the folder to the server, `latest.txt` last. |
| D8 | The Slint launcher has its own version, starting at **6.8.0**, in `client/slint-proto/Cargo.toml`. It is no longer read from `client/ui/gradle/libs.versions.toml` (Compose was 6.7.15). |
| D9 | `:ui-service:gameRuntime` keeps building the game-runtime jars until after the switch; removing it is not part of J6b-J6d. |
| D10 | `publish` keeps the 20 newest versions per platform. Older `{version}.json` files move to `client-libs/launcher-archive/<published version>/`, with every blob and patch that no kept manifest of any platform still names. Nothing is deleted, and `publish` prints the moved paths so the server copy can follow. |

Added to the steps with the owner's agreement: a spike on renaming the running exe and the loaded
DLL before J6c; J6c tests for a start with an empty `runtime/` and for an update check that fails
(it must never block startup).

Not in J6: macOS and Linux updates (signed `.app`, `rdi.sh`), code signing against antivirus
false positives, `local_credentials.json` import into `data.db` (Slint already reads the file),
uninstall entry, download resume, zstd-jni as a library jar (`ZSTD-LIB-PLAN.md`, deferred).

## 2. Code facts (checked 2026-11-25)

- `client/installer` (Rust): default folder = largest non-C fixed SSD `<X>:\mc\rdi`, else
  `Documents\rdi`; folder picker; Y/N for shortcuts; streams the embedded `client.tar.zst` into a
  staging folder, requires `start.exe`, merges over the install folder (`installer.rs:80-110`),
  creates `.lnk` files for `start.exe`. Decoder: `zstd::stream::read::Decoder::new`.
- Today the package comes from `makeShipPackZst` / `makeShipInstaller` in
  `client/ui/build.gradle.kts` (about line 848), from `Documents/rdi5ship`.
- Master update routes: `server/master/.../service/UpdateService.kt` and `UiReleaseStore.kt`,
  registered outside `authenticate("auth-jwt")` (`RDI.kt:389` vs `:409`):
  - `/update/ui/*`: Compose jars for Windows (`client-libs/ui/{version}/release.zip`).
  - `/update/ui/p/{platform}/*`, `/update/script/{platform}`: Linux/macOS `rdi.sh`.
  - `/update/updater[/hash]`: `client-libs/updaters/updater.exe.zst` + sha1.
  - `/update/mc/{ver}[/hash]`: RDI core mod, also used by Slint (`src/play/core.rs:55,65`).
- Today's `start.exe` is `client/updater`: calls `/update/ui/*` with backup API hosts, then
  **replaces the whole `lib/` folder** with the Compose manifest's files
  (`ui_library_updater.rs:108-128,151`, `library_switch_recovery.rs:83-85`); sets the install
  folder as working directory (`main.rs:110,1270`); single-instance mutex (`main.rs:111-113`);
  accepts `--debug`, `--app-logs`, `--no-update` (`main.rs:372-376`).
- Compose's `UpdaterUpdater.kt` replaces `start.exe` from `/update/updater` (Windows only; waits
  up to 15s for the old `start.exe`; deletes its backup at `:98`). Reviewed: works when that
  route serves the Slint exe.
- Compose's data folder is the install folder. Slint dev-only defaults that must change:
  `src/paths.rs:6` (data dir → `CARGO_MANIFEST_DIR/../ui/run`), `src/play/runtime.rs:56`
  (game-runtime jars, built by `:ui-service:gameRuntime`), `src/catalog/mod.rs:54`
  (`mod_catalog.db` from Compose resources). `src/gallery.rs:236` is dev-only.
- `src/gpu_setup.rs` loads `dxcompiler.dll` only from the exe folder; without it wgpu uses FXC
  (`crates/rdi-renderer/src/gpu.rs:115-125`).
- `src/config.rs:77` bails on unknown arguments. `slint-proto` has no single-instance mutex.
- Games put game-runtime jars on their class path (`runtime.rs:92-95`, `play_ui.rs:344`) and
  outlive the launcher (`play/recovery.rs`). Windows cannot replace an open jar.
- `runtime.rs:62,66` tell the player 「请重新安装启动器」 on a missing manifest or schema mismatch.
- Sizes: Slint release exe 43.2MB, `dxcompiler.dll` 22.3MB, `mod_catalog.db` 12.3MB,
  game-runtime jars about 14MB in 12 files plus `manifest.json`.

## 3. Folder layout

```
start.exe                        the Slint launcher
dxcompiler.dll, LICENSE-LLVM.txt next to the exe (gpu_setup.rs looks only there)
runtime/game-runtime/*.jar + manifest.json
runtime/mod_catalog.db
runtime/LICENSE.txt              the project's GPLv3 text
runtime/installed.json           applied update manifest: version, then path, slot, sha1 per file
runtime/.staging/                downloads in progress
logs/launcher.log                the launcher log (previous run: launcher.1.log)
launcher.lock                    single-instance lock of this data folder
```

The data folder is the install folder, as with Compose: saved accounts, `config.toml`,
`data.db`, `mc/versions` and DLC carry over. `runtime/` is never touched by an old `start.exe`,
and the Compose `lib/` can later be archived as one folder.

## 4. Master: `/update2`

Registered beside `updateRoutes()`, outside auth. `route("/update")` matches whole segments, so
`/update2` does not clash.

```
GET /update2/{platform}/latest
    -> {version, files: [{path, slot, sha1, size, zstSize, patches: [{from, size}]}]}
GET /update2/blob/{sha1}               full file, zstd-compressed
GET /update2/patch/{from}-{to}         patch, zstd --patch-from
```

```
client-libs/launcher/{platform}/latest.txt
client-libs/launcher/{platform}/{version}.json
client-libs/launcher/blobs/{sha1}.zst
client-libs/launcher/patches/{from}-{to}.zst
```

- `path` is relative to the install folder and limited to `start.exe`, `dxcompiler.dll`,
  `LICENSE-LLVM.txt` and `runtime/...`; no `..`, no absolute paths.
- Every sha1 in a URL is checked against `^[0-9a-f]{40}$` before touching the disk.
- Responses are immutable; files are stored once by sha1.
- After the switch these stay: `/update/ui/p/*`, `/update/script/*`, `/update/mc/*`. From the
  switch on, every Slint release also refreshes `/update/updater`, so a late Compose player gets
  the current exe. **Before the switch, never touch `/update/updater`**, or Compose players move.

## 5. Release script

Runs on the owner's machine; output mirrors `client-libs/launcher/` for upload.

1. Build the release exe; build game-runtime (`:ui-service:gameRuntime` until J6 removes the
   service); collect `mod_catalog.db`, `dxcompiler.dll`, `LICENSE-LLVM.txt`, Slint GPL notices.
2. Name changed jars with their sha1 (section 6) and write `game-runtime/manifest.json`.
3. Slots: a stable name per file (`launcher`, `dxcompiler`, `mod-catalog`, `kotlin-stdlib`,
   `ffmpeg-natives`, ...), set in the script, independent of versioned file names.
4. Blobs: `zstd -19 --long=27` (window at most 2^27, so zstd-jni's default limit also accepts
   the exe on `/update/updater`).
5. Patches: per slot, from each of the last 3 distinct sha1s; keep if under 80% of the blob.
6. Write `{version}.json`; write `latest.txt` last.
7. Build `client.tar.zst` with the same files plus `runtime/installed.json`, then
   `rdi-installer.exe`.

## 6. Launcher update

- **Single instance.** `<data>/launcher.lock` held with `File::try_lock` (every platform; the OS
  frees it when the process ends). A second start on the same data folder shows 「RDI启动器已经在
  运行了。」 and exits; bringing the first window forward is not done. Separate `RDI_DATA_DIR`
  folders stay independent, so isolated test launchers still run beside the owner's.
- **Old arguments.** Accept and ignore `--debug`, `--app-logs`, `--no-update`.
- **Release paths.** `paths.rs`, `runtime.rs`, `catalog/mod.rs` default to the exe folder in
  release layout. Env overrides stay. Recommended: a cargo feature `release-layout` that only
  the release script turns on, so dev builds keep their current paths; settle this in J6a.
- **Update before UI.** The check starts on its own thread before GPU and window init, using
  the same API hosts and fallbacks as other server requests, so a release that fails at GPU/UI
  init can still be replaced.
- **Plan.** Compare the manifest with local files. The local sha1 is the truth (cached by size
  and mtime); `installed.json` only says which file holds which slot. A local file whose sha1
  equals a listed `from` is the patch base; otherwise download the blob.
- **Download and decode** into `runtime/.staging/`. Patches:
  `zstd::stream::read::Decoder::with_ref_prefix` + `window_log_max(27)`, written to a temp file,
  never in place. A wrong base is detected only at the end, so the result's sha1 decides; any
  mismatch or error falls back to the blob. Reviewed with zstd 0.13.3: 43.2MB exe from a 7.2MB
  patch in 0.16s, peak RSS about 80MB.
- **Apply order**, only after every file is staged: jars, then `game-runtime/manifest.json` by
  atomic rename, then `mod_catalog.db`, then `installed.json`, then `dxcompiler.dll` and the exe.
- **Never overwrite a jar.** A changed jar goes into a new folder named by its sha1,
  `runtime/game-runtime/<sha1 prefix>/<original file name>`, so a running game keeps its open
  files; only `manifest.json` switches. The file name stays as it is because JPMS derives
  automatic module names from it (`zstd-jni` has no `Automatic-Module-Name`) and Forge
  de-duplicates libraries by module name (correction found in J6a, 2026-11-25; v1 said "a new
  name with the sha1"). `play/runtime.rs` then accepts `<hex>/<name>.jar`. Orphans are deleted
  later, failures tolerated, only inside `runtime/`.
- **Exe self-check.** Before the swap, run the staged exe with `--self-check` (loads config and
  paths, creates the GPU device without a window, exits 0). Swap only on exit code 0: rename
  `start.exe` to `start.exe.old`, move the new exe in; `dxcompiler.dll` the same way.
- **Rollback.** After a swap, write `runtime/update-pending.json` with a start counter. Very
  early in startup (before GPU init) the exe raises the counter; after the main window shows, it
  deletes `.old` and the marker. If the counter reaches 3, it restores `.old` and starts it.
- **Self-check failure.** A release whose new launcher fails `--self-check` (exit code, or no
  answer within 60s) is written to `runtime/update-skip.json` and skipped like a rolled-back one,
  so it is not downloaded and checked at every start (owner, 2026-11-26).
- **Texts.** `runtime.rs:62,66` say an update is pending instead of 「请重新安装启动器」, and the
  launcher starts the update.
- **UX.** The window opens as soon as it can; progress shows as a task; after an exe update,
  ask for a restart; game launch waits until game-runtime is complete.

## 7. Steps and gates

### J6a: layout, single instance, installer package

Additions found while implementing (2026-11-25), all needed to ship: the release-layout Windows
build is a GUI program (`windows_subsystem`), so it logs to `logs/launcher.log`, logs panics and
shows fatal errors in a dialog; the exe gets an icon and version resource (`build.rs`,
`embed-resource`) for the installer's shortcuts; the launcher is built with `+crt-static`
because the dev release exe imports `VCRUNTIME140.dll`, and the pack tool refuses one that does;
`client/installer/build.rs` takes another package through `RDI_INSTALLER_PACKAGE`, so the Compose
package in `client/installer/assets` stays untouched. Tool: `crates/rdi-release` (`pack`),
driven by `tools/release-pack.ps1`, output in `target/ship/out`.

1. Release paths (section 6) with the `release-layout` feature; dev builds unchanged.
2. Old arguments; single-instance mutex.
3. Pack script part: release exe + runtime files + `installed.json` → `client.tar.zst` →
   `rdi-installer.exe` (installer code unchanged).
4. Tests: path selection with and without the feature; argument parsing.

**Gate GJ6a.** On Windows: fresh install through the installer (shortcuts, login, local pack and
room game launch); install over an existing Compose folder keeps accounts, `config.toml`,
`mc/versions`; old shortcut arguments start the launcher; a second start does not open a second
launcher. Report package and installer sizes.

### J6b: master routes and release script

1. Kotlin store and routes for `/update2` in `server/master`, with `*Test.kt` tests: manifest
   parse, path and sha1 validation (traversal), missing blob or patch.
2. Release script sections 5.1-5.6 (publishing output), including the patch rule.

### J6c: launcher update

1. `src/update/`: plan, download, patch decode, staging, apply order, jar naming, orphan cleanup.
2. Self-check argument, exe and DLL swap, rollback counter.
3. Task UI, restart prompt, game launch wait, new texts.
4. Unit tests with temp folders: plan from local files, wrong base → blob, interrupted apply,
   orphan cleanup limited to `runtime/`.

**Gate GJ6bc** on a local master: publish version A, then B. The launcher on A updates to B
through patches (report bytes downloaded vs full). Fault cases: corrupt patch → blob; download
killed halfway → next start completes; staged exe that fails `--self-check` → no swap; exe that
crashes at GPU init after a swap → restored after 3 starts; a game running during the update
keeps running and the next launch uses the new jars.

### J6d: switch rehearsal

On a local master: a Compose install, then put the Slint exe at `/update/updater`. Compose
replaces `start.exe`; the Slint exe fills `runtime/` through `/update2`, uses FXC until
`dxcompiler.dll` arrives, keeps the player's data, and starts a room game.

**Gate GJ6d**, then GU5 (`UI-PORT-PLAN.md` section 8): nothing reaches players before the owner
approves the switch.

Detailed J6d plan, approved by the owner 2026-11-26. Facts checked first: the old `start.exe
--debug` uses `http://127.0.0.1:65231` for `/update/ui/*` and starts Compose with
`-Drdi.debug=true`, so Compose asks the local master for `/update/updater/hash`; Compose unpacks
the `.zst` with zstd-jni (default window limit 2^27, our blobs use window log 27), waits up to 15s
for the old `start.exe` (it exits once Compose runs stably) and renames the new file over
`start.exe`. The Slint exe ignores `--debug`, so the rehearsal sets `RDI_PROTO_SERVER`.

Code:

- **C1.** `rdi-release publish --updater <dir>` (`release-pack.ps1 -Updater <dir>`, needs
  `-Mirror`): after `latest.txt`, copies the release's `start.exe` blob to
  `<dir>/updater.exe.zst`, checks that it decodes with a 2^27 window to the manifest's sha1, then
  writes `<dir>/updater.exe.sha1`. The pair it replaces is copied first to
  `<dir>/archive/<old sha1>/`, so the Compose-era `start.exe` stays for a rollback. Off by default:
  before the switch `/update/updater` is never touched.
- **C2.** When the release version equals the running launcher's version (a Compose player's first
  start fills `runtime/`), the restart question says 「游戏运行库已下载完成，重启启动器后生效。现在
  重启吗？」 instead of 「启动器已更新到…」.

Rehearsal, isolated in `%TEMP%\rdi-j6d`:

1. Local master: move the GJ6bc test releases (`run/client-libs/launcher`, 6.9.0-6.9.6) to `DEL/`;
   copy `run/client-libs/updaters/updater.exe.{zst,sha1}` (the old `start.exe`) to `DEL/` too.
2. `release-pack.ps1 -Mirror <new mirror>` builds and publishes 6.8.0; sync to the master;
   check `/update2/windows-x64/latest`.
3. A Compose install from the owner's package (`client/installer/assets/client.tar.zst`, read
   only) with test player data; record the data files' sha1.
4. `publish --updater` writes 6.8.0 into the master's `updaters/`; `start.exe --debug` updates
   Compose to 6.7.15 and Compose replaces `start.exe`; check its sha1; close Compose and restore
   the old updater files at once (any Compose on this machine started with `--debug` would move
   while they are served).
5. First Slint start: window opens, FXC in the log, `runtime/` filled from blobs, data files and
   `lib/` unchanged, restart question with the C2 text.
6. Second start: DXC, up to date, accounts kept.
7. A 1.20.1 Forge or 1.21.1 NeoForge room game (launcher MCP; else owner checklist).
8. Faults: `/update2` unreachable at the first start (window opens, game launch says the runtime
   is missing, the next start fills it); Compose still open when the new `start.exe` is started
   (record only).
9. `evidence/jvm-removal/j6d/` and the switch runbook below.

### Switch runbook (production, after GJ6d and GU5)

Written from the J6d rehearsal (2026-11-26). Nothing here runs before the owner approves the
switch.

1. **Master.** Deploy a master with J6b. Check `GET /update2/windows-x64/latest` (answers
   「该平台暂无启动器版本」 while nothing is published) and that `/update/updater/hash` still gives
   the Compose-era sha1.
2. **Local mirrors.** On the owner's machine: `<m>\launcher` (the D7 mirror) and `<m>\updaters`, a
   copy of the server's `client-libs/updaters` pair, so `publish --updater` archives the
   Compose-era `start.exe` in `<m>\updaters\archive\<sha1>\`.
3. **Publish.** `tools\release-pack.ps1 -Mirror <m>\launcher -Updater <m>\updaters`. This writes
   only the local mirrors.
4. **`/update2` first.** Sync `<m>\launcher` to the server's `client-libs/launcher`: blobs and
   patches, then `<version>.json`, `latest.txt` last (`tools\release-sync-launcher.ps1`). Check
   with a Slint install (the new `rdi-installer.exe` in a test folder): up to date; a folder with
   only `start.exe` fills `runtime/`.
5. **Then `/update/updater`.** Sync `<m>\updaters` to the server's `client-libs/updaters`:
   `updater.exe.zst` first, `updater.exe.sha1` last (`tools\release-sync-updater.ps1`). From now
   on every Compose player that opens Compose (Windows) downloads the Slint exe (18.1MB) as
   `start.exe`; the next start runs Slint, which downloads the other 16 files whole (25.2MB). So
   each moving player costs about 43MB of server traffic, since no patch base exists on a Compose
   install.
6. **Fresh installs.** Replace the downloadable installer with `target\ship\out\rdi-installer.exe`.
7. **Every later release.** Same command; sync `launcher` before `updaters`, so late Compose players
   always get the current exe.

**Rollback.** Copy `<m>\updaters\archive\<Compose sha1>\updater.exe.zst`, then `updater.exe.sha1`,
back to the server (`tools\release-sync-updater.ps1 -Mirror <m>\updaters\archive\<Compose sha1>`).
Compose players stop moving. Players already on Slint stay on Slint, as decided (no Compose
fallback). A Compose that is open at that moment and still has the old `start.exe` keeps it.

Checked on Windows 2026-11-25 (spike before J6c, a copied `pwsh.exe` that loaded
`dxcompiler.dll`): a running exe and a loaded DLL cannot be deleted but can be renamed; new files
then move in under the old names, the new exe starts and loads the new DLL while the old process
keeps running; `*.old` can be deleted only after the old process exits, and renaming another file
over it fails too, so the swap must fall back to a unique name when `*.old` is still held.
Defender reported nothing. Still open for GJ6bc: antivirus on the real self-replacing launcher.

## 8. Progress

- 2026-11-25 J6b done (no gate of its own; GJ6bc follows J6c):
  - Master: `LauncherReleaseStore.kt` + `launcherUpdateRoutes()` in `UpdateService.kt`, registered
    beside `updateRoutes()` outside auth. `/latest` answers in the usual `{code,msg,data}` envelope;
    blob and patch downloads answer 400/404 with real status codes and `immutable` caching. A
    release with a missing blob is refused; a missing patch is left out. Test task
    `launcherUpdateTest` (8 new tests + `UiReleaseStoreTest`, 18 pass). The running local master
    needs a restart to serve `/update2`.
  - `crates/rdi-update-format`: `Installed`, `Manifest`, path/sha1/slot rules (same as the
    master), version order, blob and patch encode/decode. Used by `rdi-release` and the launcher.
  - `rdi-release pack` reads the version from the launcher `Cargo.toml` (D8, now 6.8.0; `build.rs`
    sets `RDI_APP_VERSION` from it); jars go to `runtime/game-runtime/<10 hex of sha1>/<name>`
    with a rewritten `manifest.json`; `play/runtime.rs` accepts that form.
  - `rdi-release publish --package --mirror` (D7, D10), `release-pack.ps1 -Mirror <dir>`.

- 2026-11-25 measured with real packages (J6a build at 6.7.15 → this build at 6.8.0): launcher patch
  2,161,432 bytes vs 18,895,913 whole (11%); unchanged jars, DLL and catalog reuse their blobs;
  `publish` took 40s. Package 44.1MB, installer 44.7MB.
- 2026-11-26 J6c implemented in `src/update/` (`local`, `plan`, `fetch`, `stage`, `apply`,
  `pending`, `tests`) and `src/update_ui.rs`; 11 unit tests with temp folders and an in-process
  `/update2` server. Differences from section 6, found while implementing:
  - Every file is staged first and `runtime/.staging/ready.json` records the release; a file
    that cannot be replaced stays staged and is applied at the next start, before the catalog
    opens. (Written for `mod_catalog.db`, which SQLite holds open; GJ6bc showed that on NTFS
    Rust's `std::fs::rename` replaces it anyway with POSIX semantics, so this path is for other
    file systems.)
  - `installed.json` is written after the files moved, from what is actually in place (a waiting
    file keeps its old entry), instead of before the DLL and the exe.
  - A file whose content is already on disk under another path (the `installed.json` entry of
    its slot) is copied instead of downloaded. Needed for 6.7.15 → 6.8.0, where every jar moved
    into its sha1 folder unchanged (about 14MB otherwise).
  - A rollback skips the release by version, not by launcher sha1, so a release with the same
    exe and a fixed `dxcompiler.dll` is not skipped too.
  - No sha1 cache by size and mtime: the check hashes the release's files on its own thread
    (about 105MB). Add the cache if GJ6bc shows the check is slow.
  - The restart question (「立即重启」) appears only when no game and no task runs; otherwise a
    toast says the update takes effect at the next start. Restart starts `start.exe` after the
    instance lock is released.
  - `tasks::Manager::begin` adds a task whose work runs elsewhere, so the update does not hold
    one of the two blocking threads for the whole download.
  - Game launch texts: 「缺少游戏运行库，启动器正在联网下载，请稍后再试」 and
    「游戏运行库版本不匹配，启动器会自动更新，请稍后再试」.
  - Patches use `LdmMinMatch(16)`: level 19's own long-distance settings made a 3.3MB patch for
    a launcher that differed by 4KB (zstd CLI 11.7KB, now 10.6KB).
- 2026-11-26 live run on Windows against static `/update2` files: see
  `evidence/jvm-removal/j6bc/gate-summary.md`. Stopped at GJ6bc; J6d not started.
- 2026-11-26 second run against the real local master (owner allowed the restart): A → B by
  patch (12.6% of the whole exe), self-check failure skipped through `runtime/update-skip.json`
  (owner decision), corrupt patch → blob, a download cut halfway finished at the next start,
  crash rollback. The run found that a start right after a killed one could not rename over
  `update-pending.json` (`Access is denied`), so `write_atomic` retries for 1s. Owner checks
  left: restart dialog, a room game during an update (`owner-checklist.md`).
- 2026-11-26 the owner asked to commit J6b+J6c and start J6d.
- 2026-11-26 J6d: C1 and C2 implemented (tests: `rdi-release` + `rdi-update-format` 24/24, launcher
  `update` 22/22); rehearsal on the local master, see `evidence/jvm-removal/j6d/gate-summary.md`.
  Compose 6.7.15 replaced `start.exe` from `/update/updater`; the first Slint start filled
  `runtime/` with FXC, the second used DXC; player data and `lib/` unchanged. Found: the old
  `start.exe --debug` makes Compose use https 65331, so an http-only local master needs
  `--jvmArg=-Drdi.noHttps=true`; after a failed update check the game launch text still says the
  launcher is downloading (F1). Owner 2026-11-26: F1 text acceptable as it is, F2 (Compose and
  Slint side by side on one folder) accepted; committed.
- 2026-12-08 GU5 approved; 兼容模式显示 (software renderer fallback) added before the switch
  (`UI-PORT-PLAN.md` section 8).
- 2026-12-08/09 **switch on production**, runbook steps 1-6, each on the owner's word:
  - Step 1 (12-08): master with J6b deployed and restarted; `/update2/windows-x64/latest` answered
    「该平台暂无启动器版本」, `/update/updater/hash` still the Compose-era `1d738f5c…`.
  - Steps 2-4 (12-08): mirrors in `Documents\rdi-release` (`launcher`, `updaters`, `installers`);
    6.8.0 published and synced. Checked against production: a full install is up to date; a
    folder with only `start.exe` fills `runtime/` (16 files, 25.2MB).
  - 6.8.1 (version bump only) was published too; 6.8.0 → 6.8.1 by the 964KB patch passed on two
    installs; withdrawn the same night before anyone had it (json, blob and patch moved to
    `client-libs/launcher-archive/withdrawn-6.8.1` on the server and in the mirror). 6.8.1 can be
    used again: `publish` compares only with the mirror's `windows-x64/*.json`, clients plan by
    file sha1, and no install skips 6.8.1.
  - Step 5 (12-09 09:34): `client-libs/updaters` = the 6.8.0 pair (exe sha1 `78fba95d…`, the same
    exe as `/update2` 6.8.0). Checked through production: `/update/updater/hash` and the
    downloaded `/update/updater` both give `78fba95d…`. Windows Compose players move at their next
    Compose start; macOS and Linux stay on Compose.
  - Step 6 (12-09): the owner replaced the downloadable installer
    (`installers\6.8.0\rdi-installer.exe`).
  - The sync steps are `tools\release-sync-launcher.ps1` and `tools\release-sync-updater.ps1`;
    rollback passes `-Mirror <m>\updaters\archive\1d738f5ce535ecfc3b0c6a78ea234f4da2d73788`.
  - Not checked before the switch (owner accepted): 360/火绒 on the self-replacing exe, the
    signed-in pages in 兼容模式显示, the owner checklist (restart dialog, a host game during an
    update).

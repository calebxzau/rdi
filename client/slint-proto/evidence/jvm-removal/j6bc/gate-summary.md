# GJ6bc gate summary (2026-11-26)

J6b and J6c of `J6-PLAN.md`: master `/update2`, `rdi-release publish`, launcher self-update.
Committed 2026-11-26, when the owner asked to commit J6b+J6c and start J6d.

## Done

- Master: `LauncherReleaseStore.kt`, `launcherUpdateRoutes()` (`/update2/{platform}/latest`,
  `/blob/{sha1}`, `/patch/{from}-{to}`), outside auth beside `/update`, which is untouched.
- `crates/rdi-update-format`: `installed.json`, update manifest, path/sha1/slot rules (same as
  the master), version order, blob and patch encoding.
- `rdi-release pack`: version from the launcher `Cargo.toml` (6.8.0, decision D8); jars in
  `runtime/game-runtime/<10 hex of sha1>/`. `rdi-release publish` into a local mirror (D7),
  last 3 bases per slot, patches under 80%, keep 20 versions per platform, archive the rest (D10).
  `tools/release-pack.ps1 -Mirror <dir>` runs it.
- Launcher `src/update/` + `src/update_ui.rs`: check on its own thread before the GPU starts,
  patches with blob fallback, local copy when only the path changed, staging + `ready.json`,
  self-check of a new launcher (`--self-check`: GPU device without a window), exe/DLL swap by
  rename, rollback after 3 starts without a window, orphan cleanup inside `runtime/` only.
  Progress as a task (`更新启动器`); 「立即重启」 only when no game and no task runs.

## Tests

| Suite | Result |
|---|---|
| master `launcherUpdateTest` (8 new + `UiReleaseStoreTest`) | 18/18 |
| `rdi-update-format` + `rdi-release` | 22/22 |
| launcher `update::` | 12/12 |
| launcher, whole workspace in WSL | 473 pass, 4 fail = the known WSL mirrored-network tests (catalog transport, 3 pack_install) |
| clippy | no warning in changed code (others are new lints on existing code) |

## Live run on Windows (static `/update2` files, isolated install in `%TEMP%`)

The owner's local master runs and was not restarted, so the routes were served as static files
with the same paths and answers; the master routes themselves are covered by the Ktor tests.

| Case | Result |
|---|---|
| A (6.8.0) against A | up to date, check 82ms including hashing, first frame 606ms |
| A → B (exe + catalog changed) | 12,021 bytes downloaded of 23,010,369 whole; self-check 501ms; running exe renamed and replaced; restart asked |
| B starts | 「新版启动器已正常打开」, `start.exe.old` and marker removed |
| C: launcher fails the self-check (exit 2) | not installed, `start.exe` unchanged |
| D with a corrupt patch | 「补丁不可用，改为下载完整文件」, installed from the blob |
| D while another process holds `mod_catalog.db` open | replaced anyway (Rust's rename uses POSIX semantics on NTFS); the next-start path stays for other file systems |
| D killed twice before its first frame, third start | old launcher restored and started in 17ms, 6.8.3 skipped, `.failed-*` removed |
| Defender | no detection |

Patch sizes (start.exe, 54MB): J6a build → this build 3.13MB of 18.9MB whole; a build that
differs by 4KB 10.6KB. The first encoder gave 3.3MB for the 4KB case; `LdmMinMatch(16)` fixed it
(zstd CLI: 11.7KB).

## Not verified in the first run (see the second run)

- Against the real local master: needs a restart of the running `gradlew run` master.
- A download cut halfway (only in unit tests; localhost is too fast to cut by hand).
- A game running during an update, then a launch with the new jars (needs a real game).
- The 「立即重启」 dialog and its button (no UI clicks were made).
- macOS/Linux: the updater is off there (`update::PLATFORM`), as J6 decided.

## Decisions (owner, 2026-11-26)

1. A release whose new launcher fails the self-check is remembered and skipped, as after a
   rollback: done, see the second run.
2. The agent may restart the local master: done.

## Second run against the real local master (2026-11-26)

Changes since the first run:

- `runtime/update-skip.json` (`pending::skip`, `pending::is_skipped`): a failed self-check
  records the version; the check skips it like a rolled-back one. A separate file because
  `update-pending.json` may still guard the running launcher. Added to the updater-owned names
  in `rdi-update-format` and in `LauncherReleaseStore.kt`, so a release cannot ship it and the
  orphan cleanup keeps it. `check` split into `install_latest(…, self_check)` for the test.
- Bug found by this run: a start about 40ms after a killed one could not rename over
  `update-pending.json` (`Access is denied`, os error 5), so the start was not counted and the
  launcher was not rolled back. `write_atomic` now retries the rename for up to 1s on os
  error 5 or 32 (Windows only). The renames that put files in place during apply are not
  retried: there a held file is meant to wait for the next start.
- New tests: `a_launcher_that_fails_its_self_check_is_kept_out_and_its_release_skipped`,
  `a_marker_held_for_a_moment_is_still_written` (Windows; also checks that a plain rename fails
  while the file is held). The master and format tests have `update-skip.json` in their lists of
  refused paths.

Tests: launcher `update::` 14/14 (Windows), `rdi-update-format` 16/16, `rdi-release` 6/6, master
`launcherUpdateTest` 18/18; clippy has no warnings in `src/update`.

The local master was stopped and started again with `gradlew.bat run` (log
`%TEMP%\rdi-master-run.log`). Its `run/client-libs/launcher` holds the test mirror `mirror2`,
copied with robocopy after each publish, as the real upload would be. Launcher builds: `exe-b`
and `exe-d` are J6c builds from before this change, `exe-e` has the skip, `exe-f` has the skip
and the rename retry. `exe-c` is the 61KB stub whose self-check exits 2.

| Case | Result |
|---|---|
| A → B: 6.9.0 (`exe-b`) → 6.9.1 (`exe-e`), real code change | 2,396,617 bytes downloaded, `start.exe` whole zst 18,967,764 (12.6%); package whole 44,189,554; self-check 601ms, check 1,072ms; B started, `start.exe.old` removed |
| 6.9.2 = `exe-c`, the self-check fails | 18,352 bytes downloaded, not installed, `update-skip.json` = 6.9.2 (exit code 2); next start skips it in 9ms without a download |
| 6.9.3, catalog patch corrupted on the master | `Data corruption detected`, whole catalog 4,036,804 bytes, installed; catalog replaced while the launcher had it open (`complete=true`) |
| Download cut halfway: `install3` with only `start.exe`, empty `runtime/`, 2MB/s TCP throttle, process killed with 22.5MB staged | 4 files staged, `kotlin-reflect` blob cut at 278,392 bytes; next start downloaded 17,566,551 of 25,221,791 and finished; all 17 files match the manifest (`install2` too) |
| Crash rollback, first try (`exe-d` as the new launcher) | the third start failed to count (`Access is denied`), so no rollback; bug above |
| Crash rollback, 6.9.5 = `exe-f`, starts 50ms apart | third start restored `exe-d` in 2ms, `exe-d` skipped 6.9.5, `.failed-*` removed |
| 6.9.6 (catalog + one jar changed) on a copy of `install4` | 1,588 bytes of 4,308,722, `restart=true`; new jar in `907a8bd44c/`, manifest switched, old folder left for the next start |
| Defender | no detection |

Not verified by the agent (owner checklist): the restart dialog and its buttons, and a room
game running during an update plus its next launch using the new jars.

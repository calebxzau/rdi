# GJ6d gate summary (2026-11-26)

J6d of `J6-PLAN.md`: the switch rehearsal on the local master. Plan approved by the owner
2026-11-26 (archive the GJ6bc test releases, C1, C2). Committed 2026-11-26 at the owner's
request, with F1 and F2 accepted as they are; the owner did not report the checklist items.

## Code

- **C1** `rdi-release publish --updater <dir>` / `release-pack.ps1 -Updater <dir>` (needs
  `-Mirror`, checked before the build): after `latest.txt`, copies the release's `start.exe` blob
  to `<dir>/updater.exe.zst`, checks that it decodes with the default window limit (2^27, what
  Compose's zstd-jni uses) to the manifest's sha1, and writes `updater.exe.sha1` last. The pair it
  replaces is copied to `<dir>/archive/<old sha1>/` first.
- **C2** `update_ui.rs` `Texts`: when the installed release has the running launcher's version (a
  Compose player's first start), the task says 「下载完成，重启后生效」, the question
  「游戏运行库已下载完成，重启启动器后生效。现在重启吗？」 and the toast
  「游戏运行库已下载完成，重启启动器后生效」. The dialog text now comes from Rust
  (`update-restart` holds the question).

Tests: `rdi-release` + `rdi-update-format` 24/24 (2 new: the updater pair, the kept pair),
launcher `update` filter 22/22 (2 new for `Texts`), on Windows.

## Rehearsal (kit `%TEMP%\rdi-j6d`)

Local master restarted 13:04 (it had been stopped at 11:24), minimized `cmd`
(`%TEMP%\rdi-j6d\master.cmd`, log `%TEMP%\rdi-master-run.log`). GJ6bc test releases 6.9.0-6.9.6
and a copy of the old `updaters` pair moved to `DEL/j6d-gj6bc-test-releases-20261126/`.

`release-pack.ps1 -Out kit\out -Mirror kit\client-libs\launcher -Updater kit\client-libs\updaters
-SkipGameRuntime`: 6.8.0, `start.exe` 54,173,184 bytes (zst 18,970,323), package 44,130,757,
installer 44,773,376, 17 files 44,192,121 bytes whole. `--updater` archived the Compose-era
`start.exe` (`1d738f5c…`, the same one inside the owner's Compose package). Mirror synced to the
master's `run/client-libs/launcher`, `latest.txt` last.

| Step | Result |
|---|---|
| Compose install | owner's package `client/installer/assets/client.tar.zst` extracted (read only); Compose 6.7.15; test account 11111 (QQ 9900000101) as a saved account |
| Slint exe on `/update/updater` | 13:20:03-13:24:44, then the old pair restored (same bytes as the `DEL/` copy) |
| `start.exe --debug` | Compose asked `https://127.0.0.1:65331/update/updater/hash`: refused, 「启动程序后台更新失败」. The old `start.exe --debug` passes no `-Drdi.noHttps`, and the local master serves only http 65231 |
| `start.exe --debug --jvmArg=-Drdi.noHttps=true` | Compose downloaded 18.1MB and replaced `start.exe` within 5s of starting (sha1 `aa366744…` = 6.8.0); no `.pending`, `.replacing-backup`, `.downloading.zst` left |
| First Slint start (`--debug`, `RDI_PROTO_SERVER`) | `--debug` ignored; GPU device with **FXC** (no `dxcompiler.dll` yet); 16 files 25,221,798 bytes downloaded whole, installed in 604ms, `restart=true` (the C2 case); first frame 1,114ms; 17 files match the manifest; Compose data (22 files) unchanged, only `running_games.json` added; `lib/` unchanged |
| Second start | up to date in 86ms, GPU device with **DXC**, first frame 581ms; data unchanged |
| First start with `/update2` unreachable (`compose2`, server `127.0.0.1:1`) | window first (first frame 763ms), check failed after 2,048ms, 「无法连接服务器」 in the log only; next start with the master filled all 16 files |
| Compose open, then the new `start.exe` (`compose4`) | both run in the same folder (Compose 6.7.15 and Slint 6.8.0), Slint filled `runtime/`, no errors in its log; nothing stops the second launcher (recorded only) |

## Findings

- **F1 (owner 2026-11-26: the text is acceptable, no change).** After a failed update check the room game launch still says
  「缺少游戏运行库，启动器正在联网下载，请稍后再试」 (`play/runtime.rs:14`), but nothing downloads
  and the check runs only at start. A Compose player whose network fails at the first Slint start
  cannot play rooms until the launcher is opened again. Recommended: a game launch that finds the
  runtime missing starts the update check again when none runs, with the text
  「缺少游戏运行库，正在重新下载，请稍后再试」.
- **F2 (owner 2026-11-26: accepted).** A player who keeps Compose open and starts the new `start.exe` gets both
  launchers on one folder. Recommended: accept; Compose says 「启动程序已更新，下次启动生效」.
- **Recipe.** Compose started by the old `start.exe --debug` talks https 65331; an http-only local
  master needs `--jvmArg=-Drdi.noHttps=true`. So other `--debug` Compose installs on this machine
  could not have moved while the Slint exe was served.
- **Compose logs the login password.** Compose's `httpLgr` wrote the test account's login body,
  password included, to `%LOCALAPPDATA%\.rdi\logs\latest.log` (first Compose run, auto login).
  Replaced with `***` after Compose closed; later runs had auto login off. Slint logs hold no
  password. Not fixed: Compose goes away with the switch.

## Not verified by the agent (owner checklist)

- The C2 dialog and 「立即重启」 on screen (the Slint window exposes no UI Automation text, and
  the launcher MCP has no screen tools).
- A room game (1.20.1 Forge or 1.21.1 NeoForge) from the migrated folder (needs a login and the
  launcher MCP switch or clicks).

## Left behind

- Local master running with 6.8.0 on `/update2` (`run/client-libs/launcher`) and the Compose-era
  pair on `/update/updater`.
- Kit `%TEMP%\rdi-j6d`: `compose` (migrated, used twice), `compose2` (offline case), `compose3`
  (untouched just-swapped state, for the owner), `compose4` (beside Compose), mirrors in
  `client-libs`, logs in `evidence`. The `local_credentials.json` files hold the test account's
  password.
- The GJ6bc owner checklist (`../j6bc/owner-checklist.md`) can no longer run: its releases are in
  `DEL/`.

# rdi-launcher

The Rust + Slint launcher, which replaces the Compose launcher. It is built with Cargo, outside Gradle; releases are
orchestrated from WSL with `./release.sh` (`N3-RUNBOOK.md`; Python 3.11+ schedules builds on rdi6 and Windows-native Rust verifies packages).

## Build and run (Windows, MSVC toolchain)

```powershell
cd C:\Users\calebxzhou\Documents\coding\rdi5\client\launcher
cargo build --release
$env:RDI_PROTO_USR = '<account>'
$env:RDI_PROTO_PWD = '<password>'
.\target\release\rdi-launcher.exe
```

From WSL, wrap the same commands in `pwsh.exe -NoProfile -Command "..."`; don't build against `/mnt/c` with the
WSL toolchain.

Without both account variables (always in the release layout), the launcher opens the login page and uses saved-account
prefill/auto-login settings. The launcher stores saved passwords as plain text in data.db. Saved passwords stay in Rust.
Sign-out disables automatic login. Use 移除本机账号 on the login screen to remove a saved account.

### Launcher database

The Rust launcher manages `<data>/data.db` through [data_db.rs](src/data_db.rs). Startup holds
`launcher.lock` and initializes the database before installation recovery. New profiles start
at schema v8. An upgrade from v1–v7 runs in one transaction and keeps existing installation,
scan, player cache and launch option rows. The application ID stays `0x524449`. Initialization
errors are logged and the launcher leaves unrecognized or newer databases in place.

Schema v6 adds `mod_side_test_run` and `mod_side_history`. Each successful join test writes its
tested Mod list in one transaction, independent of publication or draft expiry. A history write
failure is reported separately from the test result.

Schema v8 adds local_account, local_account_state and local_account_import. The launcher imports
the old local_credentials.json once for the production environment and verifies the saved rows
before removing the file. Keep data.db and its SQLite journals private.

Older launchers that require schema v5 reject v8. Before testing a downgrade, use an isolated
`RDI_DATA_DIR` with a pre-upgrade copy. The updater does not roll back player data.
Keep `protocol/fixtures/data_v5.db` unchanged for migration tests. Add future migrations to
`src/data_db/` and append them to `MIGRATIONS` in version order.

### Creating a host through MCP

For V1 modpacks, call `host_query(action="creation_options")` with the exact
`modpack_id` and published `version`. Both this query and `host_create` default to
`host_type="cloud"` for Minecraft 1.20.1 Forge/Fabric and 1.21.1 NeoForge.
Confirm the settings and at least one invite with the player. Verify each QQ
number with `player_get`, pass `friend_qqs` to `host_create`, then check
`host_query(action="list")` for readiness.

Use `host_type="dm"` only when the player explicitly requests DM or hosting on
their own computer. On 1.21.1 NeoForge, the player runs `/rdi host create` in
their single-player world. Keep the same host type throughout the workflow.
Report errors without switching types. Modpack V2 does not support cloud hosts.

### DM host visibility and sync marks

`host_query(action="list")` shows owned and invited hosts. Use
`scope="public"` for public DM hosts or `scope="directory"` for all DM hosts.
Pass `next_before` as `before` for the next page. Private hosts appear grey
and disabled for uninvited players. Their directory entries have role `locked`
and expose only the host ID, name and access flags. A guest can play and
take over a public save without joining the member list.

New DM hosts are private. The creator and configured DM system admins have
the effective `owner` role. The actual creator stays listed as `owner_id`.
Players with the owner role can use
`host_manage(action="set_public", host_id=..., is_public=true)` while the host
is offline and idle. Confirm this with the player first. Any signed-in player
can download and edit a public save. Setting `is_public=false` restricts future
access to the creator, invited members and DM system admins. Downloaded copies remain.

Players with the owner role can inspect registrations with
`host_query(action="sync_chunk_list", host_id=...)`. Confirm the exact mark
before calling `host_manage(action="sync_chunk_remove", host_id=...,
expected_revision=..., dimension_id=..., chunk_x=..., chunk_z=...)`. Use chunk
coordinates and the returned revision. Recheck the list after a conflict.
Future edits to an unmarked chunk may be lost.

### Upload draft Mod sides

When a draft opens, the launcher looks for a successful join test with the same Minecraft
version, loader, platform, project ID, file ID and hash. Only the latest matching test from
each pack counts. New packs use their name until they have an ID. Server pack merges,
client overrides and sides declared by Fabric jars are excluded from local reuse.

The launcher sends remaining keys to the authenticated `POST /modpack/mod-sides` endpoint
in batches of up to 512. The request has `mcVer`, `modLoader` and a `mods` array. Each key
contains `platform` and either `projectId` or `slug`, with optional `fileId` and `hash`.
A hash requires a file ID. Project ID takes priority over slug. The response's `data[i]`
corresponds to `mods[i]`, including duplicate keys and null entries for misses.
The `file`, `project` and `slug` counts represent uploaded versions with status `OK`.
Each pack contributes its latest matching vote for each level.

Only unanimous exact file votes set a side automatically. Project and slug counts help
with review. Missing or conflicting results keep the initial side. The MCP tool
`modpack_upload_draft_get` summarizes reuse and accepts `mods=review` to list unresolved
entries with their sources and votes. Reuse never grants a passed test to a new draft.

### Environment

| Variable | Meaning |
|---|---|
| `RDI_PROTO_USR`, `RDI_PROTO_PWD` | Dev builds only: sign in with this account at once, before saved accounts. The release layout (`release-layout` feature) never reads them. Never commit them |
| `RDI_PROTO_SERVER` | API base URL override, for a local test master; it also turns off node switching and public nodes |
| `RDI_DM_SERVER` | Direct dm-master origin for authentication, profile and DM requests. Defaults to `https://rdi.calebxzhou.cn:15566` in production. Local tests can use an HTTP loopback origin. |
| `RDI_DATA_DIR` | Launcher data directory; defaults to the install folder in the release layout and to `client/launcher/run` in dev builds |
| `WGPU_BACKEND` | Overrides the forced DX12 backend on Windows (`vulkan`, `gl`), for comparisons only |
| `WGPU_DX12_COMPILER` | `fxc` or `dxc` overrides the default shader compiler (the `dxcompiler.dll` beside the exe, then FXC), for comparisons only |

### Flags

| Flag | Meaning |
|---|---|
| `--gallery` | Start the U3 shared-component gallery without an account; Home opens the real menu if credentials are supplied |
| `--show-others`, `--all-playable` | Legacy flags accepted for benchmark script compatibility. Open 房间列表 from the title bar to browse all rooms. |
| `--solid-window` | Opaque window instead of a transparent one |
| `--scale <f>` | Override the DPI scale factor (0.5–4) |
| `--renderer <name>` | Slint renderer, default `femtovg-wgpu` (DX12 on Windows); `software` runs without the parade, for memory comparison only |
| `--background parade` | Milk-white (`#F7F3E8`) with players currently online in rooms running along the bottom. Default background. |
| `--no-scene` | Plain window color without the player parade (paired memory/startup comparison) |
| `--gpu-setup=manual\|automatic` | Who creates the GPU device: the app (default) or Slint, for startup comparison |
| `--no-glass` | Old name of `--no-scene`, kept for measurement scripts; the glass pass was removed on 2026-11-28 |
| `--log <filter>` | `tracing` filter, default `info` (e.g. `info,rdi_launcher=debug`) |

## Assets

- `assets/` contains the launcher resources, fonts, and bundled player skin.
- The window starts with its plain milk-white color; the parade strip appears once its worker is ready.

## Layout

- `ui/*.slint` — window, title bar, home tab bar and screens.
- `ui/components/*.slint` — reusable buttons, fields, tiles, grids, player heads and other shared UI.
- `src/navigation.rs`, `src/shell.rs` — back stack and shared window state.
- `src/packs.rs`, `ui/packs.slint` — local import, installed packs, advanced
  options, account-choice dialog, tasks and console.
- `src/gallery.rs`, `ui/gallery.slint` — deterministic component fixtures and
  interactive review; gallery console/tasks intentionally keep their samples.
- `src/http.rs` owns the two shared HTTP clients. Use `api()` for login, authenticated requests and DM, and `public()` for downloads, images and updates. Both follow the launcher proxy settings. Saving a proxy change replaces both pools together. In-flight requests retain their connections.
- `src/api` — direct Rust login/server requests, envelope handling and typed DTOs. `src/hosts.rs` — paging/merge/filter and grid constants.
- `src/images.rs` — icon download/decode/resize, player heads. `src/app.rs` — state, jobs, Slint wiring.
- Panels, tiles, the tab bar and the home shortcuts are plain Slint (`GlassSurface`, `HostTile`,
  `GlassButton { surface: true }`): translucent fills, a faint rim (`Theme.rim`) and drop shadows on
  tiles. Until 2026-11-28 a wgpu glass pass (`crates/rdi-renderer/src/glass`, see git history) drew
  them as frosted glass; on the flat milk-white background the frost showed nothing. Removing it moved
  the first frame ~260ms earlier (median of 9) and cut GPU memory in use from 122 to 63MiB.
- `src/gpu_setup.rs` — the GPU device; 4-8MiB suballocation blocks, so window-sized textures get heaps
  of their own and resizing the window gives their memory back.
- `crates/rdi-renderer/src/scene` — golden-valley P4a: accepted deterministic terrain/forest/village/grass, source
  textures and2048² shadows, clear sky/sun, fancy clouds and planar water/reflection. Adds64³ R8
  valley-fog noise,640×360 march, bilateral HDR composition, linear mip chain, bloom atlas and
  final tonemap/saturation. Includes the account player with idle arm/head/cape motion in both
  main/reflection passes; crowd remains P4b. The worker starts after the first static
  frame; output remains1280×720, with no runtime CPU readback or per-frame target allocation.
- `crates/rdi-renderer/src/parade.rs` — a strip along the bottom edge (`parade-height`) with a single looping queue,
  shared classic/slim/legacy meshes. It uses the existing `/player/unique-skin-list` response
  (currently capped at50distinct skins by the server). Players are84logical pixels tall,112pixels
  apart and walk at28pixels/second, with their feet8pixels above the bottom. It uses the existing
  inactive/menu pause and GPU completion policy. Its startup/error fallback is the same milk-white.
  While a game runs, the window is minimized or a page covers the strip, its textures are dropped
  (`release_targets`) and created again with the next live frame.
- Mesh generation preserves placements, seeds, colors, UVs, AO and sway constants. It rounds only emitted
  positions to1/16, validates non-zero/same-sign part offsets, part extents, face area/winding, and
  uploads one mesh shared by the shadow bake and main pass. The24B local fixed-point packer stays strict.
- `examples/scene_preview.rs` — Windows/DX12 captures at0/15/45, shadow-depth PNG and paced timings:
  `cargo run --release -p rdi-renderer --example scene_preview -- evidence/bg-port/p4a/preview 0 15 45`.
- `examples/p1_mesh_report.rs` — count, strict codec and displacement audit without account/network access.
  `examples/p1_precision_audit.rs` retains the original off-grid source examples that motivated approval.
- `examples/baseline.rs` — empty Slint window for measuring the renderer/driver floor:
  `cargo run --release --example baseline -- femtovg-wgpu` (or `software`; set `WGPU_BACKEND=dx12`).
- `release.sh` — unified WSL release entry (`prepare`, `test`, `publish`, `rollback`, `cleanup`). See [N3-RUNBOOK.md](N3-RUNBOOK.md) for rdi6 builds, the local fallback and native Actions tests.
- `release.py` and `tools/release/` — Python standard library release orchestration. Run offline tests with `python3 -B -m unittest discover -s tools/tests`.
- `tools/ci/` — the macOS and Linux CI
  checks of `.github/workflows/launcher-platforms.yml` (`UNIX-CI-PLAN.md`): `ui_smoke.py` drives the window
  through Slint MCP against a local stub server, `sample_pack.py` and `packs/` feed the game join test.
  `evidence/` — local, git-ignored output (scene captures, gallery log exports); created when needed.

See `REPORT.md` for results and `PROGRESS.md` for the work log.

## 开发环境的游戏运行库

先按[媒体库构建说明](../../common/media-rs/README.md)生成目标平台的`rdi-media-<平台>.jar`。在`client/launcher`运行以下命令，默认选择当前平台。

```sh
cargo run --locked -p rdi-release -- runtime
```

可传`--platform windows-x64|linux-x64|macos-arm64`指定平台，`--media-dir`指定媒体JAR所在目录。发布工具用curl从Maven Central下载对应平台的zstd-jni，每次复用前校验固定的SHA-256。默认缓存目录为`target/zstd-cache`，可传`--cache`更改。导出前会检查媒体包中的动态库名称、大小和完整性。

开发版读取`client/launcher/target/game-runtime`。自定义`--out`时将`RDI_GAME_RUNTIME_DIR`指向同一目录。只有清单列出的两个JAR参与打包。发布包继续使用 `runtime/game-runtime`。

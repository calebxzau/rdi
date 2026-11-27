# rdi-slint-proto

The Rust + Slint launcher, which replaces the Compose launcher. It is built with Cargo, outside Gradle; releases are
made with `tools/release-pack.ps1` (`J6-PLAN.md`).

## Build and run (Windows, MSVC toolchain)

```powershell
cd C:\Users\calebxzhou\Documents\coding\rdi5\client\slint-proto
cargo build --release
$env:RDI_PROTO_USR = '<account>'
$env:RDI_PROTO_PWD = '<password>'
.\target\release\rdi-slint-proto.exe
```

From WSL, wrap the same commands in `pwsh.exe -NoProfile -Command "..."`; don't build against `/mnt/c` with the
WSL toolchain.

Without both account variables (always in the release layout), the launcher opens the login page and uses saved-account
prefill/auto-login settings. Rust reads saved passwords from the Compose-compatible account file; they never reach Slint properties.

### Environment

| Variable | Meaning |
|---|---|
| `RDI_PROTO_USR`, `RDI_PROTO_PWD` | Dev builds only: sign in with this account at once, before saved accounts. The release layout (`release-layout` feature) never reads them. Never commit them |
| `RDI_PROTO_SERVER` | API base URL override, for a local test master; it also turns off node switching and public nodes |
| `RDI_DATA_DIR` | Launcher data directory; defaults to the install folder in the release layout and to `client/ui/run` in dev builds |
| `WGPU_BACKEND` | Overrides the forced DX12 backend on Windows (`vulkan`, `gl`), for comparisons only |
| `WGPU_DX12_COMPILER` | `fxc` or `dxc` overrides the default shader compiler (the `dxcompiler.dll` beside the exe, then FXC), for comparisons only |

### Flags

| Flag | Meaning |
|---|---|
| `--gallery` | Start the U3 shared-component gallery without an account; Home opens the real menu if credentials are supplied |
| `--show-others`, `--all-playable` | Legacy flags accepted for benchmark script compatibility. Open 房间列表 from the title bar to browse all rooms. |
| `--solid-window` | Opaque window instead of a transparent one |
| `--scale <f>` | Override the DPI scale factor (0.5–4) |
| `--renderer <name>` | Slint renderer, default `femtovg-wgpu` (DX12 on Windows); `software` runs without glass, for memory comparison only |
| `--background parade` | Milk-white (`#F7F3E8`) with players currently online in rooms running along the bottom. Default background. |
| `--no-scene` | Use the plain window color with glass effects (paired memory/startup comparison) |
| `--gpu-setup=manual\|automatic` | Who creates the GPU device: the app (default) or Slint, for startup comparison |
| `--no-glass` | Skip the glass/background pass, to measure the renderer with real content only |
| `--log <filter>` | `tracing` filter, default `info` (e.g. `info,rdi_slint_proto=debug`) |

## Assets

- `assets/` contains the launcher resources, fonts, and bundled player skin.
- The glass renderer starts with a plain window color and uses the selected scene once it is ready.

## Layout

- `ui/*.slint` — window, title bar, home tab bar and screens.
- `ui/components/*.slint` — reusable buttons, fields, tiles, grids, player heads and other shared UI.
- `src/navigation.rs`, `src/shell.rs` — back stack, shared window state and layout-to-glass bridge.
- `src/packs.rs`, `ui/packs.slint` — local import, installed packs, advanced
  options, account-choice dialog, tasks and console.
- `src/gallery.rs`, `ui/gallery.slint` — deterministic component fixtures and
  interactive review; gallery console/tasks intentionally keep their samples.
- `src/api` — direct Rust login/server requests, proxy policy, envelope handling and typed DTOs. `src/hosts.rs` — paging/merge/filter and grid constants.
- `src/images.rs` — icon download/decode/resize, player heads. `src/app.rs` — state, jobs, Slint wiring.
- `crates/rdi-renderer/src/glass` — wgpu pass run before Slint renders each frame. It draws the cover-cropped background and all
  glass into one texture that Slint shows behind the UI (`backdrop` in `app.slint`). WGSL ports:
  `grid.wgsl` (`GLASS_TILE_GRID_SKSL`), `pill.wgsl` + `liquid.wgsl` (`LIQUID_GLASS_SKSL`, selected tab),
  `haze.wgsl` + `rim.wgsl` (Haze glass for the tab bar and buttons). Blurs are computed in background image
  space. `cargo test` validates every shader with naga and checks the Rust uniform layouts against them.
  The earlier OpenGL version is archived under `DEL/20261030-slint-proto-gl-to-wgpu/`.
- `crates/rdi-renderer/src/scene` — golden-valley P4a: accepted deterministic terrain/forest/village/grass, source
  textures and2048² shadows, clear sky/sun, fancy clouds and planar water/reflection. Adds64³ R8
  valley-fog noise,640×360 march, bilateral HDR composition, linear mip chain, bloom atlas and
  final tonemap/saturation. Includes the account player with idle arm/head/cape motion in both
  main/reflection passes; crowd remains P4b. The worker starts after the first static
  frame; output remains1280×720, with no runtime CPU readback or per-frame target allocation.
- `crates/rdi-renderer/src/parade.rs` — a separate, window-sized background with a single looping queue,
  shared classic/slim/legacy meshes. It uses the existing `/player/unique-skin-list` response
  (currently capped at50distinct skins by the server). Players are84logical pixels tall,112pixels
  apart and walk at28pixels/second, with their feet8pixels above the bottom. It uses the existing
  inactive/menu pause and GPU completion policy. Its startup/error fallback is the same milk-white.
- Mesh generation preserves placements, seeds, colors, UVs, AO and sway constants. It rounds only emitted
  positions to1/16, validates non-zero/same-sign part offsets, part extents, face area/winding, and
  uploads one mesh shared by the shadow bake and main pass. The24B local fixed-point packer stays strict.
- Live glass shares half/quarter downsample targets; its existing pause/fallback policy is preserved.
- `examples/scene_preview.rs` — Windows/DX12 captures at0/15/45, shadow-depth PNG and paced timings:
  `cargo run --release -p rdi-renderer --example scene_preview -- evidence/bg-port/p4a/preview 0 15 45`.
- `examples/p1_mesh_report.rs` — count, strict codec and displacement audit without account/network access.
  `examples/p1_precision_audit.rs` retains the original off-grid source examples that motivated approval.
- `examples/baseline.rs` — empty Slint window for measuring the renderer/driver floor:
  `cargo run --release --example baseline -- femtovg-wgpu` (or `software`; set `WGPU_BACKEND=dx12`).
- `tools/release-pack.ps1` — installer and update files (`J6-PLAN.md`). `tools/u1-platform-window.py` — the
  CI window smoke check (`.github/workflows/slint-proto-platforms.yml`). `evidence/` — local, git-ignored output
  (the CI checks, scene captures, gallery log exports); created when needed.

See `REPORT.md` for results and `PROGRESS.md` for the work log.

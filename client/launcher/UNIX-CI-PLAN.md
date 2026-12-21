# Unix CI plan: macOS and Linux launcher and game tests on GitHub Actions

Written 2026-12-08 for an agent with no prior context. The owner reviews this plan before any
code changes, and again at gate GCI.

**Owner decision (2026-12-08):** GitHub Actions replaces real Mac and real-GPU Linux machines for
the U5 item "Real-Mac and real-GPU Linux tests, including IME and game launch"
(`UI-PORT-PLAN.md` section 8). What CI cannot show (IME, real drivers) is checked by a Mac or
Linux player after release, not before.

This plan covers testing only. Getting the Slint launcher to Mac and Linux players (packaging,
`rdi.sh`, updates) is not designed yet (`J6-PLAN.md` leaves it out) and is a separate plan. None
of this blocks the Windows switch.

## 1. Code facts (checked 2026-12-08)

- **Workflow** `.github/workflows/launcher-platforms.yml` runs on `macos-15` and `ubuntu-24.04`:
  adapter probe, `cargo test --workspace`, `scene_preview`, a release build, and a window check
  through `tools/u1-platform-window.py` (`--ui-proof`, 20 s, OS screenshot). The window step is
  `continue-on-error`. A `mac-fallback` job retries on `macos-14` only when `macos-15` has no
  adapter. Outputs go to `evidence/ui-port/u1/platform/`, uploaded as `slint-proof-<os>`.
- **Run 46884011600 (2026-12-02)**, from its artifacts:
  - `macos-15`: Metal adapter "Apple Paravirtual device"; the window lived 20 s and the screenshot
    shows the `--ui-proof` screen with correct Chinese text. Close via `osascript` failed
    (exit 1); the process was terminated.
  - `ubuntu-24.04`: only llvmpipe (`device_type: Cpu`). The launcher exits at once:
    "WGPU 30.x rendering was required but no GPU-backed WGPU adapter is available ... Set
    SLINT_WGPU_CPU=1 to allow CPU adapters." The run still shows green.
  - Tests: 555 passed, 11 ignored in the launcher crate on both platforms.
- **The window script is stale:** it closes the window by the title `RDI Slint Prototype`; the
  title is now `RDI {version}` (`src/main.rs`). It does not set `RDI_DATA_DIR`, so the launcher
  uses the dev folder `client/ui/run`.
- **Without an account** only the login screen (with 注册 and 忘记密码) and `--ui-proof` are
  reachable. The menu needs a signed-in session (`ui/app.slint`: `menu` is visible only when
  `!root.login-visible`). `--gallery` also shows the login screen without an account.
- **Slint MCP works in compiled builds:** feature `slint/mcp` plus the env var `SLINT_MCP_PORT`
  (`i-slint-backend-testing-1.19.1/mcp_server.rs`). Tools: `list_windows`,
  `get_element_tree`, `find_elements_by_id`, `get_element_properties`, `click_element`,
  `set_element_value`, `dispatch_key_event`, `scroll_element`, `take_screenshot` (Slint renders
  the window to PNG itself, so no OS screenshot tool is needed). `cargo preview-run` uses the
  same feature together with live preview.
- **Game test without an account:** the ignored test `upload::tester_tests::real_join_test`
  reads a modpack (`RDI_UPLOAD_SAMPLE`), installs Minecraft and the loader, starts a local
  dedicated server and a real client through `play::room::RoomDeps`, and passes when the client
  joins and answers the chat code (30 s stay, code every 5 s). Env: `RDI_JOIN_SIDES`,
  `RDI_JOIN_EXPECT`, `RDI_JOIN_KEEP` (copies the logs). It hardcodes `prefer_mirror: true`
  (BMCLAPI) in two places. The client heap is 8 GiB (`tester.rs` `CLIENT_MEMORY_MB`).
- **Java:** `java_runtime::start` finds a JDK through `JAVA_HOME`, `JDK_HOME` and `PATH` on Unix.
  Mac and Linux players install JDK 25 themselves (`client/ui/nix-port.md`), so CI uses
  `actions/setup-java` (Temurin 25).
- **Game-runtime jars:** room games, and so the join test, load them from
  `RDI_GAME_RUNTIME_DIR`, else `client/ui/ui-service/build/game-runtime`, written by
  `:ui-service:gameRuntime` (Kotlin, zstd-jni, mediaproc and Forgeguard jars). `client/ui`
  Gradle already runs on `macos-15` and `ubuntu-24.04` in `mediaproc-tests.yml` with
  `-Prdi.targetPlatform=<platform>`. Not checked yet: whether `gameRuntime` follows that
  property.
- **Linux floor:** glibc 2.35 (FFmpeg natives, `nix-port.md`). A binary built on
  `ubuntu-24.04` probably needs glibc 2.39; not checked yet.
- **Mac OpenGL:** on NoMac (a Mac VM with no GPU) GLFW failed with "NSGL: Failed to find a
  suitable pixel format", because it asks for an accelerated format. Whether the GitHub
  paravirtual device passes this is unknown.
- **Loader versions used by the project:** Forge 1.20.1-47.4.13 (`client/mc/1.20.1-forge`),
  NeoForge 21.1.250 (`client/mc/1.21.1-neoforge`).
- The repository is public, so standard GitHub-hosted runners cost nothing. The current macOS
  job takes about 28 minutes.

## 2. Scope

In:

- The launcher window on macOS (Metal), Linux X11 and Linux Wayland: start, the login screen,
  its error path, dialogs, title bar window actions, close.
- The Linux binary's glibc floor.
- A real 1.20.1 Forge and 1.21.1 NeoForge client on macOS and Linux X11: install, launch, join a
  local server.

Out, and why:

| Not covered | Reason |
|---|---|
| Chinese IME | Cannot be automated; a player checks it after release |
| Real GPU drivers, HiDPI, transparency on real compositors, performance | Runners have a paravirtual or software GPU at 1024x768 |
| Screens after sign-in | Needs an account (decision D1) |
| Room games through the RDI proxy | Needs an account and a production room |
| Gatekeeper and quarantine | CI-built files carry no quarantine flag; belongs to the packaging plan |
| Packaging and updates on Mac and Linux | Not designed yet |

## 3. Decisions for the owner

**Owner, 2026-12-08: all four as recommended** (D1 a, D2 a, D3 a, D4 a).

**D2 updated 2026-12-21.** In GitHub Actions, choose **Launcher platforms** or
**Unix launcher migration**, select **Run workflow** and enable the game join tests
to run Forge and NeoForge against a local host. Both workflows leave `game` unchecked
by default. Pushes and scheduled runs skip game joins. Migration runs manually.

| # | Question | Options | Recommendation |
|---|---|---|---|
| D1 | Screens after sign-in | (a) not in CI; (b) a small fake master in CI that serves sign-in and empty lists (about 1-2 days, drifts from the real API); (c) a production test account in GitHub secrets (breaks the "no credentials in CI" rule) | **(a)**: those screens are the same Slint code on every platform and Windows covers them; the platform-specific parts are the window, GPU, fonts, files and the game, which this plan tests |
| D2 | When the game job runs | Manual opt-in via `game` | **Manual only** |
| D3 | Game test pack | (a) loader only, no mods; (b) plus one common mod per loader | **(a)**: the platform risk is in install, natives, Java and GLFW, not in mods |
| D4 | Linux versions | (a) build in an `ubuntu:22.04` container, run the window job on 22.04 and 24.04; (b) 24.04 only | **(a)**: 22.04 is the glibc 2.35 floor |

## 4. Design

### Jobs in `launcher-platforms.yml`

1. **`build`** (matrix):
   - `macos-15`: `cargo build --release -p rdi-launcher --features slint/mcp`.
   - Linux: the same inside an `ubuntu:22.04` container. Then fail when
     `objdump -T` lists a `GLIBC_` version above 2.35.
   - Both run `cargo test --workspace` as today and upload the binary.
   - The binary carries `slint/mcp` and is not the shipped build. MCP only starts when
     `SLINT_MCP_PORT` is set. Use one build per platform; a second build without the feature
     doubles the time for no gain.
2. **`window`** (matrix): `macos-15`, `ubuntu-22.04` (Xvfb), `ubuntu-24.04` (Xvfb),
   `ubuntu-24.04` (headless Weston, Wayland). Linux sets `SLINT_WGPU_CPU=1` (see section 7).
   Runs `tools/ci/ui_smoke.py`, which is described below. Without `continue-on-error`.
3. **`game-runtime`** (`ubuntu-24.04`, JDK 25): `:ui-service:gameRuntime` once per target
   platform, uploaded as artifacts. If the task ignores `rdi.targetPlatform`, run it on each OS
   instead.
4. **`game`** (matrix `macos-15`, `ubuntu-24.04` under Xvfb; trigger per D2): JDK 25, the
   game-runtime artifact via `RDI_GAME_RUNTIME_DIR`, sample packs built by
   `tools/ci/sample_pack.py` from committed `manifest.json` fixtures (CurseForge format, Forge
   47.4.13 and NeoForge 21.1.250, no mods). Runs
   `cargo test --release real_join_test -- --ignored --exact` once per pack, with
   `RDI_DATA_DIR` in the runner temp folder and `RDI_JOIN_KEEP` pointing at the artifact folder.
   Timeout 60 min.

The `mac-fallback` job goes: `macos-15` has had an adapter since U1.

### `tools/ci/ui_smoke.py` (Python 3 standard library only)

1. Start a stub server on `127.0.0.1` that answers every request with the usual
   `{code,msg,data}` envelope: 401 for sign-in, 404 for everything else. The launcher runs with
   `RDI_PROTO_SERVER` pointing at it, so CI never touches production. The failed update check
   at start must not block the window, as J6c requires.
2. Start the launcher with a fresh `RDI_DATA_DIR`, `SLINT_MCP_PORT`, `--log debug`; wait for
   the MCP port.
3. Through MCP, saving a `take_screenshot` after each step:
   - login screen present;
   - fill the account and password fields, submit, and read the error text through
     `get_element_properties`;
   - open and close 注册 (Escape is sent as a raw POST, see the `slint-mcp-testing` note) and
     忘记密码;
   - title bar minimize, maximize, restore;
   - close through the title bar. Pass when the process exits with code 0 within 10 s.
4. Second run with `--ui-proof`: scroll the list and open and close the dialog.
5. A second launcher on the same data folder while the first runs: record what happens (the
   `launcher.lock` path in `src/startup.rs`). Recorded only; not a pass criterion.
6. The log must contain no `ERROR` and no panic, except lines on an allow list kept in the
   script (for example the stub's 404 on the update check), each entry with a reason.
7. Write `result.json` (one entry per check: pass, fail or not verified) and upload the
   screenshots, the log and `result.json`.

Element ids come from `get_element_tree` on Windows first (`cargo preview-run`), so the script
uses ids, not coordinates. Check `accessibleLabel` before a click.

### Small code changes outside CI

- `real_join_test`: read `RDI_PREFER_MIRROR` (default `true`, so local runs do not change);
  CI sets `0`, because BMCLAPI is far from GitHub runners.
- Remove `tools/u1-platform-window.py` and the `evidence/ui-port/u1/platform` paths (the
  `evidence/` folder was deleted 2026-11-27). Outputs go to `target/ci-out/`.

No other launcher behaviour changes in this plan. A bug found on Mac or Linux is reported at the
gate with a proposed fix, not fixed in passing.

## 5. Steps

- **S0, local checks (no push).**
  1. Run `:ui-service:gameRuntime -Prdi.targetPlatform=macos-arm64` and `linux-x64` on
     Windows and diff the manifests with the Windows one.
  2. On Windows, pass `real_join_test` with the mod-free Forge and NeoForge fixtures. If a
     mod-free pack cannot pass (for example, nothing answers the chat code), stop and report.
  3. Build with `slint/mcp`, run `ui_smoke.py` against the Windows build, and collect the
     element ids.
  4. Optional: run the Linux smoke test in WSL (WSLg has X11 and Wayland). Results there are
     only a hint, because WSL is not a runner.
- **S1, window job.** Rewrite the workflow (build, window), push after the owner approves, and
  read the run. Fix the script, not the product, until the checks report real results.
- **S2, game jobs.** Add `game-runtime` and `game`; trigger them by hand; read the run.
  - If macOS fails with the NSGL pixel format error, stop and report the options: a GLFW shim
    on CI only (does not show what players get), Linux-only game tests, or ask a Mac player.
  - If memory runs out on the 7 GB macOS runner, lower the client heap through an env var on
    the test only.
- **S3, gate GCI.** Write `ci-summary.md` next to this plan: the table from section 6 with links
  to the run and artifacts, timings, and what stays unverified. Then update the U5 line in
  `UI-PORT-PLAN.md`.

## 6. Pass criteria (gate GCI)

Each cell is pass, fail or not verified, with the run link.

| # | Check | macos-15 | 22.04 X11 | 24.04 X11 | 24.04 Wayland |
|---|---|---|---|---|---|
| 1 | Build and workspace tests | x | x (container) | | |
| 2 | Linux binary needs glibc ≤ 2.35 | | x | | |
| 3 | Window starts, login screen screenshot readable, Chinese text correct | x | x | x | x |
| 4 | Sign-in error path against the stub | x | x | x | x |
| 5 | 注册 and 忘记密码 open and close | x | x | x | x |
| 6 | `--ui-proof` list scroll and dialog | x | x | x | x |
| 7 | Minimize, maximize, restore; close exits with 0 | x | x | x | x |
| 8 | No unexpected `ERROR` or panic in the log | x | x | x | x |
| 9 | 1.20.1 Forge join test passes | x | | x | |
| 10 | 1.21.1 NeoForge join test passes | x | | x | |

Item 3 is judged by eye from the screenshots at the gate; the rest is automatic.

## 7. Related finding to decide separately

`SLINT_WGPU_CPU=1` is a CI setting. A real Linux player whose machine only offers a CPU adapter
(no GPU driver), or a Windows machine whose only DX12 adapter is WARP, gets the same startup
failure today, and the launcher has no fallback to Slint's software renderer. That is a product
decision for the switch (see the 2026-12-08 readiness check), not part of this plan.

## 8. Rules

- Never put account credentials in CI. Never let CI reach the production server; the stub covers
  every call.
- Every push needs the owner's approval. The repository is public: scan the outgoing diff for
  credentials and personal details first.
- Workflow logs are public; the launcher log in CI holds no secrets because there is no account.

## 9. Progress

- 2026-12-08 S0:
  - S0.1 answered from the code, no Gradle run: `GameRuntimeExport.kt` takes the media natives
    from `FfmpegNativePlatform.current` (the OS running Gradle), so each OS writes its own
    `game-runtime` in the `game` job. Linux local proxy builds already use
    `x86_64-unknown-linux-gnu.2.35` (`client/gradle/target-platform.gradle.kts`).
  - S0.2 Windows, fresh data folder, mirror on: Forge 1.20.1 mod-free pack **passed** (525 s,
    codes answered by vanilla chat logging, slowest 73 ms). NeoForge 1.21.1: the first run failed
    only because the monitors were off (`glfwGetPrimaryMonitor failed`, NeoForge early display);
    the rerun with a monitor on **passed** (65 s on the already-installed data folder, slowest
    code 79 ms). The server logs one `Connection reset` ERROR when the test closes the client;
    that is expected. The game job needs a display on every runner (Xvfb on Linux), as planned.
  - S0.3 `ui_smoke.py` against a Windows `--profile preview --features slint/mcp` build in
    `target/ci`: **10/10 pass**. Needs `SLINT_EMIT_DEBUG_INFO=1` at build time (without it Slint
    MCP returns the root element only; now set in the workflow env). Text fields are found by id
    `TextField::edit`, because a hidden read-only `AppWindow::mcp-clip` TextInput comes first by
    role. 忘记密码 is a page closed with 返回, 注册 a dialog closed with Escape. Only
    `POST /player/login` reached the stub; no other hosts in the logs.
  - Workflow rewritten (not pushed): jobs `build-linux` (ubuntu:22.04 container, glibc check),
    `build-macos`, `window` (4 targets), `game` (manual, weekly). The old adapter probe,
    `scene_preview` and `mac-fallback` steps are gone: the scene background is no longer used, the
    parade renders on the login screen in the window job. `tools/u1-platform-window.py` removed.
  - Side check for the readiness review, not part of GCI: FXC/DXC A/B on Windows (same preview
    exe with and without `dxcompiler.dll`, fresh data folder, closed local server port, 5 rounds,
    kit `scripts/dxc-ab.ps1`). Medians of rounds 2-5: first frame DXC 526 ms vs FXC 1107 ms
    (round 1 cold: 579 vs 1536); device creation about 170 ms on both; private memory about 215 MB on
    both, working set DXC +7 MB (137 vs 130). No ERROR or WARN in either log. The log confirms
    `compiler="dxc"` and `compiler="fxc"` per arm.
  - **S0 done.** Next: S1, push the rewritten workflow after the owner approves.
- 2026-12-08 S1, first run [48015654666](https://github.com/calebxzau/rdi/actions/runs/48015654666)
  (push of b1803670):
  - `build-linux` pass (17 min): newest glibc symbol 2.35; 650 tests pass, 11 ignored.
    `build-macos` pass (27 min): 650 pass, 11 ignored.
  - `window` 22.04 X11, 24.04 X11 and 24.04 Wayland green, macOS red. Screenshots: Chinese text
    correct on all four; the stub saw only `POST /player/login`.
  - The run exposed four script faults, none in the launcher:
    1. The ERROR check never matched: tracing colours the level (`\x1b[31mERROR`), so `\bERROR`
       has no word boundary. With colours stripped, X11, macOS and Windows logs are clean; Wayland
       has two winit lines `XDG Settings Portal did not return response in time` (headless Weston
       has no xdg-desktop-portal). They are now on the allow list. The old `(?i)update` entry
       matched nothing (dev builds do no update check) and would have hidden any line with that
       word; removed.
    2. `--ui-proof` dialog open and close (section 6 row 6) was missing; added. Slint MCP leaves
       out invisible elements, so `确定` disappearing proves the dialog closed.
    3. macOS: 最大化 works (the log shows the window resized to the 1024x684 visible frame and
       back to 1280x653), but Slint MCP reports `isMaximized` false. Maximize and restore are now
       judged by the window size.
    4. Windows with a real monitor: clicking 关闭 on a minimized window never reaches the button
       (S0 passed only because the monitors were off). Minimize moved to the end of the
       `--ui-proof` run; close now runs on a normal window, as a player would use it.
  - Fixed script: 12/12 pass on Windows (`target/ci` preview build, monitors on).
  - Observation for the gate, not a fix: on a Linux desktop without xdg-desktop-portal, winit
    waits 2 x 100 ms at window creation.
- 2026-12-08 S1 second run [48024267172](https://github.com/calebxzau/rdi/actions/runs/48024267172):
  all four window targets pass. Both game jobs failed before the game:
  `:ui-service:gameRuntime` pulled `:local-proxy-natives:buildLocalProxy` (a Zig cross build the
  runners lack); the job now skips it, as game-runtime never ships that jar. **S1 done.**
- 2026-12-08 S2, run [48033154459](https://github.com/calebxzau/rdi/actions/runs/48033154459)
  (`game=true`): builds and all four window targets pass again.
  - Linux: Forge 1.20.1 and NeoForge 1.21.1 join tests pass (xvfb, Mesa llvmpipe).
  - macOS: everything up to the game window works (game and loader install, Java, natives, test
    server, ModLauncher), then GLFW stops at "NSGL: Failed to find a suitable pixel format" for
    every profile, as on NoMac: the VM has only the Apple Software Renderer and GLFW asks for an
    accelerated format. The test then waits out its 15 minutes per pack.
  - Stop rule hit; owner chose the CI-only shim (2026-12-08): `tools/ci/macos-swgl/swgl.c`, the
    NoMac agent rewritten (its source was lost with NoMac). It drops `NSOpenGLPFAAccelerated`,
    only in the JVM that starts with `-XstartOnFirstThread` (the client), loaded through
    `JDK_JAVA_OPTIONS` in the macOS game job. A pass then proves the game runs on macOS, not that
    a player's GPU opens the window; real Macs have hardware OpenGL.
  - The workflow gained a dispatch input `os` (all, macos, linux) and a `plan` job that builds
    the window and game matrices from it.

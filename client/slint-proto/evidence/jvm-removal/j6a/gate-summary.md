# GJ6a gate summary (2026-11-25)

J6a of `J6-PLAN.md`: release layout, single instance, old arguments, installer package.
Nothing is committed.

## Done

- `release-layout` cargo feature, turned on only by `tools/release-pack.ps1`: data folder =
  exe folder (as Compose), game runtime from `runtime/game-runtime`, `mod_catalog.db` from
  `runtime/`. Dev builds keep their paths; `RDI_DATA_DIR` / `RDI_GAME_RUNTIME_DIR` still win.
- Single instance per data folder: `<data>/launcher.lock` with `File::try_lock`. A second start
  shows 「RDI启动器已经在运行了。」 and exits 1. It does not bring the first window forward.
- Old `start.exe` arguments (`--debug`, `--app-logs`, `--no-update`, `--jvmArg=`) are accepted,
  logged and ignored.
- Found while implementing, all needed to ship:
  - Release Windows build is a GUI program; log in `logs/launcher.log` (one previous run kept
    as `launcher.1.log`), panics logged, fatal errors shown in a dialog.
  - Exe icon and version resource (`build.rs`, `embed-resource` 3.0.11, as the installer).
  - Window title `RDI <version>` in the release layout, as Compose (`RDI 6.7.15`); dev keeps
    `RDI Slint Prototype` because old measurement scripts in `tools/` look for it.
  - The dev release exe imports `VCRUNTIME140.dll`; the shipped one is built with
    `+crt-static` (only in `target/ship`) and imports no CRT DLL. The pack tool refuses a
    launcher that names `vcruntime140`.
- `crates/rdi-release` (`pack`): takes the jars the game runtime manifest names, assigns slots,
  writes `client.tar.zst` (zstd 19, window 2^27, checksum) with `runtime/installed.json`, then
  reads it back and checks every sha1. `client/installer/build.rs` takes another package through
  `RDI_INSTALLER_PACKAGE`; without it nothing changes, and the Compose package in
  `client/installer/assets` was not touched.
- Plan correction for J6b (in `J6-PLAN.md`): changed jars keep their file name inside a sha1
  folder instead of a new name, because JPMS module names come from file names.

## Numbers

| Item | Size |
|---|---:|
| Launcher exe (static CRT, all UI compiled in) | 56,423,424 |
| Package contents, 17 files | 105,694,213 |
| `client.tar.zst` (44.8s to compress) | 45,277,913 |
| `rdi-installer.exe` | 45,920,256 |
| Compose installer package today (`client/installer/assets/client.tar.zst`) | 97,503,608 |

The 43MB `target/release` exe is a `preview-run` build (UI interpreted at run time), so it is
not comparable with 56MB.

## Validation

- Windows `cargo test --bin rdi-slint-proto`: 463 passed, 10 ignored, 0 failed (14 new tests in
  `paths`, `config`, `startup`). `cargo test -p rdi-release`: 7 passed.
- `cargo clippy`: launcher dev and `release-layout`, and `rdi-release --all-targets`: no warnings.
- Smoke test of the packed launcher, extracted to `%TEMP%\rdi-j6a-smoke` and `rdi-j6a-smoke2`
  (left there for you to look at): starts with `--no-update --debug` (logged as ignored), log and
  data files in the exe folder, `compiler="dxc"`, first frame 1.04s, Java 25 found; a second
  start showed the dialog; both closed through `CloseMainWindow` (exit 0); title `RDI 6.7.15`.
  No `ERROR` in the logs.

## Not verified (owner checklist)

The installer itself (it is interactive), shortcuts and their icon, login and game launch from an
installed folder, installing over a Compose folder, a machine without the VC++ runtime.

## Owner result

2026-11-25: the owner installed through the Slint installer ("安装没问题了") and asked to commit
J6a. The remaining checklist items were not reported separately.

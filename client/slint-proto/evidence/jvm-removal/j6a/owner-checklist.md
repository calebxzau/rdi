# GJ6a owner checklist

Build: `client\slint-proto\tools\release-pack.ps1` (add `-SkipGameRuntime` to reuse the current
`client\ui\ui-service\build\game-runtime`). Output: `client\slint-proto\target\ship\out\`
(`rdi-installer.exe`, `client.tar.zst`). Nothing is committed.

Installing over a folder replaces its `start.exe` with the Slint launcher, and there is no way
back except the Compose installer. Use copies, not the folder you play from.

## Fresh install

- [ ] Run `rdi-installer.exe`, pick a new empty folder, Y for both shortcuts: 安装完成.
- [ ] Desktop and start menu shortcuts show the RDI icon.
- [ ] Double-click: the launcher opens with no console window; the taskbar says `RDI 6.7.15`.
- [ ] Log in; start a local pack (整合包) and a room game. The room game needs the runtime
      jars from `runtime\game-runtime`.
- [ ] Mod names in 模组 pages come from `runtime\mod_catalog.db` (Chinese names, not only
      platform names).
- [ ] Double-click again while it runs: 「RDI启动器已经在运行了。」, no second launcher.
- [ ] `logs\launcher.log` is in the install folder; after a second start the previous run is
      `logs\launcher.1.log`.

## Install over a Compose folder (a copy)

- [ ] Saved accounts, 设置 (`config.toml`), installed packs in 整合包, skins and DLC are all
      there.
- [ ] Compose's `lib\` is untouched; the Slint files are in `runtime\`.
- [ ] A shortcut or script that passes `--debug`, `--no-update` or `--jvmArg=...` still
      starts the launcher (the log says `Ignoring arguments of the old start.exe`).

## Review

- [ ] Diff review. New: `src/startup.rs`, `crates/rdi-release/`, `tools/release-pack.ps1`,
      `J6-PLAN.md`, this folder. Changed: `Cargo.toml`/`Cargo.lock`, `build.rs`,
      `src/main.rs`, `src/config.rs`, `src/paths.rs`, `src/play/runtime.rs`,
      `src/catalog/mod.rs`, `ui/app.slint`, `client/installer/build.rs`,
      `JVM-REMOVAL-PLAN.md`.

# Launcher

Follow the repository AGENTS.md. Paths below are relative to `client/launcher/`.

## Build and test

- Build and test `rdi-launcher` here with Windows Cargo through `pwsh.exe`.
- Build and check Linux and macOS targets on `rdi-build@rdi6`. Skip local cross-compilation.
  The release Actions workflow tests prebuilt artifacts.
- Windows runs `start.exe`. Linux and macOS run `start`.

## Files

- Assets and fonts live in `assets/`. Development data defaults to `run/`.
- Keep legacy data fixtures in `protocol/fixtures/` and retain migration scripts in `nix/`.

## Slint UI and MCP

- For icon-based actions, consider `CircleIconButton` (`ui/components/glass_button.slint`) before introducing another button style.
- Hover hints use `hint: "...";` (drawn by `HintLayer`), never Slint's `Tooltip`.
- Paged lists load the next page on scroll with `AutoLoad` (`ui/components/auto_load.slint`). No 加载更多 button. A retry button appears only after a failed page.
- Times in lists use `crate::human_time::relative_now` (昨天14:37, 3天前), phrased `{time}安装` / `{time}上传`. Detail views keep exact times.
- Test the UI through the `slint-ui` MCP with `cargo preview-run` or `cargo preview-ship` (aliases in `.cargo/config.toml`). Do not use native mouse or keyboard scripts.
- Launcher MCP tool names are `[namespace_]resource_action` in snake_case, verb last (`modpack_version_mod_add`).
- 启动器MCP工具返回给Agent的操作结果用短文本，扁平列表用紧凑表格，复杂配置用YAML。

## Releases

Production operations require explicit owner approval. Follow [N3-RUNBOOK.md](N3-RUNBOOK.md)
and the repository's rdi6 release restrictions. From WSL, use `./release.sh` for
`prepare`, `test`, `publish`, `rollback` and `cleanup`. By default `prepare` uses
`rdi-build@rdi6` for isolated compilation, packaging and delta generation.
For an explicit local Windows build, use `./release.sh prepare windows-x64 --builder local`. Windows-native
`rdi-release.exe` verifies candidates. Only `rdi-deploy` may perform production
release operations. `test --confirm` uploads candidates for native Actions tests.

[J6-PLAN.md](J6-PLAN.md) records the 2026-12-09 switch.

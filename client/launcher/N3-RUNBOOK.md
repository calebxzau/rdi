# N3 跨平台自动更新发布与恢复手册

本文记录 Slint 启动器三平台（`windows-x64`、`linux-x64`、`macos-arm64`）的准备、确认上传、指针回滚及本机恢复操作。

## 1. 一键准备（默认仅本地准备，不上传）

```powershell
# 准备三平台（Windows 本地构建，Linux/macOS 触发 launcher-release.yml 并自动下载校验）
.\client\launcher\tools\release-prepare.ps1 `
    -Platforms windows-x64,linux-x64,macos-arm64 `
    -SourceMirror "$HOME\Documents\rdi-release\launcher"

# 单平台准备或单平台重试（复用已有 GitHub Actions run）
.\client\launcher\tools\release-prepare.ps1 `
    -Platforms linux-x64 `
    -RunId <workflow-run-id> `
    -SourceMirror "$HOME\Documents\rdi-release\launcher"
```

- 候选镜像生成在隔离的 `client\launcher\target\release-stage\<timestamp>\candidate-mirror`，取消或失败重试不会污染正式本地镜像历史。
- 脚本校验每个平台产物的 `run ID`、`gitSha`、`platform`、`version`、归档 SHA-256 及 `rdi-release verify` 全量内容。

## 2. 确认后上传（需 owner 授权）

先确认目标 master 已部署支持三平台清单校验的 `LauncherReleaseStore`，再显式指定 `-Upload` 与 `-Server`：

```powershell
.\client\launcher\tools\release-prepare.ps1 `
    -Platforms windows-x64,linux-x64,macos-arm64 `
    -SourceMirror "$HOME\Documents\rdi-release\launcher" `
    -Upload `
    -Server '\\rdi6\rdi\master\client-libs\launcher' `
    -UpdaterSource "$HOME\Documents\rdi-release\updaters" `
    -UpdaterServer '\\rdi6\rdi\master\client-libs\updaters'
```

- 按顺序同步：`blobs/` 与 `patches/` → 选定平台的 `<version>.json` → 选定平台的 `latest.txt`。
- 未选平台的 `latest.txt` 保持不变并做前后哈希核对。
- 仅当包含 `windows-x64` 且主更新回读验证通过后，才同步旧 Windows 迁移用的 `/update/updater`。

## 3. 故障回退：暂停新分发 vs 已升级玩家的本机恢复

两者必须区分处理：

### 3.1 暂停新分发（服务端指针回滚）

阻止尚未升级的玩家继续拉取问题版本，并保持其他平台指针不动：

```powershell
.\client\launcher\tools\release-rollback.ps1 `
    -Server '\\rdi6\rdi\master\client-libs\launcher' `
    -Platform linux-x64 `
    -Version 6.8.5
```

若同时需要回退 Windows 旧版 Compose 迁移入口 `/update/updater`：

```powershell
.\client\launcher\tools\release-rollback.ps1 `
    -Server '\\rdi6\rdi\master\client-libs\launcher' `
    -Platform windows-x64 `
    -Version 6.8.5 `
    -UpdaterServer '\\rdi6\rdi\master\client-libs\updaters' `
    -UpdaterArchiveDir "$HOME\Documents\rdi-release\updaters\archive\<old-sha1>"
```

### 3.2 已升级玩家的本机恢复与自动回滚边界

- **进程可启动但未显示首帧**：新版本连续 3 次未显示主窗口时，第 3 次启动会在早期自动将 `start`（或 Windows 的 `start.exe` / `dxcompiler.dll`）与 `runtime/game-runtime/manifest.json` 回退到备份版本，校正 `runtime/installed.json` 并跳过失败版本。
- **自动回滚限制**：若系统连新版程序入口（`start` / `start.exe`）都无法执行（例如二进制损坏、架构不匹配、动态库缺失或被安全软件拦截），进程内启动计数器不会运行，**此情况无法自动回滚**。
- **本机手动恢复（保留玩家数据 `config.toml`、`data.db`、`mc/`、`logs/`）**：
  1. **从本机备份恢复**（安装目录下存在 `start.old` 或 `start.old-*`）：
     ```sh
     cd /path/to/rdi
     mv -f start.old start
     chmod 0755 start
     # 若存在旧版运行库清单备份，一并恢复
     [ -f runtime/game-runtime/manifest.json.prev ] && mv -f runtime/game-runtime/manifest.json.prev runtime/game-runtime/manifest.json
     rm -f runtime/.staging/ready.json runtime/update-pending.json
     ```
  2. **用对应平台便携包覆盖修复受管文件**：下载正确平台的 `rdi-<版本>-<平台>.tar.gz`，只覆盖安装目录中的 `start` 与 `runtime/`，不要删除安装目录下的 `config.toml`、`data.db`、`mc/` 与 `logs/`。

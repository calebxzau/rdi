# N3跨平台自动更新发布与恢复手册

在WSL中从`client/launcher`使用统一入口`./release.sh`执行准备、发布、回滚和清理。该入口转发给`python3 release.py`。WSL需要Python 3.11或以上，仅使用标准库。`tools/release/`负责Git核对、GitHub Actions调度、Windows构建和本地安装器归档。Windows原生`target/ship/release/rdi-release.exe`校验安装器及标准包，远端Linux x64的`rdi-release`执行发布、回滚和清理。

## 1. 日常准备候选包

默认在Windows的`Documents/rdi-release`下维护本地镜像（`launcher/`）、历史归档（`launcher-archive/`）、安装器归档（`installers/<版本>/`）与按版本和完整提交SHA隔离的暂存目录（`staging/<版本>/<完整SHA>/`）。准备阶段**不会连接或写入服务器**。

```bash
cd client/launcher
./release.sh --help

# 默认并行准备三平台(Windows本机构建 + Unix单次CI触发)
./release.sh prepare

# 仅准备Windows(不依赖gh或远端网络)
./release.sh prepare windows-x64

# 仅准备Unix单平台或双平台
./release.sh prepare linux-x64 macos-arm64

# 复用已有GitHub Actions run(不再次触发CI)
./release.sh prepare linux-x64 --run-id <run-id>
```

- 准备前会读取`client/launcher/Cargo.toml`的`[package].version`与当前`HEAD`完整SHA，检查构建输入（启动器、安装器、`client/launcher/assets/`、发布编排代码、共享Rust依赖、Rust运行库导出、许可证、工作流与打包脚本）无未提交改动。构建结束会再次核对`HEAD`与相关输入，防止产物归入旧提交。
- Windows媒体库在发布根目录的`build-cache/windows-x64/media/`下跨工作树共享，按源码、锁文件、原生构建脚本、平台和工具链信息匹配JAR。SHA-256校验通过后直接交给`rdi-release runtime`，缓存缺失或校验失败时重新构建。Linux和macOS继续使用CI缓存。Zstd平台JAR由发布工具从Maven Central获取并校验固定的SHA-256，Windows缓存位于同级的`zstd/`目录。
- 跨平台Mod slug对照表`assets/mod_slug_map.tsv.zst`内嵌于启动器，随启动器一同更新。新包无需`runtime/mod_catalog.db`。`rdi-release verify`和`extract`也可校验和解包带旧库的历史发行包。
- 触发Unix CI前会核对远端`origin/<当前分支>`与本地`HEAD`一致；不一致时直接停止对应Unix任务，**不会自动推送**。
- 新触发的CI只接受本次`request_id`匹配的run。旧工作流请显式指定`--run-id`，不会按创建时间猜测或二次触发。
- Windows与Unix并行执行，单平台失败不会取消其他已完成平台。重试优先复用同版本、同SHA、同run且通过SHA-256和Rust校验的缓存；校验失败、不同run或中断残留不会冒充成功。若等待CI期间中断，终端会打印可复用的`--run-id`命令。
- 若仅被要求“准备”，输出准备报告后即停止，不要继续执行发布。

## 2. 发布、重试与退出码

生产发布通过SSH调用`rdi-deploy@rdi6`，默认密钥为`~/.ssh/rdi-deploy`，可设置`RDI_DEPLOY_HOST`和`RDI_DEPLOY_KEY`。接收端安装见`server/deploy/README.md`。目标为`/opt/rdi/master/client-libs`下的`launcher`与`updaters`。**生产发布必须先获得owner本次明确授权**，并确认master已支持目标平台清单。`publish`、`rollback`、`cleanup`都必须且只能指定一个`--dry-run`或`--confirm`。

```bash
cd client/launcher

# 先预演。SSH传输标准包及候选到临时目录，不切换正式文件、本地镜像或安装器归档。
./release.sh publish --dry-run
./release.sh publish macos-arm64 --dry-run

# 核对预演输出并获得本次授权后再正式发布
./release.sh publish --confirm
./release.sh publish macos-arm64 --confirm
```

- `publish`严格按当前`Cargo.toml`版本与`HEAD`完整SHA定位`staging/<版本>/<完整SHA>/<平台>/prepared/`，并复核来源记录和文件SHA-256；缺失或失败平台会明确报告并继续处理其余可用平台，绝不回退到旧目录或自动重建。
- 为配合共享服务器独占锁（`.rdi-release.lock`），`publish`按平台串行调用`rdi-release.exe deploy`。Windows自动携带`--updater`，Linux/macOS绝不携带`--updater`。
- 预演和正式部署均由Rust校验标准包与候选清单的版本、平台、文件槽位、路径、大小和SHA-1。Windows还会逐字节比对安装器内嵌资源和标准包。
- Windows正式发布成功后，脚本会将已校验的`rdi-installer.exe`与`client.tar.zst`归档到本地`installers/<版本>/`（同名不同内容报错且不覆盖，不会上传安装器到下载站）。
- **断线或中断后重试**：保留原候选目录，直接重试同一条`./release.sh publish <平台> --confirm`命令。Rust会依据服务器`.rdi-release.json`校验同版内容、补齐迁移文件和本地镜像。**禁止再次运行`prepare`覆盖基准，也不要先手动执行本地`publish --prepared`**。若Rust报基准变化、版本已撤回或同版本不同内容，按原始错误排查，不要强制覆盖。

### 2.1 退出码约定

| 退出码 | 含义 |
|---|---|
| `0` | 全部请求平台成功 |
| `1` | 参数错误、环境变量或路径校验失败、工作树不洁或全部平台失败 |
| `2` | 部分平台成功、部分平台失败（已成功平台保留结果，按输出中的重试命令补发失败平台） |

### 2.2 隔离测试与路径覆盖

测试和演练禁止指向生产路径或真实镜像，使用以下环境变量隔离全部目录：

```bash
# 方式一：统一隔离根目录(自动派生 local/、server/、updater/)
RDI_RELEASE_ISOLATED_ROOT="$PWD/target/isolated-test" ./release.sh prepare windows-x64
RDI_RELEASE_ISOLATED_ROOT="$PWD/target/isolated-test" ./release.sh publish windows-x64 --dry-run

# 方式二：显式指定全部独立目录
RDI_RELEASE_ROOT="$PWD/target/isolated-test/local" \
RDI_RELEASE_SERVER="$PWD/target/isolated-test/server" \
RDI_RELEASE_UPDATER="$PWD/target/isolated-test/updater" \
  ./release.sh publish windows-x64 --dry-run
```

- 设置任意隔离变量即禁用所有默认生产路径。未指定统一根目录时，准备需要ROOT，清理需要SERVER，发布和回滚需要ROOT与SERVER，操作Windows发布或回滚还需UPDATER。空值和网络共享路径会被拒绝。
- 首次演练前自行创建空的模拟服务器与迁移目录，例如`mkdir -p target/isolated-test/{server,updater}`。预演不会创建这些目录。
- 本地根、服务器目录和迁移目录必须相互独立，不能重叠或嵌套。
- 单独执行`publish`/`rollback`/`cleanup`不重建启动器和游戏运行库，仅要求`target/ship/release/rdi-release.exe`已构建；缺少时先运行：
  ```bash
  pwsh.exe -NoProfile -Command 'cargo build --locked --release --target-dir target/ship -p rdi-release'
  ```

在WSL运行离线回归测试。Python测试使用临时目录和替身，不调用真实GitHub Actions或生产共享目录。

```bash
python3 -B -m unittest discover -s tools/tests -v
pwsh.exe -NoProfile -Command 'cargo test --locked -p rdi-release -p rdi-update-format'
```

### 2.3 清理历史文件

服务器保留每个平台的当前版、上一稳定版和它们引用的所有完整文件与补丁。每次完成发布或回滚后，Rust会汇总三平台引用并在`.rdi-release.json`记录首次无引用时间；连续至少72小时无引用的受管文件才会进入清理名单。`cleanup`扫描整个共享服务器，不能限定单平台，也不会在发布时自动执行。

```bash
cd client/launcher
./release.sh cleanup --dry-run
# 核对清单并获得清理授权后执行
./release.sh cleanup --confirm
```

## 3. 故障恢复

### 3.1 回滚到上一稳定版

`rollback`必须显式指定单个平台和目标版本号，直接调用`rdi-release.exe rollback`，不依赖当前构建产物、最新CI或当前`Cargo.toml`版本。Windows回滚会自动同步恢复`/update/updater`迁移入口，未选平台指针保持不变。撤回版本不能再次作为普通新版本发布，修复版需提高版本号。

```bash
cd client/launcher
./release.sh rollback windows-x64 6.8.4 --dry-run
# 核对并获得回滚授权后执行
./release.sh rollback windows-x64 6.8.4 --confirm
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

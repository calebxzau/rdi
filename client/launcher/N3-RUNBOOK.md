# N3跨平台自动更新发布与恢复手册

在WSL中从`client/launcher`使用统一入口`./release.sh`执行准备、发布、回滚和清理。该入口转发给`python3 release.py`。WSL需要Python 3.11或以上，仅使用标准库。`tools/release/`负责Git核对、三平台构建调度、GitHub Actions测试调度和本地安装器归档。Windows原生`target/ship/release/rdi-release.exe`校验安装器及标准包，远端Linux x64的`rdi-release`执行发布、回滚和清理。

## 1. 日常准备候选包

默认在Windows的`Documents/rdi-release`下维护本地镜像（`launcher/`）、历史归档（`launcher-archive/`）、安装器归档（`installers/<版本>/`）与按版本和完整提交SHA隔离的暂存目录（`staging/<版本>/<完整SHA>/`）。默认准备阶段只连接构建账号`rdi-build@rdi6`，仅使用其家目录。正式发布仍单独走`rdi-deploy`。

```bash
cd client/launcher
./release.sh --help

# 默认在rdi6准备三平台
./release.sh prepare

# 仅准备Windows
./release.sh prepare windows-x64

# 仅准备Unix单平台或双平台
./release.sh prepare linux-x64 macos-arm64

# 仅在本机编译Windows版并生成差分
./release.sh prepare windows-x64 --builder local

# 单独授权后才上传安装器或便携包到GitHub运行原生测试
./release.sh test --confirm
./release.sh test macos-arm64 --confirm
```

- 准备前会读取`client/launcher/Cargo.toml`的`[package].version`与当前`HEAD`完整SHA，检查构建输入（启动器、安装器、`client/launcher/assets/`、发布编排代码、共享Rust依赖、Rust运行库导出、许可证、工作流与本地打包脚本）无未提交改动。构建结束会再次核对`HEAD`与相关输入，防止产物归入旧提交。
- 选择本机编译时，Windows在发布根目录的`build-cache/windows-x64/`下跨工作树共享缓存。首次需要冷构建。发布工具、启动器、媒体库和安装器分别保留Cargo依赖中间产物，每次调用Cargo构建前清理本地路径包，最终可执行文件仍在当前工作树的`target/ship/`。隔离测试使用隔离根下的本地缓存。
- Windows媒体库在发布根目录的`build-cache/windows-x64/media/`下跨工作树共享，按源码、锁文件、原生构建脚本、平台和工具链信息匹配JAR。SHA-256校验通过后直接交给`rdi-release runtime`，缓存缺失或校验失败时重新构建。三平台的Zstd平台JAR都由发布工具从Maven Central获取，校验固定的SHA-256并缓存到各自的`build-cache/<平台>/zstd/`。
- 本地差分镜像按平台保留最近50版，另保护回滚后的当前版本，更早的文件按引用关系移入`launcher-archive/`。每个文件按槽位去重，最多为50个历史基准生成直达补丁。单平台传输限512MiB、1023个文件，超限时优先舍弃各槽位排名靠后的新增补丁，缺少直达补丁的文件走完整下载。
- 跨平台Mod slug对照表`assets/mod_slug_map.tsv.zst`内嵌于启动器，随启动器一同更新。新包无需`runtime/mod_catalog.db`。`rdi-release verify`和`extract`也可校验和解包带旧库的历史发行包。
- 单平台失败不会取消其他平台。重试优先复用同版本、同SHA且通过SHA-256和Rust校验的候选。旧的Actions来源记录仍可校验和发布。新候选记录rdi6或本机构建来源，`prepare`不再接受`--run-id`。
- 若仅被要求“准备”，输出准备报告后即停止，不要继续执行测试上传或发布。

### 1.1 rdi6构建和差分

1. 在WSL配置`~/.ssh/rdi-build`并核实主机密钥。通过`RDI_BUILD_HOST`和`RDI_BUILD_KEY`可指定构建主机与密钥，账号固定为`rdi-build`。构建失败时显式报告，不自动切换本机。
2. `remote_build.py`通过`git archive`提取指定提交的构建输入，校验SHA-256，在`~/work/launcher-<任务ID>`解包。无需推送提交。除了源码，还从本机镜像按需同步所选平台的历史清单、仍在使用的文件槽位对应的完整文件和可复用的非启动器补丁。构建缓存位于`~/cache/update`，每次任务只链接本次选中的文件。构建账号不访问生产目录。
3. `worker.py`通过`~/cache/launcher-build.lock`串行处理不同请求。每个目标使用`nproc`个Cargo任务，共享`~/cache/launcher`内的第三方依赖，跨快照重新编译本地路径包。编译下一平台时可同时打包上一平台。每个平台在`~/cache/<平台>/last-package`保留一份安装包。重试时匹配提交、平台、编译工具版本和SDK标识并校验摘要，始终基于当前历史重新准备差分。
4. Linux原生`rdi-release prepare-batch`在共享的Rayon线程池并行压缩文件、生成补丁和解码校验。每个平台有独立的`prepared/`。单个补丁达到完整压缩文件的80%时丢弃。每个平台最多50个不同启动器基准，实际CPU占用取决于任务数。
5. SSH按文件名白名单传回标准包、安装器或便携包和差分，逐文件检查长度与SHA-256。本机原生`rdi-release.exe prepare`读取已有候选，复核基准、安装器资源、完整文件及补丁还原结果。成功后才将候选移入本地暂存目录。正常退出时删除本次远端任务目录，保留缓存。断线后核对任务是否仍在运行，再处理遗留目录。

构建机使用Debian x64，需Python 3.11+、Rust/Cargo、Zig、cargo-zigbuild和cargo-xwin。Rust目标包括`x86_64-unknown-linux-gnu`、`aarch64-apple-darwin`和`x86_64-pc-windows-msvc`。工具入口位于`~/.cargo/bin`和`~/.local/bin`。Windows使用`~/.local/opt/win-cross/usr`下的LLVM 19、LLD、Ninja、NASM和Python pefile，SDK及CRT缓存位于`~/cache/windows-x64/xwin`。macOS使用`~/cache/macos-arm64/MacOSX.sdk`。构建账号无需GitHub令牌和部署密钥。

三平台的已审核媒体JAR可放在本机`common/media-rs/build/`。首次同步后位于`~/cache/<平台>/media/<源码指纹>/`。媒体输入变化时更新`tools/release/media.py`内的源码指纹及三份平台摘要，见下节。Zstd由Rust工具核对固定摘要并在缺失时下载。

### 1.2 Unix媒体缓存与本机交叉编译旧流程

Linux和macOS的编译及检查均在rdi6执行。本机保留已审核的媒体JAR。以下交叉编译环境说明仅供查阅旧流程。

在Windows上安装Zig、cargo-zigbuild和Rust目标。已使用Zig 0.14.1和cargo-zigbuild 0.24.0。macOS需要本机有可用的macOS SDK，默认路径为`Documents/rdi-release/build-cache/macos-arm64/MacOSX.sdk`。也可以在WSL设置`RDI_MACOS_SDK`指向SDK目录。SDK需保留`usr/lib`和`System/Library/Frameworks`下的链接文件及`Versions`子目录。Zig编译原生依赖，Rust自带的`rust-lld`链接Mach-O。SDK仅供本机链接，勿加入发行包。

```powershell
rustup target add x86_64-unknown-linux-gnu aarch64-apple-darwin
cargo install --locked cargo-zigbuild --version 0.24.0
```

- Linux目标为`x86_64-unknown-linux-gnu.2.35`，macOS目标为`aarch64-apple-darwin`。在工作树的`target/zig-check/`中编译Release启动器。Windows版`rdi-release.exe`导出各平台运行库、生成并解开标准包。Python按安装清单生成便携包，记录可执行权限、提交和SHA-256。
- Unix媒体库只复用审核过的原生JAR。首次在`common/media-rs/build/`放入`rdi-media-linux-x64.jar`和`rdi-media-macos-arm64.jar`，可从6.10.0便携包的`rdi/runtime/game-runtime/<哈希>/`取出。首次验证后复制到`build-cache/<平台>/media/<源码指纹>/`。后续每次构建均核对源码指纹和对应平台JAR的SHA-256，缓存损坏时尝试从本地JAR恢复。缺少有效文件会停止该平台构建。
- 修改媒体源码、锁文件、头文件或原生构建脚本后，在对应原生环境的`common/media-rs/`按顺序运行`python native/build.py`、`cargo build --locked --release`和`python native/package.py`。复核三份新JAR和来源后，在`tools/release/media.py`同步更新`UNIX_INPUT`、`UNIX_SHA256`和`WINDOWS_SHA256`。在WSL的`client/launcher`计算指纹和摘要。

```bash
python3 -B -c 'from tools.release import config, media; print(media.key(config.REPO / "common/media-rs", "v1", "unix"))'
sha256sum ../../common/media-rs/build/rdi-media-{windows-x64,linux-x64,macos-arm64}.jar
```

### 1.3 Actions原生测试

`prepare`不调用GitHub。只有`test --confirm`使用已登录的`gh`上传所选Windows安装器或Unix便携包。首次需确保默认分支已包含手动调度工作流，当前远端分支与本地HEAD一致。命令不会推送代码。它创建以`launcher-test-`开头的临时Release草稿，按请求ID和提交识别任务，返回各平台结果。退出时复核草稿身份并删除本次草稿。若强行中断导致草稿残留，按输出的ID和随机名称核对后清理。

`launcher-release.yml`只测试已生成的产物。Windows核对安装器SHA-256，使用`--extract-test <全新绝对目录>`非交互解压，校验版本、平台并执行`start.exe --self-check --software --require-runtime`。此检查不覆盖硬件渲染、快捷方式和交互安装。Unix下载便携包，核对SHA-256、版本、架构、Linux的glibc上限、macOS签名和跨工作目录的`--self-check --require-runtime`。独立的`launcher-platforms.yml`保留单元、窗口、升级和进房测试所需的测试程序及样例包构建。媒体JAR和开发动态库按平台、编译器及源码精确缓存。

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

### 本机产物清理

每个平台执行`publish --confirm`成功后，自动清理该平台较旧的已发布暂存产物及对应Windows安装器。保留当前版和上一版，回滚时还保留更新版本。Linux与macOS的6.8.5迁移包长期保留。未发布、清单不一致、归属不明或含未知文件的目录会保留。删除前将版本、提交和SHA-256写入`release-history/`。本机清理失败会给出警告，不改变已完成的发布结果。

可运行`./release.sh cleanup-local --dry-run`预演，再运行`./release.sh cleanup-local --confirm`执行。两个命令都可在选项前指定平台，只处理本机文件，不连接服务器。服务器清理仍使用独立的`cleanup`命令。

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
RDI_RELEASE_ISOLATED_ROOT="$PWD/target/isolated-test" ./release.sh prepare windows-x64 --builder local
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

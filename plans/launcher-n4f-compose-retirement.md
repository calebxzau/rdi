# N4f · Compose启动器退役计划

2026-12-15 · 计划已记录，尚未实施。N4a～N4e已上线，迁移基线为`dev`的`13fafedd`。参见[N4迁移与恢复手册](../client/launcher/N4-RUNBOOK.md)和[N3发布手册](../client/launcher/N3-RUNBOOK.md)。

目标是让Slint成为Windows、Linux和macOS唯一维护的启动器，同时保证长期未上线的玩家仍能迁移。

建议先实施N4f-1和N4f-2，保留玩家现有的回退能力。后三阶段分别评估，生产变更须获得owner明确授权。

## N4f-1 · 停止Compose构建与发布

先核对Gradle任务、CI及发布脚本的调用关系。启动器发布统一使用`client/launcher/release.sh`。

| 现有任务 | 处理方式 |
|---|---|
| `出core2-local`、`出core2-release` | 归档旧版发布任务 |
| `packageUiRelease`、`makeNixShipPack`及分平台任务 | 归档Compose打包逻辑 |
| `desktopInstallLibs`及分平台任务 | 解除剩余依赖后退役 |
| `出rdi-sh-local`、`出rdi-sh-release` | 将迁移脚本的本地准备与发布能力转入launcher工具，验证后退役旧任务 |
| `:ui-service:gameRuntime` | 保留，三平台打包仍依赖它 |

验收时从干净构建目录导出游戏运行库，验证三平台打包和迁移脚本准备流程。此阶段不改生产文件或玩家入口。

## N4f-2 · 归档Compose源码并精简Gradle

- 把Compose桌面入口、界面、页面、组件及确认无其他调用者的业务逻辑归档到`DEL/`，保留Git历史。按项目约定归档源码，不直接删除。
- 移除仅供Compose使用的Gradle依赖。保留或先迁出Slint依赖的Kotlin模块，不能整体归档`client/ui/`。
- 保留`GameRuntimeExport.kt`、游戏运行库导出、Slint使用的图片、图标、字体，以及Kotlin/Rust兼容性测试和所需样本。

验收时复跑账号、微软会话和设置兼容测试，确认三平台能构建、打开窗口、启动游戏并进服。旧版回退继续可用。

## N4f-3 · 简化Linux和macOS启动脚本

待实际迁移反馈稳定，确认可以取消Compose回退后实施。

1. 保留`rdi.sh`和`RDI.command`。已安装时直接启动`start`，未安装时下载、校验、自检并原地安装。保留JDK路径兼容和失败重试。
2. 退役Compose JAR更新与恢复、JVM启动和失败回退。脚本静默忽略旧快捷方式中的`--legacy`、`--no-update`、`--select-java`和`--jvmArg=...`，不转发给Slint，不增加Rust兼容逻辑。保留`--retry-migration`、`--debug`、`--app-logs`和`--solid-window`。
3. 已迁移的安装会跳过脚本自更新。Slint更新后一次性直接覆盖安装目录中已有的`rdi.sh`和`RDI.command`，包括自定义脚本。无需核对来源或历史哈希，替换后确保脚本可执行。

验收覆盖未迁移和已迁移的安装，确认官方和自定义脚本均被替换，验证旧快捷方式、离线启动、下载失败重试及N3自更新。确认旧脚本不再依赖Compose后再考虑本地清理。

## N4f-4 · 归档全部Compose发行包，保留启动程序更新通道

Windows从5.17.1（`bcda5dc4e`）起至6.7.15保留自动更新`start.exe`的通道。旧更新器取不到UI清单时会尝试启动本地Compose。能正常启动的客户端仍可尝试自动迁移，服务端不再修复缺失或损坏的Compose库。无法自动升级的玩家（包括5.16等远古版本）关闭游戏和启动器后下载最新版，选择原目录覆盖安装并使用新快捷方式。无需专门制作迁移JAR。

### 4a · 建立本地迁移基线

按历史源码、发行包和本地Master接口验证兼容性，无需重建旧客户端。5.17.1的C#更新器只请求无版本号的UI清单和文件，后期更新器优先使用带版本号的接口。Compose通过`/update/updater/hash`和`/update/updater`取得新版启动程序，Slint接手后通过N3更新。

### 4b · 按依赖缩减Master接口

- 保留`/update/updater`及其`/hash`、`client-libs/updaters/`和每次Windows发布时同步更新它们的流程。核对解压后EXE的SHA-1与Slint发行清单一致。
- 停止Windows和Unix的Compose清单与文件分发，移除Master对`UiReleaseStore`及`client-libs/ui/`的依赖。
- N4f-3上线并验证旧Unix脚本能自更新后，退役`/update/ui/p/{platform}/*`。保留脚本平台校验、`/update/script/{platform}`及其`/hash`、`/update2/*`、bootstrap完整包和`/update/mc/*`。
- 全部`/update/ui/*`接口返回HTTP 410和升级提示，禁止返回成功的空清单，以免旧客户端清理本地库。

### 4c · 下线前验收

在无`client-libs/ui/`的环境中从`server/master`运行`launcherUpdateTest`。覆盖Windows带版本和无版本路径及Unix旧库的410响应、启动程序及哈希、脚本与哈希、MC核心兼容路径和N3更新。核对Slint启动程序和两个Unix首次安装包的哈希。此项验证接口和发行资料，未覆盖玩家机器上的实际升级、覆盖安装及进服。

### 4d～4e · 归档、发布和回滚

4d由管理员在rdi6控制台一次性归档`client-libs/ui/`，包括`latest.txt`和6.7.15全部发行文件。核对归档和源目录，保留线上原件。历史文件清单仅用于归档核对。不扩展`rdi-deploy`。

4e发布新版Master并验证保留接口后，再由管理员移出线上`ui/`。回滚时先恢复资源及指针，再恢复原Master。生产变更须owner明确授权，Agent发布仍只使用`rdi-deploy` SSH。此阶段不清理玩家文件。

## N4f-5 · 清理玩家本地旧文件

正式版Slint成功显示首帧、运行库完整且没有未完成的迁移或更新时，后台执行一次。Linux和macOS还需确认N4f-3脚本已切换。

仅检查安装根目录的`lib/`。目录本身须为真实目录，且其中的`rdi-ui.jar`或`rdi-5-ui.jar`至少一个是普通文件。拒绝符号链接和目录联接。将整个目录连同自定义内容移入系统回收站，不做逐文件哈希匹配，不处理`lib.previous-*`、`lib.updating-*`或其他目录。

回收站不可用或无法保证只回收时保留原件，禁止永久删除。操作失败时记录并在后续启动重试。成功后写入一次性完成标记，玩家恢复目录后不再重复回收。用隔离安装验证上述行为及中断恢复。

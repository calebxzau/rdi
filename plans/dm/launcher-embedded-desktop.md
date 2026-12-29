# P8 Windows启动器桌面验收

环境为Windows、JDK25、Python3.13。启动器使用Windows Cargo的`preview-run`别名和Slint UI MCP。测试通过界面控件点击，创建独立的临时数据目录，使用本机HTTP回环服务及虚构账号。每次运行保留预览日志、MCP截图和HTTP请求路径，正常退出后检查游戏记录和进程句柄。

## 复跑

先按[实机测试准备步骤](tools/live/README.md)生成带标记的Core、开发编译类路径和仅监听回环的DM服务工作区。桌面测试从启动器的本地MC缓存复制1.21.1运行库、资源对象和指定SHA1的Kotlin for Forge。真实客户端和Java探针使用NeoForge 21.1.265。

从仓库根目录用Windows PowerShell 7执行。先将`$env:RDI_DM_SERVICES`设为本轮通过`live.py prepare --build-services`创建的NeoForge工作目录。旧版dm13缺少当前需要的`live-accounts`。

~~~powershell
$env:PYTHONUTF8 = '1'
Push-Location client/launcher
try {
    $services = (Resolve-Path $env:RDI_DM_SERVICES).Path
    $test = '../../plans/dm/tools/desktop/check.py'
    foreach ($case in @('confirmed', 'stall')) {
        python.exe -B $test $case
        if ($LASTEXITCODE) { throw "Desktop case failed ($case)" }
    }
    python.exe -B $test game --services $services --classpath ../mc/1.21.1-neoforge/build/p78-classpath-265.txt
    if ($LASTEXITCODE) { throw 'NeoForge desktop case failed' }
    python.exe -B $test game --close-game --services $services --classpath ../mc/1.21.1-neoforge/build/p78-classpath-265.txt
    if ($LASTEXITCODE) { throw 'NeoForge game window close failed' }
} finally {
    Pop-Location
}
~~~

[测试脚本](tools/desktop/check.py)默认调用Cargo编译预览。可用`--preview target/preview/start.exe`复用刚构建的预览。`game`由[服务脚本](tools/desktop/services.py)启动临时PG18、签票服务、DM Master和网关。`--services`指向含有`prepared.json`和回环服务源码的工作区，`--classpath`指向Gradle导出的类路径文件。测试使用本机15566端口。

## 界面和IPC

`confirmed`和`stall`用本机虚构房间，右键房间后点「开始游玩」。测试把临时安装清单的主类设为仓库中的Java IPC客户端`Interop`，由正式启动路径生成JVM命令、记录PID并建立IPC。测试客户端模拟正在主持的游戏，分别发出完整回执或停在收到关闭请求之后。两种测试都从窗口红点进入「关闭并退出」。

`game`通过「整合包」→「单人游玩」进入真实NeoForge客户端。额外测试Mod复用实机探针，生成平坦世界、写入物品、创建DM房间。房间开服后从启动器窗口退出。核对独立数据库的最终版本、周期ID、清单SHA1及本地`session-meta.json`，并检查网关注册日志。

## 实测记录

2026-12-26，初始预览SHA256为 `d36338939af084e3159149fae9accad1bd40c29222d325fac1acb4a4230751d9`，Core SHA256为 `b76fcd907c84d6cb89d9f71d86c730e73aab8baa94f497023aa6fb1e3c0a8045`。启动日志显示 `-Drdi.dm.writer=launcher` 和 `-Drdi.dm.tunnel=launcher`，无需额外启用开关。

| 场景 | 结果 | 临时目录后缀 |
|---|---|---|
| Java IPC确认 | 收到最终回执后显示“房间存档同步完成”。从关闭到释放锁约3.15秒 | ipjkbfef |
| Java IPC超时 | 首次提示15.20秒，点击「继续等待」后15.48秒再次提示。选「强制结束」后显示“房间存档同步未确认，请保留本地世界” | fyc4xgm4 |
| 真实NeoForge首次启动 | 游戏加载时`mHandshakeRoutePort`注入失败。日志`logs/latest.log`第72行给出签名错误。通过MCP关闭窗口和游戏 | ui0xhmev |

前两项通过Windows进程句柄检查游戏退出，启动器退出码为0，`running_games.json`为空，日志包含`Launcher lock released`。另用无标记旧Core验证启动命令没有两项托管参数，模拟最终回执正常处理。上述模拟仅覆盖生命周期和UI。

## 真实游戏

显式初始化MixinExtras后，Core SHA256为 `59b785b90ee16a397296a18ed879be9ef0d140106b6ba47026ec162b088d9968`。首轮使用21.1.250的探针编译类路径，游戏运行于21.1.265。临时目录后缀`ojk9skof`。网关记录了房间`01a2b1f6-5bbd-735a-b6eb-d2da7e8098cd`注册和会话结束。关闭窗口后游戏保存三维度并上传最终存档，约5.77秒后启动器释放锁。PG18和本地Clean元数据确认第3版，周期`01a2b1f6-a116-73d1-b277-e990bf4ed705`，清单SHA1为`c3dbec17dc3b5447c81d5120b59012ede99bb7fa`。

最终复测用21.1.265重新编译Core和探针。启动器由`cargo preview-run`构建，复用该预览运行最终轮次。启动日志核对两项Rust参数，网关记录注册和会话结束。临时目录`%TEMP%\rdi-dm-desktop-e_yml2fa`内保留`preview.log`、`dm-gateway.log`、MCP截图、世界及会话元数据。启动器关闭至释放锁用时3.93秒，游戏PID 50396退出，运行记录为空，启动器退出码0，显示“房间存档同步完成”。

| 项目 | 最终复测值 |
|---|---|
| 启动器SHA256 | `55faf13cfd2b3163748dec38a5e33d865cf0bbf17d30d8186998480f73c6b055` |
| Core SHA256 | `e71f97ff2cf957f5493850cee99872edc99b6ba63dc8c91e72987cd35cbbc367` |
| 房间ID | `01a2b1f9-7284-77d8-b7c1-58245a403428` |
| PG18和本地确认版本 | 第3版，`Clean` |
| 最终周期 | `01a2b1f9-99b0-76db-b8fb-d4e89b2cf4d3` |
| 清单SHA1 | `0a693ee2339adfbe704268ff738d75fb90181173` |
| PG18上传包SHA1 | `11f4cdde49773402ba28d714559f49981b71b77d` |

### 游戏先关闭

`game --close-game`沿用上述预览和21.1.265。游戏内探针在客户端线程设置GLFW窗口关闭标志，由Minecraft的`runTick`检查`window.shouldClose()`并调用`stop()`。这是游戏窗口关闭路径的测试，未模拟操作系统鼠标点击。退出游戏后先检查启动器仍在运行，再从Slint界面关闭启动器。

首次已确认第2版，但脚本只点了一次「关闭」，等待启动器退出超时。脚本现支持先关闭活动面板再关闭主窗口。复测目录为`%TEMP%\rdi-dm-desktop-j32zpyjp`。游戏PID 33140退出，运行记录清空，PG18和本地`Clean`均确认第2版，周期`01a2b201-ae01-710a-9695-a715b80ee0e2`，清单SHA1为`206b934fa933425335a3294f7b0f69dd7e84d256`。启动器仍可通过MCP操作，最终释放锁并以退出码0结束。

真实桌面测试覆盖本机单房主。由游戏内的独立Mod创建世界和房间，启动器界面操作使用Slint UI MCP。真实访客、接管、恢复与多玩家场景见[独立实机测试](launcher-embedded-validation.md)。

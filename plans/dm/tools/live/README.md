# 本机DM实机测试

从仓库根目录用Windows PowerShell 7运行。需要JDK 25、Python 3.13、Windows Cargo、已缓存的NeoForge 21.1.250和Create 6.0.10依赖，以及本机Docker镜像`postgres:18`。每次测试新建工作目录。测试使用临时账号和签票程序、独立PG18、本机dm-master与dm-gateway。启动器用Windows debug测试程序运行真实的进程守卫、会话、IPC和退出流程，未启动Slint界面。

## 构建和导出运行时依赖

```powershell
$ErrorActionPreference = 'Stop'
$env:PYTHONUTF8 = '1'
$tool = (Resolve-Path plans/dm/tools/live/live.py).Path
$init = (Resolve-Path plans/dm/tools/live/classpath.gradle).Path
$base = [IO.Directory]::CreateTempSubdirectory("dm-live-").FullName
$classpath = Join-Path $base "classpath.txt"
Push-Location client/mc/1.21.1-neoforge
try {
    .\gradlew.bat --offline --no-configuration-cache -I $init "-PdmClasspath=$classpath" :jar :prepareClient2Run :writeClient2LegacyClasspath :exportDmClasspath
    if ($LASTEXITCODE) { throw "NeoForge build failed" }
    $core = (Resolve-Path build/libs/rdi-5-mc-client-1.21.1-neoforge.jar).Path
} finally {
    Pop-Location
}
Push-Location client/launcher
try {
    $artifacts = cargo test --locked --offline --bin start --no-run --message-format=json
    if ($LASTEXITCODE) { throw "Launcher build failed" }
    $test = $artifacts | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.target.name -eq 'start' -and $_.profile.test -and $_.executable } |
        Select-Object -Last 1 -ExpandProperty executable
    if (!$test) { throw "Missing launcher test executable" }
} finally {
    Pop-Location
}
$caseArgs = @('--ignored', '--exact', 'play::tests::dm_live::managed_neoforge_dm', '--nocapture')
```

导出脚本读取实际Mod和NeoForge运行库以及`client2LegacyClasspath.txt`的依赖版本。实测与原开发环境的130个JAR路径集合一致。准备工具过滤共享构建目录和Core内嵌依赖，把探针加入私有Core副本。要验证打包版本，在NeoForge目录执行`.\gradlew.bat :packCore`并将上面的`$core`改为`build/core-release/rdi-core-1.21.1-neoforge.jar`的绝对路径。

## 真实房主、访客和接管开档

```powershell
$capture = Join-Path $base "capture"
$env:RDI_DM_LIVE_CASE = 'takeover'
python.exe -B $tool prepare --workspace $capture --core $core --classpath $classpath --build-services --capture
if ($LASTEXITCODE) { throw "Preparation failed" }
python.exe -B $tool run --workspace $capture -- $test @caseArgs
if ($LASTEXITCODE) { throw "Takeover failed" }
$services = Join-Path $capture "target/debug"
```

`--build-services`复制当前服务源码，在私有副本中限定IPv4回环监听并离线构建。之后的`--services`只复用本轮构建的回环二进制，切勿传入默认监听所有网卡的发布文件。运行时核对程序摘要、监听地址和测试库版本。结束后释放服务、签票进程和临时数据库，保留游戏目录、`prepared.json`、`receipts.txt`及成功时的`final.txt`。

房主在新平坦世界保存37颗钻石和金块，建房并等待周期保存。访客接受邀请后用Rust预下载，房主向其槽4放入11枚金锭，等访客退出后核对玩家文件。房主最终保存并退出。启动器用同一访客身份在新的游戏目录申请并续租，下载最新版本，核对权威版本并从`rdi/dm/hosting/<hostId>/world`开档。探针阻止自动托管，检查种子、三个维度、离线房主背包、接管玩家背包和金块，确认未发布后退出并释放租约。

## 启动器写入与同实例换主

使用上面的`$test`、`$core`、`$classpath`和回环服务目录`$services`。每例使用新的目录、账号和数据库，不加载Kotlin上传探针。

```powershell
foreach ($scenario in @('rust-host', 'rust-takeover', 'rust-title', 'rust-force')) {
    $env:RDI_DM_LIVE_CASE = $scenario
    $env:RDI_DM_LIVE_SLOW_SAVE = if ($scenario -eq 'rust-host') { '1' } else { '0' }
    $workspace = Join-Path $base $scenario
    python.exe -B $tool prepare --workspace $workspace --core $core --classpath $classpath --services $services
    if ($LASTEXITCODE) { throw "Preparation failed" }
    python.exe -B $tool run --workspace $workspace -- $test @caseArgs
    if ($LASTEXITCODE) { throw "Managed DM failed" }
}
```

这四例均使用正式启动器会话和IPC，由测试入口分别选中测试实例目录。普通debug启动器通过`RDI_DM_MANAGED_GAME_DIR`指定单个绝对路径，要求账号服务和DM服务均使用本机回环HTTP直连。不能在同一实例同时开启仅预下载试验。发布构建不读取此开关。

- `rust-host`要求游戏上报`writer=launcher`，真实新建房间并确认周期存档。启动器请求退出，最后检查游戏回报、缓存和PG回执。`RDI_DM_LIVE_SLOW_SAVE=1`在已发布的集成服务器停止时额外等待16秒，记录`host/local-delay-ms`。这模拟本地保存延迟，不是磁盘写入性能数据。
- `rust-takeover`让同一个访客持续在线至少75秒。原房主保存退出后，访客沿用同一游戏进程和`dmSessionId`竞选、恢复并发布集成服务器。核对原房主的37颗钻石、访客的11枚金锭、金块和三维度。新房主也须完成最终保存。比较`guest/rdi/dm/hosting/<hostId>/session-meta.json`、已验证的对象池和`final.txt`。

- `rust-title`先保存并返回标题，等待房间解绑，检查同步成功。再关闭已空闲的游戏，要求收到`finished/not_applicable`，上一次同步结果仍然可见。
- `rust-force`在测试房主本地保存阶段注入40秒等待。启动器发起关闭，等到实际出现超时提示且探针写入`host/delaying-local-save`后，只强制结束这个测试JVM。核对最后确认版本、本机世界、`FinalSaveFailed`、禁止自动重启及`DamagedWorld`恢复分支。此例不操作恢复界面。

真实访客连接仍由Kotlin隧道转发。Rust隧道的回环测试单独执行。

## 冻结批次与Rust独立写入

```powershell
$env:RDI_DM_LIVE_CAPTURE_DIR = Join-Path $capture "host/captures"
$env:RDI_DM_COMPARE_BYTES = '1'
Push-Location common/dm-rs
try {
    cargo test --offline --locked --features client --test live_capture -- --ignored --nocapture
    if ($LASTEXITCODE) { throw "Frozen capture differs" }
} finally {
    Pop-Location
}
$writer = Join-Path $base "writer"
$env:RDI_DM_LIVE_CASE = 'writer'
python.exe -B $tool prepare --workspace $writer --core $core --classpath $classpath --services $services
if ($LASTEXITCODE) { throw "Preparation failed" }
python.exe -B $tool run --workspace $writer --replay $capture -- $test @caseArgs
if ($LASTEXITCODE) { throw "Rust writer failed" }
```

`--capture`用于`takeover`或`launcher`，保存冻结批次、封存描述、原始归档和周期基准。先从已关闭游戏的采集目录离线比较清单、槽位、时间戳、对象和元数据。`RDI_DM_COMPARE_BYTES`额外要求用原cycle重封时与Kotlin包逐字节相同。

`writer`需要已通过的`takeover --capture`样本。沿用玩家UUID，新签票、新库、新房间。只有Rust提交，建房重放同一请求，周期丢弃成功响应后查回执，重新注册网关并验证旧会话失效，最后发送离开及最终上传。每次上传只允许一次POST。登记用模拟的游戏端口，拒绝接客。再用真实访客账号下载并启动NeoForge核验存档。运行中游戏的写入路径由上面的`rust-*`用例覆盖。

## 其他退出场景

```powershell
foreach ($case in 'launcher', 'game', 'title', 'disconnect', 'force', 'guest') {
    $run = Join-Path $base $case
    $env:RDI_DM_LIVE_CASE = $case
    $extra = @()
    if ($case -eq 'launcher') { $extra = @('--inspect') }
    python.exe -B $tool prepare --workspace $run --core $core --classpath $classpath --services $services @extra
    if ($LASTEXITCODE) { throw "Preparation failed for $case" }
    python.exe -B $tool run --workspace $run -- $test @caseArgs
    if ($LASTEXITCODE) { throw "Failed $case" }
}
```

| 用例 | 验证内容 |
| --- | --- |
| `launcher` | 连续两次请求关闭启动器。可选`--inspect`在最终挂起包落盘后调用`dm.inspect`，要求启动器验证成功日志和文件未变报告同时存在 |
| `game` | 游戏线程调用`mc.stop()` |
| `title` | 游戏保存返回标题后已确认同步，关闭空闲游戏时收到`not_applicable` |
| `disconnect` | 仅断开IPC，核对游戏继续tick后从游戏关闭，启动器阻止自动重启 |
| `force` | 周期确认后强制结束本轮启动的测试JVM，检查未确认提示和自动重启限制 |
| `guest` | 仅验证邀请、真实进房、预下载、缓存和退出 |

## 旧Core

将`RDI_DM_LEGACY_JAR`指向已核验且早于游戏IPC的旧Core。采用单个游戏JVM，最大堆2200MiB。游戏内保存返回标题后再关闭，最终序号须超过周期序号。保留`host/game.log`及`legacy-periodic.json`。这条路径不运行旧启动器。

```powershell
$legacy = (Resolve-Path plans/dm/tools/live/legacy.py).Path
$run = Join-Path $base "legacy"
$env:RDI_DM_LIVE_CASE = 'legacy'
python.exe -B $tool prepare --workspace $run --core $env:RDI_DM_LEGACY_JAR --classpath $classpath --services $services
if ($LASTEXITCODE) { throw "Preparation failed" }
python.exe -B $tool run --workspace $run -- (Get-Command python.exe).Source -B $legacy
if ($LASTEXITCODE) { throw "Legacy integration failed" }
```

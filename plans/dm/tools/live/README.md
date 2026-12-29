# 本机DM实机测试

从仓库根目录用Windows PowerShell 7运行。需要JDK 25、Python 3.13、Windows Cargo、目标客户端的Gradle依赖和本机Docker镜像`postgres:18`。默认客户端为NeoForge 21.1.265，使用Create 6.0.10。每次测试新建工作目录。测试使用临时账号和签票程序、独立PG18、本机dm-master与dm-gateway。启动器用Windows debug测试程序运行真实的进程守卫、会话、IPC和退出流程，未启动Slint界面。

## 本机归档

Windows归档根目录为`$HOME/Documents/rdi-archives/dm`。WSL下可从仓库根执行`export RDI_DM_ARCHIVE="$(realpath ../../rdi-archives/dm)"`，或将变量设为实际归档位置。归档内的`sources.tsv`记录原工作目录与新路径，`README.md`说明五份最终存档的版本和复核方法。已有样本按原用例名查找，复跑使用新的临时工作目录。

| 目录 | 内容 |
| --- | --- |
| `saves/<MC版本>-<加载器>-<用例>/` | 最终持有者的世界及会话、服务端房间文件和最终确认回执 |
| `replay/<用例>/` | [离线重放和中断恢复](../../launcher-embedded-recovery.md)所用原始文件 |
| `evidence/<用例>/` | 回执、轮次与性能记录，详见[性能对照](../../launcher-embedded-performance.md) |
| `binaries/` | 历史Core和`probejars/`两份探针 |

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

导出脚本读取实际Mod和NeoForge运行库以及`client2LegacyClasspath.txt`的依赖版本。准备时核对类路径及运行参数与客户端当前的`neo_version`一致。准备工具过滤共享构建目录和Core内嵌依赖，把探针加入私有Core副本。要验证打包版本，在NeoForge目录执行`.\gradlew.bat :packCore`并将上面的`$core`改为`build/core-release/rdi-core-1.21.1-neoforge.jar`的绝对路径。

## 1.20.1 Forge和Fabric

沿用上面的工具路径、临时目录、启动器测试程序和`$caseArgs`。可以跳过NeoForge构建。以下示例第一次运行时编译仅绑定回环地址的服务，第二端复用同一批二进制。两个加载器分别使用自己的开发命名JAR和类路径，测试目录互相独立。

```powershell
$env:RDI_DM_LIVE_DEFAULT = '1'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_CASE = 'rust-takeover'
$serviceArgs = @('--build-services')
foreach ($loader in @('forge', 'fabric')) {
    $cp = Join-Path $base "$loader-classpath.txt"
    $work = Join-Path $base "$loader-$env:RDI_DM_LIVE_CASE"
    Push-Location "client/mc/1.20.1-$loader"
    try {
        [string[]]$tasks = if ($loader -eq 'forge') {
            @(':prepareClientRun', ':writeClientLegacyClasspath')
        } else {
            @(':generateDLIConfig')
        }
        .\gradlew.bat --offline --no-configuration-cache -I $init "-PdmClasspath=$cp" :jar @tasks :exportDmClasspath
        if ($LASTEXITCODE) { throw "$loader build failed" }
        $jar = if ($loader -eq 'forge') { 'forge.jar' } else { 'fabric-dev.jar' }
        $core = (Resolve-Path "build/devlibs/rdi-5-mc-client-1.20.1-$jar").Path
    } finally {
        Pop-Location
    }
    python.exe -B $tool prepare --workspace $work --loader $loader --core $core --classpath $cp @serviceArgs
    if ($LASTEXITCODE) { throw "$loader probe preparation failed" }
    python.exe -B $tool run --workspace $work -- $test @caseArgs
    if ($LASTEXITCODE) { throw "$loader live test failed" }
    $serviceArgs = @('--services', (Join-Path $work 'target/debug'))
}
```

1.20.1要求启动器同时管理写入和隧道。测试名`managed_neoforge_dm`沿用旧名，实际MC版本和加载器读取自`prepared.json`。Forge通过`MOD_CLASSES`加载探针和Core，开发映射提供给Forge的访问转换器。Fabric通过Loom的启动配置运行KnotClient。检查正式重映射产物时另行运行`:packCore`，开发命名类路径无法直接加载正式JAR。

两个加载器都可运行`rust-takeover`、`rust-title`、`rust-rotation`及下方的网关故障用例。双人接管可加`RDI_DM_LIVE_CHUNKS=1`检查标记归属和配额。三人测试用`RDI_DM_LIVE_ROUNDS=1`跑一轮换主，使用青金石块验证近处方块，另检查未标记的远处方块。NeoForge专属的采集探针、Kotlin回退和Modpack V2用例仍用原客户端运行。

### 使用已安装的1.20.1加载器

[包装脚本](runtime.py)复现[1.20.1实机记录](../../1.20.1-validation.md)里带`r`的用例。需要Windows启动器`client/launcher/run/mc`下已安装的1.20.1、对应加载器和本机Gradle依赖。先在对应客户端模块运行`.\gradlew.bat :packCore`生成未加入测试探针的Core。沿用上节的环境和`live.py prepare`，在新工作目录用下面的命令替换`live.py run`。

```powershell
$probeDir = Join-Path $HOME 'Documents/rdi-archives/dm/binaries/probejars'
python.exe -B plans/dm/tools/live/runtime.py run --workspace $work --probe-dir $probeDir -- $test @caseArgs
```

要重新生成探针，在独立测试工作树的`client/mc/1.20.1-forge`或`client/mc/1.20.1-fabric`执行以下命令。初始化脚本会把探针加入该次客户端编译，生成的测试JAR只用于实机验证。省略`--probe-dir`时，包装脚本从对应模块的`build/dm-live-probejars/`读取探针。

```powershell
.\gradlew.bat --offline --no-configuration-cache -I ../../../plans/dm/tools/live/probes.gradle :packProbeClasses
```

## P7和P8默认路径

在下面的`rust-host`、`rust-title`、`rust-fault-restart`或`rust-rotation`用例中，准备和运行前同时设置`$env:RDI_DM_LIVE_DEFAULT = '1'`和`$env:RDI_DM_LIVE_TUNNEL = '1'`。前者让测试启动器走实际Core标记选择逻辑，后者告诉探针预期的隧道归属。工具保留原始JAR供启动器读取，在解包副本安装游戏探针，并清除旧的写入、预下载和后端环境变量。回退用JAR也必须支持游戏通过IPC取票，缺少能力的历史Core将被启动器拒绝。普通用例不设置`RDI_DM_LIVE_DEFAULT`即可复现此前的显式选择。

以下命令使用带标记的`$core`、同一测试程序和OpenSSL 3。工具在`127.0.0.2:15566`和同一回环地址的随机端口启动两个临时HTTPS服务。每次新建CA，只有该测试进程信任。检查签票API前缀、两条加速线路、房间读取、504后直连、规范存档地址和`RDI_DM_BACKEND=kotlin`。票据使用合成声明，服务端签名验收由真实游戏用例覆盖。

```powershell
python.exe -B plans/dm/tools/live/https.py --test $test --core $core --openssl 'C:\Program Files\Git\usr\bin\openssl.exe'
if ($LASTEXITCODE) { throw "HTTPS test failed" }
```

在隔离的单房主用例中还可以让真实游戏使用HTTPS。启动器测试程序和游戏只信任本次生成的CA。测试工具在本机转发TLS至临时签票服务及dm-master，dm-gateway使用原TCP协议。启动器持有合成登录令牌并通过IPC交付短期票据，游戏的RDI登录参数使用占位值。该模式支持`rust-host`和`rust-title`，只验证房主和手动重开。多人测试使用默认回环HTTP与测试公钥。

```powershell
$env:RDI_DM_LIVE_DEFAULT = '1'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_CASE = 'rust-title'
$env:RDI_DM_LIVE_MANUAL_REJOIN = '1'
$env:RDI_DM_LIVE_TLS_OPENSSL = 'C:\Program Files\Git\usr\bin\openssl.exe'
$work = Join-Path $base 'tls-title'
try {
    python.exe -B $tool prepare --workspace $work --core $core --classpath $classpath --services $services
    if ($LASTEXITCODE) { throw "Preparation failed" }
    python.exe -B $tool run --workspace $work -- $test @caseArgs
    if ($LASTEXITCODE) { throw "HTTPS host failed" }
} finally {
    Remove-Item Env:RDI_DM_LIVE_TLS_OPENSSL,Env:RDI_DM_LIVE_MANUAL_REJOIN,Env:RDI_DM_LIVE_DEFAULT,Env:RDI_DM_LIVE_TUNNEL,Env:RDI_DM_LIVE_CASE
}
```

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

`--build-services`复制当前服务源码，在私有副本中限定IPv4回环监听并离线构建。同一构建还包含仅供临时测试库使用的`live-accounts.exe`，按账号迁移脚本初始化校验记录和加密账号，生成两项服务共用的临时认证配置。之后的`--services`只复用本轮构建的这三个二进制，切勿传入默认监听所有网卡的发布文件。运行时核对程序摘要、监听地址和测试库版本。结束后释放服务、签票进程和临时数据库，保留游戏目录、`prepared.json`、`receipts.txt`及成功时的`final.txt`。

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

默认由Kotlin隧道转发。给`rust-*`用例设置`RDI_DM_LIVE_TUNNEL=1`可启用启动器隧道。

## Modpack V2锁定修订与接管

使用当前分支的Core和测试程序。在前文的`rust-takeover`上增加`RDI_DM_LIVE_MODPACK_V2=1`。此开关仅支持该用例。下例用新目录编译仅监听回环的服务，如已完成本轮构建，可把`--build-services`替换为`--services $services`。

```powershell
$work = Join-Path $base 'modpack-takeover'
$env:RDI_DM_LIVE_DEFAULT = '1'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_CASE = 'rust-takeover'
$env:RDI_DM_LIVE_MODPACK_V2 = '1'
try {
    python.exe -B $tool prepare --workspace $work --core $core --classpath $classpath --build-services
    if ($LASTEXITCODE) { throw 'Preparation failed' }
    python.exe -B $tool run --workspace $work -- $test @caseArgs
    if ($LASTEXITCODE) { throw 'Modpack V2 takeover failed' }
    Get-Content (Join-Path $work 'modpack-pin.txt')
} finally {
    Remove-Item Env:RDI_DM_LIVE_MODPACK_V2,Env:RDI_DM_LIVE_CASE,Env:RDI_DM_LIVE_TUNNEL,Env:RDI_DM_LIVE_DEFAULT
}
```

临时账号在隔离库取得传包资格。用例提交测试专用的单人健康记录，上传仅含`config/live-revision.txt`的隐藏包。两个客户端分别安装整合包，再将安装的文件和修订信息交给各自的NeoForge测试实例。Core和开发Mod来自测试环境。单人测试和外部平台下载需另行验收。

房主用Rev1建房并发出邀请，随后发布Rev2。访客查询房间并安装Rev1后进房，接管并完成最后保存。`host`和`guest`中的配置内容均应为`first`，`upload`中的内容为`second`。脚本从PG读取绑定并写出`modpack-pin.txt`，每列依次为包ID、版本ID、房间Rev、最新可用Rev和最后托管账号。后三列必须为`1|2|访客账号ID`。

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

## 网关故障、退出和恢复

用新PowerShell进程，按前文设置`$tool`、`$base`、`$test`、`@caseArgs`、`$core`、`$classpath`及`$services`。每次只选一行的参数，在`prepare`前设置。默认验证游戏端Kotlin隧道，设置`RDI_DM_LIVE_TUNNEL=1`才走Rust隧道。每次使用空目录，复跑时清除上一次用例的变量。

| `RDI_DM_LIVE_CASE` | 附加环境变量 | 验证内容 |
| --- | --- | --- |
| `rust-fault-restart` | 无 | 已确认周期保存后重启本机网关，核对业务会话、网关会话和已确认版本 |
| `rust-fault-restart` | `RDI_DM_LIVE_CHUNK_RACE=1` | 首次周期采集已开始时标记区块，暂缓旧会话的成功回调。换会话从服务器重读并移除后，放行旧回调，核对游戏列表及PG修订号 |
| `rust-title` | `RDI_DM_LIVE_MANUAL_REJOIN=1` | 先在独立单机存档验证开放局域网前后的8人上限。再建房、保存回标题，等服务端离线，在原进程的加入界面触发“接管房间”，用原IPC连接核对新会话及再次退出的存档 |
| `rust-fault-wait` | 可设`RDI_DM_TUNNEL_GATEWAY=127.0.0.1:1`模拟首选端点不可用 | 本地保存超时选择继续等待，退出前仍占用整合包 |
| `rust-host` | `RDI_DM_LIVE_FINAL_FAULT=restart`或`receipt` | 最终包落盘后重启网关或丢回执，对照`intercepted.json`和`final.txt` |
| `rust-fault-timeout` | 可设`RDI_DM_LIVE_RECOVERY=upload`或`cloud` | 最终包延迟到原预算耗尽。检查挂起包，按选项通过恢复界面重开 |
| `rust-fault-timeout` | `RDI_DM_LIVE_CRASH=1`和`RDI_DM_LIVE_RECOVERY=upload` | 仅终止本次启动器测试子进程，确认进程保护已回收游戏，再启动新测试进程重开保存 |
| `rust-force` | `RDI_DM_LIVE_RECOVERY=local`、`cloud`或`preserve` | 本机保存过程中强退，再选择本机、云端或保全未验证副本。`preserve`先把元数据移到测试目录，并检查救援目录里的原始文件 |
| `rust-force` | `RDI_DM_LIVE_RECOVERY=local`与`RDI_DM_LIVE_RECOVERY_FAULT=version`或`lease` | 点击选择之后，回环代理仅修改一次主服务响应。模拟权威版本前进或续租失败，核对游戏保持未托管、元数据与level.dat不变 |
| `rust-takeover` | `RDI_DM_LIVE_CHUNKS=1`和可选的`RDI_DM_LIVE_INTERRUPT=1` | 两名玩家、1个标记配额，核对重复添加、归属、满额和换主后的PG记录。可在访客第一次下载时断流 |
| `rust-takeover` | `RDI_DM_LIVE_PUBLIC=1`和`RDI_DM_LIVE_CHUNKS=1` | 创建者退回标题画面后公开房间并重开。未受邀访客从公共列表进入并登记，创建者移除该标记。访客接管并保存退出后，创建者改回私人房间。核对访客失去访问权、PG成员数为1、标记数为0、版本号为5 |
| `rust-takeover` | `RDI_DM_LIVE_ADMIN=1` | 把第二个账号的UUID加入本机测试配置的`master.host_admins`。管理员从全部房间列表查看和改名，未经邀请进入私人房间并接管。核对`admin.txt`中的私人状态、原创建者、接管者和成员数1。 |
| `rust-takeover` | `RDI_DM_LIVE_ACTIVE_DOWNLOAD=1` | 代理将首次预下载的轮询间隔设为60秒。第二次响应只发送首字节，等原房主退出，要求旧预下载连接在接管同步请求前关闭。换主后检查玩家物品、金块和箱子槽7的19颗绿宝石 |
| `rust-host` | `RDI_DM_LIVE_ROLLBACK_CORE`设为旧Core的路径 | 旧进程退出、确认无挂起包后，切回旧Core与游戏写入方，核对同一世界的下一次确认 |

例如，验证已持久化的最终包在换会话后仍使用同一份目标清单。

```powershell
$env:RDI_DM_LIVE_CASE = 'rust-host'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_FINAL_FAULT = 'restart'
$run = Join-Path $base 'restart-final'
python.exe -B $tool prepare --workspace $run --core $core --classpath $classpath --services $services
if ($LASTEXITCODE) { throw 'Preparation failed' }
python.exe -B $tool run --workspace $run -- $test @caseArgs
if ($LASTEXITCODE) { throw 'Final checkpoint recovery failed' }
```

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

## 多端换主、连接压力和流量对照

沿用上面的Windows构建步骤和本轮回环服务。每例使用新的目录、账号签票端口和数据库。命令在仓库根目录执行。以下示例先试新版隧道，再用同一组测试UUID跑Kotlin基线。只在基线复跑时把`$baselineCore`设为已核验的旧版Core。游戏内置Create 6.0.10，使用种子53531、平坦世界、固定的物品、金块和Create传动轴。每轮在同一host上继续，保留玩家缓存。

若要测挂机，把下方清除轮数的命令替换为`$env:RDI_DM_LIVE_ROUNDS = '1'`和`$env:RDI_DM_LIVE_IDLE = '1'`，两组保持相同。首名访客打开暂停菜单约12秒，房主在第6秒放置钻石块。验证访客暂停期间未收到更改、恢复后可见钻石块，房主日志应包含离开和恢复报告。`compare.py`按首名访客第一次进房的网关端口从JFR读取收发量，分别比较暂停和恢复后第3至11秒，另列恢复首秒。正常多轮测试需清除`RDI_DM_LIVE_IDLE`。

```powershell
$env:RDI_DM_LIVE_CASE = 'rust-rotation'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_MEASURE = '1'
Remove-Item Env:RDI_DM_LIVE_ROUNDS -ErrorAction Ignore
$rotation = Join-Path $base 'rotation'
python.exe -B $tool prepare --workspace $rotation --core $core --classpath $classpath --services $services
if ($LASTEXITCODE) { throw 'Rotation preparation failed' }
python.exe -B $tool run --workspace $rotation -- $test @caseArgs
if ($LASTEXITCODE) { throw 'Rotation failed' }

$env:RDI_DM_LIVE_CASE = 'rotation'
Remove-Item Env:RDI_DM_LIVE_TUNNEL -ErrorAction Ignore
$baseline = Join-Path $base 'baseline'
python.exe -B $tool prepare --workspace $baseline --core $baselineCore --classpath $classpath --services $services
if ($LASTEXITCODE) { throw 'Baseline preparation failed' }
python.exe -B $tool run --workspace $baseline --accounts-from $rotation -- $test @caseArgs
if ($LASTEXITCODE) { throw 'Baseline failed' }
python.exe -B plans/dm/tools/live/compare.py $baseline $rotation
if ($LASTEXITCODE) { throw 'Comparison failed' }
```

- `rust-rotation`使用启动器写入，`RDI_DM_LIVE_TUNNEL=1`同时启用启动器隧道。清除该变量可测Kotlin隧道。裸`rotation`使用游戏写入和Kotlin隧道。默认10轮，调试可用`RDI_DM_LIVE_ROUNDS=1`至`10`缩短。每轮由当前房主记录两个访客连续在线超过75秒，确认退出和最终提交，胜者同JVM接管，落选者重新加入，原房主在原目录重启为访客。每轮保存`round-N.json`，核对打开的版本、清单、背包、三个维度、金块、Create传动轴和远处未标记基地。第一轮用临时槽位持物阻塞采集并记录`host/slot-cleared`。启动器写入要求胜者沿用原DM会话。
- 双端和三端实例各用最大堆2500MiB、`ActiveProcessorCount=4`、30FPS上限。`rust-pressure`和`pressure`使用九个真实JVM，房主保留相同的堆和处理器参数，访客各用最大堆1408MiB、`ActiveProcessorCount=2`，全体上限15FPS。另有JVM原生内存、显存及本机服务开销。先按上面的步骤新建目录，用对应的`RDI_DM_LIVE_CASE`运行一次。每4秒启动1名访客，房主核对8个访客UUID的同时在线时间，测量模式额外核对8条网关转发记录。保留`pressure.json`及数据库最终回执。
- 九端压力测试只在独立实例写入`earlyWindowControl = false`，跳过FML启动闪屏。保留实际游戏窗口和正常登录校验。`rust-pressure`还要求9人同时在线时，房主人数上限为9，并在服务端直接调用`canPlayerLogin`检查额外玩家得到`server_full`。此检查不新建网络连接。测试Mixin将游戏端口限定在IPv4回环并禁止局域网发现广播。
- `--accounts-from`沿用已有多端场景中的测试UUID，核对各实例配置和`run.json`，新的签票和数据库独立生成。记录`run.json`、`prepared.json`、`registry-fingerprint.txt`和最终回执。用于对照的两组应保持相同轮数、游戏参数、机器和网络条件。若不同，只能对比同一阶段或单次传输。
- `RDI_DM_LIVE_MEASURE=1`启用回环HTTP代理和JFR。可用`RDI_DM_LIVE_BYTES_PER_SEC`限制每次请求或响应的字节速率，默认不限速。HTTP记录含头和分帧，网关按访客转发计数。两者用于估计公网传输，排除TLS、TCP/IP开销、重传及回环IPC。进程采样每秒一次，统计启动器、JVM和本地DM服务的工作集、进程I/O及DM临时目录。JFR记录GC事件、GC时的堆用量和IPC端口的读写字节。帧时间按游戏内相邻两次渲染事件统计。换主耗时从旧网关会话结束算到新注册，重进耗时从新注册算到落选访客确认预下载。原始记录为`http.jsonl`、`resources.jsonl`、各游戏目录的`frames-*.csv`及`recordings/*.jfr`，汇总为`metrics.json`。
- `rust-esc`在本地保存超时后强制结束测试JVM，再以同一身份和游戏目录重新打开。探针向实际的恢复界面传递ESC，检查退出恢复流程、房间离线、存档基准及本地文件不变。

## 33MiB高熵文件与补缺

先运行`plans/dm/tools/p0-replay.sh`，将`run-1`放入Windows可读路径。对新版和旧版分别执行`prepare`，再用`payload.py`加入P0中的4096字节原始对象和固定种子7919的33MiB测试数据。初始化只加入P0对象。第一轮访客完成预下载后，探针将大文件放入托管世界的`data`目录。接管后逐字节核对两个文件。以下示例使用新版和两轮换主。对照时应使用同一组账号UUID和相同轮数。

```powershell
$sample = Join-Path $base 'payload'
$fixture = (Resolve-Path plans/dm/tools/live/payload.py).Path
$env:RDI_DM_LIVE_CASE = 'rust-rotation'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_MEASURE = '1'
$env:RDI_DM_LIVE_ROUNDS = '2'
python.exe -B $tool prepare --workspace $sample --core $core --classpath $classpath --services $services
if ($LASTEXITCODE) { throw 'Preparation failed' }
python.exe -B $fixture $sample --source $p0Run1
if ($LASTEXITCODE) { throw 'Fixture failed' }
python.exe -B $tool run --workspace $sample -- $test @caseArgs
if ($LASTEXITCODE) { throw 'Payload run failed' }
python.exe -B $fixture $sample
if ($LASTEXITCODE) { throw 'Payload verification failed' }
```

`payload.json`记录P0重放的应用层字节、两份样本摘要和大小。`payload-result.json`记录真实客户端HTTP请求和响应的字节数，包括协议头及分帧。服务端日志需确认编码后的补丁超过历史上限，转为清单及缺失对象下载。普通游戏世界与合成文件的测量分别报告。

## 轻量HTTP与跨实现对照

使用前述`prepare`和`payload.py --source`初始化新的目录。该用例使用两个测试身份、临时签票服务、真实dm-master与dm-gateway。Core的Kotlin编码器将P0的4096字节原始对象作为合成`level.dat`构造建房包，再加入33MiB文件生成上传包。服务端按实际180秒锚点周期生成分发数据。脚本保持网关连接，测量冷下载、热缓存和补缺，通过Kotlin解码器验证服务端返回的清单与对象。本例没有启动Minecraft。

```powershell
$sample = Join-Path $base 'payload-http'
python.exe -B $tool prepare --workspace $sample --core $core --classpath $classpath --services $services
if ($LASTEXITCODE) { throw 'Preparation failed' }
python.exe -B plans/dm/tools/live/payload.py $sample --source $p0Run1
if ($LASTEXITCODE) { throw 'Fixture failed' }
$env:RDI_DM_LIVE_CASE = 'payload'
Remove-Item Env:RDI_DM_LIVE_MEASURE -ErrorAction Ignore
$probe = (Resolve-Path plans/dm/tools/live/payload_http.py).Path
python.exe -B $tool run --workspace $sample -- (Get-Command python.exe).Source -B $probe
if ($LASTEXITCODE) { throw 'Payload HTTP exchange failed' }
```

应用层请求和响应文件的长度见`payload-result.json`。HTTP头及分帧也计入`http.jsonl`。在WSL从仓库根目录用已构建的共享库重放同一批次。生成的`rust.dmin`、`rust.dmup`和`rust.entries`必须与本轮实际收发的对应数据逐字节相同。超限的DMPT须在两端都被拒绝。

```sh
cargo build --manifest-path common/dm-rs/Cargo.toml --offline --locked --features client
rustc --edition 2024 -L dependency=common/dm-rs/target/debug/deps \
  --extern rdi_dm=common/dm-rs/target/debug/librdi_dm.rlib \
  plans/dm/tools/live/payload.rs -o /tmp/dm-payload-check
/tmp/dm-payload-check "$sample"
```

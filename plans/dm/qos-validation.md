# DM加速线路与共享上行实机验证

2026-12-29，在Windows本机用正式的启动器托管流程启动Minecraft，测试库使用一次性PostgreSQL 18。每轮只有一套隔离的dm-master和dm-gateway。每名玩家有独立的直连、加速入口及上行队列。两条线路都指向同一套服务。测试未连接生产DM服务或SakuraFrp公网节点。

## 三人换主

| 客户端 | 网络与故障 | 从退出到新房主通过恢复检查 | 从退出到另一名访客重入 | 重入时确认复用的区块 |
| --- | --- | ---: | ---: | ---: |
| 1.20.1 Forge | Q1，首名访客加速入口接受TCP后无回应 | 14.015秒 | 19.886秒 | 135 |
| 1.20.1 Fabric | Q2，首名访客探活成功后正式连接被关闭 | 13.830秒 | 18.801秒 | 103 |
| 1.21.1 NeoForge | Q2，房主首次加速查询网关信息收到HTML 503 | 14.592秒 | 18.047秒 | 17 |

三轮均有两名访客同时在线超过75秒。原房主确认第4版后离线，新房主校验三人的背包、钻石、金块及对应版本的地标。未标记的远处方块没有出现在恢复结果中。另一名访客重入后，最终房主退出，三轮均确认第6版，上传与清单校验通过，本机状态为Clean。换主耗时来自每轮的`round-1.json`，包含选主和存档恢复，不能用作单次HTTP耗时或退出耗时。每种组合只跑了一轮。

- Forge的故障入口接受了两次探活，上下行转发均为0字节。访客首次入房和换主重入均走直连，另一名访客仍走加速。
- Fabric的访客收到首个游戏包之前断线，自动直连一次，换主后再次通过可用的加速线路加入。收到服务端包、玩家取消或切换界面后不重试。
- NeoForge日志记录了HTTP 503触发切线，直连`/info`收到成功响应。游戏网关仍走加速。
- 三端日志均记录了`windowLog=25`。复用数来自新房主的`Chunk cache logout`日志。测试没有调整Zstd窗口和ChunkCache配置。

## 同一出口的九人测试

Fabric 1.20.1、Q2。房主先开房，8名访客每隔4秒启动一个真实MC进程。网关看到相同的回环来源。8名访客同时在线75.041秒，第10名的登录检查返回满员。网关记录8条游戏中继，持续87.778至136.445秒。每名访客只发起一次正式连接。最终房主确认第5版，4次DMUP均为HTTP 200，最大正文31936字节。

加速网关累计接受25条TCP连接，分别为1条房主控制连接、8条配对连接、8次探活及8条游戏连接。没有使用直连网关。此处统计累计连接数，单IP同时32个未完成握手的上限没有被触及。这轮没有模拟32人同时重连。

回环转发器在九人局记录到1次连接重置，在NeoForge三人局记录到2次中断或重置。记录未包含每次异常的具体时间，无法确定发生在哪个关闭步骤。两轮均通过同时在线和回执检查，NeoForge另通过换主重入检查，最终没有残留连接。

## 4MiB实机周期上传

Fabric 1.20.1、Q3，三人同时在线75.045秒。建房时附加64KiB随机文件，访客进房后再写入4MiB随机文件。首轮探针在打开托管副本时重复复制初始文件而中止。改为重开时比对原文件，沿用相同输入重跑。

- 房主第3版周期上传正文4208363字节，17.193秒收到HTTP 200，上行队列峰值1048561字节。两名访客保持在线，原房主确认第4版后离线。这次退出上传正文仅7537字节，不能据此认定4MiB最终上传也能在退出预算内完成。
- 新房主通过恢复检查用时24.528秒，另一名访客重入用时26.911秒。4MiB文件原件和接管后的SHA-256一致，均为`b4ac1657a3642db6c9a92dc9b3d3852ca52704e3e54d6ce1b03ad81a95804bc8`。最终回执为第6版。转发器没有记录连接错误。
- 本轮未限速，实机检查仅确认存档和连接结果。游戏延迟百分位来自[合成实验](upload-qos.md)。

## 构建和自动化测试

- Linux通过rdi6的rdi-build账号，在隔离源码目录构建调试版dm-gateway及启动器。网关26项、共享Rust客户端123项单元测试和1项集成测试通过。启动器使用`cargo test --locked --offline -p rdi-launcher dm`，Linux和Windows各通过103项。跨系统耗时包含不同编译缓存和工具链，不能直接比较。
- Windows上另跑默认忽略的HTTPS 504回退和真实游戏测试。HTTPS用例验证托管路径和Kotlin回退路径各一次。三端用各自的Gradle包装器运行测试及Core打包。Forge通过488项，跳过需要外部纹理样本的1项。Fabric通过501项，NeoForge通过593项。
- 弱网工具在Windows和WSL各通过8项测试。共享队列会让已经等待的游戏包先于后到的上传分块获得空间，避免将模拟器内部的排队饥饿误判为网络故障。

## 验证边界

[弱网工具](tools/qos/README.md)按玩家合并Master和Gateway流量，实机使用1MiB共享上行FIFO。Q1、Q2和Q3的上行分别为2000000、600000、250000B/s，目标RTT为60、110、180毫秒。参数用于复跑，不代表某个运营商的实测值。独立的Linux网络命名空间测试设置回环双向每程20±2毫秒、随机丢包2%，100次TCP回显全部一致。本次复跑记录222包、丢6包、平均往返53.0毫秒。内核丢包实验和Windows游戏分开进行。

本机测试替代`/server-entry`的选路结果，`/info`只改写真实响应中的直连网关端口。测试HTTPS入口每个请求使用单独的HTTP/1.1连接。签票服务、选路响应和本机TLS握手不经过整形。测试探针只为回环环境加载临时公钥，沿用游戏原有验签。Gateway保持原始TCP。没有测试公网节点故障率、运营商路由、HTTP/2或跨时段自动选路。

托管Rust和游戏Kotlin各自在进程内管理HTTP线路。加速故障后，读请求可以切回直连一次。写入结果不明时由对应的事务处理，线路层不重放。5分钟后允许一个只读请求探测恢复，失败再等15分钟。测试用受控时钟覆盖退避、并发探测和过期响应。启动器界面沿用60秒选路缓存。健康的长连接不会为了探测而断开。网关保留每IP同时32个握手的限制，加入了按原因限频的日志。

## 复跑

先按[实机工具说明](tools/live/README.md)构建Windows测试程序、对应加载器的Core、运行时类路径和隔离服务。在仓库根目录执行以下PowerShell命令，使用Python 3.13、JDK 25、OpenSSL 3及已准备的本机Docker镜像。每次指定新的工作目录。测试变量在prepare和run两步保持一致。

```powershell
$env:RDI_DM_LIVE_DEFAULT = '1'
$env:RDI_DM_LIVE_TUNNEL = '1'
$env:RDI_DM_LIVE_TLS_OPENSSL = 'C:\Program Files\Git\usr\bin\openssl.exe'
$env:RDI_DM_LIVE_CASE = 'rust-rotation'
$env:RDI_DM_LIVE_ROUNDS = '1'
$env:RDI_DM_LIVE_QOS = 'Q2'
$env:RDI_DM_LIVE_QOS_FAULT = 'guest-close'
$loader = 'fabric'
$tool = 'plans/dm/tools/live/live.py'
$caseArgs = @('--ignored', '--exact', 'play::tests::dm_live::managed_neoforge_dm', '--nocapture')
python.exe -B $tool prepare --workspace $work --loader $loader --core $core --classpath $classpath --services $services
python.exe -B $tool run --workspace $work -- $test @caseArgs
```

- 故障变量可换成`guest-blackhole`或`master-html`。无故障时设为`$null`，九人测试使用`rust-pressure`。
- 三人测试可在两步之间向新工作目录写入`p0.bin`和`large.bin`。前者参与建房，后者在两名访客进房后加入世界。新房主逐字节核对这两个文件。示例使用随机字节来控制实际上传量。

```powershell
[IO.File]::WriteAllBytes("$work/p0.bin", [System.Security.Cryptography.RandomNumberGenerator]::GetBytes(65536))
[IO.File]::WriteAllBytes("$work/large.bin", [System.Security.Cryptography.RandomNumberGenerator]::GetBytes(4194304))
```

- 查看`qos.json`中的监听端口、连接数、双向字节、各玩家队列峰值、网关信息查询及上传记录。上传统计从本地入口读完请求头开始，到上游响应读完为止。`round-1.json`或`pressure.json`包含同时在线检查。结束后清除本轮测试环境变量。
- [上传对照实验](upload-qos.md)另列100组回环数据。限速仅用于合成实验，未更改玩家的上传策略。

# 启动器内嵌DM实施与验收记录

2026-12-26，源码截至`7f337856`，对应[实施计划](launcher-embedded-rust.md)。本轮使用独立本机服务、临时数据库、测试身份和新建世界。未部署，未推送，未更改生产配置。

**正式游戏继续使用Kotlin管理存档和隧道。** 启动器负责协商、查询、进度及检查冻结包。Rust已能独立完成下载、还原、建房、上传、回执核查与DMG2转发。真实访客试验已从启动器预下载。接管与写入验证仅编入Windows调试测试，正式游戏尚未切换。

## 第二轮实机联调

[复跑步骤](tools/live/README.md)使用Windows Cargo生成的[启动器测试程序](../../client/launcher/src/play/tests/dm_live.rs)，调用真实的`Sessions`、`spawn_and_watch`、IPC、进程守卫、退出及恢复记录。未打开Slint界面。游戏使用NeoForge 21.1.250、Create 6.0.10和新建平坦世界。账号和签票由临时程序提供，dm-master、dm-gateway与PG18均为本机回环服务。

| 实现提交 | 本次验证 |
| --- | --- |
| `dacecb69`、`a3c15ea1` | 访客预下载绑定本次连接、指定实例、账号和房间。协商`join`及`prefetch`后禁用Kotlin预下载和竞选。接管使用单独的测试身份上下文 |
| `74b0fc00` | 创建3个中断点、上传8个中断点用子进程直接退出。确认后先持久化结算记录，重开时核对身份、目标、摘要，再继续清理。孤立包、被替换的包和唯一救援副本保留 |
| `fb3d3c6f` | 同一份DMIN在Windows暂存路径长100字符时成功，111和180字符时失败。修正文件移动路径、取消重复暂存目录后全部通过，深目录真实建房及退出也通过 |
| `51ef0bef`、`dbd0bac3` | 修正Kotlin冻结文件分类及Rust已知输入长度的Zstd压缩，见下方逐包比对 |
| `bce5f147` | 真实网关、模拟Master和模拟游戏端口。8个并发模拟访客各发送1MiB并接收512KiB，逐字节比对。含短控制数据的网关计数为8388688和4194312字节。停止接客后旧连接完成，换会话后旧端口及旧会话数据均被拒绝 |
| `7f337856` | [本机测试工具](tools/live/README.md)、[真实接管开档](../../client/launcher/src/play/tests/dm_live/takeover.rs)、[独立Rust写入](../../client/launcher/src/play/tests/dm_live/writer.rs)及[注册与换会话](../../client/launcher/src/play/tests/dm_live/registration.rs) |

### 游戏关闭和挂起包

下表工作目录均位于`client/launcher/target/`，长路径复测位于`client/mc/1.21.1-neoforge/build/dm-host-e7arK9/windows-long-retest/`。各目录独立建房，不复用游戏数据。

| 工作目录 | 触发动作 | 结果 |
| --- | --- | --- |
| `dm1`、`dm5` | 连续两次请求关闭启动器 | 游戏报告`finished/confirmed`，PG第3版 |
| `dm6` | 游戏线程调用`mc.stop()` | 游戏报告`finished/confirmed`，PG第3版 |
| `windows-long-retest` | 游戏保存返回标题，再关游戏 | 退回标题时已确认并解绑。空闲进程关闭时收到`finished/not_applicable`，保留先前的同步成功结果。最初测试误将两次事件视为同一次，现分开断言 |
| `dm7` | 只断开IPC，核实服务端继续tick，再关闭游戏 | PG第3版。启动器没有收到确认，提示保留本机世界，禁止自动重启 |
| `dm8` | 周期确认后强制结束本次测试JVM | PG第2版，保留`Hosting`和本地世界，提示同步未确认，禁止自动重启 |
| `dm10` | 打包Core在最终挂起包落盘后、上传前调用`dm.inspect` | 启动器日志明确验证6807字节的挂起包。27个文件的路径、大小、SHA-256和修改时间均未变，随后Kotlin正常提交第3版 |

### 真实访客、接管和冻结数据

`dm9`使用开发JAR，SHA-256为`6d000b8aa8d8316ec3950edbc7ee97df28c75692dd3b9e4ab02f34cba322e002`。房主已到第2版，访客按服务端锚点预下载第1版。退出后重新打开缓存并验证完整对象，访客清单与独立服务端清单的压缩文件SHA-256均为`59dcda4ba9d74cb0bcbfcd917d0dad8d9c58991cb3b4608d5c76f7f53802085d`。游戏转发持续4418毫秒，发往房主6301字节、访客179613字节，未计存档HTTP。

房主给访客背包槽4放入11枚金锭，等访客退出后读取玩家档确认写盘。房主正常退出并提交第3版。同一访客身份在新的空目录手动申请接管，续租3次，下载第3版、复核权威版本并从托管目录开档。游戏内核实种子53531、三个维度、离线房主的37颗钻石、当前玩家的11枚金锭和原位置金块。未发布世界，关闭后释放租约。房主、服务端和接管端第3版清单解压后的SHA-256均为`0663e18e9bb0128374e6ed7dd8720ff54b29f01190d306e7469e094cbdc64028`。

[冻结探针](tools/live/CaptureProbe.java)复制同次采集和对应Kotlin归档。第一次`dm5`对比发现`level.dat_old`被错误标为NBT。改为保留清理过的Raw gzip字节，新增用例核对两份level文件都已移除`Data.Player`且原世界未变。下表来自修正后重新采集的`dm9`。

| 版本 | 文件条目 | 槽位 | 对象 | Kotlin字节 | Rust修正前 | 修正后固定原cycle |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 建房DMIN | 35 | 9 | 22 | 18050 | 18068 | 18050 |
| 2 周期DMUP | 36 | 9 | 22 | 12687 | 12700 | 12687 |
| 3 最终DMUP | 43 | 13 | 33 | 20415 | 20451 | 20415 |

[离线校验](../../common/dm-rs/tests/live_capture.rs)核对基准、操作顺序、完整清单、槽位时间戳、元数据和对象字节。固定原cycle后，修正前Zstd帧头合计少33字节，帧体多100字节。只在已知长度的`wire::pack`声明输入大小后，WSL及Windows的三份完整归档逐字节相同。独立生成新cycle的本次试验中第2版多1字节。未改动未知长度的DMWD。样本量不足以推断整体流量和性能收益。

`dm14`在同一轮中启用`--capture --inspect`，使用下节的打包Core、启动器测试程序和最新回环服务。两端真实进房、预下载、房主最终保存、接管续租2次及开档通过。检查18517字节的挂起包前后26个文件均未改变。建房、周期及最终归档分别为18044、14844、18517字节，WSL固定cycle后逐字节一致。房主、服务端和接管端第3版压缩清单的SHA-256均为`c5fdf6be35edeb5c3d7cca31a3599cbed535c2522c62631617fa72284ee0a35c`。

### Rust独立提交和重注册

`dm13`使用更新后的回环服务和打包Core，Core JAR的SHA-256为`4f80626a0e279eeacdc995a318d1ae2be62823c7742d270bfd42e933d44c8afb`。启动器测试程序SHA-256为`8c134d65406076e361088797bdc9aaae9cd041979205a8af0323c750d00ca3cd`。仅复用`dm9`玩家UUID和已关闭游戏的冻结批次，另建账号库及签票服务。在新的空库中只由Rust提交。

1. 发送建房请求后丢弃成功结果，重新打开持久化请求并重发原始DMIN。两次回执一致，PG只生成一个房间。核对离线资格和最新版本，安装第1版后注册真实网关。登记使用模拟游戏端口并拒绝接客。
2. 添加同步区块、重复添加、拒绝旧revision、删除。最终列表恢复原状，revision为3。周期上传成功后主动丢弃响应，用`/status`核对目标及上传摘要，只发出一次上传POST。
3. 关闭首个隧道，等待房间离线，按最新基准重新签票注册。旧会话查询得到`SessionUnavailable`。新会话发出离开通知并在20秒预算内完成最终上传，只发出一次上传POST。元数据为`Clean`，无待提交包。
4. 新服务第3版的manifest SHA-1为`eb5fc970320414b687f33ef8bcb490c7a3e9dea7`。再次用访客账号申请接管、下载和实机开档，核对玩家物品、维度、金块和未发布状态。PG回执与本地元数据及接管基准一致。

这轮未实现运行中房主通过IPC交给Rust写入。真实访客没有连接Rust隧道，租约来自手动申请，接管期间启动新实例。原实例的断线竞选、玩家恢复选择及重新接客仍待联调。

### 本轮测试数

- 共享库默认配置9项、WSL客户端库105项、提交恢复1项通过。真实冻结样本在Windows和WSL各1项通过。客户端库包含Java文件锁和旧版重放。
- Windows上dm-master配合一次性PG18.4完成94项测试，0忽略。Windows启动器DM定向39项通过，1项默认忽略。完整回归913项通过，39项默认忽略。实机用例通过单独运行被忽略的测试入口执行。
- NeoForge定向214项和完整604项通过。已核验JAR、Zstd及打包清单，并在隔离实例运行加入探针的打包Core副本。旧Core对照见[旧版基线](p0-launcher-embedded-baseline.md)。

## 第一轮交付与边界（截至9db43dad）

| 提交 | 实现 | 验证边界 |
| --- | --- | --- |
| `ed09c688`、`3017e309` | [旧版基线](p0-launcher-embedded-baseline.md)、[共享协议](../../common/dm-rs/src/wire/mod.rs)、dm-master调用方、CI和发布输入 | 固定编解码器、双向向量、PG18回归。已发布Core整套联机待测 |
| `70aa84c6`、`52b14be5`、`a5579b2e` | [会话样本](../../common/dm-client-vectors/session.json)、共享Bridge、入口能力、票据、状态与取消、只读DMUP校验 | 真实房主使用模拟启动器。Rust启动器与真实游戏访客未联调 |
| `8b5fad78`、`1bb57c94`、`9db43dad` | [缓存](../../common/dm-rs/src/client/cache/mod.rs)、传输、选举、世界还原、[目录安装与中断续作](../../common/dm-rs/src/client/session/install.rs) | 真实缓存副本和游戏离线开档已测。无活动接管或接客 |
| `d76f5adc`、`26e893ef`、`b4160680` | [冻结批次](../../mc/common/2021/src/client/kotlin/calebxzau/rdi/mc/dm/DmFrozenBatches.kt)、创建记录、提交事务、同步区块、[最终上传预算](../../common/dm-rs/src/client/submit/final_sync.rs) | 独立批次跨端互读、同会话及重新封装后的回执。游戏采集和提交尚未接成同一条Rust写入流程 |
| `f88590bc`、`99b0a935` | [真实HTTP互通](tools/p34-interop.rs)与[启动器流式HTTP适配器](../../client/launcher/src/dm/remote.rs) | 前者使用内存缓冲适配器和模拟网关注册，后者仅编入启动器测试，使用回环对端 |
| `651a329e`、`bd7097cc` | [DMG2客户端](../../common/dm-rs/src/client/tunnel/mod.rs)和[网关回环](tools/dmg2-interop.rs) | 真实网关、模拟Master和游戏端口。未切换真实房主隧道 |

访客预下载试验默认关闭。仅调试构建读取`RDI_DM_PREFETCH_GAME_DIR`，要求指定已存在的游戏实例绝对路径，账号服务和DM使用数字回环HTTP地址。只允许加入启动时指定的房间，协商`join`及`prefetch`，禁用竞选和Kotlin预下载。协商失败或通信中断时停止试验。退出试验实例并移除环境变量后，新启动的游戏恢复常规路径。

## 第一轮实机与数据一致性

1. Windows GraalVM 25.0.2、NeoForge 21.1.250、Create 6.0.10，新建平坦世界。使用独立签票探针、PG18.4、dm-master和dm-gateway，服务副本限制监听回环。私有探针触发建房并模拟启动器IPC。使用的开发JAR SHA-256为`fcf22a8a3b475880f2c608787a5e5030f3ceb5698b03ba521fbbbb260c9aa928`。
2. 游戏发出`dm.attach`，建房第1版，网关注册，周期保存第2版。两次`dm.query`均得到`Connected`和`writer=game`。收到`lifecycle.shutdown`后依次报告`saving_world`、`final_sync`（剩余20000ms）、`finished/confirmed`，随后解绑，退出码0。PG记录第3版及上传与清单摘要。单次本地观测从保存到确认约1.075秒，最终同步约0.233秒。该轮没有访客，不能据此推断迁移收益。
3. [还原测试](../../common/dm-rs/tests/game_cache.rs)把关闭后的游戏缓存复制到新的临时实例。原生Windows和WSL本地临时目录均通过，核对游戏清单、对象及服务端独立清单。第3版的cycle为`01a2b0be-6618-708c-85f0-e3fb4fe9171e`，manifest SHA-1为`70f9c4f884eacbf884f55c9cde77a56f8c08f60f`。
4. 将WSL还原结果复制到新Windows实例的`rdi/dm/hosting/<hostId>/world`，按游戏接管流程使用`WorldOpenFlows`和`LevelStorageSource.createDefault`开档。探针阻止自动托管，未发布端口。世界种子53531，主世界、下界、末地可识别，原离线玩家文件中有37颗钻石，坐标`(0,-60,0)`的金块存在。正常退出后恢复源的23个文件摘要未变。未用原身份登录验证背包归属。
5. 对照组将同一结果复制到普通`saves`，日志出现18次`invalid chunk stream version 8`，金块消失。新副本显式注册ID8后金块恢复。正式托管路径由[mDmRegionFileStorage](../../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/mixin/mDmRegionFileStorage.java)自动注册。**禁止把DM还原目录当普通单机存档直接打开。**

本机证据保存在`client/mc/1.21.1-neoforge/build/dm-host-e7arK9/`的`session.log`、`isolated-2ff0c57d/history.json`、`hosted-session.log`及`offline-2382006c/log.txt`。这些是临时构建目录，不随Git提交。临时数据库与游戏进程已停止。

## 第一轮自动测试与构建

| 范围 | 结果 |
| --- | --- |
| `common/dm-rs` | 默认配置8项。客户端库WSL 96项、Windows 93项，另有回执恢复、Kotlin冻结批次和真实缓存还原各1项在两端通过。显式启用了Java双向文件锁和旧版重放 |
| dm-master、dm-gateway | 临时PG18.4全量92项、网关22项通过。dm-master Linux musl交叉构建成功 |
| HTTP互通 | 旧版编解码器与当前客户端各1项。新客户端测试覆盖DMIN、冷DMWD、热Current、补1个对象、DMPT、竞选、换主、旧会话拒绝和最终保存。故意丢弃周期及最终上传响应，两个版本分别只上传一次。调整临时锚点文件时间以触发调度 |
| DMG2 | 两个访客回环转发、半关闭、503退避、重启重连和失去资格终止。未进行9人压力测试 |
| Windows启动器6.10.1 | DM聚焦33项。完整907项通过、38项默认忽略。另跑IPC大包和模拟JVM关停各1项通过。大包用30张合成图和1000个控制请求，往返P99约6.15ms |
| NeoForge与Java IPC | DM及同步区块定向208项，NeoForge全量598项，独立Java IPC 110项通过。已核对JUnit XML。打包后核对Zstd、JAR及新类，合并后的Core JAR SHA-256为`3b5e4c06b8ef3c2548fc2332c82fb2e105914357d9f5981e82b1a8d9209cdcd6`。该包与实机探针的开发JAR分开验证 |
| Linux x86_64、macOS ARM64 | 共享库交叉编译，启动器`cargo-zigbuild check --locked --offline --bin start --release --target-dir target/zig-check --target aarch64-apple-darwin --target x86_64-unknown-linux-gnu`通过。未验证这两个平台的真实游戏、Slint界面及本机通信 |

### 已遇到的故障

- Windows持有世界锁时改名返回错误5。修复后在改名期间保留DM双锁，短暂关闭世界锁，改名后重新获取并核对目录内容。若版本、身份或现场变化则中止并保留安装记录和救援目录。已模拟多处改名中断，未模拟真实断电。
- WSL在本机`/mnt/c`上执行`renameat2(RENAME_NOREPLACE)`返回错误22。改在WSL本地临时目录和原生Windows各自验证。未降级成允许覆盖已有目录的改名。
- 首次PG18全量测试中`cold_world_is_verified_on_first_read_after_gateway_reconnect`遇到Windows拒绝访问。定向复测5次和全量复跑均通过，首次原因未确认。
- 启动器复测遇到其他快照生成的`rdi-session-resume`类型冲突。定向清理该依赖及`rdi-local-proxy`的dev构建缓存后，DM及完整回归通过。

## 如何复跑

从仓库根目录执行以下脚本。旧版重放脚本会创建输出目录，请使用尚未存在的路径。HTTP测试使用本机已缓存的`postgres:18`镜像、Windows Cargo和Docker，临时数据库只监听回环。

```sh
bash plans/dm/tools/p0-replay.sh /tmp/dm-replay-new
bash plans/dm/tools/p1-legacy.sh
bash plans/dm/tools/p34-interop.sh
bash plans/dm/tools/dmg2-interop.sh
cd common/dm-rs
DM_P0_REPLAY_DIR=/tmp/dm-replay-new RDI_DM_REPLAY_DIR=/tmp/dm-replay-new/run-1 \
    cargo test --offline --locked --features client --lib -- --include-ignored
cargo test --locked --features client --test checkpoint
```

用Windows PowerShell在`client/mc/1.21.1-neoforge`导出冻结批次，再到共享库读入。WSL通过`pwsh.exe -NoProfile`调用。

```powershell
$env:RDI_DM_CAPTURE_TEST_OUT = [IO.Directory]::CreateTempSubdirectory("dm-freeze-").FullName
.\gradlew.bat :test --rerun --tests "*DmFrozenBatchesTest" "-Pkotlin.incremental=false"
Set-Location ../../../common/dm-rs
cargo test --offline --locked --features client --test frozen_batches -- --ignored
```

在`common/dm-rs`运行`cargo test --locked --features client --test game_cache -- --ignored --nocapture`前，设置以下环境变量。测试从游戏缓存副本开始，完全离线。实机开档需另起隔离进程并阻止自动托管。

| 变量 | 值 |
| --- | --- |
| `RDI_DM_GAME_CACHE` | 已关闭的测试实例下`rdi/dm/cache/<origin哈希>/<accountId>/<hostId>`绝对路径 |
| `RDI_DM_SERVER_MANIFEST` | 同一测试房间在dm-master的`manifests/<sequence>_<cycleId>.bin` |
| `RDI_DM_TEST_ORIGIN` | 测试服务规范origin，保留末尾斜杠 |
| `RDI_DM_RESTORE_PARENT` | 可选。指定后在其中新建并保留测试实例，默认自动回收 |

## 下一轮并行安排

- **主agent**固定调试会话的写入方、注册基准、封存和结算接口。接入游戏退出后仍持有写权的任务，未核账前禁止自动重启。
- **A和B**分别负责重注册与挂起包恢复、真实选路及候选上报。先验证同一访客实例取消预下载、等锁、申请租约和补传。
- **C**在游戏接入恢复选择、开档与实时批次交付。凡是Rust接管的写操作都须停用相应Kotlin任务。失去通信时保留现场。
- **D和E**分别测同一世界的性能与传输、真实房主端口和重连。写入与退出联调通过后再切换隧道。三端带Create换主10轮、9个真实客户端、平台实机及回退演练仍待完成。

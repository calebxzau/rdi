# 启动器内嵌DM实施与验收记录

2026-12-26，源码截至`9db43dad`，对应[实施计划](launcher-embedded-rust.md)。本轮使用独立本机服务、临时数据库、测试身份和新建世界。未部署，未推送，未更改生产配置。

**正式游戏继续使用Kotlin管理存档和隧道。** 启动器负责协商、查询、进度及检查冻结包。Rust已能独立完成下载、还原、建房、上传、回执核查与DMG2转发。真实游戏尚未把建房、接管、提交或接客交给Rust。

## 交付与边界

| 提交 | 实现 | 验证边界 |
| --- | --- | --- |
| `ed09c688`、`3017e309` | [旧版基线](p0-launcher-embedded-baseline.md)、[共享协议](../../common/dm-rs/src/wire/mod.rs)、dm-master调用方、CI和发布输入 | 固定编解码器、双向向量、PG18回归。已发布Core整套联机待测 |
| `70aa84c6`、`52b14be5`、`a5579b2e` | [会话样本](../../common/dm-client-vectors/session.json)、共享Bridge、入口能力、票据、状态与取消、只读DMUP校验 | 真实房主使用模拟启动器。Rust启动器与真实游戏访客未联调 |
| `8b5fad78`、`1bb57c94`、`9db43dad` | [缓存](../../common/dm-rs/src/client/cache/mod.rs)、传输、选举、世界还原、[目录安装与中断续作](../../common/dm-rs/src/client/session/install.rs) | 真实缓存副本和游戏离线开档已测。无活动接管或接客 |
| `d76f5adc`、`26e893ef`、`b4160680` | [冻结批次](../../mc/common/2021/src/client/kotlin/calebxzau/rdi/mc/dm/DmFrozenBatches.kt)、创建记录、提交事务、同步区块、[最终上传预算](../../common/dm-rs/src/client/submit/final_sync.rs) | 独立批次跨端互读、同会话及重新封装后的回执。游戏采集和提交尚未接成同一条Rust写入流程 |
| `f88590bc`、`99b0a935` | [真实HTTP互通](tools/p34-interop.rs)与[启动器流式HTTP适配器](../../client/launcher/src/dm/remote.rs) | 前者使用内存缓冲适配器和模拟网关注册，后者仅编入启动器测试，使用回环对端 |
| `651a329e`、`bd7097cc` | [DMG2客户端](../../common/dm-rs/src/client/tunnel/mod.rs)和[网关回环](tools/dmg2-interop.rs) | 真实网关、模拟Master和游戏端口。未切换真实房主隧道 |

访客预下载试验默认关闭。仅调试构建读取`RDI_DM_PREFETCH_GAME_DIR`，要求指定已存在的游戏实例绝对路径，账号服务和DM使用数字回环HTTP地址。只允许加入启动时指定的房间，协商`join`及`prefetch`，禁用竞选和Kotlin预下载。协商失败或通信中断时停止试验。退出试验实例并移除环境变量后，新启动的游戏恢复常规路径。

## 实机与数据一致性

1. Windows GraalVM 25.0.2、NeoForge 21.1.250、Create 6.0.10，新建平坦世界。使用独立签票探针、PG18.4、dm-master和dm-gateway，服务副本限制监听回环。私有探针触发建房并模拟启动器IPC。使用的开发JAR SHA-256为`fcf22a8a3b475880f2c608787a5e5030f3ceb5698b03ba521fbbbb260c9aa928`。
2. 游戏发出`dm.attach`，建房第1版，网关注册，周期保存第2版。两次`dm.query`均得到`Connected`和`writer=game`。收到`lifecycle.shutdown`后依次报告`saving_world`、`final_sync`（剩余20000ms）、`finished/confirmed`，随后解绑，退出码0。PG记录第3版及上传与清单摘要。单次本地观测从保存到确认约1.075秒，最终同步约0.233秒。该轮没有访客，不能据此推断迁移收益。
3. [还原测试](../../common/dm-rs/tests/game_cache.rs)把关闭后的游戏缓存复制到新的临时实例。原生Windows和WSL本地临时目录均通过，核对游戏清单、对象及服务端独立清单。第3版的cycle为`01a2b0be-6618-708c-85f0-e3fb4fe9171e`，manifest SHA-1为`70f9c4f884eacbf884f55c9cde77a56f8c08f60f`。
4. 将WSL还原结果复制到新Windows实例的`rdi/dm/hosting/<hostId>/world`，按游戏接管流程使用`WorldOpenFlows`和`LevelStorageSource.createDefault`开档。探针阻止自动托管，未发布端口。世界种子53531，主世界、下界、末地可识别，原离线玩家文件中有37颗钻石，坐标`(0,-60,0)`的金块存在。正常退出后恢复源的23个文件摘要未变。未用原身份登录验证背包归属。
5. 对照组将同一结果复制到普通`saves`，日志出现18次`invalid chunk stream version 8`，金块消失。新副本显式注册ID8后金块恢复。正式托管路径由[mDmRegionFileStorage](../../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/mixin/mDmRegionFileStorage.java)自动注册。**禁止把DM还原目录当普通单机存档直接打开。**

本机证据保存在`client/mc/1.21.1-neoforge/build/dm-host-e7arK9/`的`session.log`、`isolated-2ff0c57d/history.json`、`hosted-session.log`及`offline-2382006c/log.txt`。这些是临时构建目录，不随Git提交。临时数据库与游戏进程已停止。

## 自动测试与构建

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

- **主agent**固定正式启动器和Core组合，先用隔离服务补齐只读联调及关闭验收。维护游戏实例绑定、唯一写入方和切换开关。
- **A**补断电、孤立上传和回退演练，核对启动器退出后已封存事务的持久状态。**B**对接真实访客下载、凭据和选路，在独立实例核对流量和竞选隔离。
- **C**对接游戏恢复选择、接管开档及冻结交付。**D**核验配套旧Core和固定世界基线，准备三端与9人验收。**E**在独立网关测试重注册与离开并发。
- 真实访客通过后验证接管开档。完成创建、周期保存、最终保存及重注册核账后再切换房主隧道。未通过[第7节](launcher-embedded-rust.md#7-验证命令与最终验收)前保持正式写入方和旧实现。

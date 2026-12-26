# DM在RDI启动器进程内运行的实施计划

已选定启动器内嵌Rust库、共享Kotlin Bridge和分版本游戏适配层。启动器与游戏使用[RDI本机通信协议](../rdi-ipc.md)。6.10.0原有DM路径继续由NeoForge客户端执行。下文以`d64ef6c6`的源码为实施起点，发布状态另行核对。

前期按[第5节](#5-实施顺序与subagent分工)拆分协议、入口、游戏、基线和隧道。第四轮由主agent集成，3个新subagent分别负责存档恢复与互通、隧道与启动器入口、实机与性能对照。具体任务与验收见[第6节](#6-分步实施与验收)。

**实施进度（2026-12-26）**　1.21.1 NeoForge已接通[启动器写入方](../../client/launcher/src/dm/managed.rs)、[房主隧道](../../client/launcher/src/dm/hosting.rs)和游戏适配层。P7将新版启动器和支持双能力的Core配对时的默认写入方、房主隧道切到Rust。旧Core或显式回退保留Kotlin。P8重新验证默认入口和退出流程。以上均指工作区源码，未发布。详见[实机与构建记录](launcher-embedded-validation.md)、[恢复验证](launcher-embedded-recovery.md)、[换主和传输对照](launcher-embedded-performance.md)及[复跑工具](tools/live/README.md)。

| 阶段 | 已交付和验证 | 边界 |
| --- | --- | --- |
| P0、P1 | 固定源码重放、共享协议、旧Core互读、三版真实冻结归档按相同cycle逐字节比对、PG18回归 | 回环应用层字节用于估计外网流量 |
| P2 | 能力、票据、进度及取消、Slint MCP入口、超时后继续等待、强制结束和重开 | 使用模拟Master及本机签票。实机关闭由测试调用启动器会话方法 |
| P3 | 手动接管、访客预下载、多人候选、落选重进、同实例换主、恢复与ESC。验证下载中断、箱子及离线玩家物品 | 玩家选择后的版本变化及失权由回环代理注入。取消预下载到接管同步4193毫秒，包含选举 |
| P4 | 建房、周期及最终保存、回执丢失、重注册及重新封装、最终包超时恢复 | 退出重注册只使用同一次20秒预算，不在活动会话切换写入方 |
| P5、P6 | 三客户端连续换主10次，最终确认第33版。九客户端连续同时在线75.045秒。旧Core可重开Rust保存的第3版并上传第4版 | 验收限本地。正式窗口关停、macOS原生通信、扩大启用及清理旧实现另行安排 |
| P7 | 新版Core与启动器默认使用Rust写入和房主隧道，支持HTTPS、主备线路和新会话切回Kotlin | 已验证本机双端HTTPS和回环服务，未部署 |
| P8 | Windows桌面实机通过，客户端与服务端开发环境统一至NeoForge 21.1.265。该版本已验证HTTPS手动重开和三端换主 | 桌面关停用真实房主，超时重试用模拟JVM。Linux原生IPC通过，macOS原生未验 |

## 1. 目标与约束

面向2～9人熟人联机。由启动器进程内的独立Rust库承担存档同步和隧道，复用现有Tokio运行时。Minecraft继续控制实时世界和玩家交互。正常游戏只需要启动器和游戏，DM不增加可执行文件、常驻系统服务或独立工作进程。

- 首要约束是公网流量。保留DMPT补丁链、DMWD跨条目压缩、对象去重、缺失条目批量补齐、区块缓存、pcache及挂机暂停。继续按标记区块和玩家周围3×3保留集采集，保持同步区块归属及配额语义。
- 服务端维持[存档协议v3](../dm-world-prefetch-and-delta-sync-v3.md)及[网关DMG2](../../server/dm-gateway/README.md)。保留可与已发布客户端互通的测试。初期不变更数据库、锚点策略、票据格式和网络地址。
- 跨MC版本复用客户端业务逻辑。P0～P6先完成1.21.1 NeoForge解耦，后续按[版本适配顺序](#后续版本适配顺序)逐个接入。同一房间仍要求兼容的MC版本、Loader和整合包。本计划不含跨版本联机、存档升级或降级、自动圈定建筑区块及P2P。
- 重点测量游戏堆峰值、GC停顿、接管延迟及两进程总内存。采集仍在游戏内，先记录基线再判断收益。
- 玩家可通过现有启动器界面、命令和Agent了解同步状态。保存、租约判断、恢复校验和取消由确定性代码执行，禁止自动替玩家选择损坏的本地副本。

## 2. 代码边界和依赖方向

新增独立库 `common/dm-rs/`，包名暂定 `rdi-dm`。默认只编译协议和对象原语，启动器开启 `client` feature。服务端和启动器各自通过路径依赖使用它。协议层不引用Slint、Minecraft、SQLx、Axum、主站配置或启动器全局状态。

| 位置 | 职责 | 从哪里迁移 |
| --- | --- | --- |
| `common/dm-rs/src/wire/` | Version、Manifest、Delta、对象标识、编解码、流式校验、补丁和补缺协商 | `server/dm-master/src/v3/{binary,manifest,stream,sync}.rs` |
| `common/dm-rs/src/client/` | 客户端DM会话、预下载、接管申请与续租、取消、恢复流程、同步区块请求、缓存、磁盘事务、存档还原、传输、重试及隧道 | 迁移NeoForge的`dm/v3/`、`DmWorldCache`、`DmWorldSession`、`DmHttpClient`、`DmHostTunnel`，拆出`DmParticipantSession`、`DmTakeoverService`和`DmWorldCheckpointService`中的业务流程 |
| 启动器通用IPC层 | 进程绑定、单次连接、握手、通信状态、能力协商及退出协调 | 复用`src/ipc/`和`play/lifecycle.rs`，补充DM任务对关闭、重启和版本占用的约束 |
| `client/launcher/src/dm/` | 绑定DM会话、身份和票据提供器、DM能力判断、状态展示及最终保存协调 | 接入通用IPC层、`play/room.rs`、UI及MCP |
| 共享Kotlin Bridge | 复用通用Java IPC客户端，处理DM业务编解码、任务回调、状态通知和版本适配接口 | 在`mc/common/2021/src/client/kotlin/calebxzau/rdi/mc/`下新增`dm/`，由[GameIpc.kt](../../mc/common/2021/src/client/kotlin/calebxzau/rdi/mc/ipc/GameIpc.kt)接线，Bridge隔离Minecraft和Loader类型 |
| 各版本Mod适配层 | 世界锁、注册表指纹采集、登录握手及入服校验、保留集、原版保存屏障、同tick采集与NBT冻结、界面与命令、打开世界、发布集成服务器、区块网络缓存和挂机检测 | 以NeoForge的`DmSaveHealthTracker`、`DmTickCapture`、`DmCheckpointKeepSet`及相关Mixin为首个实现 |
| `server/dm-master/` | 路由、Mod指纹与创建业务、鉴权、PG回执、服务端对象池、journal、GC及锚点调度 | 保留`storage.rs`、`distribution.rs`及依赖服务端模型的`Creation`，使用共享协议类型 |

先移动共享类型和测试，再改调用方。服务端先通过原`v3`模块重导出，避免无关重命名。独立运行共享库测试，确保仅协议配置不会引入客户端网络及UI依赖。

### 2.1 多版本边界

启动器维护一份DM能力表，供[启动与安装检查](../../client/launcher/src/play/room.rs)、[MCP建房](../../client/launcher/src/mcp/host_creation.rs)、[MCP安装](../../client/launcher/src/mcp/hosts.rs)及界面共用。启动前按MC版本、Loader和Core判断可用入口，握手后取双方实际能力的交集。加入、托管、接管分别放行。仅支持加入的客户端不参与接管竞选。保留1.20.1传统房间入口，DM失败时不得自动改建传统房间。

MC版本、Loader、存档布局、IPC版本和DM存档协议版本分别管理。Rust用`WorldLayout`集中处理存档还原时的目录与区域文件映射。Mod按当前版本的游戏语义采集玩家、实体、区块和世界数据。双方使用相同的路径样本验证读写结果。无法识别布局时禁止托管或接管。

| 内容 | 1.20.1与1.21.1 | [26.1存档变更](https://www.minecraft.net/en-us/article/minecraft-java-edition-26-1) |
| --- | --- | --- |
| 主世界、下界、末地 | 世界根目录、`DIM-1/`、`DIM1/` | `dimensions/minecraft/`下的`overworld/`、`the_nether/`、`the_end/` |
| 玩家、进度、统计 | `playerdata/`、`advancements/`、`stats/` | `players/data/`、`players/advancements/`、`players/stats/` |
| `level.dat`中的单人玩家身份 | `Data.Player` | `singleplayer_uuid`引用玩家文件 |

现有[v3清单](../../common/dm-rs/src/wire/manifest.rs)可表达`dimensions/<namespace>/<path>`。26.1适配时仍需用真实存档验证单人玩家身份、离线玩家位置、世界数据文件和换主后的背包归属。后续MC版本逐版确认布局。

## 3. 启动器与游戏之间的契约

1. **启动时连接，按需运行DM。** 遵循[RDI本机通信计划](../rdi-ipc.md)。启动器通过`-Drdi.ipc.port`和`-Drdi.ipc.instance`引导，每次游戏启动只绑定一条回环TCP连接。普通单机可中途执行`/rdi host create`。首次使用才创建DM任务，退出房间后释放，保留通用连接。
2. **协商能力。** 握手后核对DM端点、存档布局和操作能力。IPC的`instanceId`标识本次游戏启动，与整合包实例ID、房间ID、网关sessionId和接管claimId分开保存。每次进入房间只接收当前DM会话及操作的回调。
3. **固定操作归属。** 进入房间前按能力和迁移阶段选定写入方。同一房间会话的每种写操作只允许一个执行方。需要IPC的路径握手失败时明确报错，进入写入流程后不能因IPC中断直接切换回Kotlin。
4. **状态和取消。** 请求携带操作ID、DM会话标识及期望基准，回复区分已接收、进度、完成、可重试、需玩家决定、已取消和终态失败。重发同一请求返回既有结果。IPC取消后须等阻塞任务放弃写权限才能确认DM写操作已取消。对未知写入结果先核查磁盘和服务端。
5. **传递大数据。** Mod将冻结后的区块和世界文件按批放入游戏实例下的私有暂存目录，交接相对路径、类型、长度、摘要与完成标记。Rust流式读取并确认释放。严禁读写运行中世界的活动区域文件。拒绝越界、链接、重复及大小写冲突。限制未确认批次和在途字节数，测量临时磁盘写放大。进度可合并，最终回执不得丢弃。

| 操作组（拟定） | 输入与完成条件 |
| --- | --- |
| `Attach / Query / Operation / Cancel` | 在现有IPC连接上绑定DM会话。启动器查询游戏状态，游戏按操作ID查询或取消启动器任务。可多次查询，无重复副作用 |
| `Prefetch / PrepareTakeover` | 带候选身份和缓存版本，返回已验证版本或待确认的恢复选项，接管成功后给出受控世界路径 |
| `Create / BeginCheckpoint / Seal / Submit` | 提交冻结批次，封存后返回可恢复标识，服务端确认后独立返回已确认版本 |
| `WorldOpened / StartTunnel / Leave / Detach` | 世界打开及Mod校验成功后交付本机端口，网关确认注册后方可接客，最终保存处理完才解绑DM会话 |

## 4. 关键状态与失败处理

### 4.1 预下载与接管

- 每个游戏会话拥有取消令牌和受监督的任务集合。缓存以规范化origin、账号、hostId隔离。另对同一游戏目录下的`hosting/<hostId>`加互斥，覆盖多开游戏和不同账号。核对Kotlin现有origin哈希的字节编码与旧备用域名兼容规则，使用固定路径样本验证。
- 低优先级预下载跟随锚点。接管先取消在途预下载并等待释放锁，再使用接管资格协商最新权威版本。断流保留已验对象，HTTP 410重新协商，补丁缺失或不可用时按v3回退。每批最多256项、解压后64MiB。无缓存走DMWD，禁止额外全量下载做影子对比。
- 在空的私有目录还原RAW、压缩NBT、region、entities、poi及外置`.mcc`。复用现有区域写入格式，检查负坐标、维度、槽位、时间戳和超大区块。核对清单与权限后才交接目录。Mod持有原版世界锁，Rust不得在游戏使用世界时替换目录。
- **还原后从`rdi/dm/hosting/<hostId>/world`开档。** 1.21.1的[游戏适配器](../../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/mixin/mDmRegionFileStorage.java)在托管路径自动注册ID8。直接复制进普通`saves`曾导致游戏跳过区块并重新生成地形。救援、验证和回退均须保留支持ID8的加载路径。
- 玩家选择恢复时释放缓存锁，回来后重新检查元数据、实际文件、租约和权威版本。ESC等于取消。覆盖前保留最近一份有效救援副本，清理不得碰活动锁、待确认上传、唯一恢复副本或其他账号的文件。

### 4.2 建房、周期保存与退出

1. 建房由Mod确认整合包及存档，Rust持久化原始DMIN和UUIDv7创建请求ID。结果未知时使用原请求重试。收到永久hostId和首版回执后，核对最新版本与托管资格再打开世界。
2. 沿用[现有保存周期](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldSyncTiming.kt)，默认60秒，根据停顿在60～300秒间调整，挂机时暂停。Mod执行原版保存屏障、临时槽位检查、保留集健康检查及一致性采集。持续阻塞30秒时保留点名提醒。采集失败不能提交半份快照。
3. Rust以最后确认版本生成DMUP，先同步写入并原子替换上传体，再持久化`session-meta.json`里的待提交记录。复用相同会话原始字节重试。回执丢失且网关会话有效时先查`/status`。重注册前通过`getHost`核对注册基准，[服务端要求活跃会话](../../server/dm-master/src/http/worlds.rs)，收到`Ready`后才可查`/status`和补交。匹配序号、cycle和manifest摘要，按当前协议核对上传摘要。确认后发布本地清单、更新元数据，最后清理暂存。
4. 换会话时沿用`DmWorldSession`的规则。已确认目标直接结算，原基准仍有效才允许重新封装最终上传，旧周期任务可重新采集。服务端已前进到其他版本时停止写入并保留现场。严禁仅凭序号相同推进基准。
5. 退出进入Leaving，停止新任务并让位给最终保存。复用NeoForge提交`5ca6ab9c`的[游戏窗口关闭和保存退出路径](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmClientEvents.kt)。重复退出只执行一次最终同步。本地世界保存结束、`ServerStoppedEvent`进入`runFinal`时开始20秒预算。迁移后沿用此起点，以单调时钟扣减并传递剩余时长，重试不重置。确认成功才标记Clean，失败或回执未知分别保留FinalSaveFailed或FinalUploadTimedOut及相应证据。
6. 启动器普通关闭、更新重启、结束或重启游戏共用`lifecycle.shutdown`，按`lifecycle.shutdown_progress`区分本地保存、最终同步和结果。游戏自行关闭也上报进度。结合[IPC退出协调](../rdi-ipc.md#42-退出协调与进程保护)调整强杀路径、重新启动等待和关闭标记。启动器保持界面和同步任务可用，在通用后台任务3秒关闭步骤前等待DM结算。超时后允许继续等待或显式强制结束并提示回档风险。收到退出请求、进程退出或连接断开均不得视为同步成功。

### 4.3 故障隔离与崩溃恢复

- 停止新请求，撤销当前DM会话的写权限，取消网络读写，等待任务和文件锁释放。阻塞压缩和文件I/O使用有界队列，分批检查取消信号。无法收回的阻塞任务将对应房间置为不可写，禁止第二个执行方抢锁。独立任务panic应报告给会话管理器。
- 心跳超时暂停新业务并继续探测，不中断正在保存的游戏。IPC断开后不重连。若启动器仍在，依赖IPC的DM停止接客和新增写入，保留本地存档并核查未知事务。确认启动器崩溃时由进程保护回收游戏。下次启动从持久化记录核对最新版本、未确认提交和托管权。其他玩家已接管时只允许保全本地副本和作为访客重进。
- 游戏崩溃后停止隧道和预下载，只处理已封存的事务。未完成冻结不得作为最终存档。启动器和游戏同时崩溃时从持久化记录恢复，先判定可恢复性再清理磁盘。
- 隧道延续DMG2、每访客独立连接、重同步、半关闭和终态拒绝规则。注册等待和503采用退避，失去资格后不得自动覆盖新房主。测量沿用24小时上行缓存、真实传输更新和无记录时512KiB探测，下载仅取实际传输速率。

## 5. 实施顺序与subagent分工

P0～P6表示交付顺序。主agent先按5.1固定基线版本和首批接口，再按下表分派。各subagent用固定样本或模拟实现独立开发，主agent合并后接入真实依赖，按第6节验收。表中人数只计subagent。

| 轮次 | 人数 | A 协议与磁盘事务 | B 启动器入口与网络 | C 游戏与Bridge | D 测量与存档转换 | E 隧道 |
| --- | ---: | --- | --- | --- | --- | --- |
| 1 同时启动P0、P1、P2 | 4 | P1提取v3并接回dm-master | P2a能力、入口、票据、选路 | P2b共享Bridge和只读接入 | P0固定旧版基线及重放数据 | — |
| 2 P3与P5a | 4～5 | P3a对象池、锁、恢复 | P3b传输、候选、接管 | P3c访客与开世界适配 | P3d还原和独立校验 | P5a可提前做协议与回环测试 |
| 3 P4 | 4 | P4a创建与上传事务 | P4b写请求与同步区块 | P4c采集、建房和退出 | P4d批次校验与封装 | — |
| 4 P5联调 | 3 | 回执与换会话故障测试 | — | P5b端口、登录与游戏状态 | — | P5a收尾并联调真实网关 |
| 5 P6验收 | 3 | 恢复、旧版互通与回退 | 平台、启动器与MCP回归 | — | 三端换主、9人压力和流量对照 | — |

**只用4个subagent时**，B完成P4b后接手P5a，第四轮由A、B、C执行。若只有3个subagent，保留A、B、C，主agent承担D的基线、互通和验收工作，A在P3a后做P3d、P4a前做P4d，B仍负责P5a。第五轮验收通过后再由C单独清理旧代码。

### 5.1 主agent先确定的接口

1. **把基线和开发目录分开。** 记录启动器、Core、dm-master、dm-gateway的提交、构建参数和产物摘要。D在固定的旧版副本上跑P0。另准备可与新服务互通的已发布客户端，分别记录版本。禁止在基准存档原件上做故障试验。
2. **固定DM业务消息。** 建议在`common/dm-v3-vectors/`旁另建`common/dm-client-vectors/`存放跨端JSON、磁盘目录和冻结批次样本。沿用IPC v1帧和`dm.v1`只读方法，单独协商新增操作。约定游戏→启动器的`dm.attach`、`dm.operation`、`dm.cancel`、`dm.detach`和第3节各业务请求，保留启动器→游戏的`dm.query`。明确错误、重试、过期会话和终态的双端预期。
3. **分清标识。** 每次进入房间分配`dmSessionId`，从单机建房时允许尚无`hostId`。把会话绑定到本次启动的`instanceId`、账号、固定origin和实例目录。每项操作使用`operationId`，重发同一内容查原结果，同ID换内容拒绝。候选`candidateId`、租约`claimId`、网关`sessionId`和创建`createRequestId`各有用途。新增UUID用v7。跨重启按创建请求或挂起上传记录核查，不能靠内存中的操作表去重。
4. **在对应轮次开始前固定数据交接。** P3约定只读对象源、已校验的清单与版本、接管资格、恢复选项和受控开档路径。P4约定基准槽位、冻结批次、封存凭据及上传回执。P5a只依赖版本、票据提供器、注册基准查询和隧道事件接口。主agent先提供可编译的接口声明，配上成功和失败样本各一份，再分派实现。

### 5.2 独占文件和合并责任

下文Rust业务目录相对`common/dm-rs/src/client/`，启动器目录相对`client/launcher/src/`，游戏类名指NeoForge 1.21.1对应源码。每人同时负责自己模块的测试。

| 负责人 | 独占改动范围 |
| --- | --- |
| 主agent | 共享接口和跨端样本索引，各crate入口、`common/dm-rs/src/client/mod.rs`、启动器`dm/mod.rs`、Cargo依赖与锁文件、Gradle源码集、CI及发布输入。启动器`dm/session`、`play/{dm_ipc,lifecycle,mod,restart,recovery}.rs`、`app.rs`、`closing.rs`、`update_ui.rs`与会话开关 |
| A | `common/dm-rs/src/wire/`、dm-master的`src/v3/mod.rs`、调用方和测试，随后独占`cache/`、`session/`、`create/`、`submit/`。只有这一组代码能发布本地清单、替换托管目录和更新`session-meta.json` |
| B | 启动器`dm/{capabilities,identity}.rs`、`api/{dm,dm_route}.rs`、`play/room.rs`、`rooms_ui.rs`、`mcp/{host_creation,hosts,game,tools}.rs`，Rust库`remote/`、`transfer/`、`takeover/`、`sync_chunks/` |
| C | 共享Kotlin Bridge、`GameIpc.kt`、NeoForge的`dm/`和`syncchunk/`适配器。游戏侧只由C修改`DmHostService`、`DmWorldCheckpointService`及对应事件 |
| D | 独立基准脚本、离线重放与验收记录，`layout/`、`materialize/`、`staging/`、`builder/`。只向私有目录写候选产物，交A发布 |
| E | `tunnel/`和DMG2回环测试。通过接口索取票据与注册基准，不能自行更新存档或修改游戏适配器 |

主agent统一接入依赖并更新锁文件，A先交协议类型，随后接dm-master，启动器再启用`client`。并行构建用独立工作目录或目标目录，同一份Gradle输出、PG库、端口和游戏实例只交给一组测试使用。每轮交回改动清单、确切测试命令与结果、失败样本位置及未测项。按P批次独立提交，提交说明用英文，避开已有无关改动。

### 5.3 哪些步骤必须串行

| 先完成 | 才能执行 | 此前可以做 |
| --- | --- | --- |
| P1共享类型和P2消息样本 | P3接入真实缓存、HTTP和游戏 | P0、P1、P2可在不同副本并行，P2用固定JSON测，不依赖完整客户端库 |
| P0基线、P1互通、P2只读联调 | P3在本地实例启用Rust预下载 | 先做离线重放。预下载试验会话关闭竞选，禁用同一会话的Kotlin预下载 |
| P3锁、挂起记录读取、还原和开档验证 | P4用真实存档测试建房、周期及最终保存 | 按已定的批次样本编写采集端和封装端。P3接管只在隔离副本验证到开档，禁止自动注册接客 |
| P4创建、上传、最终保存及重注册核账通过 | P5切换真实房主隧道 | P5a可用模拟注册基准和本地网关开发。P4测试继续用Kotlin隧道，存档事务统一交Rust |
| P5断线、退出、换主全部通过 | P6扩大启用范围，最后清理旧实现 | 先准备平台构建、回退样本与实机脚本 |

**主agent按以下顺序联调。** 每步保留可独立复跑的测试，便于定位首次出现差异的环节。

1. P3先用A的对象池和D的还原器重放固定样本，再接B的真实下载与租约，最后由C打开游戏世界。访客预下载与接管开档分两次试验，分别设置权限。
2. P4先让D用固定批次生成DMIN和DMUP，由A持久化并模拟丢回执。再接B的本地服务请求，最后换成C的真实采集。按建房、周期保存、最终保存、断线重注册的顺序跑通。
3. P5保持同一份世界和故障脚本，只替换隧道。对比P4与P5的注册基准、回执、最终清单和访客重进结果。

## 6. 分步实施与验收

各项按本地开发实例的验证结果勾选。回环故障注入、离线重放和真实游戏分别记录。涉及发布、平台实机或正式界面的组合项，尚缺其中一环时保留未勾选状态。

### P0　建立可复跑基线

- [x] **D** 复用[已有实机记录](p0e-v3-validation.md)的测量方法，准备带Create的固定世界、Mod和注册表指纹、账号、网络限速、操作序列和复位脚本。保留脱敏的冷启动DMWD、连续DMPT、缺项补齐、DMIN、DMUP及对应清单和磁盘状态。旧记录只覆盖双客户端的3次换主。
- [x] **D** 在本地服务跑冷缓存、热缓存、少量缺失、断流、换主、挂机和退出。分别记录同步请求、隧道转发、回环IPC、进程I/O、峰值空间和第7节性能指标。用本地服务收发量估算公网字节，标明统计层级。分段记录旧连接结束到新房主注册、注册到访客重进的耗时。重置后复跑，核对清单和对象集合。合成流和真实游戏数据分别标注。
- [ ] **D** 单独统计暂存目录读写。现有进程I/O包含网络和其他文件，按秒采样的目录峰值还会遗漏短时文件。

### P1　提取共享协议

- [x] **A** 将[服务端v3](../../server/dm-master/src/v3/)的`binary/manifest/stream/sync`及纯协议测试移到`wire/`。保留服务端`Creation`、`storage`、`distribution`和`reader_does_not_recreate_deleted_host`等存储测试。按使用点开放帧压缩、补丁上限错误、`Envelope::read_header/encode_with_frames`、`Entries::keys`等必要接口。保留原v3重导出并逐一编译调用方。
- [x] **主agent** 把新crate加入[发布输入](../../client/launcher/tools/release/config.py)的`INPUTS`、[平台CI](../../.github/workflows/launcher-platforms.yml)的`push.paths`，新增独立库测试，核对相关缓存键。服务端[现有构建脚本](../../server/dm-deploy/build-linux.ps1)直接从crate构建，验证路径依赖能交叉编译。按第7节运行两种feature配置和隔离PG18回归。
- [x] **A与D** 双向读取[已有固定向量](../../common/dm-v3-vectors/README.md)，各自独立导出到临时目录，更新迁移后的测试入口说明。用旧客户端对新dm-master跑建房、下载、上传、查回执和接管。不得通过重新生成两端期望值来消除差异。

### P2　补齐DM业务会话，游戏继续写入

- [x] **P2a · B** 建能力表。统一启动、安装、建房、列表与详情的判断，主agent接入首页和`expect_ipc`。把[mcp/game.rs](../../client/launcher/src/mcp/game.rs)对固定写入方和布局的断言改为核对协商结果。UI与MCP展示同一会话的阶段、最后确认版本及失败原因。回归无Core、仅加入、1.20.1传统房间、未知布局和握手失败。
- [x] **P2a · B** 复用[选路](../../client/launcher/src/api/dm_route.rs)和[现有API票据](../../client/launcher/src/api/dm.rs)。按启动账号提供`api/tunnel/join`，后两者绑定房间。对齐Kotlin的刷新、暂时离线和401失效处理。Master和网关分别回退，保留规范origin。验证切换登录账号不会串用票据，结果未知的写请求不随线路切换盲重放。
- [x] **P2b · C** 用共享Bridge封装DM消息和异步结果，由`DmIpc`提供与游戏命令一致的状态，保留游戏端离线锁和玩家选择。游戏主线程只处理世界与UI。验证返回标题后复用连接、重复进入同一房间、单机中途建房、旧会话回调和ESC取消。
- [x] **主agent** 扩展[现有处理入口](../../client/launcher/src/play/lifecycle.rs)，将`dm.inspect`与新请求分派到当前实例。`GameIpc.callDm`现有10秒超时只约束单次RPC。耗时任务由会话监督，短请求返回已接收，`dm.operation`读取进度或终态。IPC取消和断连可能中止处理请求的任务，须另行确认业务任务释放写权。用模拟写任务测取消竞态、迟到回复和任务异常。
- [x] **主agent与C** 启动器测试进程接入真实游戏。用游戏关闭方法、返回标题、重复关闭启动器、仅断IPC及强制结束测试保存和重启状态。用真实最终挂起包核验`dm.inspect`不改盘。
- [x] **主agent与C** [P8桌面测试](launcher-embedded-desktop.md)分别通过GLFW窗口关闭标志和Slint启动器关闭触发真实游戏最终保存，核对本地和数据库回执。
- [ ] **主agent与C** 继续等待及强制结束已用模拟JVM验证，长暂停已用Linux IPC验证。崩溃重开已用[独立启动器测试进程和真实游戏](launcher-embedded-validation.md)验证，尚未通过Slint界面端到端复测这三类场景。

### P3　先离线还原，再验证接管

- [x] **P3a · A** 对照[DmWorldCache](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldCache.kt)和`v3/ObjectStore.kt`，实现旧目录读取、暂存、补缺、发布、修复和清理。用Kotlin产出的路径样本验证`SHA1(DataOutputStream.writeUTF(origin))`，包含两字节长度前缀。只兼容`DmWorldSession.readFrom`已允许的旧备用域名到主域映射。
- [x] **P3a · A** 按顺序获取`cache/<env>/<account>/<hostId>/lock`和`locks/<hostId>/lock`，同时限制进程内并发。验证Rust和Java双向互斥，Unix可参考[现有文件锁](../../common/anvilrw-rs/src/snapshot.rs)。读旧元数据与挂起包，区分已确认、可恢复、已损坏和他人接管。玩家决定前释放锁，决定后重验。模拟不同账号共用游戏目录、同大小损坏对象、空间不足和清理撞上活动世界。
- [x] **P3b · B** 实现`/sync`、`/entries`和流式校验。对P0数据逐个重放Current、DMWD、DMPT链及清单补缺，测410、断流、损坏字典、成员资格失效和取消。整条数据流校验通过后才允许发布清单。对照请求日志核对续传只补缺失或校验失败的对象。
- [x] **P3b · B** 迁移`DmParticipantSession`的候选上报和`DmTakeoverService`的申请、续租、释放、落选重进。游戏提供启动耗时、最大堆、处理器数与注册表指纹。下载只用真实样本，上行沿用24小时缓存及缺失时单次探测。换主前取消预下载并等待任务释放锁。
- [x] **P3c · C** 适配`DmJoinScreen`、`DmParticipantSession`、`DmTakeoverService`和`DmRecoveryScreen`。保留Mod差异确认、玩家决定、世界锁及主线程开档。独立试开档时阻止自动托管，同实例换主时复用原DM会话。
- [x] **P3b、P3c** 实机覆盖手动接管界面、多候选落选重进、ESC、玩家选择期间版本变化、下载未结束时断线和失去资格时中止开档。
- [x] **P3d · D** 按[Materialize.kt](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/v3/Materialize.kt)从空目录写出世界。[anvilrw-rs的rewrite](../../common/anvilrw-rs/src/region.rs)需要已有源文件。覆盖负坐标、槽位0/1023、自定义维度、region/entities/poi、压缩类型8和占用至少256扇区时的外置`.mcc`。核对`level.dat`和`level.dat_old`都已去掉`Data.Player`，用独立读取器比较解压后内容，再进游戏验证背包、离线玩家和方块实体。
- [x] **主agent** 离线回放、访客预下载和隔离接管开档分别通过。核对权威版本、清单、对象、离线房主与接管玩家背包，接管实例未发布。
- [x] **主agent** 在同一访客实例里从锚点切换到接管，核对会话、权威版本、托管目录、背包和方块，接管后发布并最终保存。
- [x] **主agent** 记录[下载中断与实际补传量](launcher-embedded-validation.md#断流和同步区块)。Kotlin与Rust对照使用互相独立的副本。
- [ ] **主agent** 单独测量锁交接耗时。现有4193毫秒是从原下载连接关闭到接管同步的区间，包含选举。

### P4　建房、周期保存与最终保存

- [x] **P4a · A** 按[DmWorldSession](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldSession.kt)实现创建记录、挂起上传、确认、重新封装和崩溃重开。创建前持久化账号、origin、请求ID、原始DMIN及摘要。原`create-*`的`upload.started`只保护现场。重试同一请求可返回首版回执，打开前另查当前权威版本和离线资格，禁止用首版覆盖已前进的房间。
- [x] **P4b · B** 实现`POST /hosts`、`/upload`、`/status`、离开通知和同步区块读写。区分成功、永久拒绝、可重试错误和结果未知，由A的事务逻辑裁定是否重发。沿用`expectedRevision`、`ownerId`和房间总配额，超时先重读列表。仅回执匹配、上传至少512KiB且持续至少100ms才更新测速缓存。
- [x] **P4c · C** 按`DmHostCreationService`区分建房的完整本机副本与只含保留集的公网初始快照。保留原单人世界。在`SyncChunkService`替换`DmSyncChunkSessionController.Transport`，接入`DmCapturedRegions`、`DmTickCapture`和`DmWorldCheckpointService`，从已确认的清单获取槽位，交付同tick冻结结果和保留集。保留`prepareFinal`与`runFinal`的时序。回执确认后才更新`DmConfirmedColumns`。
- [x] **P4b、P4c** 在真实游戏里验证区块重复添加、满额、非所有者删除、采集期间修改及换会话迟到回复。
- [x] **P4d · D** 每个批次携带操作ID、序号、文件或槽位清单、长度和摘要。逐批校验、确认释放，封存时核对批数和完整文件列表。槽位明确区分写入、删除和沿用，缺批不得推断删除。保留未变槽位时间戳，按[DmWorldBuilder](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldBuilder.kt)在`REUSE_BASE`前逐字节比对新内容和基准对象。DMUP只允许基准序号加一。验证同键异内容、旧基准、越界路径、链接和半写批次均不能封存。
- [x] **主agent与A、B、C、E** 从真实房主取得DMIN和两次DMUP，按固定cycle验证封装一致。在独立空库用Rust重放创建、网关注册、同步区块、丢回执、换会话和最终结算，校验接管后的游戏内容。
- [x] **主agent与C** Kotlin隧道每次注册前向Rust请求注册基准，按`attemptId`绑定就绪及断开事件。Rust成为试验会话唯一存档写入方，Kotlin停用原对象池、上传和清理任务。先结算旧挂起上传，基准已变则通知游戏重采。
- [x] **主agent** 启动器监督已受理的封存和建房操作，等待任务及租约释放，未确认时禁止自动重启。实测重复关闭、返回标题，以及本地保存超时后强制结束并检查恢复分支。
- [x] **主agent与C** 在运行中游戏触发换会话、基准前进及最终包重新封装。覆盖两端同时退出、超时后继续等待、20秒预算耗尽、重开恢复与下表故障，记录版本占用和锁释放时刻。

**P4合并后按下表逐点中断并重启。** 每例记录故障前后权威版本、挂起记录、可打开的本地副本、实际提交次数和释放锁的时间。

| 中断或竞态 | 恢复后的判定 |
| --- | --- |
| 创建请求已发、首版回执丢失，或回执已收而本地副本尚未安装 | 原ID和原始字节核查，只生成一个房间。房间已前进时保全本机副本 |
| 冻结只完成一半，或DMUP已落盘而元数据尚未替换 | 不提交不完整采集，不把孤立文件当作有效挂起记录，保留最后确认版本 |
| 挂起记录已落盘、服务端未收到，或已经提交但响应丢失 | 有效会话查回执。同基准按原字节重试，目标已确认只结算一次，其他版本停止写入 |
| 本地清单已发布但元数据未更新，或元数据已更新尚未清理 | 重开后清单与记录一致，清理可重复，不删除唯一救援副本 |
| 网关换会话、续租失败或他人先接管 | 新会话确认原基准有效才可重新封装最终包，周期包允许重采。旧会话回调无效 |
| 游戏、启动器或两者同时退出 | 区分`Clean`、`FinalSaveFailed`、`FinalUploadTimedOut`。用旧客户端读兼容挂起包，用新客户端读旧包，两边均不得自动选择损坏副本 |

### P5　替换隧道

- [x] **P5a · E或接手的B** 对照`DmProtocol.kt`、`DmHostTunnel.kt`和[网关协议](../../server/dm-gateway/README.md)固定DMG2角色1/2/3的帧样本。实现控制连接、每访客独立转发、半关闭、背压及失败清理。每次注册取新票据，首次注册成功后不再携带`claimId`。用回环端点验证短读、控制连接断开、503退避、拒票、版本过期和迟到的`Ready`。
- [x] **P5b准备 · E** [启动器隧道适配器](../../client/launcher/src/dm/tunnel.rs)已在测试配置接入票据与写入接口，回环覆盖本机端口、换会话、迟到的就绪回调及票据拒绝。
- [x] **P5b · C与主agent** 游戏打开世界并通过Mod校验、发布本机端口后，向Rust交付端口。仅当前`Ready`允许接客并绑定同步区块与上传。断线暂停二者，重连按新`sessionId`重绑。游戏保留登录握手、一次性加入票据交付、成员校验和UI。退出期间停止接收新访客，保留结算所需的网关会话。
- [x] **A、C与隧道负责人** 对本地真实网关测重启、短断网、主线路与加速线路切换、注册被拒、离开与接管并发。核对旧连接全部释放，旧房主失去资格后不能覆盖新房主。新会话只开一个隧道，复测P4中与换会话有关的全部故障。

### P6　分批启用和回退

- [x] **A、B、D** 分别提交[恢复与互通](launcher-embedded-recovery.md)、[平台与入口](launcher-embedded-validation.md#构建和入口)、[实机与性能](launcher-embedded-performance.md)报告。记录提交、Core与启动器版本、启用能力、输入样本及未测范围。主agent按第7节复核，在本地开发实例试用。
- [ ] **主agent** 补齐平台和正式窗口验收后再安排熟人房间。生产变更须另获所有者明确批准。
- [x] **主agent** 演练关闭新会话能力、等待旧会话结束、核查未知事务、切回旧版并重开世界。版本不能识别挂起记录时先用原写入版本核账。禁止删除缓存、覆盖本地世界或在活动会话中途切换执行方。
- [ ] **主agent与C** 在启动器和Core同步更新、回退演练及三平台验证通过后，单独清理已替代的Kotlin业务代码和临时隧道适配。保留兼容读取器、固定向量、采集及游戏适配层，逐项核对`DmHttpClient`和`DmWorldCache`剩余调用。

### P7　按实际安装的Core选择执行方

- 启动器只对已登录且使用启动账号的1.21.1 NeoForge整合包启用。传统房间、指定其他账号和其他游戏版本沿用原入口。检查[已安装的Core](../../client/launcher/src/dm/launch.rs)中的`META-INF/rdi-dm-launcher-v1`。缺少标记时兼容旧Core，损坏的JAR或未知标记报错。日志显示本次选择。启动时一次性传入写入、隧道和网络模式，IPC必须同时确认两项能力。
- [正式网络](../../client/launcher/src/dm/transport.rs)使用HTTPS。主站决定规范存档地址，签票跟随启动账号的API节点，Master和网关加速各自选择、各自回退。读请求可重试直连，写请求结果未知时先核对回执。启动器不向正式游戏注入测试票据或测试公钥。数字回环HTTP只支持双端本机直连。
- Rust负责预下载、选举、续租、恢复、存档写入、同步区块请求和房主隧道。游戏保留世界与玩家交互、冻结采集、开档、Mod校验、访客登录以及相关查询和票据。新Core配旧启动器时仍支持Kotlin。
- 回退前先关闭游戏，核对最终回执及挂起包。存在待确认事务时先用原写入版本完成恢复。用`RDI_DM_BACKEND=kotlin`重新启动启动器，只影响随后启动的游戏，取消该变量并重新启动即可恢复自动选择。禁止在一次会话中途替换执行方。

### P8　验证默认入口与兼容性

- 分开记录[默认启动、HTTPS与实机结果](launcher-embedded-validation.md)和[桌面入口](launcher-embedded-desktop.md)。自动测试读取和游戏一致的Core，去掉旧的路径试验开关。覆盖正常开房、换主、故障重连及旧版重开。
- Windows构建与Slint界面、真实NeoForge、模拟JVM、Linux原生IPC和Linux/macOS交叉检查分别验收。回环HTTPS单独使用临时CA，验证选路、签票、读取回退和显式回退。
- 外网联机、发布和P9旧实现清理另行安排。生产操作须获得所有者明确授权。

### 后续版本适配顺序

1. 1.21.1 NeoForge作为首个完整实现，固定协议样本、采集结果和实机验收场景。
2. 1.20.1 Forge验证共享Bridge及Rust业务逻辑的复用，确认传统房间仍可正常创建和加入。
3. 1.20.1 Fabric复用同版本存档布局，单独验证Loader事件、注册表、登录和保存钩子。
4. 26.1及后续版本先验证启动环境和新存档布局，再按能力开放加入、托管与接管。

每个组合独立验收。可先开放加入。托管和接管须分别通过对应的采集、最终保存、恢复及换主测试后才能启用。

## 7. 验证命令与最终验收

各行均从对应模块目录运行。WSL下启动器使用Windows Cargo，Gradle使用Windows的`gradlew.bat`，均通过`pwsh.exe -NoProfile`调用。[本地复跑说明](tools/live/README.md)列出如何准备回环服务、游戏依赖、故障注入及多端对照。单独的Linux传输测试使用[IPC脚本](tools/ipc-interop.sh)和原始JDK25互操作用例。

| 目录 | 验证命令 | 核对内容 |
| --- | --- | --- |
| `common/dm-rs`（P1新增） | `cargo test --locked`、`cargo test --locked --features client`、`cargo tree --locked -e normal --no-default-features` | 两种配置独立通过，默认依赖树无客户端网络、Slint、SQLx和Axum |
| `server/dm-master` | `cargo test --locked`，再按[数据库测试说明](../../server/dm-master/README.md#tests)设置隔离本机PG18的`DATABASE_URL`，运行`cargo test --locked -- --include-ignored` | 检查数据库用例确实执行，单列回执、权限和服务端存储结果 |
| `server/dm-gateway` | `cargo check --locked`、`cargo test --locked` | 配合P5的真实网关联调 |
| `client/launcher` | `cargo test --locked --bin start dm`、`cargo test --locked --bin start ipc::`、`cargo test --locked --bin start` | 先跑相关测试，再做完整回归。另跑[跨进程与关停测试](../../common/ipc-vectors/README.md#双端互操作)的两个ignored命令 |
| `client/mc/1.21.1-neoforge` | `.\gradlew.bat :c-mc-common:ipcTest :test --tests 'calebxzau.rdi.mc.client.dm.*' --tests 'calebxzau.rdi.mc.client.syncchunk.*' --tests '*RSyncChunksPayloadTest'`，合并后运行`.\gradlew.bat :test --rerun :packCore` | 核对JUnit XML实际测试数，覆盖v3向量、缓存、恢复、采集、同步区块与隧道。验证打包后的Core可加载 |

启动器界面使用`cargo preview-run`配合`slint-ui` MCP。Linux和macOS先用`cargo-zigbuild`检查，缺少工具链的构建用GitHub Actions补齐。把编译、自动测试、模拟JVM和真实游戏结果分开记录。实机测试使用本地Master、dm-master、dm-gateway及隔离游戏目录。

### 最终验收清单

- [x] 独立crate的默认配置与客户端配置分别运行Cargo测试。运行dm-master、dm-gateway回归，以及隔离PG18集成测试。启动器从模块目录使用Windows Cargo，NeoForge通过Windows Gradle运行DM和同步区块测试。检查Linux及macOS构建，在WSL的Linux侧运行独立IPC测试。
- [ ] 在macOS原生运行IPC测试。Linux与macOS的完整启动器、Slint和真实游戏联调尚未执行。
- [x] 未压缩规范数据逐字节相同。压缩流允许编码差异，双向解码、目标清单、对象集合及内容必须相同。用本地应用层收发量对比冷缓存、缺少少量对象、连续锚点、超过32MiB补丁、挂机及重复登录。
- [ ] 逐项解释任何增加。已分解新增HTTP操作、补缺和网关转发量，尚未逐包解释落选者重进及挂机窗口的全部差值。暂不扩大启用范围。
- [x] 模拟磁盘不足、错误路径、半写文件、损坏对象、重复请求、取消后迟到的回复、丢失回执、旧租约、崩溃重启及最终保存超时。核对故障前后世界文件和权威版本，确保任何时刻最多一个写入者。
- [x] 只用本地测试服务，按[实机记录](p0e-v3-validation.md)复测。至少3个客户端带Create连续换主10次，每次访客在线超过75秒，覆盖多维度、离线玩家、未标记基地、临时槽位和ESC取消。另做9人连接压力测试，分别报告真实客户端和模拟连接数。
- [x] 同一机器、世界和网络下比较新旧版本的接管中位及最长耗时、游戏帧时间、GC、堆峰值、总RSS、临时磁盘峰值和公网传输。缺失实测项单列，未达到存档一致性或存在无法解释的流量回退时不扩大启用范围。

# DM存档同步与锚点差量预下载实施计划 v3

2026-12-20 · **可直接开工版架构与协议详规（尚未实施）** · 首批支持Minecraft 1.21.1 NeoForge · 演进自[v2](dm-world-prefetch-and-delta-sync-v2.md)与[原方案](dm-world-prefetch-and-delta-sync.md)

## 1. 目标、原则与v2→v3核心调整

面向几位朋友（通常1房主+2～4访客）联机的Minecraft分布式托管房间（host）。房主在本地集成服务器运行世界，`dm-master`保存最近一次成功提交的可独立恢复共享存档。所有在线访客在后台保持较新的本地热缓存，即使房主和首选接管者同时离线，剩余成员也能快速接管；所有人离线后，下次仍可从`dm-master`恢复。

**优先级：存档正确性与可恢复性 > 游戏流畅度 > 减少服务器总出站字节数。** 允许服务器适度使用CPU换取带宽与协议简洁，允许多用玩家本地存储与后台CPU。同步范围沿用现有手动标记区块（默认每房间最多256区块）与每位玩家最后已知位置周围的3×3区块（自动保留规则另见[dm-auto-sync-chunks.md](dm-auto-sync-chunks.md)）。[P2P分发](dm-p2p-world-distribution.md)保留为独立后续项目，一期按纯服务器分发验收。

### v2→v3确认调整总览

| 维度 | v2 / 旧实现 | v3确认方案 | 核心收益 |
|---|---|---|---|
| **访客预下载节奏与`chunkcache`** | 进服立即检查，全员固定每60秒轮询 | **方案B**：进服立即拉首轮基准，随后默认3～5分钟起步，由`/sync`下发`nextPollSec`动态控频（客户端钳制30～900秒）；不拆3×3清单；**不接入`chunkcache`** | 解耦房主回档周期与访客预下载周期；大幅减少无接管期出站和跑图3×3无效广播；保持纯黑盒原始NBT协议 |
| **跨版本差量与历史字典** | 房主发相邻Delta；本地3份历史字典④A～④E + 多访客试压③B/⑤A～⑤C + 访客上传旧字典③C/⑤D | **方案2A（分发锚点对齐）**：每3～5分钟标一个分发锚点`E_k`，全员日常追最新锚点；`dm-master`留**1份只读上一锚点`E_{k-1}`**，后台生成唯一共享直达补丁`E_{k-1}→E_k`；**一期彻底剥离④A～④E、⑤A～⑤D、③B/③C**；断档和紧急接管按清单补Full；房主不再维护64MiB字典LRU或传可选Delta | 多轮重复写入与跑图3×3在锚点间自动抵消；32MiB共享历史可覆数小时；砍掉7套边缘子系统；全员补丁逐字节一致，天然适配未来P2P |
| **清单与差异发现** | 持久化跨房主`pathId`、逐条`lastChangedSequence`/`versionDelta`、断档方案D | **方案3A**：非区块直接用规范化UTF-8相对路径（完整清单保留前缀压缩）；断档与`REPAIR`统一直接下发压缩完整清单（**方案A**）；去掉逐条`lastChangedSequence`与`versionDelta` | 消除跨房主`maxPathId`状态机与方案D额外RTT/推演分支；**`manifest.bin`/`manifestSha1`成为世界逻辑状态的纯确定性函数** |
| **MCA落盘压缩格式** | DM区块拟用ID 8，考虑单人兼容 | **方案4B**：RDI存档仅限RDI内打开，不需兼容外部工具；DM世界与`dm-master`统一沿用压缩ID 8（Zstd L7，`RegionZstdStreams`），兼容读旧zlib并验证首开前注册时序 | 复用RDI已有成熟代码，自带帧校验和，全链路透传免重压缩 |
| **传输与封装格式** | 旧版ZIP外层（格式v6） | **流方案B**：全链路彻底告别ZIP与tar，统一**极简顺序二进制条目流**；上传、journal、`PATCH`、`/entries`直接透传ID 8独立帧；仅首次`03 WORLD`下发「压缩完整`manifest.bin` + 原始条目顺序流套外层Zstd流」 | 消除ZIP尾目录无法续传和tar 512B头安全面；首次冷拉取吃满跨区块15%～30%压缩率，同时支持断流逐条续传 |
| **两端同构存储引擎** | 服务端`world/`原地改写`.mca`（`anvil.rs`）+ 全局`gate`锁；客户端`rdi/dm/<hostId>/world` + `DEL/` | **方案6.8-B + 破旧②**：客户端只读缓存与`dm-master`服务端统一采用**房间内条目级不可变对象池`objects/` + 不可变`manifests/` + 标记清除GC**；客户端仅在托管/接管时零重压缩物化`.mca`到独立可写`hosting/`；**移除服务端`anvil.rs`与客户端`DEL/`归档** | 服务端读写天然无锁并发、2A上一锚点`E_{k-1}`变成零拷贝；客户端无需进度位图即可零损坏窗口续传，105切106零搬运复用，避开Windows目录重命名锁 |
| **建房、直开、采集与上传** | 就地往`saves/`写`rdi/host.json`；`initial-world`与`checkpoint`双管线；`saveEverything`+`mDmRegionFile`；每轮查`/files` `/regions` `/region` | **破旧①③④ + 细化1**：建房仅导入副本并直接作为**`sequence = 1`**提交，绝不碰原`saves/`，创建完自动切入`hosting/`；消灭`NoCheckpoint`双管线；三路开房合三为一；改用同tick内存+FIFO信箱采集；房主每轮0次前置扫盘查询 | 杜绝单人档污染/分叉与误回退初始世界；彻底绕开10秒冷却漏保存；消除服务端每轮全盘SHA-1扫描 |
| **退出恢复与选举排序** | 预设30秒起步；选举用`download_ms + startup_ms` | **方案5A+5B + 细化3**：保留`PresenceState::Leaving`保护并补最终注册实际基准校验；未确认退出保留`hosting/`并按`session-meta.json`安全分流；选举改为**≤5秒热接管分桶 + `rtt_ms + upload_penalty_ms`加权排序**；P0b-1停顿实测决定起步周期 | 避免开机整合包加载时间淹没热缓存下载差距；防止选出高延迟/窄上行房主；异常崩溃最后几十秒可安全挽救且不覆盖队友进度 |

### 核心参数与状态

| 项目 | 约定 | 状态 |
|---|---|---|
| 升级策略 | 强制同步切换客户端、`dm-gateway`、`dm-master`（DM尚未正式上线，不背负旧v6格式和旧缓存兼容包袱） | 已确认 |
| 落盘与传输编码 | 区块对象与可写`.mca`落盘统一ID 8（Zstd L7，`RegionZstdStreams`），可读旧zlib；锚点Delta用`Zstd_L3(newNBT, dictionary=oldNBT)`；首次`03 WORLD`采用原始条目流套外层Zstd(L3)流 | 已确认 |
| 校验体系 | 条目原始内容用RapidHash v3 64bit（8B小端）；原上传流、逻辑变更、完整清单分别用SHA-1 | 已确认 |
| 房主提交周期 | 初始和最短待P0b-1重型Mod实测决定（30秒或60秒起步，最长300秒）；停顿>50ms翻倍，连续3轮<25ms减半 | 试验参数 |
| 分发锚点间隔 | 距上一锚点满3～5分钟且`manifestSha1`有实际变化时发布新锚点`E_k` | 试验参数 |
| 访客预下载周期 | 进服成功后立即首轮同步；随后服从`/sync`下发的`nextPollSec`加随机抖动（默认180～300秒，客户端钳制30～900秒；大房间可对非前2候选人拉长至600秒） | 试验参数 |
| 服务端共享历史 | 每房间最多32MiB（存放不可变锚点补丁`E_{k-1}→E_k`），超限淘汰最旧；`objects/`、最新清单、上一锚点清单与journal独立管理 | 试验参数 |
| 客户端本地缓存配额 | 跨房间只读缓存总额上限2GiB、单房间硬上限512MiB、分区剩余低于512MiB暂停后台预下载 | 试验参数 |
| 选举热接管分桶与加权 | Tier 0阈值`download_ms <= 5000`；充裕上行封顶`2,500,000 B/s`，突发基准`50,000 B` | 试验参数 |

---

## 2. P0a　双端二进制线格式详表与HTTP契约（已定案）

### 2.1 公共基础编码与安全限额

- **字节序与VarInt**：定长整数统一**小端序**（`u16`/`u32`/`u64`）；VarInt为**最短无符号ULEB128**（拒绝非最短尾零；`u32`最多5B且末字节`<= 0x0f`；`u64`最多10B且末字节`<= 0x01`）；有符号`i32`先ZigZag`(v << 1) ^ (v >> 31)`再写ULEB128。
- **UUID / 哈希**：UUID为标准RFC 4122 16B大端字节（Java `msb/lsb`与Rust `Uuid::as_bytes()`一致）；SHA-1为20B原始字节；RapidHash v3默认参数输出固定8B小端（Kotlin hash4j `rapidhashV3()` ↔ Rust `rapidhash::v3::rapidhash_v3`，纳入固定测试向量）。
- **路径与维度路径**：
  - 规范化相对路径：`byteLen(VarInt)`+UTF-8字节，用`/`分隔，禁止前导/尾随`/`、空段、`.`、`..`、`\`、控制字符、NUL、Windows保留名、大小写冲突；单路径≤`1,024B`、深度≤`64`。
  - `dimensionPath`规范值：主世界`""`（长度0）、下界`"DIM-1"`、末地`"DIM1"`、Mod维度`"dimensions/<ns>/<path>"`。
- **版本三元组`VersionId`（41～45B）**：`sequence: VarInt(u32, >= 1)` + `cycleId: 16B`（UUIDv7） + `manifestSha1: 20B`。房间就绪后永远满足`sequence >= 1`，禁止回绕，**彻底移除`NoCheckpoint`状态**。
- **双端统一硬限额（解码与分配内存前强制校验）**：
  - 清单解压上限`16MiB`、压缩上限`8MiB`；总条目数≤`100,000`；区块组≤`16,384`、每组`1..=1024`槽位
  - 单条原始/载荷上限`64MiB`；Zstd解码最大窗口`windowLog <= 23`（8MiB）
  - `/entries`单批≤`256`条、原始总展开量≤`64MiB`；`01 PATCH`单次链≤`64`段；单次上传流≤`512MiB`

### 2.2 完整清单`manifest.bin`（魔数`DMMF`，传输与缓存外层固定单帧Zstd L3）

**不包含`pathId`、`maxPathId`、逐条`lastChangedSequence`、传输压缩长度或本地扇区布局。**

解压后字段顺序：
1. **文件头**：`"DMMF"(4B)` + `formatVersion:u8(1)` + `hostId(16B)` + `sequence(VarInt >= 1)` + `cycleId(16B)`
2. **区块段**：`chunkGroupCount(VarInt)`，各组按`(dimensionPath UTF-8序, regionX升序, regionZ升序, folderType 0<1<2)`严格升序，禁止重复组：
   - 组头：`dimensionPath` + `regionX(ZigZag)` + `regionZ(ZigZag)` + `folderType:u8(0=region, 1=entities, 2=poi)` + `slotCount(VarInt 1..=1024)`
   - 槽位按`0..=1023`严格升序：`slotDelta(VarInt)`（首条绝对槽位，后续正差`>= 1`）+ `rawHash(8B)` + `rawSize(VarInt >= 1)` + `timestamp(u32 LE)`
   - 坐标推导：`chunkX = regionX * 32 + (slot & 31)`，`chunkZ = regionZ * 32 + (slot >> 5)`
3. **非区块文件与目录段**：`fileEntryCount(VarInt)`，按规范化相对路径UTF-8无符号字节序严格升序，公共字节前缀压缩：
   - `prefixBytes(VarInt)`（首条必须为0，后续`<= prevPath.len`）+ `suffixBytes(VarInt)` + `suffix` + `kind:u8(0=RAW, 1=NBT, 2=DIR)`
   - 仅文件（`kind 0/1`）追加：`rawHash(8B)` + `rawSize(VarInt)`（`RAW`允许0字节空文件，`NBT`必须`>= 1`；目录到`kind`为止）
   - 严格校验UTF-8、无重复路径、无文件/目录同名、无路径以文件作父目录

**两项确定性派生（零额外字段）**：
- **`manifestSha1`**：SHA-1覆盖固定域前缀`"RDI-DM-MANIFEST-V3\0"` + `hostId(16B)` + `chunkGroupCount(u32 LE)`与每组/每槽展开后的定宽小端字段`(dimPathLen u32 LE, dimPath, regionX i32 LE, regionZ i32 LE, folderType u8, slotCount u32 LE, [slot u16 LE, rawHash 8B, rawSize u32 LE, timestamp u32 LE])` + `fileEntryCount(u32 LE)`与每条展开后的`(pathLen u32 LE, fullPath, kind u8, [rawHash 8B, rawSize u32 LE])`。**完全不含`sequence`、`cycleId`、前缀压缩编码与`mtime`，是磁盘逻辑世界内容的纯确定性函数。**
- **全局条目编号`entryIndex: u32`**：区块段所有槽位按顺序编号`0 .. totalChunks-1`，接着跳过`DIR`对所有文件按顺序编号`totalChunks .. totalChunks+totalFiles-1`。

### 2.3 增量清单`manifest.delta.bin`（魔数`DMDL`，外层固定单帧Zstd L3）

1. **文件头（95～103B）**：`"DMDL"(4B)` + `formatVersion:u8(1)` + `hostId(16B)` + `base: VersionId` + `target: VersionId`（校验`1 <= base.sequence < target.sequence`）
2. **区块变更段**：`chunkGroupCount(VarInt)`，每组头同完整清单；每条按变化槽位严格升序，`tag = (slotDelta << 2) | op`（1～2B VarInt）：

| 操作 | 低2位 | 字段 | 规则 |
|---|---|---|---|
| `UPSERT` | `00` | `tag, rawHash(8B), rawSize(VarInt >= 1), timestamp(u32 LE)` | 新增或替换条目 |
| `DELETE` | `01` | `tag` | 删除基准中存在槽位及关联外置数据 |
| `META` | `10` | `tag, timestamp(u32 LE)` | 基准槽位必须存在，仅更新MCA时间戳 |
| 保留 | `11` | — | 拒绝 |

   - **双端样例（102→105同组3条共22B）**：槽位5 `UPSERT`（rawSize 32768, ts 1700000000）`14 01 02 03 04 05 06 07 08 80 80 02 00 f1 53 65`（16B）；槽位8 `DELETE`（差3）`0d`（1B）；槽位12 `META`（差4, ts 1700000001）`12 01 f1 53 65`（5B）。
3. **非区块变更段**：`fileChangeCount(VarInt)`，按规范相对路径严格升序+公共前缀压缩：
   - `prefixBytes(VarInt)` + `suffixBytes(VarInt)` + `suffix` + `op:u8(0=UPSERT_RAW, 1=UPSERT_NBT, 2=MKDIR, 3=DELETE)`
   - 仅`op 0/1`追加：`rawHash(8B)` + `rawSize(VarInt)`
   - 每路径至多一条最终操作；同名文件↔目录切换原子替换并校验无父子冲突；目录删除不隐式递归，消失子项须逐一列出；中途新增又删除或内容与时间戳恢复原值的项省略。
4. **确定性`payloadIndex: u32`**：区块`UPSERT`按序编号，紧接非区块`UPSERT_RAW`/`UPSERT_NBT`按序编号，用于流中正文一一对应。

### 2.4 四种统一顺序二进制条目流（彻底告别ZIP与tar）

| 流类型与魔数 | 头部字段 | 载荷序列（按编号严格升序） | 校验与说明 |
|---|---|---|---|
| **建房初始流 `DMIN`**<br>`POST /hosts` | `"DMIN"(4B)` + `ver:u8(1)` + `metaJson(len+UTF8)`（name/modpackId/packVer/modFingerprint/hostPlayerId/capturedAtMs）+ `manifestZst(len+bytes)`（`seq=1`） | 全部`entryIndex(0..N-1)`：`entryIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7)` + `payloadLen(VarInt)` + `payload` | 尾`streamSha1(20B)`；服务端直接验盘提交为`sequence = 1` |
| **房主权威上传 & Journal `DMUP`**<br>`POST .../upload` | `"DMUP"(4B)` + `ver:u8(1)` + `hostId(16B)` + `sessionId(16B)` + `hostPlayerId(16B)` + `capturedAtMs(u64 LE)` + `modFpJson(len+UTF8)`（0表示未变）+ `deltaZst(len+bytes)` + `changesSha1(20B)` | 全部`payloadIndex(0..M-1)`：`payloadIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7 / 2 REUSE_BASE)` + `payloadLen(VarInt)` + `payload` | 全流SHA-1即`uploadSha1`（核对HTTP头`X-DM-Upload-Sha1`）；`REUSE_BASE`正文0B，仅限`(kind, rawHash, rawSize)`已存在于基准对象池；验证通过后原样作`journal/<seq>.bin` |
| **锚点共享补丁 `DMPT`**<br>`history/*.patch` & `01 PATCH`段体 | `"DMPT"(4B)` + `ver:u8(1)` + `deltaZst(len+bytes)` + `changesSha1(20B)`（不含房主私有字段） | 全部`payloadIndex(0..M-1)`：`payloadIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7 / 2 REUSE_BASE / 3 ZSTD_L3_DELTA)` + `payloadLen(VarInt)` + `payload` | `ZSTD_L3_DELTA`隐式使用`E_{k-1}`中**同一逻辑键**原始NBT作字典，省去每条11B字典标识；仅含索引严格小于Full时采用Delta |
| **首次整包流 `DMWD`**<br>`03 WORLD`体 | 明文头：`"DMWD"(4B)` + `ver:u8(1)` + `manifestZst(len+bytes)` | 紧跟**单帧外层流式Zstd(L3, 带checksum)**；解压内按`entryIndex(0..N-1)`顺序写：`entryIndex(VarInt)` + `rawBytes[manifest[i].rawSize]` | 边解压边核对`rawHash`并转ID 8 Zstd L7入`objects/`；断流前已解完条目全保留，重连切`/entries`补余量 |

**三项SHA-1口径**：`uploadSha1`覆盖`DMUP`原流字节；`changesSha1`覆盖房间、起止版本、规范化逻辑操作、元数据及还原后的实际变更内容（Full/Delta等价）；`manifestSha1`覆盖完整展开逻辑世界状态。

### 2.5 成员HTTP接口、接管与网关最终注册契约

1. **`POST /hosts/{hostId}/world-checkpoint/sync`**（成员API票据，`Cache-Control: no-store`）
   - 请求（`application/octet-stream`）：`ver:u8(1)` + `cacheState:u8(0 EMPTY / 1 READY / 2 REPAIR)` + `candidateId(16B)` + `[base: VersionId if READY]`（EMPTY/REPAIR 18B，READY 55～59B）。
   - 成功响应（200，`application/octet-stream`）：`ver:u8(1)` + `result:u8` + `nextPollSec:u16 LE` +
     - `0x00 CURRENT`：结束（总长**4B**）
     - `0x01 PATCH`：`target: VersionId` + `segmentCount(VarInt 1..=64)` + `N × (patchLen:VarInt, DMPT)`
     - `0x02 MANIFEST`：`target: VersionId` + `manifestZstLen(VarInt)` + `manifestZst`（统一方案A）
     - `0x03 WORLD`：`target: VersionId` + `DMWD`流（chunked流式下发）
   - 异常响应（JSON + 明确HTTP状态码与`reason`）：`409 ClientAhead`（附服务端当前`sequence`）、`410 TargetExpired`、`403 MembershipRevoked/NotMember`、`404 HostNotFound`、`503 Recovering/Busy`（附`Retry-After`）。
2. **`POST /hosts/{hostId}/world-checkpoint/entries`**（批量补缺Full）
   - 请求（`application/octet-stream`）：`ver:u8(1)` + `target: VersionId` + `count(VarInt 1..=256)` + `count × entryIndexDelta(VarInt)`（按`target`清单的`entryIndex`严格升序写差值，首条绝对值，后续正差`>= 1`；256条请求体仅约260B）。
   - 响应（200，`application/octet-stream`）：`ver:u8(1)` + 按请求顺序逐条返回`entryIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7)` + `payloadLen(VarInt)` + `payload`（服务端从`objects/`零拷贝直发）。
3. **接管与网关最终注册**：
   - `POST /hosts/{hostId}/takeover` JSON扩展可选字段：`completed: {sequence, cycleId, manifestSha1}`、`staging: {sequence, cycleId, manifestSha1, remainingBytes}`。
   - 网关注册握手（客户端→`dm-gateway`→`dm-master /gateway/hosts/{hostId}/registration`）协议升版，**强制携带实际打开的基准`VersionId`**；`dm-master`在房间临界区核对恢复完成+成员+离线/租约+`base == current`（房主隧道重连核对本会话最后确认版本），版本落后返回`VersionOutdated`拒收。

---

## 3. P0b-1　房主同tick采集技术方案（已定案，首个前置验证门槛）

### 3.1 架构替换与源码级隐患修正
**彻底放弃现行`saveEverything(true, false, false)` + [mDmRegionFile.java](../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/mixin/mDmRegionFile.java) + [DmRegionChangeLog.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmRegionChangeLog.kt)**；以仓库内已有[DmSnapshotMemoryCapture.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmSnapshotMemoryCapture.kt)为底座，将在线玩家档、`level.dat`、`DimensionDataStorage`和`keepSet`三类区块全部冻结在同一`ServerTickEvent.Post`边界：
- 彻底绕开`ChunkMap.saveChunkIfNeeded`的10秒`chunkSaveCooldowns`，且不触发原版全图`saveAllChunks`；
- 未加载列由tick T主线程向`IOWorker`单线程FIFO信箱投递`read(pos)`，天然排在tick T之前写入之后、tick T之后写入之前，无异步日志归属竞态；
- **修正旧原型隐患1**：禁止调用[DmSnapshotArchive.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmSnapshotArchive.kt#L57)的`prepareTerrain`，必须完整保留`Heightmaps`、`isLightOn`、`BlockLight`、`SkyLight`及全部原始NBT；
- **修正旧原型隐患2（单人坐骑重复）**：依据1.21.1 `ServerPlayer.addAdditionalSaveData`与`PlayerList.placeNewPlayer`/`remove`，`serializeEntities`除过滤`ServerPlayer`、`!shouldBeSaved()`、`isPassenger`外，**必须过滤`entity.hasExactlyOnePlayerPassenger()`**，防止骑乘的马/驴/船既写入`RootVehicle`又写入`entities/r.*.mca`导致接管后掉出载具或驴箱物品复制（多人共乘为`false`仍归`entities`）。

### 3.2 主线程同一`ServerTickEvent.Post`步骤
确认无待确认上传且所有维度`!level.noSave`后，在同一tick内同步执行：
1. **冻结范围与只读预检（<0.5ms）**：冻结手动保留名单+玩家位置构成`keepSet`，调用`DmSnapshotMemoryCapture.preflight(server, keepColumns)`；任一列处于地形或实体加载/卸载过渡态即抛出`Deferred`，延迟2秒重试。
2. **主线程冻结核心世界NBT（约1ms）**：
   - 在线玩家：遍历`server.playerList.players`，调`player.saveWithoutId(CompoundTag())`截出脱离Tag，并同步保存`stats/*.json`、`advancements/*.json`、触发`EventHooks.firePlayerSavingEvent`；
   - `level.dat`：更新`worldBorder`、`customBossEvents`和各维度`dragonFight`后，调`worldData.createTag(registryAccess, null)`（不含`Data.Player`）取得脱离Tag；
   - `DimensionDataStorage`（`data/*.dat`）：NeoForge `SavedData.save`原本就在主线程生成`CompoundTag copied = compoundtag.copy()`再交`IOUtilities`。通过极轻的ThreadLocal拦截钩子，在DM采集调用各维度`dataStorage.save()`期间顺手收集`relativePath -> copied`（0额外深拷贝），随后触发`LevelEvent.Save(level)`并立即捕获`saveTasks = AccessorIOUtilities.rdi$getSaveDataTasks()`。
3. **主线程截取`keepSet`三类区块**：
   - **地形+方块实体**：已加载列调`ChunkSerializer.write(level, chunk)` + `ChunkDataEvent.Save`（完整原始NBT）；未加载列向`chunkMap.read(pos)`投递FIFO读；
   - **实体**：已加载列调修正后的`serializeEntities`；未加载列向`entityStorage.simpleRegionStorage.read(pos)`投递FIFO读；
   - **POI**：提取内存`PoiSection`覆盖层，有未加载section则向`poiStorage.read(pos)`投递FIFO读。
4. **交出主线程**：记录`capturedAtEpochSec`，将纯脱离的`MemorySnapshotBatch`交给后台虚拟线程。

> **停顿实测与二级脏位剪枝**：先在真实重型科技Mod基地用上述全量已加载`keepSet`序列化实测主线程耗时（`captureTerrainMs`/`captureEntitiesMs`/`capturePoiMs`）。若停顿稳定<25ms可试行30秒起步；若因大量静态已加载区块导致>25ms，则维持60秒或启用**脏位剪枝**（Mixin追踪`ChunkAccess.setUnsaved(true)`、`LevelChunk.setBlockState`置脏及`ChunkMap.save`清脏前记入`dmDirtyChunks`，新进`keepSet`/首加载必标脏，未变脏且已在已确认`manifest.bin`中的地形列直接跳过`ChunkSerializer.write`）。

### 3.3 后台线程、正常退出与Mod边界
- **后台线程**：等待`saveTasks`与全部FIFO `CompletableFuture`（限时30秒；**任一必需列失败整轮推迟，禁止跳过或视作删除**）→ 合并POI覆盖层与磁盘读回基础Tag → 跑[DmWorldDataCapture.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldDataCapture.kt)扫描其余非区块文件及空目录，**并用tick T内存冻结的`level.dat`、在线`playerdata/*.dat`与本轮截获的脏`SavedData`覆盖对应路径**（彻底封死后台扫盘期间的250ms竞态窗口）→ 算RapidHash v3与`rawSize`对比本地已确认`manifest.bin`（未变条目沿用原`timestamp`、0字节上传；变化条目Zstd L7压缩写入`DMUP`流；离范围槽位/消失路径显式`DELETE`）。
- **正常退出（`runFinal`）**：`ServerStoppedEvent`触发时Minecraft已完成`stopServer()`全量落盘且无并发写入，直接从静止的`hosting/<hostId>/world`按`finalKeep`读盘打包`DMUP`在20秒预算内上传。
- **Mod边界声明**：对原版+NeoForge全部区块/方块实体/附件、实体/坐骑、在线玩家档、`level.dat`和`SavedData`保证**100%同一tick原子一致**；对独立后台线程自写外部文件/SQLite的第三方Mod，沿用前后两次目录扫描防半写冲突（冲突即重采/推迟）。

---

## 4. P0b-2　建房、房主提交与`dm-master`同构对象池（已定案）

### 4.1 建房与房主端
- **建房不碰`saves/`且直落`sequence = 1`**：建房时将单人世界副本（含建房者当前3×3区块、去`Data.Player`的`level.dat`与必要世界文件）打包为`DMIN`流上传，`dm-master`提交为**`sequence = 1`**。**绝不往原`saves/`写`rdi/host.json`或修改其MCA格式**；创建成功后写入只读`objects/`并自动切入`hosting/<hostId>/world`开服托管。
- **验证ID 8（4B）**：客户端首次开世界前完成[ClientRegionZstd](../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/chunkcache/ClientRegionZstd.java)注册，DM世界写入ID 8（Zstd L7），兼容读旧zlib。
- **0前置查询上传**：房主开服即继承本地已确认`manifest.bin`，每轮提交确认后同步更新本地`manifest.bin`、把新增对象落入只读`objects/`并推进`current.bin`。日常每轮保存**0次前置HTTP查询**（移除服务端`/files`、`/regions`、`/region`接口）；仅在超时重试查回执或基准冲突时查一次`/status`（必要时拉压缩完整`manifest.bin`）。
- **单轮待确认与正常退出**：每会话最多一轮待确认，沿用`DmCheckpointUploadState`查回执；**保留现有`PresenceState::Leaving`正常退出机制**（`announceLeaving`→`runFinal`20秒预算→`finishLeaving`）。

### 4.2 `dm-master`同构不可变对象池与可重放恢复
`dm-master`不运行Minecraft，**彻底移除[anvil.rs](../server/dm-master/src/anvil.rs)与原地修改`.mca`的`world/`目录**，每房间采用与客户端完全同构的布局：

```text
<masterData>/hosts/<hostId>/
├── objects/<00..ff>/<kind>_<rawHash16>_<rawSize>.obj   // 不可变对象（区块直存ID 8 Zstd L7帧）
├── manifests/<seq>_<cycleId>.bin                       // 不可变完整清单（另缓存单帧Zstd L3压缩版）
├── journal/<seq>.bin                                   // 已验证的DMUP原始上传流（DB提交后清理）
└── history/<fromSeq>_<toSeq>_<cycleId>.patch           // 不可变DMPT锚点补丁（每房间≤32MiB）
```

**服务端提交流程**：
1. 鉴权、限流并校验`uploadSha1`；按房间串行恢复未完成journal；**先识别同流重试（返回原回执，同身份不同内容直接拒绝），再检查基准**。
2. 全局锁外逐条流式解压验证变更Full的`rawSize`与`rawHash`，直接保留已验过的ID 8 Zstd L7帧（零重压缩），计算目标`manifest.bin`与`manifestSha1`。
3. 房间短临界区内复核房间存在、房主与活跃会话有效、基准未变、序号连续；将验证通过的`DMUP`流与目标`manifest.bin`原子持久化为`journal/<seq>.bin`并`fsync`。
4. 将本轮新增对象幂等落盘`objects/`并`fsync`，持久化`manifests/<seq>_<cycle>.bin`，再事务提交PostgreSQL（`sequence`、`cycle_id`、`manifest_sha1`、`world_bytes`、`mod_fingerprint`）。**DB提交成功后才对外发布、开放下载/接管、返回回执并清理journal**。
5. 标记清除GC存活根：`LiveRoots = currentManifest ∪ prevAnchorManifest ∪ activeReaderPins`；单房间故障隔离，重放不依赖共享历史或上一锚点。

---

## 5. P0c　分发锚点与无锁并发读（已定案）

1. **锚点发布与零拷贝上一锚点**：权威提交发布后，若距上一锚点满3～5分钟且`manifestSha1`有实际变化（或尚无锚点），将该版本标为新锚点`E_k`。保留上一锚点`E_{k-1}`**无需复制世界目录，只需保留`manifests/E_{k-1}.bin`在`LiveRoots`中**（未变对象100%共享）。后台线程对比`E_{k-1}`与`E_k`生成唯一不可变`DMPT`补丁写入`history/`（上限32MiB，淘汰最旧），再将`prevAnchorManifest`推进至`E_k`。
2. **天然无锁并发读**：已发布的`objects/`、`manifests/`、`history/`全部不可变；读取目标时在内存登记`activeReaderPins`即可无锁并发流式读取，房主提交新版与多访客慢速下载互不阻塞；多个冷访客同时请求同一目标的`DMWD`流时可短期合并复用临时流文件。
3. **下载中版本推进**：普通后台同步固定当前目标，材料仍可用则先完成再追新锚点；已淘汰返回`410 TargetExpired`，保留已完成旧版与已落盘对象重新协商。紧急接管始终以最新权威提交为准。

---

## 6. P0d　访客本地缓存、续传、未确认退出恢复与选举（已定案）

### 6.1 进服与进度方案B
- 在线加入跳过进服前整包下载，身份与Mod检查通过即进服；进服成功后立即首轮后台同步，此后服从`nextPollSec`加随机抖动后台同步，游戏流量优先。
- **进度方案B**：平时`/sync`只报已发布完整版本；暂存对象可逐条复用，整版验盘并原子切`current.bin`后才对外推进完成版本。仅申请接管时，若暂存目标清单已验且现有传输计划能覆盖全部压缩缺口（不含半截`DMWD`外层Zstd流），可选附带`(stagingTarget, remainingBytes)`，未知省略。

### 6.2 本地目录三分、对象池与配额
彻底废弃旧`DEL/rdi/dm/`归档，**本地直开、手动接管、自动接管三条开房路径合三为一**：

```text
<gameDir>/saves/                                    // 玩家普通单人存档：DM永不写入、永不绑定、永不清理
<gameDir>/rdi/dm/hosting/<hostId>/                  // 可写托管世界 + session-meta.json（不参与缓存淘汰）
<cacheRoot>/<env>/<accountId>/<hostId>/             // DM只读对象池缓存
├── lock                                            // OS跨进程非阻塞FileLock
├── current.bin                                     // 已发布只读指针（hostId, VersionId, manifestFile + CRC32）
├── manifests/<seq>_<cycleId>.bin                   // 不可变完整清单
├── staging/target.manifest.bin                     // 在途下载的已验证目标清单
└── objects/
    ├── .tmp/                                       // 写完校验后原子改名移入下方
    └── <0..f>/<kind>_<rawHash16>_<rawSize>.obj     // 区块存ID 8 Zstd L7帧；文件存独立压缩帧或原字节
```

- **物化可写世界**：按目标`manifest.bin`将`objects/`中ID 8帧**零重压缩**顺序拼成全新无碎片`.mca`写入`hosting/<hostId>/world`（5MiB约20～80ms），自动建齐空目录，绝不残留已删槽位或外置`.mcc`。
- **配额与保护**：跨房间只读缓存总额上限**2GiB**、单房间硬上限**512MiB**、分区剩余低于**512MiB**暂停后台预下载；超限时按最后活跃时间从旧到新清理**非当前且未持`lock`**的房间只读缓存；严格保护当前`current.bin`、托管工作目录与原单人存档。

### 6.3 4步持久化顺序、无位图续传与双层单写者
1. 验完目标清单 → `staging/target.manifest.tmp` → `fsync` → 原子改名`staging/target.manifest.bin`。
2. 流式接收条目 → 解压验`(rawSize, rawHash)` → `objects/.tmp/<tmp>` → 关闭 → 原子改名入`objects/<bucket>/<key>`。
3. 缺口补齐后，对本轮新增对象统一`fsync` → 持久化`manifests/<seq>_<cycle>.bin`（`fsync`）→ `current.tmp`（`fsync`）→ 原子替换`current.bin`（Windows重试）。
4. 删除`staging/target.manifest.bin`，以`LiveRoots = current.bin ∪ staging/target.manifest.bin ∪ pinnedManifests`执行标记清除GC（遇杀毒占用跳过等下轮）。

- **重启续传（无位图）**：拿`lock`→清`objects/.tmp/`→若存在`staging/target.manifest.bin`，逐条重扫`objects/`解压复核`rawSize+rawHash`（5MiB约30～80ms），删掉NTFS断电可能产生的0字节/截断脏文件放回缺口，完好对象跳过重下；缺口为0B直接补完步骤3～4；若`staging`目标等于`current.bin`直接清理并GC。
- **双层单写者交接**：跨进程`FileLock`防双开并发写；进程内`HostCacheCoordinator`维护递增`activeGen`，每房间至多一个活跃写任务，所有落盘/切换/GC均核对`job.gen == activeGen && !cancelled`。选举申请只读快照；**当选（`Granted`）**统一“停旧启新+零搬运复用`objects/`”（取消旧`PREFETCH`、切最新权威目标、复用匹配对象、批量`/entries`补Full；物化期间pin目标清单）；**落选（`Claimed`）**立即停`PREFETCH`等待重连；**撤销/删除**立即取消并删`staging`。

### 6.4 未确认退出的残留`hosting/<hostId>/`恢复规范（细化3已定案）
`hosting/<hostId>/session-meta.json`原子维护`hostId`、`accountId`、`openedBase`、`lastConfirmed`、`pendingUpload`、`state(Hosting | FinalUploadTimedOut | Clean)`与`updatedAtMs`：
- **正常退出且最终提交确认**：推进只读`current.bin`后直接删除`hosting/<hostId>/`（遇Windows占用删不掉则标`Clean`待下次启动静默清理）。
- **异常崩溃或20秒超时保留残留**：下次进入房间前查服务端最新状态，按4种情形确定性分流（须匹配`hostId + accountId`）：
  1. **服务端最新匹配`pendingUpload`**：上次超时上传其实已成功 → 零打扰静默清理`hosting/`，走常规路径；
  2. **服务端版本`> lastConfirmed`且不匹配`pendingUpload`**：队友已接管推进 → 绝不覆盖，温和提示已落后并清理过期`hosting/`，走常规路径（若房间在线且仍在`lastConfirmed`，直接作访客进服暂不动`hosting/`）；
  3. **房间离线且服务端严格等于`lastConfirmed`**：检查`hosting/<hostId>/world/level.dat`可读且`session.lock`无占用（损坏则提示清理走常规路径）；完好则弹出玩家友好二选一：
     - **继续上次未同步的本地进度（推荐）**：走标准离线租约流程，复核服务端仍为`lastConfirmed`后直接打开`hosting/<hostId>/world`（网关注册声明实际基准为`lastConfirmed`），注册通过后**立刻触发首轮同tick采集将差额作为`seq+1`上传**；若期间队友抢先提交导致注册被`VersionOutdated`拒绝，安全关停并重同步；
     - **放弃未同步进度，使用房间最新存档**：清理`hosting/`，从只读`objects/`重新物化开服；
  4. **`lastConfirmed.sequence > server.sequence`**：触发`ClientAhead`，保留现场暂停自动同步并提示核实。
- **硬性隔离**：未完成新提交确认前，`hosting/`中的未同步改动**绝不写入只读`objects/`或`current.bin`**。

### 6.5 选举排序与最终注册（5A已定案）
- 沿用3秒选举窗口、30秒租约、Mod指纹校验与合格门槛（内存≥4GiB、上传≥250KB/s、RTT≤250ms）；`download_bps`用真实下载样本更新（缺省1,000,000 B/s）。
- **4档+带宽延迟加权排序（纯`u64`整数，低者胜出）**：
  - `download_ms = remaining_bytes * 1000 / download_bps`
  - `effective_upload = min(upload_bps, 2_500_000)`，`upload_penalty_ms = (50_000 * 1000) / effective_upload - 20`，`host_penalty_ms = rtt_ms + upload_penalty_ms`
  - **Tier 0（合格且`download_ms <= 5000`）**：`(host_penalty_ms, download_ms, Reverse(upload_bps), order)`
  - **Tier 1（合格且`download_ms > 5000`）**：`(download_ms, host_penalty_ms, Reverse(upload_bps), order)`
  - **Tier 2（不合格有指标）**：`(download_ms, Reverse(upload_bps), order)`；**Tier 3（无指标）**：按申请顺序
- 最终注册经`dm-gateway`携带实际打开的`VersionId`，由`dm-master`房间临界区核验通过才放行。

---

## 7. P0e　本地验收矩阵与二期演进边界

仅在本地隔离环境（本地master、`dm-master`、`dm-gateway`与测试世界副本）执行。

| 对照组 | 配置 | 验证目标 |
|---|---|---|
| A | 现有60秒格式6同步 + 按需整包下载 | 记录现状上行、下行、停顿与接管耗时基线 |
| B | P0b-1同tick采集（变更Full + ID 8）分别测60秒与30秒 | 测量重型Mod基地主线程停顿、退避率、物品/坐骑一致性与实际回档窗口，确定房主起步周期 |
| C | 方案B（3～5分钟锚点）对比「仅补Full」与「`dm-master`生成锚点共享Delta」；另测首次`DMWD`流压缩率与断流续传 | 对比每房间每小时服务端出站、CPU、磁盘、32MiB覆盖时长与热/冷缓存接管耗时 |
| D | 故障注入与并发：journal各点断电、访客4步发布各点断电（含NTFS 0字节模拟）、双开`lock`冲突、105切106、双房间并发、房主与首选同时离线、当选者掉线、正常退出20秒与超时残留`hosting/`四种分流、隔夜断档、成员撤销、旧版注册拒收 | 验证零数据损坏、无物品/坐骑复制或丢失、所有路径还原出逐字节一致原始NBT与相同`manifestSha1` |

**二期优化仅以一期实机出站账本为准**：
- 若**多人重复拉取同一锚点补丁**占出站大头 → 优先接入[P2P分发](dm-p2p-world-distribution.md)（v3 `DMPT`天然逐字节一致，可直接转发）。
- 若**隔夜断档补Full**占出站大头 → 优先在`dm-master`每房间多留1份“上个会话收尾冷锚点清单”（零拷贝共享`objects/`）即可，不默认引入复杂本地多副本历史字典引擎或访客回传字典（③C）。

---

## 8. 分阶段实施清单（可直接开工顺序）

| 阶段 | 涉及模块与改造清单 | 移除/替换的旧组件 | 阶段通过门槛 |
|---|---|---|---|
| **1. P0a 双端编解码与互操作向量** | `client/mc/1.21.1-neoforge`（Kotlin）与`server/dm-master`（Rust）：实现ULEB128/ZigZag、RapidHash v3校验、`DMMF`/`DMDL`、`DMIN`/`DMUP`/`DMPT`/`DMWD`编解码、限额检查与`manifestSha1`/`changesSha1` | — | Kotlin↔Rust交叉编解码固定测试向量全绿，覆盖全部边界与恶意截断/超限/碰撞拒绝用例 |
| **2. P0b-1 同tick采集验证（前置门槛）** | `client/mc/1.21.1-neoforge`：升级`DmSnapshotMemoryCapture`（去掉`prepareTerrain`剥离、增加`hasExactlyOnePlayerPassenger()`过滤）；新增`SavedData.save` ThreadLocal拦截与同tick `playerdata`/`level.dat`内存冻结；重型基地停顿压测 | 移除`mDmRegionFile.java`、`DmRegionChangeLog.kt`与定时`saveEverything`触发路径 | 10秒冷却内箱子↔背包/漏斗/驴箱坐骑/跨维度压测零复制丢物；输出实测停顿分布并拍板起步周期（30s/60s） |
| **3. P0b-2 建房、上传与服务端对象池** | `server/dm-master`：实现房间级不可变对象池`objects/`、`manifests/`、`DMUP` journal可重放恢复、建房`DMIN`直落`seq=1`与`LiveRoots` GC；`client/mc`：建房改发`DMIN`且不再写`saves/`的`rdi/host.json`，房主0前置查询上传`DMUP` | 移除服务端`anvil.rs`、`initial-world`双管线、`NoCheckpoint`分支、`/files` `/regions` `/region`轮询接口与客户端`DmWorldInitArchive` ZIP逻辑 | 服务端journal各阶段断电恢复与同流重试幂等测试全绿；验证ID 8首开前注册；关闭锚点历史仍可完整恢复与托管 |
| **4. P0c 分发锚点与成员协商** | `server/dm-master`：实现3～5分钟锚点标记、零拷贝`prevAnchorManifest`、后台`DMPT`生成与32MiB历史淘汰、`activeReaderPins`无锁并发读、`POST /sync`（含`nextPollSec`）与`POST /entries`（`entryIndexDelta`） | 移除旧全局`gate`锁与内存构建整包ZIP下载路径 | 模拟32MiB淘汰、双房间并发慢下载不阻塞提交、锚点Delta与纯Full还原同一`manifestSha1` |
| **5. P0d 本地对象池、续传与选举注册** | `client/mc`：实现6.8-B只读对象池、4步持久化、无位图重启重验续传、`HostCacheCoordinator`+`FileLock`、零重压缩物化`hosting/`、`session-meta.json`未确认退出4分支弹窗、进度方案B与进服跳过整包；`dm-gateway`+`dm-master`：升级握手携带实际`VersionId`校验，替换`takeover.rs`为4档+带宽延迟加权排序 | 移除旧`DmWorldCache`目录替换与`DEL/rdi/dm/`归档、旧`DmAutoOpenService` `saves/`扫描、`startup_ms` 1:1估值 | 覆盖4步断电/NTFS 0字节模拟、105切106、双开锁、未确认退出4分支、热/冷分桶选举单测与旧版注册拒收 |
| **6. P0e 本地多人实机验收** | 隔离本地master、`dm-master`、`dm-gateway`与2～3客户端实机跑完第7节A～D对照组 | — | 全部一致性、故障注入、并发与权限用例通过；输出真实出站/CPU/停顿/接管耗时账本决定二期方向 |

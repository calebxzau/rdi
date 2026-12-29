# DM存档同步与锚点差量预下载实施计划 v3

2026-12-20 · **正式定稿版架构与协议详规** · 首批支持Minecraft 1.21.1 NeoForge · 演进自[v2](dm-world-prefetch-and-delta-sync-v2.md)与[原方案](dm-world-prefetch-and-delta-sync.md)

实施进度见[本地验收记录](dm/p0e-v3-validation.md)。P0a至P0d已接入，P0e已完成双客户端交接与部分故障验证。下文保留原始设计和完整验收目标。

## 1. 目标、原则与v2→v3核心调整

面向几位朋友（通常1房主+2～4访客）联机的Minecraft分布式托管房间（host）。房主在本地集成服务器运行世界，`dm-master`保存最近一次成功提交的可独立恢复共享存档。所有在线访客在后台保持较新的本地热缓存，即使房主和首选接管者同时离线，剩余成员也能快速接管；所有人离线后，下次仍可从`dm-master`恢复。

**优先级：存档正确性与可恢复性 > 游戏流畅度 > 减少服务器总出站字节数。** 允许服务器适度使用CPU换取带宽与协议简洁，允许多用玩家本地存储与后台CPU。同步范围沿用现有手动标记区块（默认每房间最多256区块）与每位玩家最后已知位置周围的3×3区块（自动保留规则另见[dm-auto-sync-chunks.md](dm-auto-sync-chunks.md)）。[P2P分发](dm-p2p-world-distribution.md)保留为独立后续项目，一期按纯服务器分发验收。

### v2→v3确认调整总览

| 维度 | v2 / 旧实现 | v3确认方案 | 核心收益 |
|---|---|---|---|
| **访客预下载节奏与`chunkcache`** | 进服立即检查，全员固定每60秒轮询 | **方案B**：进服立即拉首轮基准，随后默认3～5分钟起步，由`/sync`下发`nextPollSec`动态控频（客户端钳制30～900秒）；不拆3×3清单；**不接入`chunkcache`** | 解耦房主回档周期与访客预下载周期；大幅减少无接管期出站和跑图3×3无效广播；保持纯黑盒原始NBT协议 |
| **跨版本差量与历史字典** | 房主发相邻Delta；本地3份历史字典④A～④E + 多访客试压③B/⑤A～⑤C + 访客上传旧字典③C/⑤D | **方案2A（分发锚点对齐）**：每3～5分钟标一个分发锚点`E_k`，`/sync`以`syncMode`区分预下载追锚点与接管追权威版；`dm-master`留**1份只读上一锚点`E_{k-1}`**，后台生成唯一共享直达补丁`E_{k-1}→E_k`；**一期彻底剥离④A～④E、⑤A～⑤D、③B/③C**；断档和紧急接管按清单补Full；房主不再维护64MiB字典LRU或传可选Delta | 多轮重复写入与跑图3×3在锚点间自动抵消；大幅延长32MiB共享历史覆盖时长；砍掉7套边缘子系统；全员补丁逐字节一致，天然适配未来P2P |
| **清单与差异发现** | 持久化跨房主`pathId`、逐条`lastChangedSequence`/`versionDelta`、断档方案D | **方案3A**：非区块直接用规范化UTF-8相对路径（完整清单保留前缀压缩）；断档与`REPAIR`统一直接下发压缩完整清单（**方案A**）；去掉逐条`lastChangedSequence`与`versionDelta` | 消除跨房主`maxPathId`状态机与方案D额外RTT/推演分支；**`manifest.bin`/`manifestSha1`成为世界逻辑状态的纯确定性函数** |
| **MCA落盘压缩格式** | DM区块拟用ID 8，考虑单人兼容 | **方案4B**：RDI存档仅限RDI内打开，不需兼容外部工具；DM世界与`dm-master`统一沿用压缩ID 8（Zstd L7，`RegionZstdStreams`），仅对`hosting/`显式指定ID 8写入，兼容读旧zlib且普通单人`saves/`维持原版ID 2 | 复用RDI已有成熟代码，自带帧校验和，全链路透传免重压缩，且不污染单人世界 |
| **传输与封装格式** | 旧版ZIP外层（格式v6） | **流方案B**：全链路彻底告别ZIP与tar，统一**极简顺序二进制条目流**；上传、journal、`PATCH`、`/entries`直接透传ID 8独立帧；仅首次`03 WORLD`下发「压缩完整`manifest.bin` + 原始条目顺序流套外层Zstd流」 | 消除ZIP尾目录无法续传和tar 512B头安全面；首次冷拉取吃跨区块压缩率（待实测），同时支持断流逐条续传 |
| **两端同构存储引擎** | 服务端`world/`原地改写`.mca`（`anvil.rs`）+ 全局`gate`锁；客户端`rdi/dm/<hostId>/world` + `DEL/` | **方案6.8-B + P0-3**：客户端只读缓存与`dm-master`服务端统一通过`ObjectStore`抽象采用**房间内条目级不可变对象池`objects/<0..f>/` + 不可变`manifests/` + 写槽串行GC**；客户端仅在托管/接管时零重压缩物化`.mca`到独立可写`hosting/`；**移除服务端`anvil.rs`与客户端`DEL/`归档** | 服务端读写天然无锁并发、2A上一锚点`E_{k-1}`零拷贝、消除GC写入与ABA竞态；客户端无位图零损坏窗口续传，105切106零搬运复用，避开Windows目录重命名锁 |
| **建房、直开、采集与上传** | 就地往`saves/`写`rdi/host.json`；`initial-world`与`checkpoint`双管线；`saveEverything`+`mDmRegionFile`；每轮查`/files` `/regions` `/region` | **P0-1/2/6/7/9/10～16**：建房上传初始共享范围`DMIN`（带`createRequestId`幂等）直落**`sequence = 1`**（服务端分配`hostId`），原`saves/`永不改动，同时完整拷贝原世界到`hosting/`保留远处老建筑；消灭`NoCheckpoint`双管线；三路开房合三为一；`preflight`拦截鼠标光标与临时菜单持物；主线程压平+**0脏追踪Hook全采已加载列+房主后台`semanticHash`去重**+全会话序列化异常与`DmSaveHealthTracker`（`SaveKey`槽位粒度、单调`writeGeneration`与`safeReplace`结果监控）+三态`Present/Absent/Corrupt`读盘+卸载/退出循环前一次性`keepSet`强制`setUnsaved(true)`落盘；房主每轮0次前置扫盘查询 | 杜绝单人档污染/分叉、老世界远处建筑丢失与误回退初始世界；彻底消除光标/合成栏丢物、卸载与退出静默序列化丢数据、脏位追踪漏采与未置脏回档、同tick/跨tick`SavedData`与玩家档混装、损坏区块误删以及静态区块因`LastUpdate`重复上传 |
| **退出恢复与选举排序** | 预设30秒起步；选举用`download_ms + startup_ms` | **方案5A+5B + P0-5/8 + P1-3/4**：保留`PresenceState::Leaving`保护、补最终注册实际基准校验与全会话`FinalSaveResult`门禁；未确认退出严格区分完整`DMUP`包（成员票据离线核对`GET /hosts/{hostId}` + 新会话重封装上传）与可能断电撕裂的`hosting/`（崩溃/保存失败默认推荐服务端已验证存档，残留进`rescue/`）；选举采用**基于锚点与补丁链的6档剩余量估算（与接管两段追齐`PATCH(A)→MANIFEST(L)`精确对齐） + ≤5秒热接管分桶 + `rtt_ms + upload_penalty_ms`加权排序**；P0b-1停顿实测决定起步周期 | 避免开机整合包加载时间与保守整包估算打废Tier 0热接管分桶，且选举估算与实际接管下载路径完全一致；防止选出高延迟/窄上行房主；消除跨会话`DMUP`恢复协议矛盾；防止把断电撕裂或保存失败的本地世界当作默认推荐传播给全房间 |

### 核心参数与状态

| 项目 | 约定 | 状态 |
|---|---|---|
| 升级策略 | 强制同步切换客户端、`dm-gateway`、`dm-master`（DM尚未正式上线，不背负旧v6格式和旧缓存兼容包袱） | 已确认 |
| 落盘与传输编码 | 区块对象与可写`.mca`落盘统一ID 8（Zstd L7，`RegionZstdStreams`），可读旧zlib；锚点Delta用`Zstd_L3(newNBT, dictionary=oldNBT)`；首次`03 WORLD`采用原始条目流套外层Zstd(L3)流 | 已确认 |
| 校验体系 | 条目原始内容用RapidHash v3 64bit（8B小端）；原上传流、逻辑变更、完整清单分别用SHA-1 | 已确认 |
| 房主提交周期 | 初始和最短待P0b-1重型Mod实测决定（30秒或60秒起步，最长300秒）；停顿>50ms翻倍，连续3轮<25ms减半 | 试验参数 |
| 分发锚点间隔 | 距上一锚点满3～5分钟且`latestSeq > anchorSeq`时发布新锚点`E_k`（建房`seq=1`即为初始锚点） | 试验参数 |
| 访客预下载周期 | 进服成功后立即首轮同步；随后服从`/sync`下发的`nextPollSec`加随机抖动（默认180～300秒，客户端钳制30～900秒；大房间可对非前2候选人拉长至600秒） | 试验参数 |
| 服务端共享历史 | 每房间最多32MiB（存放不可变锚点补丁`E_{k-1}→E_k`），超限淘汰最旧；实际可覆盖时长取决于补丁体积（待实测）；`objects/`、最新清单、上一锚点与journal独立管理 | 试验参数 |
| 客户端本地缓存配额 | 后台预下载**软上限**：单房间512MiB、跨房间总额2GiB、分区剩余512MiB；当选接管与主动开房允许突破软上限（仅核对实际磁盘余量，兼容服务端默认8192MiB世界上限） | 试验参数 |
| 选举热接管分桶与加权 | Tier 0阈值`download_ms <= 5000`；充裕上行封顶`2,500,000 B/s`，突发基准`50,000 B` | 试验参数 |

---

## 2. P0a　双端二进制线格式详表与HTTP契约（已定案）

### 2.1 公共基础编码与安全限额

- **字节序与VarInt**：定长整数统一**小端序**（`u16`/`u32`/`u64`）；VarInt为**最短无符号ULEB128**（拒绝非最短尾零；`u32`最多5B且末字节`<= 0x0f`；`u64`最多10B且末字节`<= 0x01`）；有符号`i32`先ZigZag`(v << 1) ^ (v >> 31)`再写ULEB128。
- **UUID / 哈希 / 时间戳**：UUID为标准RFC 4122 16B大端字节（Java `msb/lsb`与Rust `Uuid::as_bytes()`一致）；SHA-1为20B原始字节；RapidHash v3默认参数输出固定8B小端（Kotlin hash4j `rapidhashV3()` ↔ Rust `rapidhash::v3::rapidhash_v3`，纳入固定测试向量）。全协议统一使用`capturedAtMs: u64 LE`（Unix毫秒），区块MCA 32位秒级时间戳统一派生为`(capturedAtMs / 1000) as u32`。
- **路径与维度路径**：
  - 规范化相对路径：`byteLen(VarInt)`+UTF-8字节，用`/`分隔，禁止前导/尾随`/`、空段、`.`、`..`、`\`、控制字符、NUL、Windows保留名、大小写冲突；单路径≤`1,024B`、深度≤`64`。
  - `dimensionPath`规范值：主世界`""`（长度0）、下界`"DIM-1"`、末地`"DIM1"`、Mod维度`"dimensions/<ns>/<path>"`。
- **版本三元组`VersionId`（37～41B）**：`sequence: VarInt(u32, >= 1, 1～5B)` + `cycleId: 16B`（UUIDv7） + `manifestSha1: 20B`。房间就绪后永远满足`sequence >= 1`，禁止回绕，**彻底移除`NoCheckpoint`状态**。
- **双端统一硬限额（解码与分配内存前强制校验）**：
  - 清单解压上限`16MiB`、压缩上限`8MiB`；总条目数≤`100,000`；区块组≤`16,384`、每组`1..=1024`槽位
  - 单条原始/载荷上限`64MiB`；Zstd解码最大窗口`windowLog <= 23`（8MiB）
  - `/entries`单批≤`256`条、原始总展开量≤`64MiB`；`01 PATCH`单次链≤`64`段；单次上传流≤`512MiB`（可随服务端`max_upload_bytes`配置对齐）

### 2.2 完整清单`manifest.bin`（魔数`DMMF`，传输与缓存外层固定单帧Zstd L3）

**不包含`pathId`、`maxPathId`、逐条`lastChangedSequence`、传输压缩长度或本地扇区布局。**

解压后字段顺序：
1. **文件头**：`"DMMF"(4B)` + `formatVersion:u8(1)` + `hostId(16B)` + `sequence(VarInt >= 1)` + `cycleId(16B)`（注：建房`DMIN`上传流中`hostId`置全0占位，由服务端生成`hostId`后重写正式`manifest.bin`）
2. **区块段**：`chunkGroupCount(VarInt)`，各组按`(dimensionPath UTF-8序, regionX升序, regionZ升序, folderType 0<1<2)`严格升序，禁止重复组：
   - 组头：`dimensionPath` + `regionX(ZigZag)` + `regionZ(ZigZag)` + `folderType:u8(0=region, 1=entities, 2=poi)` + `slotCount(VarInt 1..=1024)`
   - 槽位按`0..=1023`严格升序：`slotDelta(VarInt)`（首条绝对槽位，后续正差`>= 1`）+ `rawHash(8B)` + `rawSize(VarInt >= 1)` + `timestamp(u32 LE)`
   - 坐标推导：`chunkX = regionX * 32 + (slot & 31)`，`chunkZ = regionZ * 32 + (slot >> 5)`
3. **非区块文件与目录段**：`fileEntryCount(VarInt)`，按规范化相对路径UTF-8无符号字节序严格升序，公共字节前缀压缩：
   - `prefixBytes(VarInt)`（首条必须为0，后续`<= prevPath.len`）+ `suffixBytes(VarInt)` + `suffix` + `kind:u8(0=RAW, 1=NBT, 2=DIR)`
   - 仅文件（`kind 0/1`）追加：`rawHash(8B)` + `rawSize(VarInt)`（`RAW`允许0字节空文件，`NBT`必须`>= 1`；**0字节`RAW`固定校验`rawHash == rapidhash_v3(b"")`并按内联空字节处理，双端均不写入`objects/`也不经`/entries`拉取**，确保`objects/`内任何合法文件恒满足`rawSize >= 1`且磁盘大小`>= 1`；目录到`kind`为止）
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

### 2.4 四种统一顺序二进制条目流与`changesSha1`逐字节定义

`Kind::Raw`表示对象类型。DMIN、DMUP、DMPT和`/entries`对非空Raw尝试独立Zstd帧，只有更小时才使用codec 1，落盘仍为原始内容。DMWD维持整流压缩。DMUP仅在当前托管会话的`GET /world-checkpoint/status`明确返回`data.uploadDictionary=true`时启用codec 3。字典来自已确认基准的同类型、同位置非Raw对象。只有字典帧严格更小时才采用。已封包的重传先查回执，若未确认且服务端已不支持字典，则保留原包。详见[离线兼容验证](dm/codec-validation.md)。

| 流类型与魔数 | 头部字段 | 载荷序列（按编号严格升序） | 校验与说明 |
|---|---|---|---|
| **建房初始流 `DMIN`**<br>`POST /hosts` | `"DMIN"(4B)` + `ver:u8(1)` + `metaJson(len+UTF8)`（含**`createRequestId: UUIDv7`**、name/modpackId/packVer/modFingerprint/hostPlayerId/capturedAtMs）+ `manifestZst(len+bytes)`（`seq=1`, `hostId=全0`） | 全部`entryIndex(0..N-1)`：`entryIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7)` + `payloadLen(VarInt)` + `payload` | 尾`streamSha1(20B)`；服务端按`(creator_id, createRequestId)`去重实现建房幂等（重试且`streamSha1`相同直接返回已创建的`hostId + VersionId(1)`，不同返`409`）；首次创建生成`hostId = Uuid::now_v7()`，重写带`hostId`的正式`manifest.bin`并重算`manifestSha1`，提交为`sequence = 1`并返回 |
| **房主权威上传 & Journal `DMUP`**<br>`POST .../upload` | `"DMUP"(4B)` + `ver:u8(1)` + `hostId(16B)` + `sessionId(16B)` + `hostPlayerId(16B)` + `capturedAtMs(u64 LE)` + `modFpJson(len+UTF8)`（0表示未变）+ `deltaZst(len+bytes)` + `changesSha1(20B)` | 全部`payloadIndex(0..M-1)`：`payloadIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7 / 2 REUSE_BASE / 3 ZSTD_L3_DELTA)` + `payloadLen(VarInt)` + `payload` | 全流SHA-1即`uploadSha1`（核对HTTP头`X-DM-Upload-Sha1`）；`sessionId`强绑定当前活托管会话，服务端拒绝旧会话原始包直传（跨会话恢复见6.4重封装流程）；`REUSE_BASE`正文0B，**仅限`(kind, rawHash, rawSize)`被`baseManifest`实际引用**（禁止依赖服务端尚未GC的历史孤立对象）；全部合法性与冲突预检通过后原样作`journal/<seq>.bin` |
| **锚点共享补丁 `DMPT`**<br>`history/*.patch` & `01 PATCH`段体 | `"DMPT"(4B)` + `ver:u8(1)` + `deltaZst(len+bytes)` + `changesSha1(20B)`（不含房主私有字段） | 全部`payloadIndex(0..M-1)`：`payloadIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7 / 2 REUSE_BASE / 3 ZSTD_L3_DELTA)` + `payloadLen(VarInt)` + `payload` | `ZSTD_L3_DELTA`隐式使用`E_{k-1}`中**同一逻辑键**原始NBT作字典，省去每条11B字典标识；仅含索引严格小于Full时采用Delta |
| **首次整包流 `DMWD`**<br>`03 WORLD`体 | 明文头：`"DMWD"(4B)` + `ver:u8(1)` + `manifestZst(len+bytes)` | 紧跟**单帧外层流式Zstd(L3, 带checksum)**；解压内按`entryIndex(0..N-1)`顺序写：`entryIndex(VarInt)` + `rawBytes[manifest[i].rawSize]` | 边解压边核对`rawHash`并转ID 8 Zstd L7入`objects/`；断流前已解完条目全保留，重连切`/entries`补余量；跨区块压缩节省率及服务端重压CPU待P0e实测（离线区块参考复测：44条基地省3.54%，8,426条旧大世界省93.61%） |

**`changesSha1`逐字节规范化定义与校验边界**（全定宽小端，变长前加`u32 LE`字节长；无论载荷采用`RAW`/`ZSTD_L7`/`REUSE_BASE`/`ZSTD_L3_DELTA`均仅覆盖还原后的`rawHash`与`rawSize`——其职责是验证逻辑变更记录并保证Full与Delta语义等价，而**条目原始内容完整性始终由接收端逐条解压校验`rawSize`与`rawHash`**以及外层`uploadSha1`/`streamSha1`独立保证）：
1. 域分离前缀：`"RDI-DM-CHANGES-V3\0"`（18B）
2. 房间与起止版本：`hostId(16B)` + `base.seq(u32 LE)` + `base.cycleId(16B)` + `base.manifestSha1(20B)` + `target.seq(u32 LE)` + `target.cycleId(16B)` + `target.manifestSha1(20B)`
3. 区块变更段（按`manifest.delta.bin`规范序展开）：`chunkGroupCount(u32 LE)` + 每组`(dimPathLen u32 LE, dimPath, regionX i32 LE, regionZ i32 LE, folderType u8, changeCount u32 LE)` + 每条：
   - `UPSERT`：`0x00(u8)` + `slot(u16 LE)` + `rawHash(8B LE)` + `rawSize(u32 LE)` + `timestamp(u32 LE)`
   - `DELETE`：`0x01(u8)` + `slot(u16 LE)`
   - `META`：`0x02(u8)` + `slot(u16 LE)` + `timestamp(u32 LE)`
4. 非区块变更段（按规范序展开完整相对路径，不含前缀压缩）：`fileChangeCount(u32 LE)` + 每条：
   - `UPSERT_RAW`：`0x00(u8)` + `pathLen(u32 LE)` + `fullPath` + `rawHash(8B LE)` + `rawSize(u32 LE)`
   - `UPSERT_NBT`：`0x01(u8)` + `pathLen(u32 LE)` + `fullPath` + `rawHash(8B LE)` + `rawSize(u32 LE)`
   - `MKDIR`：`0x02(u8)` + `pathLen(u32 LE)` + `fullPath`
   - `DELETE`：`0x03(u8)` + `pathLen(u32 LE)` + `fullPath`

### 2.5 成员HTTP接口、接管与网关最终注册契约

1. **`POST /hosts/{hostId}/world-checkpoint/sync`**（成员API票据，`Cache-Control: no-store`）
   - 请求（`application/octet-stream`）：`ver:u8(1)` + **`syncMode:u8(0 PREFETCH / 1 TAKEOVER)`** + `cacheState:u8(0 EMPTY / 1 READY / 2 REPAIR)` + `candidateId(16B)` + `[base: VersionId if READY]`（EMPTY/REPAIR **19B**，READY **56～60B**）。
   - 服务端精确判定顺序（令最新权威提交为`L`，最新分发锚点为`A`，`1 <= A.seq <= L.seq`；**硬不变量：`READY`状态绝不允许自动向更小的`sequence`降级**，仅客户端显式发`REPAIR`可重置）：
     1. 校验成员身份；`TAKEOVER`另校验有效接管租约或离线开房资格（房间在线返回`409 HostOnline`）。
     2. **超前检查永远对照最新权威`L`**：`READY`且`base.seq > L.seq` → 返回**`409 ClientAhead`**（附`L.seq`）。
     3. **确定默认目标`T`**：`PREFETCH`默认取`T = A`；`TAKEOVER`取`T = L`。
     4. **免下载与禁止降级修复判定（`READY`）**：
        - `TAKEOVER`：`base == L` → `0x00 CURRENT`；`base.seq == L.seq`但三元组不匹配 → `0x02 MANIFEST(L)`；`base.seq < L.seq`进入步骤5。
        - `PREFETCH`：
          - `base.seq == L.seq`：若`base == L` → `0x00 CURRENT`；若摘要或`cycleId`不匹配 → **临时将目标提升为`T = L`并返回`0x02 MANIFEST(L)`修复**（严禁退回`MANIFEST(A)`降级）；
          - `A.seq < base.seq < L.seq`（例如接管失败后本地停在115、锚点110、权威117）：核对`dm-master`内存保存的`A..L`权威提交头链，若`base`命中真实历史提交 → 返回**`0x00 CURRENT`**（绝不降级，等待下一锚点`>= base.seq`）；若三元组不匹配或服务端重启后该内存链缺失 → **临时将目标提升为`T = L`并返回`0x02 MANIFEST(L)`核验修复**；
          - `base.seq == A.seq`：若`base == A` → `0x00 CURRENT`；若不匹配 → `0x02 MANIFEST(A)`；
          - `base.seq < A.seq`：进入步骤5。
     5. **下发路径（含P1-4接管两段追齐）**：
        - `EMPTY`→`0x03 WORLD(T)`；`REPAIR`→`0x02 MANIFEST(T)`；
        - **`TAKEOVER`且`base.seq < A.seq < L.seq`**：若`history/`存在`base→A`连续锚点链（≤64段）且`patchChainBytes(base→A) + anchorToLatestFullBytes(A→L)`严格优于直补Full估算 → **先返回`0x01 PATCH(A)`**；客户端应用推进到本地`A`后立即再调`/sync(TAKEOVER)`拉`0x02 MANIFEST(L)`+`/entries`直至收到`0x00 CURRENT`才允许开服（零新消息类型，与6.5选举估算完全一致）；
        - 其余`base.seq < T.seq`：若`history/`存在`base→T`连续锚点链（≤64段）且总字节优于补缺/整包估算→`0x01 PATCH(T)`，否则→`0x02 MANIFEST(T)`（统一方案A）。
   - 成功响应（200，`application/octet-stream`）：`ver:u8(1)` + `result:u8` + `nextPollSec:u16 LE` +
     - `0x00 CURRENT`：结束（总长**4B**）
     - `0x01 PATCH`：`target: VersionId` + `segmentCount(VarInt 1..=64)` + `N × (patchLen:VarInt, DMPT)`
     - `0x02 MANIFEST`：`target: VersionId` + `manifestZstLen(VarInt)` + `manifestZst`
     - `0x03 WORLD`：`target: VersionId` + `DMWD`流（chunked流式下发）
   - 异常响应（JSON + HTTP状态码与`reason`）：`409 ClientAhead`、`409 HostOnline`、`410 TargetExpired`、`403 MembershipRevoked/NotMember`、`404 HostNotFound`、`503 Recovering/Busy`（附`Retry-After`）。
2. **`POST /hosts/{hostId}/world-checkpoint/entries`**（批量补缺Full）
   - 请求（`application/octet-stream`）：`ver:u8(1)` + `target: VersionId` + `count(VarInt 1..=256)` + `count × entryIndexDelta(VarInt)`（按`target`清单的`entryIndex`严格升序写差值，首条绝对值，后续正差`>= 1`；256条请求体最少**296B**）。
   - 响应（200，`application/octet-stream`）：`ver:u8(1)` + 按请求顺序逐条返回`entryIndex(VarInt)` + `codec:u8(0 RAW / 1 ZSTD_L7)` + `payloadLen(VarInt)` + `payload`（独立压缩对象复用原帧，Raw按上面的规则选择编码）。
3. **离线回执查询、接管与网关最终注册**：
   - **`GET /hosts/{hostId}`（现有成员API票据接口）**：保留离线时先`flush_checkpoint(id)`的行为，并在`HostData`补充`checkpointManifestSha1`（与已有`checkpointSequence`、`checkpointCycleId`构成完整权威`VersionId`），供旧房主在房间离线、无活`sessionId`时安全核对上次`pendingUpload`是否已生效。
   - `POST /hosts/{hostId}/takeover` JSON扩展可选字段：`completed: {sequence, cycleId, manifestSha1}`、`staging: {sequence, cycleId, manifestSha1, remainingBytes}`。
   - 网关注册握手（客户端→`dm-gateway`→`dm-master /gateway/hosts/{hostId}/registration`）协议升版，**强制携带实际打开的基准`VersionId`**；`dm-master`在房间临界区核对恢复完成+成员+离线/租约+`base == current`（房主隧道重连核对本会话最后确认版本），版本落后返回`VersionOutdated`拒收。

---

## 3. P0b-1　房主同tick采集与退出保存一致性方案（P0-1/6/7/9/10～16已定稿，首个前置验证门槛）

### 3.1 架构替换与源码级关键修复
**彻底放弃现行`saveEverything(true, false, false)` + [mDmRegionFile.java](../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/mixin/mDmRegionFile.java) + [DmRegionChangeLog.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmRegionChangeLog.kt)**（保留其中的槽位键`DmRegionChunkKey`思路用于`SaveKey.Chunk`）；以仓库内已有[DmSnapshotMemoryCapture.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmSnapshotMemoryCapture.kt)为底座，将在线玩家档、`level.dat`、`DimensionDataStorage`和`keepSet`三类区块全部冻结在同一`ServerTickEvent.Post`边界。对照本地NeoForge 21.1.250源码，必须落实以下6项硬修正：

1. **彻底切断主线程共享活引用（禁止直接把原始`CompoundTag`交后台）**：
   - 源码确认存在至少4处共享活引用：`Heightmap.getRawData()`直接入`LongArrayTag(long[])`（`ChunkSerializer.java:395`）、`DataLayer.getData()`（`BlockLight`/`SkyLight`）直接入`ByteArrayTag(byte[2048])`（`ChunkSerializer.java:335,339`）、`PrimaryLevelData.customBossEvents`直接挂进`level.dat` Tag（`PrimaryLevelData.java:277`），以及第三方Mod在`BlockEntity`/`Entity`/`Attachment`中挂入的内部对象。
   - **推荐实现**：主线程直接调用`NbtIo.write(tag, reusableBuffer)`压平为紧凑的不可变`byte[]`（仅混合态POI内存小覆盖层先`copy()`，后台合并后再写字节），既100%物理切断一切引用，又避免主线程构造双倍`CompoundTag`对象树的GC压力，并省去后台二次序列化。P0b-1实机基准时保留`CompoundTag.copy()`作主线程耗时对照。
   - 禁止调用旧原型[DmSnapshotArchive.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmSnapshotArchive.kt#L57)的`prepareTerrain`（它剥离了`Heightmaps`/`isLightOn`/`BlockLight`/`SkyLight`），必须保留完整原始NBT。
2. **全会话拦截NeoForge静默吞掉的序列化异常（`DmStrictCaptureGuard` + P0-14）**：
   - 将序列化异常监控扩展至**整个DM托管会话**（覆盖主动采集、普通自动保存、区块卸载写盘与退出`stopServer()`），拦截源码中全部静默跳过点：
     - `AttachmentHolder.serializeAttachments`的`catch (Exception)`（一次覆盖**Player/Entity/BlockEntity/LevelChunk/ServerLevel**全部5类NeoForge附件）；
     - `LevelChunk.getBlockEntityNbtForSaving`的`catch (Exception)`（防止箱子/机器NBT静默丢失）；
     - `ChunkSerializer.write`的`writeAttachmentsToNBT`的`catch (Exception)`；
     - `EntityStorage.storeEntities`的`catch (Exception)`（跳过异常实体继续保存其余实体）；
     - `SectionStorage.writeColumn`（POI Codec `resultOrPartial(LOGGER::error)`）及`BlendingData`/`BelowZeroRetrogen`/`WorldGenSettings`/`WorldDataConfiguration`的Codec报错（注：`Entity.shouldBeSaved()`已原生包含`!hasExactlyOnePlayerPassenger()`过滤，沿用即可）。
   - **分级处理**：DM主动采集期间触发 → 立即作废整轮采集并记录完整Mod/坐标/异常栈；普通自动保存/卸载/退出写盘期间触发 → 不崩溃原版，将对应`SaveKey`在`DmSaveHealthTracker`中标记为`succeeded = false`（直至该条目后续完整无异常重新保存成功），**彻底堵住卸载时静默丢机器写盘后被下一轮读盘上传的缺口**。
3. **`level.dat`完整构造与显式去`Player`**：
   - 对照`LevelStorageSource.saveDataTag`与`PrimaryLevelData.createTag`源码：更新`worldBorder`/`customBossEvents`/`dragonFight` → 调`worldData.createTag(registryAccess, null)` → **显式`dataTag.remove("Player")`**（堵住传`null`回退`this.loadedPlayerTag`的漏洞）→ 包装`root.put("Data", dataTag)` → **调用`CommonHooks.writeAdditionalLevelSaveData(worldData, root)`**（保住NeoForge根级注册表与WorldData附加数据）→ 主线程`NbtIo.write(root)`压平为不可变`byte[]`。
4. **放弃“完备脏位追踪”前提：一期默认0脏Hook全采已加载列 + 后台`semanticHash`去重 + 卸载强制落盘（P0-6 + P0-12）**：
   - 源码核查证实仅凭`chunk.isUnsaved()`+脏Hook**无法保证完备**（4个源码反例：①`ServerChunkCache.java:368`/`ChunkAccess.java:380` `incrementInhabitedTime`不置`unsaved`；②`AbstractFurnaceBlockEntity.java:282,317`每tick修改`litTime`/`cookingProgress`及第三方科技Mod机器不调`setChanged()`；③`LevelChunkTicks.poll()`清空最后一个计划刻不置`unsaved`，且`TickAccess`仅有`count()`无`isEmpty()`；④`ChunkAccess.getData()`允许Mod原地修改可变Attachment而不置`unsaved`）。
   - 同时全库源码证实：`ChunkSerializer.write`写入的`LastUpdate`在MC 1.21.1/NeoForge 21.1.250中**只写不读**；`InhabitedTime`在原版`ChunkMap.save`里本身也不会单独触发保存（且局部难度需3,600,000 ticks即50小时拉满）。
   - **一期默认策略（零脏追踪Mixin）**：
     - 主线程对`keepSet`中**所有当前已加载地形列**直接调用`ChunkSerializer.write` + `ChunkDataEvent.Save` + `NbtIo.write`压平，100%覆盖熔炉、科技Mod机器、可变附件、计划刻清空与自定义保存事件监听。
     - **卸载防回档（P0-12）**：源码`ChunkMap.java:541-544`先发`ChunkEvent.Unload`再调`this.save(chunkaccess)`（且`!isUnsaved()`会跳过写盘）。在DM托管期间于`ChunkMap.scheduleUnload`调`this.save`前**一次性**对属于`keepSet`的`LevelChunk`执行`chunk.setUnsaved(true)`，并在`this.save()`提交写盘后以`SaveKey.Chunk`记录`writeGeneration`（**取代`ChunkEvent.Unload`作为未加载列重读依据**），确保卸载后的磁盘绝不落后于内存中已确认状态；未加载列若已存在于`lastConfirmed`且自上次确认后无新的成功卸载写入、且不存在未解决写入失败，直接复用旧条目跳过`IOWorker.read()`。
     - **房主后台本地`semanticHash`去重（不改动任何线格式）**：后台线程用零分配顶层NBT字节扫描器跳过根级`"LastUpdate"`（8B）与`"InhabitedTime"`（8B）计算`semanticHash`；若与上次确认一致（可选在`InhabitedTime`累计差`>= 12000` ticks即10分钟时顺带刷一次，或对齐原版随真实变更与退出同步），**直接沿用上次确认的`(rawHash, rawSize, timestamp)`，实现0字节上传、0对象池写入**；一旦有任何真实变化则上传**原封不动的真实`rawBytes`**。
   - **P0b-1实测备选（仅当重型基地256已加载列全采确实超出主线程停顿预算时启用）**：降级为纯CPU优化的“保守静态跳过”——仅跳过同时满足`!chunk.isUnsaved() && !dmDirtySinceLastConfirmed && inLastConfirmed && chunk.blockEntitiesPos.isEmpty() && !chunk.hasAttachments() && chunk.blockTicks.count() == 0 && chunk.fluidTicks.count() == 0 && !hadScheduledTicksInLastConfirmed`的纯静态空白列；若启用，脏集使用**单调代号`dirtyGen: Long`**（确认时仅清理`<= capturedGen`，严禁全局`.clear()`以免误删采集后新增变化），被采集的方块实体/附件列仍走后台`semanticHash`去重。
5. **全会话`DmSaveHealthTracker`、`SaveKey`槽位粒度与单调`writeGeneration`（统一解决P0-9/11/13/14/15）**：
   - 源码证实三大隐蔽漏洞：①`MinecraftServer.java:718,929,958`在`ServerTickEvent.Post`后、下一次`tickCount++`前仍会执行其他监听器与队列任务，故`server.tickCount`粒度不足以区分同tick先后写入；②`SavedData.java:45-53`在异步写入完成前即清除`dirty`并吞掉`IOException`，且`Util.safeReplaceFile()`（`Util.java:682-700`）丢弃`safeReplaceOrMoveFile()`的`false`返回值；③集成服务器退出时玩家保存在`ServerGamePacketListenerImpl.onDisconnect`→`PlayerList.remove`→`IntegratedServer.halt`阶段执行，**早于`ServerStoppingEvent`**；④单个`.mca`包含1,024个槽位，按文件路径记录会被同文件其他槽位的成功覆盖失败。
   - 建立**覆盖整个DM托管会话（开服到`ServerStoppedEvent`）**的`DmSaveHealthTracker`：维护全局单调`AtomicLong writeGeneration`与按**`SaveKey = File(path) | Chunk(region, slot)`**记录的`WriteState(generation: Long, completed: Boolean, succeeded: Boolean)`，永不全局`.clear()`：
     - **单调CAS规则**：每次写入开始前在主线程分配`gen = writeGeneration.incrementAndGet()`并登记`completed = false`；**较早代号的异步回调（`cbGen < current.generation`）绝不可覆盖较新代号的状态**；
     - **真实异步完成**：`ChunkMap.save()`/`EntityStorage.storeEntities()`/`SectionStorage.writeColumn()`返回仅代表已提交（`completed = false`），**必须在底层`IOWorker`写Future完成回调中**（且该次保存未触发P0-14序列化异常、无IO异常）才更新`completed = true, succeeded = true`；
     - 全面覆盖：`Util.safeReplaceOrMoveFile`返回值（返回`false`立即标`succeeded = false`）、`SavedData.save`（`IOUtilities`异步worker `finally`）、`PlayerDataStorage.save`/`ServerStatsCounter.save`/`PlayerAdvancements.save`、`LevelStorageSource.saveLevelData`、P0-14全会话序列化异常、`MinecraftServer.reportChunkSaveFailure`、`ServerLevel.close`与`MinecraftServer.stopServer`。
   - **定期采集时**：主线程冻结完所有内存快照后立即记录`captureGen = writeGeneration.get()`：
     - 本轮内存压平的脏`SavedData`、在线玩家档与`level.dat`直接覆盖对应路径；
     - 其余由MC托管的clean `SavedData`和离线`playerdata`/`stats`/`advancements`：若存在于`lastConfirmed`且最新`WriteState`满足`generation <= lastConfirmedCaptureGen && completed && succeeded` → **不读磁盘直接复用`lastConfirmed`**（100%免疫后续同tick/跨tick落盘覆盖）；否则后台读盘前后均须校验`generation <= captureGen && completed && succeeded`（配合`before == after`），若出现更大代号、未完成或失败 → **立即作废并推迟本轮采集**；
     - **未加载区块列**：若其`SaveKey.Chunk`存在未解决写入失败（`!succeeded`）或仍在途（`!completed`），**必须推迟本轮采集，绝不直接复用旧区块**（防止旧区块与新玩家背包组合产生物品复制）。
6. **三态区块读取，禁止把损坏区块误判为空槽删除（P0-16）**：
   - 源码`RegionFile.java:130-152,175-200`在区块头截断、压缩数据截断、压缩ID非法或外置`.mcc`丢失时均仅记日志并返回`null`，`IOWorker.loadAsync()`随之包装为`Optional.empty()`，与真正空槽（`offset == 0`）无法区分，极易导致损坏的实体/POI区块被误当空槽`DELETE`。
   - DM读取未加载区块（FIFO读与`runFinal`读盘扫描）必须显式返回三态**`ChunkReadResult = Present(bytes/tag) | Absent | Corrupt(reason)`**：
     - 仅当明确确认槽位`offset == 0`（或区域文件不存在）时返回`Absent`（允许`DELETE`）；
     - 原版首次只读打开区域也会创建**0字节**的`.mca`。此时没有可核验的槽位偏移，禁止据此删除或覆盖任何已知记录。排队读取和退出读盘都要确认对应`.mcc`不存在、当前服务端基准与本地已确认清单均无该槽记录，才允许将该槽按空处理。任一检查不通过则中止提交。无磁盘底本且所有内存POI覆盖项均为空时，省略合成的空`Sections`记录。详见[实测](dm/p0b-1-validation.md)。
     - 任一头截断、流截断、非法压缩ID、解压异常或缺失`.mcc`均返回`Corrupt` → **整轮采集或最终提交立即中止失败，保留服务端上一健康存档**。

### 3.2 主线程同一`ServerTickEvent.Post`步骤、后台收尾与退出保存完整性判定（P0-7/P0-10/P0-11/P0-12）
1. **冻结范围与`preflight`（含P0-10临时槽位/光标持物检查）**：
   - 冻结手动名单+玩家位置构成`keepSet`，跑`DmSnapshotMemoryCapture.preflight`：任一列处于地形/实体过渡态即`Deferred`延迟2秒重试；
   - **在线玩家未归属临时物品检查（P0-10）**：遍历`server.playerList.players`，若任一玩家满足以下条件则推迟2秒重试（允许普通箱子/Mod机器界面保持打开）：
     - `player.containerMenu.getCarried()`非空（覆盖原版与全部Mod菜单鼠标光标持物）；
     - `player.inventoryMenu.getCraftSlots()`非空（2×2合成栏）；
     - 当前打开原版已知临时输入菜单且输入槽非空（`CraftingMenu`、`ItemCombinerMenu`[铁砧/锻造台]、`EnchantmentMenu`、`GrindstoneMenu`、`LoomMenu`、`CartographyTableMenu`、`StonecutterMenu`、`BeaconMenu`、`MerchantMenu`输入槽0/1）或非`SlotItemHandler`的`TransientCraftingContainer`（**严禁泛判`SimpleContainer`**，因为NeoForge `SlotItemHandler`底层挂载哑`SimpleContainer(0)`）。
     - 连续推迟超过30秒时在房主状态提示“等待玩家关闭临时槽位以完成存档同步”，避免静默长期不同步且不强行丢物。
2. **开启`DmStrictCaptureGuard`，主线程冻结全部核心数据**：
   - 记录`capturedAtMs`（MCA秒级取`/1000`）；
   - 按3.1.3构造并压平`level.dat`；
   - 遍历`server.playerList.players`，调`player.saveWithoutId(CompoundTag())`压平玩家NBT，用原版编码器将统计和进度冻结为UTF-8 JSON，保留`EventHooks.firePlayerSavingEvent`。后台只对NBT做GZIP压缩。周期采集只对已冻结的具体路径跳过磁盘写入状态校验，离线玩家档和最终退出保存仍执行原有检查。
   - 调用各维度`dataStorage.save()`，在`SavedData.save`中拦截已深拷贝的`copied`并压平为`byte[]`，触发`LevelEvent.Save(level)`后捕获`saveTasks = AccessorIOUtilities.rdi$getSaveDataTasks()`；
   - 对`keepSet`三类区块：地形按3.1.4策略（默认所有已加载列调`ChunkSerializer.write`+`ChunkDataEvent.Save`后直接`NbtIo.write`压平，需读的未加载列投递FIFO `chunkMap.read(pos)`）；实体已加载列调`serializeEntities`压平，未加载列投递FIFO `entityStorage.simpleRegionStorage.read(pos)`；POI提取内存覆盖层并按需投递FIFO `poiStorage.read(pos)`；
   - 冻结本轮截止代号`captureGen = writeGeneration.get()`，关闭守卫并把脱离的批次交后台虚拟线程。
3. **后台线程**：等`saveTasks`与FIFO读完成（限时30秒，任一必需列失败整轮推迟）→ 合并混合态POI并压平 → 地形列先按3.1.4算本地`semanticHash`滤除纯`LastUpdate`/`InhabitedTime`变动 → `DmWorldDataCapture`扫描非MC托管的其余世界文件与空目录（与原版自动保存撞车时`before != after`自动重试），**按3.1.5用tick T内存压平数据覆盖并按`captureGen`校验/复用MC托管的`SavedData`与离线玩家档** → 算RapidHash v3比对已确认`manifest.bin`（未变条目沿用原`timestamp`、0字节上传；变化条目用Zstd L7打包进`DMUP`；离范围项显式`DELETE`）。
4. **正常退出（`runFinal`）全会话保存健康判定与强制落盘（P0-7/P0-11/P0-12）**：
   - 源码证实退出流程中玩家保存早于`ServerStoppingEvent`、`stopServer()`异常或tick崩溃仍会触发`ServerStoppedEvent`，且原版`ChunkMap.save`（`!isUnsaved()`）与`saveAllChunks(true)`（`wasAccessibleSinceLastSave`）会跳过未置脏但内存中已推进的熔炉/Mod机器/可变附件区块，导致最终读盘回档。
   - **退出强制完整落盘（P0-12，防`do-while`死循环）**：在`ServerStoppingEvent`（且`DmHostService.isLeaving(server)`为真）记录`serverStoppingFired = true`；在`stopServer()`执行`playerList.removeAll()`（确保所有玩家光标与临时槽物品已归还/掉落）后的`scheduleUnload`（`this.save`前一次）以及**`ChunkMap.saveAllChunks(true)`进入`do-while`循环之前一次性**对全部`keepSet` `LevelChunk`执行`chunk.setUnsaved(true)`并取消`saveAllChunks(true)`的`wasAccessibleSinceLastSave`过滤（**严禁在`ChunkMap.save()`内部无条件置脏，否则`ChunkMap.java:447-458`的`do-while`将无限循环**），确保内存最新状态真实写入`hosting/<hostId>/world`（使落盘世界与最终`upload.dmup` 100%逐字节一致）。
   - **基于全会话`DmSaveHealthTracker`的`FinalSaveResult`门禁（P0-11/14/15）**：`FinalSaveResult = Success | ServerLoopCrashed | ServerStopFailed | PlayerSaveFailed | ChunkSaveFailed | WorldDataSaveFailed | SerializationError | IoTimeout`。`ServerStoppedEvent`触发后：
     - 核对`serverStoppingFired == true`（否则`ServerLoopCrashed`）且`!stopServerThrew`；
     - 等待全会话全部在途写（`!completed`）与`IOUtilities`刷盘完成（超时判`IoTimeout`）；
     - 核对整个会话（包括`ServerStoppingEvent`之前已执行的玩家退出保存、全会话P0-14序列化异常与`Util.safeReplaceOrMoveFile`底层结果）不存在任何未解决的`!succeeded` `SaveKey`。
   - **仅当`FinalSaveResult == Success`时**，`runFinal`才按3.1.6三态规则读取静止的`hosting/<hostId>/world`（显式清理`stopServer()`写回`level.dat`的`Data.Player`，并同样应用`semanticHash`去重避免静态强制落盘浪费20秒预算；任一区块返回`Corrupt`立即中止），原子落盘`pending-upload/upload.dmup`并在20秒预算内上传；**任一失败结果严禁上传、不生成`upload.dmup`**，写`session-meta.json`状态为`FinalSaveFailed(reason)`，保留服务端上一健康存档并提示玩家。
5. **Mod边界声明**：对原版+NeoForge全部区块/方块实体/附件、实体、在线与离线玩家档（含光标与已知原版临时槽）、`level.dat`与`SavedData`保证同一tick一致且异常即中止；对未知自定义Mod非持久化临时界面槽位及独立线程自写外部文件/SQLite的第三方Mod，沿用原版保存语义与前后两次目录扫描防半写冲突。

---

## 4. P0b-2　建房、房主提交与`dm-master`同构对象池（P0-2/P0-3已定案）

### 4.1 老单人世界建房与房主端
- **建房保留老世界全部建筑且绝不碰原`saves/`**：
  1. 校验分区余量（至少`原世界大小×1.2 + 512MiB`）；暂停并完整保存原单人世界。
  2. 打包初始共享范围（建房者当前3×3区块+去`Data.Player`的`level.dat`+必要非区块世界文件）为`DMIN`流（清单头`hostId`填全0）上传`POST /hosts`；`dm-master`分配真实`hostId = Uuid::now_v7()`、重写带真实`hostId`的`manifests/1_<cycleId>.bin`与`manifestSha1`提交为`sequence = 1`并在响应返回。
  3. 客户端将`saves/<原世界>`**完整拷贝一份**到`<gameDir>/rdi/dm/hosting/<hostId>/world`（排除`session.lock`和`rdi/host.json`，清理副本`level.dat`的`Data.Player`），同时把`sequence = 1`共享对象与正式清单写入只读缓存`objects/`和`current.bin`。**原`saves/`全程只读、绝不写`rdi/host.json`、绝不染ID 8**。
  4. 切入`hosting/<hostId>/world`以`sequence = 1`注册托管，并明确告知玩家：“原单人存档保留在单人列表不受影响；当前本机保留了原世界全部区域，但换房主或下次重开后仅保留标记的同步区块与玩家周围3×3，请记得前往第二基地/铁路标记同步区块。”
- **显式指定ID 8写入（4B）**：[ClientRegionZstd](../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/chunkcache/ClientRegionZstd.java)仅注册算法，`RegionFile.java:52`/`RegionFileStorage.java:42`默认仍使用`RegionFileVersion.getSelected()`（ID 2）。客户端首次开世界前完成ID 8注册，并在`RegionFileStorage.getRegionFile`中**仅对`<gameDir>/rdi/dm/hosting/`目录下的`.mca`显式传入`ClientRegionZstd.version()`（ID 8，Zstd L7）**，兼容读旧zlib，普通单人`saves/`继续保持原版默认ID 2；验收时直接核对新生成MCA的压缩ID字节为`8`。
- **上传与正常退出**。启动器在网关登记和提交前复用现有`/status`核对基准、回执与字典能力。Kotlin回退路径可在首次周期上传前查询能力，首次保存即为退出保存时跳过额外查询。确认成功后发布新清单和对象，推进`current.bin`。正常退出沿用`PresenceState::Leaving`。

### 4.2 `dm-master`同构对象池、`ObjectStore`抽象与无ABA竞态GC
`dm-master`不运行Minecraft，**彻底移除[anvil.rs](../server/dm-master/src/anvil.rs)与原地修改`.mca`的`world/`目录**，两端统一通过`ObjectStore`接口（`put/get/exists/verify/gc`）访问同构**16桶**对象池（一期独立文件实现，预留未来平滑切换合卷存储能力）：

```text
<masterData>/hosts/<hostId>/
├── anchor.bin                                          // 持久化的distributionAnchor指针（VersionId + CRC32，原子fsync）
├── objects/<0..f>/<kind>_<rawHash16>_<rawSize>.obj     // 不可变对象（仅rawSize >= 1；按rawHash高4位分16桶；区块直存ID 8 Zstd L7帧；0B RAW内联不落盘）
├── manifests/<seq>_<cycleId>.bin                       // 不可变完整清单（另缓存单帧Zstd L3压缩版）
├── journal/<seq>.bin                                   // 已通过全部合法性与冲突预检的DMUP原始上传流（DB提交后清理）
└── history/<fromSeq>_<toSeq>_<cycleId>.patch           // 不可变DMPT锚点补丁（每房间≤32MiB）
```

**房间级并发协调与6大`LiveRoots`（彻底消灭写入竞态与ABA复用误删）**：
```text
LiveRoots =
    objects(currentManifest)
  ∪ objects(distributionAnchor)
  ∪ objects(previousAnchorDuringBuild)
  ∪ union(pendingCommits)
  ∪ union(objects(v) for v in activeReaderPins)
  ∪ union(objects(v1) ∪ objects(v2) for (v1, v2) in activePatchBuilderPins)
```
1. **先Pin后写**：提交/建房/journal恢复在向`objects/`写入任何对象前，先在房间短锁内向`pendingCommits`登记本轮对象键集合。
2. **先Pin后读**：任何`/sync`、`/entries`或后台`DMPT`构建前，先在房间短锁内登记`activeReaderPins`/`activePatchBuilderPins`（RAII `Drop`自动移除），释放锁后无锁并发流式读取。
3. **提交流程与前置冲突硬拒（P1-5，杜绝毒journal）**：鉴权验`uploadSha1` → 房间`write_slot`内串行恢复未完journal → 先识别同流重试再验基准 → 全局锁外逐条验证Full（零重压缩保留ID 8帧；`REUSE_BASE`严格核对键存在于`baseManifest`；0B `RAW`内联核对`rapidhash_v3(b"")`） → **冲突预检前置（在写journal之前完成）**：在`write_slot`内检查本批内同键`(kind, rawHash, rawSize)`是否内容一致，并对已存在于`ObjectStore`的同键读取解压做逐字节比对（内容不等立即硬拒提交并告警，**绝不落盘毒journal**） → 验证目标`manifest.bin` → 短临界区复核房间/会话/基准并持久化`journal/<seq>.bin`（`fsync`） → 幂等落盘新对象与清单（`fsync`，`ObjectStore.put`保留内部防御性校验） → 事务提交PostgreSQL（`sequence`/`cycle_id`/`manifest_sha1`/`world_bytes`/`mod_fingerprint`） → 更新房间内存态（`anchorToLatestFullBytes`与`A..L`短权威提交头链）、对外发布、返回回执并清理journal。
4. **写槽串行GC（无ABA竞态）**：GC复用并持有房间`write_slot`在提交清理完journal后执行（与新提交互斥、**绝不阻塞并发读与补丁构建**），在房间短锁内快照完整`LiveRoots`后删除未引用孤立对象。启动恢复先串行重放全部journal对齐DB、恢复锚点（见第5节）后再跑单房间GC；单房间故障隔离。

---

## 5. P0c　分发锚点与无锁并发读（P1-4已定案）

1. **锚点发布、零拷贝上一锚点、失败回退与重启恢复**：权威提交发布成功后，若距上一锚点满3～5分钟且`latestSeq > anchorSeq`（建房`seq=1`自动作为初始锚点并落盘`anchor.bin`），将最新权威版标为新锚点`E_k`。保留上一锚点`E_{k-1}`无需复制世界目录，只需把`previousAnchorDuringBuild`留在`LiveRoots`中；后台线程登记`activePatchBuilderPins(E_{k-1}, E_k)`后生成唯一不可变`DMPT`写入`history/`（每房间上限32MiB，淘汰最旧），完成后原子更新`anchor.bin`与内存锚点指针、**按`E_k → 当前最新L`重新计算`anchorToLatestFullBytes`（构建期间若`L`继续推进绝不可直接清零）并裁剪`A..L`提交头链为`> E_k.seq`**，最后释放pin。
   - **补丁生成失败处理**：先核验`E_k`自身对象池完整性（若发现对象缺失/损坏则告警且**不推进**锚点）；若`E_k`健康而仅补丁构建失败（如临时磁盘不足/Zstd超时），延迟10～30秒重试1次，仍失败则**直接推进`distributionAnchor = E_k`（更新`anchor.bin`、重算`anchorToLatestFullBytes`、不写该段`history/`）并立即释放`previousAnchorDuringBuild`与pin**，旧锚点客户端通过`/sync`自动优雅回退到`0x02 MANIFEST(E_k) + /entries`补缺，既不阻塞锚点演进也不永久钉死旧对象。
   - **`dm-master`重启恢复**：重放完`journal/`后读取`anchor.bin`；若存在有效`A`（`A.seq <= L.seq`且`manifests/A`及全部引用对象完好），直接恢复`A`并懒重算`anchorToLatestFullBytes(A → L)`（跨重启保持锚点连续性）；否则初始化`A = L`、`anchorToLatestFullBytes = 0`并清理不指向`A`的孤立`history/*.patch`。重启后`A..L`内存中间头链为空时，`PREFETCH`遇`A < base < L`安全提升至`MANIFEST(L)`核验，选举按`world_bytes`保守估值。
2. **天然无锁并发读**：已发布的`objects/`、`manifests/`、`history/`全部不可变；读取者通过`activeReaderPins`保护后无锁并发流式发送，房主提交与多访客慢速下载互不阻塞；多个冷访客同时请求同一目标的`DMWD`流时可短期合并复用临时流文件（复用收益与服务端CPU待P0e实测）。
3. **下载中版本推进**：`PREFETCH`固定当前锚点目标，材料仍可用则先完成再追新锚点；已淘汰返`410 TargetExpired`，保留已完成旧版与已落盘对象重新协商。`TAKEOVER`始终追最新权威提交`L`。

---

## 6. P0d　访客本地缓存、续传、分层抢救与选举（P0-4/P0-5/P1-1已定案）

### 6.1 进服与进度方案B
- 在线加入跳过进服前整包下载，身份与Mod检查通过即进服；进服成功后立即首轮后台同步，此后服从`nextPollSec`加随机抖动后台同步，游戏流量优先。
- **进度方案B**：平时`/sync`只报已发布完整版本；暂存对象可逐条复用，整版验盘并原子切`current.bin`后才对外推进完成版本。仅申请接管时，若暂存目标清单已验且现有传输计划能覆盖全部压缩缺口（不含半截`DMWD`外层Zstd流），可选附带`(stagingTarget, remainingBytes)`，未知省略。

### 6.2 本地目录分层、同构对象池与软/硬配额
彻底废弃旧`DEL/rdi/dm/`归档，**本地直开、手动接管、自动接管三条开房路径合三为一**：

```text
<gameDir>/saves/                                    // 玩家普通单人存档：DM永不写入、永不绑定、永不清理
<gameDir>/rdi/dm/hosting/<hostId>/                  // 可写托管世界 + session-meta.json + pending-upload/
<gameDir>/rdi/dm/rescue/<hostId>/                   // 每房间最多留最近1份的本地异常抢救副本（不自动膨胀）
<cacheRoot>/<env>/<accountId>/<hostId>/             // DM只读对象池缓存（通过ObjectStore接口访问）
├── lock                                            // OS跨进程非阻塞FileLock
├── current.bin                                     // 已发布只读指针（hostId, VersionId, manifestFile + CRC32）
├── manifests/<seq>_<cycleId>.bin                   // 不可变完整清单
├── staging/target.manifest.bin                     // 在途下载的已验证目标清单
└── objects/
    ├── .tmp/                                       // 写完校验后原子改名移入下方
    └── <0..f>/<kind>_<rawHash16>_<rawSize>.obj     // 16桶，与服务端同构；区块存ID 8 Zstd L7帧
```

- **物化可写世界（含超限区块`.mcc`支持）**：接管或离线重开时按目标`manifest.bin`将`objects/`中ID 8帧**零重压缩**顺序拼成全新无碎片`.mca`写入`hosting/<hostId>/world`；**单区块（5B头+压缩帧）达到`>= 256`个4KiB扇区时，按原版`RegionFile.java:318`规则写出外置`c.<chunkX>.<chunkZ>.mcc`并在`.mca`写`(8 | 128) = 136`桩**，同时清理无用旧`.mcc`；0字节`RAW`文件直接创建空文件不查`objects/`（实际物化耗时、小文件4KiB簇占用及Defender扫描影响待P0e在Windows实测；大样本8,426条小对象实算4KiB簇放大约7.8倍，故通过`ObjectStore`抽象预留合卷替换能力）。
- **软/硬配额（解决512MiB vs 8192MiB死锁）**：
  - **后台预下载软上限**：单房间**512MiB**、跨房间总额**2GiB**、分区剩余**512MiB**；触发时仅暂停后台自动预下载，优先按最久未活跃清理非当前且未持`lock`的房间只读缓存。
  - **接管与主动开房允许突破软上限**：仅校验实际分区剩余空间满足`待补字节 + 物化预留 + 256MiB`（必要时清理其他非活跃房间只读缓存），确保服务端允许保存的任何合法世界（上限8192MiB）均可完整接管。

### 6.3 4步持久化顺序、无位图续传与双层单写者
1. 验完目标清单 → `staging/target.manifest.tmp` → `fsync` → 原子改名`staging/target.manifest.bin`（OS支持时`fsync`父目录）。
2. 流式接收条目 → 解压验`(rawSize, rawHash)` → `ObjectStore.put`（同键已存在时解压逐字节比对，内容不等硬拒并转`REPAIR`）→ `objects/.tmp/<tmp>` → 关闭 → 原子改名入`objects/<bucket>/<key>`。
3. 缺口补齐后，对本轮新增对象统一`fsync` → 持久化`manifests/<seq>_<cycle>.bin`（`fsync`，OS支持时`fsync` `manifests/`父目录）→ `current.tmp`（`fsync`）→ 原子替换`current.bin`（Windows重试，OS支持时`fsync`房间根目录）。
4. 删除`staging/target.manifest.bin`，在单写者锁内以`LiveRoots = current.bin ∪ staging/target.manifest.bin ∪ pinnedManifests`执行标记清除GC（遇杀毒占用跳过等下轮）。

- **重启续传与悬空指针自愈（无位图）**：
  - 拿`lock`→清`objects/.tmp/`；
  - 若存在`staging/target.manifest.bin`：逐条重扫`objects/`解压复核`rawSize+rawHash`（真实重验耗时待P0e实测），自动删除NTFS断电可能产生的0字节/截断脏文件放回缺口，完好对象跳过重下；缺口为0B直接补完步骤3～4；若`staging`目标等于`current.bin`直接清理并GC。
  - **指针完整性核对（防`current.bin`指向缺失/损坏对象，并与0字节`RAW`解耦）**：因0字节`RAW`按内联处理不入`objects/`，**`objects/`中每个合法对象文件恒满足磁盘大小`>= 1`**（任意0字节文件必为NTFS断电残留可直接删除）。启动及物化前核对`current.bin`的CRC32、对应`manifests/<seq>_<cycle>.bin`存在，以及该清单引用的全部非空对象文件在`objects/`中存在且长度非零（启动快速`stat`，物化时全量解压验`rawHash`）。一旦发现`current.bin`损坏、清单缺失或任一引用对象缺失/验哈失败，**保留所有完好对象不删池，仅删除损坏对象与失效`current.bin`并降级为`REPAIR`**，下次`/sync`只经`/entries`重补缺失条目。
- **双层单写者交接**：跨进程`FileLock`防双开；进程内`HostCacheCoordinator`维护递增`activeGen`，每房间至多一个活跃写任务，所有落盘/切换/GC核对`job.gen == activeGen && !cancelled`。当选（`Granted`）统一“停旧启新+零搬运复用`objects/`”（`syncMode = TAKEOVER`追最新权威`L`，物化期间pin目标清单）；落选（`Claimed`）立即停`PREFETCH`；撤销/删除立即取消并删`staging`。

### 6.4 未确认退出的分层安全抢救与跨会话`DMUP`恢复规范（P0-5 + P0-8已定案）
`hosting/<hostId>/session-meta.json`原子维护`hostId`、`accountId`、`origin`、`openedBase`、`lastConfirmed`、`pendingUpload`、`state(Hosting | FinalUploadTimedOut | FinalSaveFailed | Clean)`与`updatedAtMs`。严格区分**经`FinalSaveResult == Success`生成的完整原子上传包`pending-upload/upload.dmup`**与**可能断电撕裂或保存失败的可写目录`hosting/`**：

1. **正常退出且最终提交确认**：推进只读`current.bin`后删除`hosting/<hostId>/`（遇Windows占用删不掉则标`Clean`待下次静默清理）。
2. **存在未确认的完整`DMUP`（`FinalUploadTimedOut`，跨会话2步恢复协议）**：
   - **步骤1（成员票据离线查回执）**：调用`GET /hosts/{hostId}`（无需活`sessionId`，服务端离线时自动`flush_checkpoint`并返回`state`与权威`latest: VersionId`）：
     - 若`latest == pendingUpload.target`（上次超时包其实已在服务端提交成功）→ 将已验证对象归入只读`objects/`推进`current.bin`，零打扰静默清理`pending-upload/`与`hosting/`，按常规路径开服；
     - 若`state == Offline && latest == lastConfirmed`，且本地`upload.dmup`通过`uploadSha1`、`changesSha1`与`base == lastConfirmed`完整性核验 → **推荐选项**为“恢复并上传上次已完整保存但未上传的进度”，次选为放弃并按房间最新存档开服。
   - **步骤2（新会话重封装上传 + 本地世界对齐）**：玩家选择恢复后，先确保本地待打开的`hosting/<hostId>/world`即为`pendingUpload`对应状态（通常已是`FinalSaveResult == Success`后静置的目录；若缺失或校验不符，则从只读`objects/(lastConfirmed) + upload.dmup`重新物化到`hosting/`）→ 打开该世界并以`base = lastConfirmed`经网关注册获取合法新会话**`sessionId = S2`** → 在任何定时采集前，`DmWorldCheckpointService`立即执行**优先恢复任务**：复用`upload.dmup`内已验证的`delta`与载荷，仅**重封装头部的`sessionId = S2`并重算`uploadSha1`**（零区块重压缩），提交为`seq+1`。确认后推进`current.bin`、删除`pending-upload/`并从`seq+1`继续定时采集（直接重放旧会话`S1`原始包会被服务端拒绝）。
3. **仅有异常崩溃/断电残留或`FinalSaveFailed`的`hosting/`（无完整`DMUP`）**：
   - 房间离线且服务端严格等于`lastConfirmed`时，**默认推荐安全存档**，绝不把可能已撕裂或保存失败的目录标为默认推荐：
     - **选项1（推荐）**：“使用房间最近已验证的完整存档打开”（将残留目录移入`rdi/dm/rescue/<hostId>/`保留最近1份，再从只读`objects/`物化干净世界开服）；
     - **选项2（次要，带明确风险警示）**：“尝试抢救崩溃时的本地世界（可能含物品异常或部分回档）”（核对`level.dat`可读与`session.lock`无占用后打开`hosting/`，以`lastConfirmed`注册并立即同步；若遭`VersionOutdated`拒绝则安全退出）。
4. **队友已推进版本（`server.seq > lastConfirmed.seq`且不匹配`pendingUpload`）**：绝不覆盖队友进度，也不静默永久销毁——将旧`hosting/`移入`rdi/dm/rescue/<hostId>/`（仅保留最近1份），温和提示已改用房间最新存档（若房间在线且仍在`lastConfirmed`，直接作访客进服暂不动`hosting/`）。
5. **`lastConfirmed.seq > server.seq`**：触发`ClientAhead`，保留现场暂停自动同步并提示核实。未完成新提交确认前，残留改动**绝不写入只读`objects/`或`current.bin`**。

### 6.5 选举排序与最终注册（5A + P1-2/3/4已定案）
- 沿用3秒选举窗口、30秒租约、Mod指纹校验与合格门槛（内存≥4GiB、上传≥250KB/s、RTT≤250ms）；`download_bps`用真实下载样本更新（缺失用缺省`1,000,000 B/s`）。
- **基于分发锚点与补丁链的6档`effective_remaining_bytes`估算口径**（对照服务端最新权威版本`L`、最新分发锚点`A`、`anchorToLatestFullBytes`、`A..L`短权威提交头链、`history/`补丁链与`world_bytes`，与2.5 `TAKEOVER`两段追齐路径严格一致，零额外客户端上报与RTT）：
  1. `completed == L`（三元组全等）→ **`0B`**（`download_ms = 0`）；
  2. 未完成`L`，但上报`staging`且`staging.VersionId == L`且`remainingBytes <= world_bytes` → 取**`staging.remainingBytes`**；
  3. `completed == A`（正常预下载已追平最新锚点）→ 取**`min(anchorToLatestFullBytes, world_bytes)`**；
  4. `completed`命中`dm-master`内存`A..L`真实提交链（如接管失败后停在`A < completed < L`）→ 取**`min(sumAddedBytes(completed..L), world_bytes)`**（禁止拿`anchorToLatestFullBytes`封顶，防止“锚点存在→中间版本删除GC→权威版本恢复”时严重低估缺口）；
  5. `completed`命中`history/`中存在完整连续补丁链`E_i → ... → A`的历史锚点`E_i`（接管时先走`0x01 PATCH(A)`再补`A → L` Full）→ 取**`min(patchChainBytes(E_i → A) + anchorToLatestFullBytes, world_bytes)`**；
  6. 其余一切情况（无缓存、断档超出`history/`、未知或处于`DMWD`流中省略字段）→ 保守按**`world_bytes`**估算。
- **4档+带宽延迟加权排序（纯`u64`整数，低者胜出）**：
  - `download_ms = effective_remaining_bytes.saturating_mul(1000) / download_bps`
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
| B | P0b-1同tick采集与退出保存（对比主线程`NbtIo.write`压平 vs `CompoundTag.copy()`；测64/128/256已加载列0脏Hook全采+后台`semanticHash`去重与60秒/30秒周期；必要时对照保守静态跳过） | 实测重型Mod基地主线程停顿、GC压力、静态与空闲方块实体区块0重复上传、鼠标光标与2×2/工作台/铁砧等临时槽持物自动推迟（且打开Mod `SlotItemHandler`箱子不误推迟）、燃烧熔炉/计划刻清空及正常退出/区块卸载未置脏零回档（且`saveAllChunks(true)`不死循环）、10秒冷却内物品一致性、同tick与跨tick `SavedData`/离线玩家档`writeGeneration`拦截、全会话卸载序列化异常（P0-14）、同`.mca`不同槽位失败不互相覆盖（P0-15）、删除外置`.mcc`与截断实体区块触发`Corrupt`中止而非误删（P0-16）、人工注入`ServerStoppingEvent`前玩家保存失败/`Util.safeReplaceOrMoveFile`返回`false`/方块实体与附件异常及`stopServer()`失败必中止提交，确定房主起步周期 |
| C | 方案B（3～5分钟锚点）对比「仅补Full」与「`dm-master`生成锚点共享Delta」；另测首次`DMWD`外层Zstd节省率、服务端CPU、冷流复用及Windows下独立文件物化/重验/Defender耗时 | 产出真实每房间每小时服务端出站、CPU、4KiB簇磁盘放大、32MiB实际覆盖时长与热/冷缓存接管耗时账本 |
| D | 故障注入与并发：journal各点断电、冲突预检前置（拒绝同键异内容且绝不留毒journal）、`REUSE_BASE`越界拒收、0字节`RAW`空文件重启不误触发`REPAIR`、≥256扇区超限区块`.mcc`物化读写、服务端GC与提交/读/补丁并发压测、建房`createRequestId`响应丢失重试幂等、锚点后台生成期间权威版本继续推进时`anchorToLatestFullBytes`重算、锚点`DMPT`生成失败回退`MANIFEST`、`dm-master`重启恢复`anchor.bin`、接管`105→110(PATCH)→111(MANIFEST)`两段追齐与选举估值一致性、访客4步发布各点断电（含NTFS 0字节与`current.bin`悬空对象降级`REPAIR`）、双开`lock`冲突、115 vs 110锚点与`base.seq == L.seq`摘要不符不降级边界、105切106、老单人世界建房保第二基地、>512MiB世界接管突破软上限、双房间并发、房主与首选同时离线、当选者掉线、正常退出20秒与`FinalSaveFailed`/跨会话`S1→S2`重封装`DMUP`恢复（及拒绝旧`S1`直传）/崩溃残留抢救、隔夜断档、成员撤销、旧版注册拒收 | 验证零数据损坏、无物品复制或丢失、所有路径还原出逐字节一致原始NBT与相同`manifestSha1` |

**二期优化仅以一期实机出站账本为准**：
- 若**多人重复拉取同一锚点补丁**占出站大头 → 优先接入[P2P分发](dm-p2p-world-distribution.md)（v3 `DMPT`天然逐字节一致，可直接转发）。
- 若**隔夜断档补Full**占出站大头 → 优先在`dm-master`每房间多留1份“上个会话收尾冷锚点清单”（零拷贝共享`objects/`）即可，不默认引入复杂本地多副本历史字典引擎或访客回传字典（③C）。
- 若Windows实机发现**大量小对象文件导致4KiB簇放大或Defender扫描卡顿** → 直接替换`ObjectStore`内部实现为合卷存储，保持协议与上层业务不变。

---

## 8. 分阶段实施清单（开工顺序）

| 阶段 | 涉及模块与改造清单 | 移除/替换的旧组件 | 阶段通过门槛 |
|---|---|---|---|
| **1. P0a 双端编解码与互操作向量** | `client/mc/1.21.1-neoforge`（Kotlin）与`server/dm-master`（Rust）：实现ULEB128/ZigZag、RapidHash v3校验、`DMMF`/`DMDL`、`DMIN`（含`createRequestId`）/`DMUP`/`DMPT`/`DMWD`编解码、`syncMode`请求体、限额检查与`manifestSha1`/`changesSha1`逐字节定义 | — | Kotlin↔Rust交叉编解码固定测试向量全绿，覆盖全部边界与恶意截断/超限/碰撞拒绝用例 |
| **2. P0b-1 同tick采集与退出保存验证（前置门槛）** | `client/mc/1.21.1-neoforge`：升级`DmSnapshotMemoryCapture`（去`prepareTerrain`剥离、主线程`NbtIo.write`压平对比`copy()`、0脏Hook全采已加载列+后台`semanticHash`去重、`preflight`拦截鼠标光标与原版已知临时槽且不误判`SlotItemHandler`）；全会话`DmStrictCaptureGuard`拦截5处NeoForge静默异常（P0-14）；修正`level.dat`（显式去`Player`+`CommonHooks.writeAdditionalLevelSaveData`）；建全会话`DmSaveHealthTracker`（`SaveKey.File`/`SaveKey.Chunk`槽位粒度、单调`writeGeneration` CAS、真异步Future完成、`Util.safeReplaceOrMoveFile`返回值与`FinalSaveResult`）；实现三态`ChunkReadResult(Present/Absent/Corrupt)`；加卸载与`stopServer()`循环前一次性`keepSet`强制`setUnsaved(true)`（及退出绕过`wasAccessibleSinceLastSave`） | 移除`mDmRegionFile.java`、`DmRegionChangeLog.kt`（保留槽位键设计）与定时`saveEverything`触发路径 | 10秒冷却内箱子↔背包/漏斗/跨维度压测零复制丢物；光标/合成栏持物自动推迟且打开Mod箱子不误推迟；熔炉燃烧/计划刻清空及卸载/正常退出未置脏零回档且退出无死循环；注入卸载序列化异常、同`.mca`单槽失败、删`.mcc`/截断实体区块（`Corrupt`）、`ServerStoppingEvent`前玩家保存失败/`safeReplace`返回`false`/同tick `SavedData`写入必中止或推迟；验证静态/空闲方块实体区块0重复上传并拍板起步周期 |
| **3. P0b-2 建房、上传与服务端对象池** | `server/dm-master`：实现`ObjectStore`（16桶不可变对象池、0B `RAW`内联不落盘）、`manifests/`、`anchor.bin`、`DMUP` journal恢复（冲突预检前置到journal落盘前、`REUSE_BASE`限`baseManifest`）、建房`DMIN`按`createRequestId`幂等分配`hostId`直落`seq=1`、`GET /hosts/{hostId}`返回完整`VersionId`与6大`LiveRoots`+`write_slot`无ABA竞态GC；`client/mc`：建房发`DMIN`+完整拷贝原世界到`hosting/`（绝不碰`saves/`），`RegionFileStorage`仅对`hosting/`显式指定ID 8写入，房主按会话能力上传`DMUP` | 移除服务端`anvil.rs`、`initial-world`双管线、`NoCheckpoint`分支、`/files` `/regions` `/region`轮询接口与客户端`DmWorldInitArchive` ZIP逻辑 | 服务端journal各点断电恢复、冲突拒绝绝不留毒journal、`REUSE_BASE`越界拒收、0B `RAW`处理、建房与上传同流重试幂等与GC并发压测全绿；老世界建房保留第二基地；直接校验`hosting/`新生成MCA压缩ID字节为`8`且`saves/`维持ID 2 |
| **4. P0c 分发锚点与成员协商** | `server/dm-master`：实现3～5分钟锚点标记与`anchor.bin`持久化/重启恢复、零拷贝`previousAnchorDuringBuild`、后台`DMPT`生成（含失败回退`MANIFEST`释放pin、发布时按`E_k→L`重算`anchorToLatestFullBytes`）与32MiB历史淘汰、`A..L`短权威链维护、`activeReaderPins`无锁并发读、`POST /sync`（含`syncMode`、禁止降级修复、`TAKEOVER`两段追齐`PATCH(A)→MANIFEST(L)`与`nextPollSec`）与`POST /entries`（`entryIndexDelta`） | 移除旧全局`gate`锁与内存构建整包ZIP下载路径 | 覆盖115 vs 110锚点与`base.seq == L.seq`摘要不符不降级修复、接管`105→110→111`两段追齐、构建期间`L`推进重算、锚点补丁失败回退、重启恢复`anchor.bin`、32MiB淘汰、双房间并发慢下载不阻塞提交、锚点Delta与纯Full还原同一`manifestSha1` |
| **5. P0d 本地对象池、续传、分层抢救与选举** | `client/mc`：实现`ObjectStore`（16桶+冲突硬拒+0B `RAW`内联）、软/硬配额解死锁、4步持久化（含OS支持时父目录`fsync`）、无位图重启重验续传与`current.bin`悬空对象自愈`REPAIR`、`HostCacheCoordinator`+`FileLock`、零重压缩物化`hosting/`（含≥256扇区`.mcc`外置与清理）、跨会话2步`DMUP`重封装恢复与`FinalSaveFailed`/崩溃`hosting/`分层抢救+`rescue/`目录、进度方案B与进服跳过整包；`dm-gateway`+`dm-master`：升级握手携带实际`VersionId`校验，替换`takeover.rs`为4档+带宽延迟加权排序与锚点6档剩余字节估值 | 移除旧`DmWorldCache`目录替换与`DEL/rdi/dm/`归档、旧`DmAutoOpenService` `saves/`扫描、`startup_ms` 1:1估值 | 覆盖4步断电/NTFS 0字节/0B `RAW`/悬空指针自愈、≥256扇区`.mcc`物化、105切106、>512MiB突破软上限、双开锁、跨会话`S1→S2`恢复与旧`S1`拒收、`FinalSaveFailed`/崩溃抢救、锚点6档选举单测与旧版注册拒收 |
| **6. P0e 本地多人实机验收** | 隔离本地master、`dm-master`、`dm-gateway`与2～3客户端实机跑完第7节A～D对照组 | — | 全部一致性、故障注入、并发与权限用例通过；输出真实出站/CPU/簇放大/停顿/接管耗时账本决定二期方向 |

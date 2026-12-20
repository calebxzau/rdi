# 整合包增量更新与旧版资源复用实施计划 v2

2026-12-20 · **v2正式修订版（已采纳首轮评审与43份真实归档验证的全部P0/P1/P2修正）** · 演进自v1初稿（commit `f9c4eea6`） · 涵盖`common`、`server/master`、`client/launcher`

---

## 1. 目标、已确认决策与v1→v2核心修正

### 1.1 目标与已确认决策

1. **目录模型采用路线A**：保留`mc/versions/{modpackId}_{verName}`目录命名约定，与[local_packs.rs](../client/launcher/src/local_packs.rs)、[play/room.rs](../client/launcher/src/play/room.rs)、[rdipack2.rs](../client/launcher/src/rdipack2.rs)及`data.db`完全兼容；在“只读复用+增量下载”和“并存模式数据复制”先独立交付并稳定后，再于阶段4通过故障注入验收启用“替换旧版本（自动迁移个人数据并将旧版移入回收站）”。
2. **兼容边界**：**兼容首次整包下载，不兼容老启动器**（启动器强制更新最新版）；仅改造`common`、`server/master`和Rust Slint启动器（`client/launcher`），不维护`client/ui`。
3. **冲突配置策略**：受控玩法配置若作者与玩家同时改动，**以新版为准并将玩家旧版备份至`.rdi/update-backups/{oldVer}/`**；个人偏好文件（`options.txt`、光影`*.zip.txt`、JEI/EMI/渲染设置等）保留玩家版。
4. **优先级**：**玩家存档与个人数据安全 > 协议与状态机简洁可恢复 > 下载流量节省 > 服务端磁盘空间**。

### 1.2 v1→v2核心调整总览

| 维度 | v1初稿问题 | v2修正方案 |
|---|---|---|
| **整包回退与流量基准** | 仅允许首次安装回退整包；误以为可参考`version.totalSize`（实际是`fullPackFile.length()`） | 基于43份本地客户端归档实测（含3.5→3.6增量比整包大2.7%的案例），清单新增`clientArchiveSize`与`clientArchiveSha1`；**所有安装/更新场景均对比增量估算与整包大小择优**，且高压缩率文本/NBT大文件（`<=16MiB`）统一走`delta`的Zstd打包流；即使回退整包下载也照常执行个人数据迁移 |
| **替换事务与崩溃恢复（P0）** | 空`moved_items`窗口存在丢档风险；与现有`remove_leftovers`及`install()`无条件清理staging冲突；同版本修复易误判成功 | 引入**持久化WAL状态机**（`.rdi-tx/tx-{txId}.json`）：首次移动前写全完整操作清单，恢复按两端磁盘实态核对；用`.rdi/tx-commit.marker`匹配`txId`确认落位；未决事务保护staging/replaced不被清理，回滚失败保留现场；**同版本修复独立采用文件级原地修复，绝不整体swap目录** |
| **官方包自带`saves/`与导入记录（P0）** | 假定`saves/`只属玩家，未处理官方预置世界与`save_import/marking.rs`绝对路径及`rdi-save-import-staging` | `saves/`以**完整世界目录（含`level.dat`）为原子单位**，绝不对世界内部三方合并、永不因官方删除而丢弃、同名冲突保留玩家世界并将新版预置改名；替换旧版前校验`<data>/save-import-marking.json`，存在活跃导入记录时禁止自动替换旧版 |
| **并发门禁（P0）** | 依赖UI刷新滞后同步的`deps.running.blocks()`，且未覆盖内容安装/存档导入下载 | 泛化[play/mod.rs](../client/launcher/src/play/mod.rs#L207)的`reserve_pack_removal`为共享`PackMutationLease`，在`Sessions`互斥锁内同时预留源/目标版本，覆盖游戏启停重启、安装修复卸载、房间存档下载与导入、自装Mod/材质/光影、`.rdipack2`导入导出 |
| **Range与下载配额（P0）** | Master未装`PartialContent`；每段Range扣整文件大小会导致64MiB文件扣爆4GiB日额度 | 复用[HostWorldDownloadRoute.kt](../server/master/src/main/kotlin/calebxzau/rdi/server/service/hostworlddownload/HostWorldDownloadRoute.kt#L76)区间响应逻辑（补`416`处理），新增`HEAD`免扣路由、探测`count<=1`免扣、`GET`按实际响应区间字节`count`预扣 |
| **三方合并引擎** | 内容判断与同SHA-1复用耦合；存在损坏Jar被保留、官删已改配置未备份、`options.txt`被删、历史备份丢失、光影`*.zip.txt`被硬链接等6处矛盾 | 严格拆为**两阶段：Phase 1内容决策（What）→ Phase 2来源决策（Where）**；官方二进制强制校验修复、`Preserve`优先级高于官删、官删用户改过配置先备份再删、保留历史`.rdi/update-backups`、仅只读归档允许硬链接（排除`shaderpacks/*.zip.txt`） |
| **修订标识、基线、MCP、自动进服与GC（P1/P2）** | 忽略版本原地改Mod/rebuild、无基线仍删旧版、MCP默认删旧版、误用`room_pages_ui`的`waiting`、每次请求重解析清单、GC与构建复用旧Blob竞态 | 清单增加`revision`与服务端内存摘要索引缓存；无基线自动降级并存模式；MCP默认仅复用不删旧版；自动续接进服落位到[app.rs](../client/launcher/src/app.rs#L1358)；Blob命中刷新`mtime`+构建协调锁，GC第一版先做只读扫描与容量报告；预览诚实标注估算值 |
| **实施顺序** | 3阶段耦合交付 | 拆分为**5阶段**：先交付协议与只读增量下载（阶段1～2）→ 并存模式迁移（阶段3）→ 持久化事务/崩溃恢复/故障注入（阶段4）→ UI/MCP/自动进服/只读GC与总验收（阶段5） |

---

## 2. 真实归档基准数据与下载决策模型

### 2.1 本地43份归档实测基准（只读模拟）

对本地Master留存的43份客户端归档（压缩总计`1.87GiB`、展开`110,433`个文件）进行去重与7组实际跨版本升级模拟（未计额外`dlc`命中、平台Mod、清单与HTTP开销）：

| 跨版本样例 | 新版整包 | 按raw大文件模拟增量 | 节省比例 | 关键启示 |
|---|---:|---:|---:|---|
| `1.1.4 → 1.1.5.4` | `7.57MiB` | `4.81MiB` | `36.4%` | 中等收益 |
| `3.4 → 3.5` | `55.96MiB` | `57.49MiB` | **`-2.7%`** | 少量大文件若按raw下发可能超过zstd整包 |
| `3.5 → 3.6` | `55.97MiB` | `57.49MiB` | **`-2.7%`** | 只改1419个文件中的10个，但9个大文件原始体积超整包 |
| `8.1 → 8.1a` | `40.74MiB` | `7.46MiB` | `81.7%` | 典型热修收益极高 |
| `1.0.0 → 2.3.3` | `76.22MiB` | `73.78MiB` | `3.2%` | 跨大版本改动大，应直接回退整包 |
| `1.8.1 → 1.8.2_a5` | `0.34MiB` | `0` | `100.0%` | 仅改平台Mod列表时客户端包0字节下载 |
| `1.0.0 → 1.0.1` | `29.38MiB` | `0.44MiB` | `98.5%` | 典型小版本更新省98%+流量 |

全量去重磁盘评估（43份归档）：

| 指标 | 实测值 |
|---|---:|
| 现有客户端压缩归档总大小 | `1.87GiB` |
| 展开后文件总数 | `110,433` |
| 按SHA-1去重后唯一对象数 | `70,153`（其中`<256KiB`共`69,504`个） |
| 去重后raw对象总大小 | `2.21GiB`（不含文件系统簇对齐与元数据开销） |

### 2.2 全场景择优与压缩分流策略

针对实测暴露的`3.5→3.6`负优化与`version.totalSize`口径问题，制定两条铁律：

1. **客户端整包大小唯一真相源**：服务端`ModpackFileManifest`必须携带`clientArchiveSize`（`version.clientPackFile.length()`）与`clientArchiveSha1`（`version.clientPackFile.sha1`）。禁止使用`version.totalSize`（[ModpackBuildService.kt:135](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBuildService.kt#L135)记录的是`fullPackFile.length()`）。
2. **改进分流规则（按可压缩性+大小分流，而非纯按256KiB一刀切）**：
   - **单文件raw Blob通道（`GET .../client/blob/{sha1}`）**：仅用于`size >= 256KiB`且属于**已压缩/不可压缩二进制**的文件（扩展名为`.jar`/`.zip`/`.png`/`.jpg`/`.jpeg`/`.webp`/`.avif`/`.ogg`/`.mp3`/`.flac`/`.mp4`/`.gz`/`.7z`/`.zst`/`.bz2`/`.xz`）或单文件`> 16MiB`的超大文件；经`content_store`支持并发、Range断点续传与`<data>/dlc`去重。
   - **批量Zstd打包通道（`POST .../client/delta`）**：承载所有`< 256KiB`小文件，以及`256KiB ..= 16MiB`的**高压缩率非已压缩文件**（如大`.json`/`.snbt`/`.toml`/`.nbt`/`.js`/`.txt`/`.xml`等），吃满Zstd level 3压缩率，避免可压缩大文件走raw传爆带宽。
3. **全场景整包择优（首次安装、升级、并存、修复全部适用）**：
   - 估算增量下载成本：
     $$\text{est\_delta} = \sum_{\text{blob}} \text{size} + \lceil 0.45 \times \sum_{\text{compressible}} \text{size} \rceil + 2\text{KiB} \times N_{\text{reqs}}$$
     （其中已压缩小文件按`1.0 × size`保守计入，文本/NBT类按`0.45 × size`保守估算）。
   - 若`clientArchiveSize > 0`且`est_delta >= clientArchiveSize * 0.90`（含`est_delta >= clientArchiveSize`的一切负优化场景），**自动切换为整包`GET .../client`下载**，下载完成后从整包按需提取内容决策所需的官方文件（并在解压后将`>=256KiB`的只读二进制资产`adopt`入`<data>/dlc`）。
   - **核心解耦**：无论来源最终选了“增量”还是“整包”，都**完全执行相同的三方内容决策与个人数据迁移**，绝不因为走了整包就放弃迁移！

---

## 3. 服务端设计与接口契约（`common` + `server/master`）

### 3.1 共享模型变更（`common/model`）

1. **扩展`ModpackFileManifest`**（[ModpackFileManifest.kt](../common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackFileManifest.kt)）：
   ```kotlin
   @Serializable
   data class ModpackFileManifest(
       val modpackId: String,
       val version: String,
       val files: List<Entry>,
       /** 确定性内容修订标识（SHA-1），用于区分同版本原地重建与服务端内存索引缓存键。 */
       val revision: String? = null,
       /** 仅client清单填充：version.clientPackFile.length()，供全场景整包/增量择优。 */
       val clientArchiveSize: Long? = null,
       /** 仅client清单填充：version.clientPackFile.sha1。 */
       val clientArchiveSha1: String? = null,
   )
   ```
   - `revision`计算规则：对固定域前缀`"RDI-PACK-MANIFEST-V2\0"` + `modpackId` + `version` + `clientArchiveSha1.orEmpty()` + 按`path`字典序排列的所有`"$path\u0000$size\u0000$sha1\u0000${side?.name.orEmpty()}\n"`求SHA-1 hex（同时适用于client与full两份清单）。
   - **懒刷新兼容**：[ModpackManifestService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt)的`read()`在读取旧版磁盘JSON若发现`revision == null`或（对client清单）`clientArchiveSize == null`，在版本锁内自动重新生成并原子落盘。
2. **新增增量打包请求DTO**：`common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackClientDelta.kt`
   ```kotlin
   package calebxzau.rdi.common.model

   import kotlinx.serialization.Serializable

   @Serializable
   data class ModpackClientDeltaRequest(
       val sha1s: List<String>,
   )
   ```
3. **扩展`Modpack.BriefVo`**（[Modpack.kt](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/Modpack.kt)）：
   - 增加`val latestVersion: String? = null`，由[ModpackQueryService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackQueryService.kt)填充该整合包最后一个`status == Modpack.Status.OK`的版本名。
4. **扩展`TarZstArchiveWriter`**（[ArchiveIO.kt](../common/archive/src/main/kotlin/calebxzhou/rdi/common/archive/ArchiveIO.kt)）：
   - 新增支持写入任意`OutputStream`与自定义压缩级别（默认level 3）的构造/工厂方法，供`POST .../client/delta`直接复用。

### 3.2 服务端CAS Blob存储与内存索引缓存（`ModpackClientBlobStore`）

新增文件：`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackClientBlobStore.kt`。

#### 磁盘布局
```text
<MODPACK_DATA_DIR>/
├── <modpackId>/
│   ├── <ver>.tar.zst
│   ├── <ver>-client.tar.zst          # 保留，供首次/负优化整包回退与历史懒补齐
│   ├── <ver>-manifest-client.json
│   └── <ver>-manifest-full.json
├── .blobs/
│   ├── .tmp/                         # 原子写入临时目录，启动清理
│   └── <sha1[0..2]>/<sha1>           # 不可变raw文件内容
└── .blobs-trash/                     # 未来开启自动回收后的隔离区（首版只读报告）
```

#### 核心机制
1. **构建时单趟入库 + 历史版本按需懒补齐**：
   - 新版本在[ModpackBuildService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBuildService.kt)生成`manifest-client.json`时，单趟流式扫描`version.clientPackFile`，同时计算每个文件的SHA-1与整包`clientArchiveSha1`/`clientArchiveSize`，并将文件原子写入`.blobs/{prefix}/{sha1}`。
   - **不批量展开历史冷版本**：上线前已构建的历史版本保持不动，仅在首次收到该版本的`blob`/`delta`请求且缺失对象时，在版本`Mutex`保护下从`version.clientPackFile`懒补齐到`.blobs/`（避免一口气在磁盘上铺开数万无人访问的历史小文件）。
   - **命中已有Blob时刷新`lastModified`**：写入发现目标`.blobs/{prefix}/{sha1}`已存在且大小一致时，调用`Files.setLastModifiedTime`刷新时间戳，同时写入期间持有进程内`ActiveBlobWriterGuard`计数，为后续GC提供零竞态基础。
2. **版本清单摘要索引LRU缓存**（解决P2每段Range重复解析JSON问题）：
   - 维护有界并发缓存（例如最多缓存256个版本）：键为`VersionIndexKey(modpackId, versionName, manifestLastModified)`，值为`ClientManifestIndex(revision, archiveSize, archiveSha1, bySha1: Map<String, ModpackFileManifest.Entry>)`。
   - 64次并发Range请求同一大文件时，仅首次读取JSON并构建索引，后续全部O(1)内存命中；版本`rebuild`更新`manifest-client.json`后`lastModified`变化自动失效重建。
3. **版本/整合包删除**：[ModpackVersionService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackVersionService.kt)删除版本/整合包时不直接删除共享`.blobs/`，同时清除对应版本的内存索引缓存。

### 3.3 HTTP Range通用响应与精确配额计费（解决P0-4）

抽取公共工具：`server/master/src/main/kotlin/calebxzau/rdi/server/http/RangeFileResponse.kt`（复用[HostWorldDownloadRoute.kt](../server/master/src/main/kotlin/calebxzau/rdi/server/service/hostworlddownload/HostWorldDownloadRoute.kt#L76)和[HostWorldDownloadContent.kt](../server/master/src/main/kotlin/calebxzau/rdi/server/service/hostworlddownload/HostWorldDownloadContent.kt#L47)的分段响应代码，不依赖Ktor `PartialContent`插件）：

- **Range解析语义**：
  - 无`Range`头 → `Full(0 until length)`，`200 OK`；
  - 合法单段`bytes=<start>-[<end>]`且`0 <= start < length` → `Partial(start..min(end, length - 1))`，`206 Partial Content` + `Content-Range: bytes <start>-<end>/<length>`；
  - 带`Range`头但区间越界（`start >= length`或`end < start`）→ 直接返回`416 Range Not Satisfiable` + `Content-Range: bytes */<length>`（免扣配额）；
  - 多段Range（如`bytes=0-1,2-3`）→ 明确回退`200 OK`全量响应（客户端`download.rs`仅发单段Range）。
- **精确配额计费契约**：
  - **`HEAD`请求**：校验身份与白名单后返回`200 OK`、`Content-Length`、`ETag`、`Accept-Ranges: bytes`，**免扣配额**；
  - **`GET`单字节探测（`Range: bytes=0-0`即`count == 1`）**：返回1字节`206`，**`count <= 1`免扣配额**（避免客户端探针刷写Mongo配额记录）；
  - **`GET`正常全量或分段传输**：按本次实际响应区间长度`count`调用`DownloadQuotaService.reserve(uid, count)`；
  - **断线重试口径**：每次服务端受理并开始发送的响应均按该次响应区间长度`count`计费（与真实服务器出站流量1:1一致）；由于客户端`download.rs`按1MiB分段并发下载，一个64MiB文件64次正常分段合计精确扣64MiB，单段失败重试仅重扣该1MiB分段。
- **同步修复现有整包下载端点**：现有`GET /modpack/{modpackId}/version/{verName}/client`同步接入`RangeFileResponse`+新增对应`HEAD .../client`路由，使首次整包下载同样享受断点续传且不重复扣配额。

### 3.4 新增服务端路由（`ModpackRoute.kt`）

在[ModpackRoute.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackRoute.kt)的`/modpack/{modpackId}/version/{verName}`下新增：

1. **`HEAD /client/blob/{sha1}`** 与 **`GET /client/blob/{sha1}`**
   - 校验`ctx.version.status == Modpack.Status.OK`与`sha1`为40位小写hex；
   - 查内存索引`ClientManifestIndex.bySha1[sha1]`，**未命中返回`404`**（严格白名单防跨包探测）；
   - `ModpackClientBlobStore.resolveOrMaterialize(ctx.version, sha1, entry.size)`；
   - 设置`ETag: "\"$sha1\""`、`Cache-Control: private, max-age=31536000, immutable`、`Content-Type: application/octet-stream`；
   - `HEAD`免扣返回元数据；`GET`按3.3节执行Range响应与精确区间配额扣减。

2. **`POST /client/delta`**
   - 请求体：`ModpackClientDeltaRequest(sha1s)`；
   - **前置硬限额校验**：
     - 去重后`1..=4000`条；每条均为40位hex（转小写）且必须存在于当前版本`ClientManifestIndex.bySha1`中；
     - 单条文件原始大小`<= 16MiB`；本批去重后原始总大小`<= 16MiB`；
   - **并发控制与打包**：
     - 进程内`Semaphore(16)`限制并发打包数；
     - 确保全部blob已落位，按`sha1`字典序用`TarZstArchiveWriter(outputStream, level = 3)`打包至内存缓冲（单批上限16MiB，条目名为40位`sha1`，`mtime = 0`）；
     - 拿到精确压缩后字节`compressedBytes`，调用`DownloadQuotaService.reserve(ctx.player._id, compressedBytes)`（配额不足返回标准JSON错误，不发半截流）；
     - 响应`Content-Type: application/zstd`（[RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt#L365-L386)的`Compression`插件不匹配此类型，不会二次压缩）、精确`Content-Length`、`X-Delta-Blob-Count`。

### 3.5 服务端容量监控与只读GC先行（`ModpackBlobGcService`）

新增文件：`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBlobGcService.kt`：

- **第一版默认只读模式（`dryRun = true`）**：启动后异步扫描一次+每日扫描一次，计算并记录日志：
  - 总Blob数与总字节、`<256KiB`小文件占比、活跃引用Blob数与字节、孤立Blob数与字节（区分`<24h`与`>=24h`）、与`client.tar.zst`总盘占对比。
- **并发协调条件（开启自动清理前必须全部满足）**：
  1. MongoDB中无`WAIT`/`BUILDING`状态版本；
  2. 进程内`ActiveBlobWriterGuard`计数为0（无正在构建或懒补齐任务，扫描阶段加只读快照或构建前检查GC状态互斥）；
  3. 所有`OK`版本的`clientManifestFile`均完整可读（任一缺失或解析失败则中止本轮GC，绝不误删）；
  4. 仅将不在活集合且`lastModified < now - 24h`（且命中时已`touch`续期）的对象移入`.blobs-trash/<yyyyMMdd>/`，超7天再删除。
- 待线上只读报告验证多轮零误判后，再通过`config.toml`配置开关启用自动回收。

---

## 4. 客户端设计与核心模块（`client/launcher`）

### 4.1 并发门禁升级：`PackMutationLease`（解决P0-3）

废弃“把UI刷新滞后同步的`deps.running.blocks()`当作写锁”的做法（`deps.running`仅保留给UI渲染）。

在[play/mod.rs](../client/launcher/src/play/mod.rs)的`Sessions`互斥锁内，将现有`deleting_packs: HashSet<String>`升级为`mutating_packs: HashMap<String, MutationKind>`（`Install` / `Upgrade` / `Repair` / `Remove` / `ContentInstall` / `SaveDownload` / `SaveImport` / `RdiPack2`）：

- 提供`Sessions::reserve_pack_mutation(&self, version_ids: &[&str], kind: MutationKind) -> Result<PackMutationLease>`：
  - 对`version_ids`去重排序后在**同一把锁内原子检查**：
    1. 每个`version_id`均无`alive() || restarting`的游戏会话；
    2. 每个`version_id`均不在`mutating_packs`中；
  - 全部通过后一次性插入所有`version_id`，返回RAII `PackMutationLease`（`Drop`时统一移除）；
  - `admit_kind()`（游戏启动）与`restart`入口在锁内拒绝任何处于`mutating_packs`中的`version_id`（提示对应的中文忙碌原因，如“整合包正在更新，完成后才能启动”）。
- **必须接入`PackMutationLease`的6类入口**：
  1. 游戏启动与重启：[play/mod.rs](../client/launcher/src/play/mod.rs)、[play/restart.rs](../client/launcher/src/play/restart.rs)
  2. 整合包安装/更新/修复/移入回收站：[pack_install/mod.rs](../client/launcher/src/pack_install/mod.rs)（更新时同时预留`[source_version_id, target_version_id]`）
  3. 房间存档下载：[rooms/world.rs](../client/launcher/src/rooms/world.rs)、[room_pages_ui.rs](../client/launcher/src/room_pages_ui.rs)
  4. 存档导入标记副本准备与上传：[save_import/marking.rs](../client/launcher/src/save_import/marking.rs)
  5. 内容页自装Mod/材质/光影：[content/install.rs](../client/launcher/src/content/install.rs)、[content_ui.rs](../client/launcher/src/content_ui.rs)
  6. `.rdipack2`导入导出：[rdipack2.rs](../client/launcher/src/rdipack2.rs)

### 4.2 客户端模块划分

在`client/launcher/src/pack_install/`下拆分为6个高内聚子模块：

| 模块 | 职责 |
|---|---|
| `pack_install/manifest.rs` | `ClientManifest`（含`revision`/`clientArchiveSize`/`clientArchiveSha1`）、清单路径/重复/大小写/文件目录冲突与`.rdi/`保留命名空间校验、`.rdi/installed-manifest.json`基线读写、老版本服务端回退基线（标记`BaselineKind::Exact | Approximate | Missing`） |
| `pack_install/policy.rs` | 6类文件归属策略判定（见4.3）、硬链接白名单判定、可压缩性判定 |
| `pack_install/diff.rs` | **严格两阶段纯函数引擎**：`decide_content`（内容决策）→ `resolve_sources`（来源决策与全场景整包/增量择优），零文件系统写入，100%单测覆盖 |
| `pack_install/delta.rs` | 大文件`GET/HEAD .../client/blob/{sha1}`经`content_store`下载、小/可压缩文件分批`POST .../client/delta`验签解包、整包回退下载与大文件`adopt`入`dlc` |
| `pack_install/repair.rs` | **独立的同版本文件级原地修复流程**（绝不整体swap目录、绝不触碰`saves/`） |
| `pack_install/tx.rs` | 持久化WAL事务状态机（`.rdi-tx/tx-{txId}.json`）、用户数据迁移、冲突备份、自装Mod去重、`MarkingRecord`校验、`data.db`启动参数复制与启动崩溃恢复 |

### 4.3 文件归属分类与安全校验（`policy.rs` + `manifest.rs`）

#### 清单与路径安全校验（全量复用现有归档防线）
- 服务端`manifest-client.json`、本地基线和事务日志中的所有相对路径必须通过[normalize_safe_path](../client/launcher/src/pack_install/archive.rs#L353)、大小写冲突校验、重复路径校验、文件/目录前缀冲突校验、单文件上限`2GiB`/总大小上限`8GiB`/总条目上限`100_000`校验；
- **`.rdi/`为启动器保留管理命名空间**：拒绝官方清单中任何位于`.rdi/`的条目，禁止普通用户数据迁移越权覆盖`.rdi/installed-manifest.json`、`.rdi/tx-commit.marker`、`.rdi/content-installations.json`。

#### 6类互不重叠的文件归属策略

| 类别 | 路径范围 | 是否允许硬链接至`dlc` | 冲突/官删处理原则 |
|---|---|---|---|
| **1. `OfficialImmutableBinary`** | 官方清单中位于`mods/*.jar`、`resourcepacks/*.zip`、`shaderpacks/*.zip`的只读二进制归档（**严格排除`shaderpacks/*.zip.txt`等文本文件**） | **是** | **永远以新版目标摘要为准**；即使官方未改、本地损坏或篡改，也强制校验修复 |
| **2. `PersonalPreference`（`Preserve`）** | `options.txt`（合并RDI必需键值）、`optionsof.txt`、`optionsshaders.txt`、`servers.dat`、`servers.dat_old`、`shaderpacks/*.zip.txt`、`config/jei/bookmarks.ini`、`config/jei/jei-client.ini`、`config/emi.json`、`config/embeddium-options.json`、`config/sodium-options.json`、`config/rubidium-options.json`、`config/iris.properties`、`config/oculus.properties`、`config/xaerominimap.txt`、`config/xaeroworldmap.txt`、`config/xaeropatrons.txt` | **否**（独立拷贝） | **优先级高于官方更新与官方删除**：旧目录存在即保留玩家版；仅旧目录缺失且新版提供时安装 |
| **3. `WorldDirectory`** | `saves/<worldName>`（以完整世界子目录为最小原子单位，含其内所有文件） | **否** | **绝不拆单文件三方合并、永不因官方删除而丢弃**；若新版官方自带同名`saves/<worldName>`，保留玩家世界原名，新版预置世界安装到`saves/<worldName> (版本{newVer}预置)`（重名递增后缀） |
| **4. `UserExplorationDir`** | `xaero/`、`XaeroWaypoints/`、`XaeroWorldMap/`、`journeymap/`、`voxelmap/` | **否** | 保留玩家全部文件，永不因官方删除而丢弃；新版官方若自带预设文件，仅目标缺失时补齐（`InstallIfMissing`） |
| **5. `OfficialManagedConfig`** | 其余官方受控配置与脚本（`config/*`、`defaultconfigs/*`、`kubejs/*`、`scripts/*`、`local/*`及未列入上述的官方普通文件；`config/fancymenu/options.txt`由启动器固定写入） | **否**（独立拷贝） | 严格三方合并：官改民未改→用新版；官未改民改→保留玩家版；双方都改→用新版+**备份玩家版**；**官删但民改过→备份玩家版后移除**；官删且民未改→直接移除 |
| **6. `UserData & HistoryBackup & Excluded`** | - **纯用户数据**：`screenshots/`、`schematics/`、`litematica/`、`blueprints/`、`replay_recordings/`、`hotbar.nbt`、玩家自装材质/光影/Mod、以及不在旧基线且不在排除列表中的自定义文件<br>- **历史冲突备份**：`.rdi/update-backups/**`（升级时**保留最近5次更新备份**，仅`.rdipack2`导出排除）<br>- **排除垃圾**：`logs/`、`crash-reports/`、`.mixin.out/`、`dynamic-data-pack-cache/`、`tacz_backup/`、`natives/`、`webcache/`、`jcef/`、`*.log`、`*.log.gz`、`hs_err_pid*.log`、`mods/X$_*`、`mods/rdi-5-mc-client-*.jar`、`.rdi/installing`、`.rdi/repair-*`、`rdi-save-import-staging/`（见4.6特殊处理） | 自装材质/光影/Mod可硬链接；其余拷贝/移动 | 按分类保留或排除 |

### 4.4 两阶段三方合并引擎（`diff.rs`）

#### 基线可靠性分级（解决P1原地改Mod/rebuild与缺失基线）
- `Exact`：旧目录存在`.rdi/installed-manifest.json`（含`manifestRevision`、`versionTime`、`clientFiles`、`officialModFileNames`、`officialExtraPaths`）。
- `Approximate`：旧目录无本地基线（上线前安装的旧版），但成功从服务端拉取到旧版本清单与`mods`/`clientExtras`（因旧版本可能曾原地改Mod或rebuild，视作近似基线）。
- `Missing`：既无本地基线，服务端也已查不到旧版本（例如旧版已删）。**当基线为`Missing`时，强制禁止自动回收旧版本（降级为保留旧版并存），仅做白名单安全个人数据迁移（`WorldDirectory`、`UserExplorationDir`、`PersonalPreference`、`screenshots/`、`schematics/`、`litematica/`、`.rdi/content-installations.json`与`data.db`启动参数），不盲拷未知`config/`和未知`mods/`。**

#### Phase 1：内容决策（`decide_content` —— 决定每个路径最终放什么）

1. **先处理`saves/`（按完整世界目录）**：
   - 收集旧目录`saves/`下所有子世界目录（**跳过已被`save-import-marking.json`登记为`copy_path`的存档导入临时副本**，避免把标记副本带入新版被当作普通单人档误玩！）；
   - 收集新版清单中属于`saves/<worldName>/...`的官方预置世界；
   - 对每个旧玩家世界：发出`PreserveWorld(worldName)`；
   - 对每个新版官方预置世界：若旧目录已有同名世界，发出`InstallOfficialWorldRenamed(src_world, unique_target_name)`，否则发出`InstallOfficialWorld(worldName)`。
2. **再处理`UserExplorationDir`**：
   - 保留旧目录中该类目录下的全部文件；新版清单中落在这些目录下的文件仅在旧目录无同名路径时发出`NeedOfficial(p, N)`。
3. **处理新版清单中的其余条目`N(path=p, size, sha1)`**：
   - 若`p`属于`PersonalPreference`：旧目录存在`D` → `KeepLocal(p)`；否则`NeedOfficial(p, N)`。
   - 若`p`属于`OfficialImmutableBinary`：无条件`NeedOfficial(p, N)`（Phase 2再看`D`的SHA-1是否等于`N.sha1`，相等直接本地复用，不相等即损坏/更新则从安全源修复，彻底消灭“保留损坏Jar”）。
   - 若`p`属于`OfficialManagedConfig`：
     - 旧目录不存在`D` → `NeedOfficial(p, N)`；
     - `D`与`N`字节一致（先比`size`，再算`sha1`）→ `NeedOfficial(p, N)`（Phase 2零下载复用）；
     - 存在旧基线条目`O`：
       - `O.sha1 == N.sha1`（官方未改）且`D != O` → `KeepLocal(p)`；
       - `O.sha1 != N.sha1`（官方更新）且`D == O` → `NeedOfficial(p, N)`；
       - `O.sha1 != N.sha1`且`D != O`（三方冲突）→ `NeedOfficialWithBackup(p, N, backup_from=D)`；
     - 不存在`O`（新版新增或无基线）：
       - 基线为`Exact`/`Approximate` → `NeedOfficialWithBackup(p, N, backup_from=D)`；
       - 基线为`Missing` → `NeedOfficial(p, N)`（且旧版目录已强制保留在磁盘上不删除）。
4. **处理旧目录中不在新版清单内的其余文件`D`**：
   - 属于`PersonalPreference` → `KeepLocal(p)`（**优先于官方删除**）；
   - 属于`Excluded` → `Drop`；
   - 属于`.rdi/update-backups/**` → `KeepHistoryBackup(p)`（裁剪保留最近5个历史版本目录）；
   - 属于旧官方`O.clientFiles`（且非上述保留类）：
     - 若属`OfficialImmutableBinary` → `Drop`；
     - 若属`OfficialManagedConfig`且`D == O` → `Drop`；
     - **若属`OfficialManagedConfig`且`D != O`（玩家曾改过）→ `DropWithBackup(backup_from=D)`**；
   - 属于旧官方`O.officialModFileNames`或`O.officialExtraPaths` → `Drop`（新版由`version.mods`/`clientExtras`统一物化）；
   - 属于`mods/*.jar`玩家自装Mod（记录于`.rdi/content-installations.json`或手动拖入的非官方Jar）：
     - 按`projectId`/`slug`/`fileName`及`upload/jar_meta.rs`读取的`mod_id`与新版官方`version.mods`及新版清单`mods/*.jar`比对；
     - 命中冲突 → `SkipUserModAsBundled(name)`（更新摘要提示“新版已内置，已自动去重”）；
     - 无冲突 → `KeepUserMod(p)`并同步迁移对应`.rdi/content-installations.json`记录；
   - 其余非官方玩家文件（在`Exact`/`Approximate`基线下，或`Missing`基线下的白名单目录）→ `KeepLocal(p)`。

#### Phase 2：来源决策（`resolve_sources` —— 决定每个`NeedOfficial(p, N)`从哪取字节）

此时合并结果已完全锁定，来源查找不会改变任何内容决策：

1. **查`<data>/dlc/{N.sha1}.sha1`**：命中且大小匹配（必要时校验SHA-1）→ `FromDlc`（只读归档硬链接，其余独立拷贝）；
2. **查旧目录同路径`D`**：若`D.size == N.size`且`sha1(D) == N.sha1` → `FromOldDir(D)`；
3. **查旧目录同SHA-1重命名/移动文件**：仅对剩余未命中的`N.size`集合扫描旧目录候选文件算SHA-1，命中`D'` → `FromOldDir(D')`；
4. **收集全部缺失的唯一`sha1`**：按2.2节划分为`blob_downloads`（不可压缩`>=256KiB`或`>16MiB`）与`delta_batches`（`<256KiB`及`<=16MiB`可压缩文件，每批原始`<=8MiB`且`<=2000`条）；
5. **全场景择优判定**：将估算增量下载字节与`new_manifest.clientArchiveSize`比较，若`est_delta >= clientArchiveSize * 0.90`则把全部缺失项的获取方式切换为`FromFullArchiveFallback`（下载整包提取缺失文件，并将其中`>=256KiB`的`OfficialImmutableBinary`调用`content_store::adopt`入库`dlc`）。

> **本地哈希性能控制**：先比`size`再算SHA-1；`saves/`、`screenshots/`、`xaero/`与排除目录永不参与哈希扫描；多线程并发计算，典型整合包扫描耗时`<300ms`。

### 4.5 持久化WAL事务状态机与崩溃恢复（`tx.rs`，解决P0-1）

#### 关键前提保护
- 事务日志存放于`versions/.rdi-tx/tx-{txId}.json`（`txId`为UUIDv7），每次状态变更必须采用**写`tx-{txId}.json.tmp` → `sync_all()` → 原子`rename`覆盖**。
- **修改现有[remove_leftovers](../client/launcher/src/pack_install/mod.rs#L347)与[install()](../client/launcher/src/pack_install/mod.rs#L417)**：
  - `remove_leftovers`扫描前必须先加载`versions/.rdi-tx/`下全部未决事务日志，**凡被任何事务日志引用的`staging_dir`、`replaced_dir`、`old_dir`、`target_dir`一律跳过，严禁删除**！
  - `install()`进入事务阶段（`phase >= MovingUserData`）后，**解除外层无条件`remove_tree(&staging)`清理**，把staging的生命周期完全移交事务状态机管理！
- **事务提交锚点**：阶段A在`staging_dir`内写入`.rdi/tx-commit.marker`（内容为`txId`），**只凭`target_dir/.rdi/tx-commit.marker == txId`判断新版是否已成功落位**。

#### 替换旧版本（`ReplaceOld`）完整状态机

仅在**阶段4通过全部故障注入测试**后启用。升级前先确认：
- 已持有`PackMutationLease(&[old_version_id, new_version_id], Upgrade)`；
- 基线不为`Missing`；
- `<data>/save-import-marking.json`中无任何记录的`copy_path`或`identity_backup_path`落在`old_dir`下（见4.6）；
- `old_dir`与`staging_dir`位于同一文件系统且所有待移动顶层目录均为真实目录（非符号链接/重解析点）。

状态转移：

```text
[阶段A: 无副作用准备]
  在 staging_dir 组装全部官方文件、小体量玩家配置、冲突备份、.rdi/installed-manifest.json、
  .rdi/content-installations.json、.rdi/tx-commit.marker (内容=txId)。
  (此阶段 old_dir 零修改，取消/失败只需删 staging_dir)
         │
         ▼
[1. Prepared] ── 持久化完整 tx-{txId}.json（包含全量 moves 列表：saves/按逐个子世界目录 saves/<worldName> 粒度列出，并已在阶段A预创建 staging/saves 等父目录以防与官方预置世界碰撞；其余大型用户目录按顶层目录列出）
         │
         ▼
[2. MovingUserData] ── 先持久化 phase=MovingUserData，再逐项执行 rename(old/rel, staging/rel)
         │               (任一项失败 -> 持久化 phase=RollingBack -> 核对两端实态逆序移回)
         ▼
[3. SwappingTarget] ── 先持久化 phase=SwappingTarget：
         │               若 target_dir 存在先 rename(target_dir, replaced_dir)；
         │               再执行 rename(staging_dir, target_dir)
         │               (失败 -> 持久化 phase=RollingBack -> 恢复 replaced_dir + 逆序移回 moves)
         ▼
[4. PostCommit] ── 先持久化 phase=PostCommit（全部步骤幂等可重入）：
         │           (a) data.db 幂等 upsert new_version_id 启动参数 (clone_options)
         │           (b) 若 replaced_dir 存在则删除
         │           (c) 若 old_dir 仍存在则尝试 trash::delete(old_dir) 移入回收站
         │               (回收站失败不回滚新版，记录日志与用户告警后直接完成事务，避免每次启动无限重试)
         │           (d) 仅当 old_dir 已确认移入回收站时，清理 old_version_id 启动参数
         │           (e) 删除 target_dir/.rdi/tx-commit.marker 与 tx-{txId}.json
         ▼
[完成]
```

#### 启动崩溃恢复与重入规则（`recover_pending_transactions`）
- **调用时机**：在`startup::lock_instance()`之后、`play::recovery`读取`running_games.json`并接管存活Java进程之后、**任何`local_packs::load` / `remove_leftovers` / 新安装之前**执行。
- **活游戏保护**：若某未决事务涉及的`old_version_id`或`new_version_id`仍在`running_games.json`中有存活Java进程，暂挂该事务并锁住对应版本，提示用户先关闭游戏。
- **按`phase`+磁盘两端实态恢复（可容忍恢复过程中再次崩溃）**：
  - `Prepared`：未动过`old_dir`，直接删除`staging_dir`和事务日志。
  - `MovingUserData` / `RollingBack`：
    - 倒序遍历预设的完整`moves`列表，对每项`(src=old/rel, dst=staging/rel)`核对磁盘实态：
      - `dst`存在且`src`不存在 → `rename(dst, src)`迁回；
      - `src`存在且`dst`不存在 → 已在原位，跳过；
      - 两端同时存在或均不存在，或`rename`发生I/O错误 → **立即置`phase = RecoveryBlocked`，停止一切自动清理，保留全部现场目录与日志，向用户展示具体路径与恢复说明**！
    - 仅当全部`moves`确认安全回到`old_dir`且`replaced_dir`（若有）已恢复，才删除空的`staging_dir`和事务日志。
  - `SwappingTarget`：
    - 检查`target_dir/.rdi/tx-commit.marker`内容是否等于`txId`：
      - **相等** → 新版已原子落位，将`phase`推进为`PostCommit`并继续幂等收尾；
      - **不等** → 新版尚未落位，若`replaced_dir`存在且`target_dir`不存在则先`rename(replaced_dir, target_dir)`，再转入`RollingBack`将`staging_dir`里的`moves`按两端实态全部迁回`old_dir`。
  - `PostCommit`：直接重入执行幂等收尾步骤`(a)~(e)`。

### 4.6 同版本原地修复（`repair.rs`）与存档导入保护

1. **同版本修复独立流程（`old_version_id == new_version_id`）**：
   - 彻底脱离目录swap状态机！
   - 持有`PackMutationLease(&[version_id], Repair)`；
   - 按4.4节运行两阶段引擎，下载缺失/损坏官方文件到`<version_dir>/.rdi/repair-{txId}/`并全部完成SHA-1校验；
   - 仅对需要修复/新增的单个文件执行同目录临时文件原子替换（`write <target>.rdi-tmp -> rename`），对需备份移除的官方废弃文件先备份到`.rdi/update-backups/`再移除；
   - 全程**零触碰`saves/`与玩家个人目录**，最后原子刷新`.rdi/installed-manifest.json`并删除`.rdi/repair-{txId}/`。
   - 另在确认框提供次级显式按钮“彻底清空并全新重装”（弹窗二次警示将清除存档与设置）。
2. **`save_import/marking.rs`联动保护（解决P0-2）**：
   - 升级计划阶段扫描`<data>/save-import-marking.json`（[marking.rs:17](../client/launcher/src/save_import/marking.rs#L17)），检查是否存在任何`MarkingRecord`的`copy_path`或`identity_backup_path`以`old_dir`为前缀：
     - **替换旧版模式**：禁止自动替换并提示“旧版本存在未完成的存档导入标记副本，请先完成/清理导入或改用保留旧版本并存”；
     - **并存模式**：`old_dir`只读不动，原有导入记录与`rdi-save-import-staging/`完全有效；并存模式若用户勾选复制`saves/`，自动跳过`MarkingRecord.copy_path`指向的标记副本目录。

---

## 5. UI交互、自动续接进服与MCP契约

遵守`AGENTS.md`第3条（`CircleIconButton`、`hint: "..."`、无多余空格中文文案）与第1条（玩家术语）。

### 5.1 升级确认弹窗（[install_dialog.slint](../client/launcher/ui/components/install_dialog.slint) & [app.slint](../client/launcher/ui/app.slint)）

当任一入口请求安装`(modpack_id, target_version)`且本地存在同`modpack_id`旧版本时，进入增量更新视图：
- **标题**：`更新整合包`（副标题如`从1.0更新至1.1`）；
- **估算预览（异步加载，诚实标注估算）**：
  - `预计需下载约12.4MB（估算，复用本地约123.6MB）`（不把未含平台Mod与实时压缩率的数字标作“精确值”）；
  - 若计算结果触发整包回退，显示`版本改动较大，将采用整包下载（约56.0MB），个人数据仍会自动保留`；
  - 若本地有多个旧版本，提供来源版本切换（默认最新已安装版本）；
- **勾选项**：
  - `[x] 保留个人数据与设置（存档、小地图、按键与启动参数）`
  - `[ ] 更新后将旧版本移入回收站`（**阶段3默认关闭仅并存；阶段4故障注入全部通过后再评估默认开启；基线为`Missing`或存在活跃存档导入标记记录时自动禁用并展示原因**）
  - 并存模式下若旧版含`saves/`：显示子选项`[ ] 同时复制单人存档（约XX MB）`（默认不勾选，避免双倍空间与存档分叉）
  - `[ ] 下载此包材质光影`（沿用`include-extras`）
- **按钮**：主按钮`立即更新`；次按钮`其他下载方式`（切回朋友分享/群文件/直接下载）与`取消`。

### 5.2 自动续接进服与三大触达入口

1. **房间进服自动续接（修正到[app.rs](../client/launcher/src/app.rs#L1358-L1372)）**：
   - `room_pages_ui.rs:700`的`waiting`保留给“下载房间存档”专用，不混用；
   - 在`app.rs`新增`pending_room_enter: Option<PendingRoomEnter { host_id, modpack_id, version, allow_duplicate }>`：当`start_room`收到`Event::NeedPack`弹出安装/增量更新对话框时记录该意图；若用户在`tick()`中确认开始安装，监听对应`task_key`完成为`Installed`后自动重新触发`start_room`；若用户关闭对话框、取消任务或任务失败，立即清空`pending_room_enter`。
2. **“我的整合包”列表更新提示**（[local_packs.rs](../client/launcher/src/local_packs.rs)、[packs.rs](../client/launcher/src/packs.rs)）：
   - 读取`POST /modpack/infos`返回的`BriefVo.latestVersion`；
   - 本地未安装`latestVersion`的RDI整合包展示`可更新至{latestVersion}`标识与`CircleIconButton`（`hint: "增量更新至{latestVersion}"`），点击直接弹出增量更新弹窗。
3. **整合包广场版本页**（[plaza.rs](../client/launcher/src/plaza.rs)）：点击未安装版本且本地存在同包旧版时自动进入增量更新弹窗。

### 5.3 Launcher MCP安全默认值（[mcp/tools.rs](../client/launcher/src/mcp/tools.rs)）

- `host_modpack_install`默认**只启用本地资源复用（不迁移不删除旧版目录）**，避免自动化调用静默删除玩家旧版；
- 如需自动迁移或清理旧版，需调用方显式传参：`source_version`、`migrate_user_data: bool`、`remove_old_version: bool`（且受同等的基线与`MarkingRecord`安全门禁约束）。

### 5.4 `.rdipack2`导出排除（[rdipack2.rs](../client/launcher/src/rdipack2.rs)）

- `excluded()`新增排除`.rdi/update-backups`、`.rdi/installing`、`.rdi/repair-*`、`.rdi/tx-commit.marker`、`rdi-save-import-staging`。

---

## 6. 五阶段渐进实施路线

按“先低风险省流量、再并存安全迁移、最后攻克替换事务与回收”的顺序交付：

### 阶段1：协议、契约与安全地基
- **改动**：
  - `common/model`：扩展`ModpackFileManifest`（`revision`/`clientArchiveSize`/`clientArchiveSha1`）、新增`ModpackClientDeltaRequest`、`BriefVo.latestVersion`；
  - `common/archive`：`TarZstArchiveWriter`支持输出至`OutputStream`与指定压缩级别；
  - `server/master`：抽取共用`RangeFileResponse`（支持`HEAD`免扣、`count<=1`免扣、按实际区间`count`扣配额、`416`响应），同步接入现有`GET/HEAD .../client`；更新`ModpackManifestService`自动计算`revision`/`clientArchiveSize`/`clientArchiveSha1`并建立LRU摘要索引缓存；`ModpackQueryService`填充`BriefVo.latestVersion`；
  - `client/launcher`：将`Sessions::reserve_pack_removal`升级为`PackMutationLease`并接入全部6类入口；落地`pack_install/manifest.rs`（含完整路径/冲突/`.rdi/`安全校验）与`pack_install/policy.rs`。
- **交付验证**：`modpackServiceTest`通过（覆盖清单修订字段、Range/HEAD计费与416、索引缓存）；`cargo test`验证`PackMutationLease`互斥与路径校验。

### 阶段2：服务端CAS与客户端增量下载（纯只读复用，绝不改动旧版）
- **改动**：
  - `server/master`：实现`ModpackClientBlobStore`（构建单趟入库、历史按需懒补齐、命中`touch`续期、`ActiveBlobWriterGuard`）、注册`GET/HEAD .../client/blob/{sha1}`与`POST .../client/delta`；
  - `client/launcher`：实现`pack_install/delta.rs`与`diff.rs`的Phase 2来源决策（`dlc`→旧目录同路径→旧目录重命名→大小/可压缩性分流→全场景与`clientArchiveSize`择优回退整包+大文件`adopt`入`dlc`），并在安装完成后写入`.rdi/installed-manifest.json`。
- **交付验证**：安装新版本时对旧版本目录全程零写入，端到端实测小版本更新（如`1.0.0→1.0.1`）流量下降>90%，且大改动/负优化版本（如`3.5→3.6`）自动择优走整包不出现负优化。

### 阶段3：两阶段三方合并与“并存模式”数据迁移
- **改动**：
  - `client/launcher`：完整实现`diff.rs` Phase 1内容决策（6类归属规则、世界目录原子保留与官方预置改名、官方二进制强制修复、`Preserve`高于官删、官删用户改过配置备份、保留历史`.rdi/update-backups`、自装Mod按`projectId`/`slug`/`modId`去重、跳过`MarkingRecord`副本）；实现`pack_options::clone_options`复制启动参数；完成**并存模式**数据复制与冲突备份；更新`rdipack2.rs`导出排除列表。
- **交付验证**：全矩阵单测覆盖所有三方合并边界；真实整合包更新到新目录后，旧目录字节级零改动，新目录自动携带设置、小地图、自装光影/Mod、启动参数及可选单人存档。

### 阶段4：持久化WAL事务、崩溃恢复、同版本原地修复与旧版回收
- **改动**：
  - `client/launcher`：实现`pack_install/tx.rs`持久化WAL状态机、`.rdi/tx-commit.marker`、活跃`MarkingRecord`替换拦截、`remove_leftovers`事务保护、`startup`启动崩溃恢复（尊重`running_games.json`存活游戏）；实现独立的`pack_install/repair.rs`文件级原地修复。
- **交付验证**：通过全部故障注入测试（每步`rename`前/后强杀、恢复中二次崩溃、目标占用触发`RecoveryBlocked`现场保全、同版本修复断电无损`saves/`）后，再将“替换旧版本”作为UI可用选项上线并评估是否默认勾选。

### 阶段5：UI交互、MCP、自动续接进服、只读GC与全链路验收
- **改动**：
  - `client/launcher`：扩展`InstallPackDialog`增量更新视图与诚实估算预览、接入`packs.rs`/`local_packs.rs`“我的整合包”更新角标、`plaza.rs`与`app.rs`进服自动续接状态机、`mcp/tools.rs`安全默认参数；
  - `server/master`：上线`ModpackBlobGcService`只读扫描与容量统计日志（`dryRun = true`），验证稳定后再通过配置评估开启自动移入`.blobs-trash/`。
- **交付验证**：通过`slint-ui` MCP（`cargo preview-run`）验收全部弹窗与中文排版；本地Master完成全链路端到端实测；用`cargo-zigbuild`检查Linux/macOS构建。

### 后续可选扩展（不阻塞上述5阶段）
- 房间服务端切版本增量同步（复用`manifest-full.json`保留房主改过的服务端`config/`）；
- 作者端发新版本增量上传（复用服务端CAS Blob池）。

---

## 7. 自动化测试与验收矩阵

### 7.1 服务端测试（Windows `pwsh.exe`于`server/master`执行`.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin`）

- **清单与缓存**：`revision`确定性、原地`rebuild`后`revision`与索引缓存同步刷新、`clientArchiveSize`精确等于`clientPackFile.length()`而非`fullPackFile.length()`、`BriefVo.latestVersion`跳过`FAIL`/`BUILDING`。
- **Range与配额（P0-4）**：`HEAD .../blob/{sha1}`免扣配额、`Range: bytes=0-0`探测免扣、64段`1MiB`并发Range总计费精确等于`64MiB`、越界Range返回`416`且免扣、跨包SHA-1返回`404`、`POST .../client/delta`去重打包返回`application/zstd`且配额不足时返回JSON错误而非半截流。
- **CAS与只读GC**：构建自动入库、同内容多路径只存1份、历史版本并发懒补齐无损坏与残余tmp、只读GC报告准确区分活对象与孤立对象且存在`BUILDING`版本时跳过。

### 7.2 客户端测试（Windows `pwsh.exe`于`client/launcher`执行`cargo test`）

- **两阶段三方合并（`diff.rs`）**：
  - 官方Jar未改但本地损坏 → 强制恢复目标摘要（绝不保留损坏Jar）；
  - 官方删除玩家改过的配置 → 备份至`.rdi/update-backups/{oldVer}/`后删除；
  - 官方删除`options.txt`或`shaderpacks/foo.zip.txt` → 保留玩家版且独立拷贝不硬链接；
  - 官方未改+玩家改配置+旧目录其他位置存在官方原文件 → 保留玩家改动（内容决策不受来源复用干扰）；
  - 连续升级`1.0→1.1→1.2`保留历史`.rdi/update-backups/`；
  - 官方包自带`saves/<world>`同名冲突 → 保留玩家世界原名，新版预置世界改名安装；官方删除旧预置世界 → 仍保留玩家世界；
  - 自装Mod按`projectId`/`slug`/`modId`与新版官方Mod去重；
  - 存在`MarkingRecord`的旧版禁止自动替换；并存模式复制`saves/`跳过标记副本；
  - `Missing`基线强制禁用清理旧版。
- **全场景下载择优与分流（`delta.rs`）**：
  - 模拟`3.5→3.6`高压缩大文件场景：可压缩大文件走`delta`；当估算仍`>= clientArchiveSize * 0.90`时全场景回退整包并照常完成数据迁移；
  - 整包回退解压后`>=256KiB`只读二进制成功`adopt`入`dlc`；
  - `POST .../client/delta`篡改任一条目内容、缺条目或非法路径均被验签拒绝；
  - `config/*`与`shaderpacks/*.zip.txt`修改后不影响`dlc`和旧版（验证未建立硬链接）。
- **并发门禁与故障注入（`play/mod.rs`、`tx.rs`、`repair.rs`）**：
  - `PackMutationLease`在多线程并发下严格互斥游戏启动/重启、安装更新修复删除、存档下载导入、内容安装与`.rdipack2`；
  - **WAL故障注入**：分别在`Prepared`、第1次`rename`前、第1次`rename`后第2次前、`SwappingTarget`前/后、`PostCommit`各子步骤注入崩溃，并模拟恢复期间二次崩溃，验证每次重启后`saves/`100%零丢失；
  - 模拟回滚时`old_dir`被占用失败 → 进入`RecoveryBlocked`，验证`remove_leftovers`绝不清理staging与日志；
  - 同版本原地修复注入中途失败 → 验证`saves/`全程未被触碰。

### 7.3 端到端与UI验收（仅本地Master，严禁触碰生产rdi6）

1. 在本地Master构建2组测试整合包：一组常规小更新（验证流量降幅>85%），一组包含官方预置`saves/`与光影`*.zip.txt`及大JSON配置变动（验证择优回退、世界防覆盖与光影配置保留）；
2. 完整走通“全新安装→进入游戏写入存档/按键/小地图/自装光影与Mod/修改配置制造冲突/设自定义内存→并存模式更新→故障注入验证→替换模式更新→房间进服自动续接启动”；
3. 通过`slint-ui` MCP（`cargo preview-run`）核验弹窗交互、估算文案、并存/替换切换与更新角标；
4. 用`cargo-zigbuild`验证Linux与macOS交叉编译通过。

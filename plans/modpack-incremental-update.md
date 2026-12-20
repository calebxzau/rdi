# 整合包增量更新与旧版资源复用实施计划 v2.2

2026-12-20 · **v2.2定稿版（已封闭三轮评审全部修复校验、P0现场保护与运行记录、统一安装快照、历史空包、多来源裁决与Delta验签细节）** · 演进自v1（`f9c4eea6`）、v2（`bba61605`）与v2.1（`ff16c5b7`） · 涵盖`common`、`server/master`、`client/launcher`

---

## 1. 目标、已确认决策与v2.1→v2.2核心修正

### 1.1 已确认架构决策

1. **路线A确定**：保留`mc/versions/{modpackId}_{verName}`目录命名约定，与[local_packs.rs](../client/launcher/src/local_packs.rs)、[play/room.rs](../client/launcher/src/play/room.rs)、[rdipack2.rs](../client/launcher/src/rdipack2.rs)及`data.db`完全兼容。
2. **兼容边界**：兼容首次及择优整包下载，不兼容老启动器（强制更新最新版）；仅改造`common`、`server/master`与Rust Slint启动器（`client/launcher`）。
3. **冲突配置策略**：受控玩法配置三方冲突时以新版为准并备份玩家旧版至`.rdi/update-backups/{oldVer}/`；个人偏好文件（`options.txt`、光影`*.zip.txt`、JEI/EMI/渲染设置等）保留玩家版。
4. **分阶段放行纪律**：先交付阶段1（协议与共享锁）、阶段2（纯只读复用增量下载）与阶段3（并存模式迁移）；**阶段4（替换旧版与回收）仅在全部WAL/修复故障注入验收通过后开放**。

### 1.2 v2.1→v2.2局部修正总览

| 编号 | v2.1遗留问题 | v2.2定稿修正 |
|---|---|---|
| **32/43修复校验** | 32/43份真实归档因启动器写入`config/fancymenu/options.txt`或合并`options.txt`后字节变化，且平台Mod含Murmur2/SHA-1/SHA-256，按原始清单逐文件SHA-1验收会导致修复永无法通过 | 基线明确区分**官方原始摘要**、**启动器生成/转换后的预期摘要（仅记录这2个受转换文件，不把动态策略写死在磁盘）**与**平台Mod多算法`Digest`**；修复验收按文件类别分层校验，`saves/`不参与官方摘要比对，并额外确认应删旧官方Mod已清除 |
| **P0-1** | 人工解锁归档日志后，`remove_leftovers`仍会按`.installing-*`命名删掉现场；旧启动器崩溃遗留的`.replaced-*`无WAL保护 | 人工解锁前先将待处理目录原子移入独立目录`versions/.rdi-recovery/<txId>/`脱离自动清理命名范围；**保留历史遗留`.replaced-*`不再按命名/UUID自动删除**（检测到含用户数据时移入恢复目录提示玩家）；恢复“未决事务引用的目录禁止任何自动清理”硬规则 |
| **P0-2** | [play/recovery.rs:39](../client/launcher/src/play/recovery.rs#L39)对未知schema返回`Ok(vec![])`，且[play/mod.rs:388](../client/launcher/src/play/mod.rs#L388)在读取失败后调用`persist()`覆写原件；损坏WAL无法解析`version_id`时仅冻结`remove_leftovers`不够 | 新增事务专用严格读取`recovery::read_strict()`并在`play.recover()`之前执行；读取失败/schema未知保留原件不覆写、暂停破坏性操作；WAL损坏到无法解析`version_id`时**全局冻结所有破坏性目录操作**直至人工确认 |
| **P1-1** | 版本信息和客户端清单分两次请求，客户端自算`installRevision`仍存在并发修改快照撕裂 | 新增统一安装快照接口`GET /modpack/{id}/version/{ver}/install-snapshot`，单次返回`manifest`+`mods`+`clientExtras`+权威`installRevision`；提交前复核修订，并区分服务端完整修订与本次实际勾选的可选材质光影集合 |
| **P1-2** | 存在仅有`0.4.5-client.tar.zst`无原包的历史样本；`buildClientPack`把空目录计入`entriesCopied`可产生`files=[]`且归档>0 | `ModpackManifestService`支持独立从现有`clientPackFile`生成客户端清单；[ModpackArchiveService.kt:210](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackArchiveService.kt#L210)改按普通文件数判断空包并在清单持久化`emptyClientPack: Boolean`；历史仅含目录归档规范为空包，无归档且无合法空包标记时尝试从原包重建或明确报错 |
| **P1-3** | 四来源一刀切零重复与[pack_install/tests.rs:234](../client/launcher/src/pack_install/tests.rs#L234)“归档优先于`clientExtras`”冲突 | 最终校验前先执行**来源优先级裁决**：归档>`clientExtras`、同内容合并、不同官方Mod争用报错、玩家自装与官方冲突时官方优先且**必须备份内容不同的玩家文件** |
| **P1-4** | [packs.rs:678](../client/launcher/src/packs.rs#L678)异步`pack_options::save()`未受互斥保护 | 将启动参数写入纳入`PackMutationLease`（第7类入口） |
| **P1-5** | 精简文档时误删Delta响应条目完整性校验 | 补回完整Delta验签规则：条目集合与请求完全一致、展开大小与SHA-1匹配、拒重复/额外/非法路径/非普通文件、验签前不写`dlc`与正式目录 |
| **§五小项** | 单连接/整包预扣口径、冗余`commitMarkerRemoved`、回收站失败留壳含`mods/`、运行期修复失败锁定、整包缓存文案、Gradle实施时要求、进程强杀vs断电边界 | 全部精准收口（其中`PostCommit`先将`old_dir`原子移入`versions/.rdi-retired/`再调用回收站，防回收站失败留下的空壳被识别为已安装） |

---

## 2. 真实归档验证基准与下载决策模型

### 2.1 本地43份客户端归档实测结果（v2分流+Tar+Zstd L3模拟）

不含平台Mod、HTTP开销与额外`dlc`命中，对43份归档（压缩总计`1.87GiB`，去重后`70,153`文件/`2.21GiB` raw，其中`69,504`个`<256KiB`）及7组真实升级的模拟结论：

| 升级版本 | 新版整包 | v2估算增量 | 实际模拟增量 | 最终选择 |
|---|---:|---:|---:|---|
| `1.1.4 → 1.1.5.4` | `7.57MiB` | `5.02MiB` | `4.81MiB` | 增量 |
| `3.4 → 3.5` | `55.96MiB` | `57.52MiB` | `57.49MiB` | 整包（全部变动为Jar/ZIP，正确避坑） |
| `3.5 → 3.6` | `55.97MiB` | `57.52MiB` | `57.49MiB` | 整包（全部变动为Jar/ZIP，正确避坑） |
| `8.1 → 8.1a` | `40.74MiB` | `7.47MiB` | `7.46MiB` | 增量（若`dlc`已有8.1a整包则0下载） |
| `1.0.0 → 2.3.3` | `76.22MiB` | `74.37MiB` | `73.78MiB` | 整包（超过90%阈值） |
| `1.8.1 → 1.8.2_a5` | `0.34MiB` | `0` | `0` | 无需下载 |
| `1.0.0 → 1.0.1` | `29.38MiB` | `0.44MiB` | `0.44MiB` | 增量 |

冷安装43份归档中42份正确选择整包，**90%回退阈值予以保留**。

### 2.2 全场景择优与分批分流规则

1. **合法空客户端包与历史归档语义**（对齐[ModpackServiceArchiveTest.kt:168](../server/master/src/test/kotlin/calebxzhou/rdi/master/service/ModpackServiceArchiveTest.kt#L168)与实测43份历史归档分布）：
   - **修复空目录计数源头**：[ModpackArchiveService.kt:210](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackArchiveService.kt#L210)的`buildClientPack`改为仅统计普通文件数`filesCopied`（纯空目录不计入），`filesCopied == 0`时删除空归档，从源头杜绝“归档大小>0但`files=[]`”。
   - **独立从现有客户端归档生成清单**：[ModpackManifestService.kt:45](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt#L45)新增仅针对客户端清单的生成路径，当历史版本仅有`clientPackFile`而无`fullPackFile`（如真实样本`0.4.5-client.tar.zst`）时，允许独立从`clientPackFile`生成`clientManifestFile`而不因缺少原包失败。
   - **明确三态判定（持久化`emptyClientPack: Boolean`）**：
     - **合法空客户端包**：构建或重建确认无任何客户端普通文件，清单显式写入`emptyClientPack = true`、`files = []`、`clientArchiveSize = 0L`、`clientArchiveSha1 = null`（历史仅含空目录的旧归档在读取后同样归范为`emptyClientPack = true`）；客户端跳过归档下载，仅物化`version.mods`/`clientExtras`并照常执行迁移。
     - **正常非空客户端包**：`emptyClientPack = false`、`files.isNotEmpty()`、`clientArchiveSize > 0L`、`clientArchiveSha1 != null`。
     - **历史缺归档且无合法空包标记**：尝试从`fullPackFile`自动重建`clientPackFile`与清单；若原包亦不存在则明确报错，**绝不把未知缺包误判为合法空包**。
2. **客户端整包大小真相源**：一律取`manifest.clientArchiveSize`（`version.clientPackFile.length()`），禁止用`version.totalSize`（[ModpackBuildService.kt:135](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBuildService.kt#L135)为`fullPackFile.length()`）。
3. **分流与装箱规则（修复8～16MiB盲区）**：
   - **单文件raw Blob通道（`GET .../client/blob/{sha1}`）**：用于`size >= 256KiB`的已压缩/低压缩率二进制（`.jar`/`.zip`/`.png`/`.jpg`/`.jpeg`/`.webp`/`.avif`/`.ogg`/`.mp3`/`.flac`/`.mp4`/`.gz`/`.7z`/`.zst`/`.bz2`/`.xz`），以及所有`size > 16MiB`的超大文件。
   - **批量Zstd打包通道（`POST .../client/delta`）**：用于`< 256KiB`小文件及`256KiB ..= 16MiB`高压缩率文件（如`.json`/`.snbt`/`.toml`/`.nbt`/`.wav`/`.js`/`.txt`/`.xml`等）：
     - `size <= 8MiB`：普通贪心装箱，每批原始总大小`<= 8MiB`且去重条数`<= 2000`；
     - `8MiB < size <= 16MiB`：**单文件独立成批（1批1个SHA-1）**，覆盖`config/world-gen.json`（11.98MiB）等真实大配置。
4. **整包缓存优先与90%择优回退**：
   - **第0优先级**：若`clientArchiveSha1 != null`且`<data>/dlc/{clientArchiveSha1}.sha1`经`content_store`摘要校验命中 → 直接从本地整包缓存按需提取所需官方文件（0字节网络下载）。
   - **增量 vs 整包择优**：估算待下载增量体积（不可压缩按`1.0 × size`，可压缩按`0.45 × size`，加每次请求`2KiB`开销）；若`clientArchiveSize > 0`且`est_delta >= clientArchiveSize * 0.90`，全场景回退下载整包（解压时将`>=256KiB`的`OfficialImmutableBinary`经`content_store::adopt`登记入`dlc`）。
   - 无论来源走本地缓存、增量还是整包，**一律执行完全一致的内容决策与个人数据迁移**。

---

## 3. 服务端设计与接口契约（`common` + `server/master`）

### 3.1 共享模型变更（`common/model`与`common/archive`）

1. **扩展`ModpackFileManifest`与统一安装快照DTO**（[ModpackFileManifest.kt](../common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackFileManifest.kt)与新增`common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackInstallSnapshot.kt`）：
   ```kotlin
   @Serializable
   data class ModpackFileManifest(
       val modpackId: String,
       val version: String,
       val files: List<Entry>,
       /** 仅覆盖客户端/完整文件清单与归档内容的确定性SHA-1。 */
       val revision: String? = null,
       /** 仅client清单填充：经构建/校验确认的合法空客户端包标记。 */
       val emptyClientPack: Boolean = false,
       /** 仅client清单填充：合法空包为0，非空包为clientPackFile.length()。 */
       val clientArchiveSize: Long? = null,
       /** 仅client清单填充：合法空包为null，非空包为clientPackFile.sha1。 */
       val clientArchiveSha1: String? = null,
   )

   @Serializable
   data class ModpackInstallSnapshot(
       val modpackId: String,
       val version: String,
       val status: Modpack.Status,
       val mcVer: McVersion,
       val modloader: ModLoader,
       /** 服务端权威完整版本修订（覆盖manifestRevision + 全部mods + 全部clientExtras）。 */
       val installRevision: String,
       val manifest: ModpackFileManifest,
       val mods: List<Mod>,
       val clientExtras: List<Content>,
   )
   ```
   - `revision`计算覆盖：域前缀`"RDI-PACK-MANIFEST-V2\0"` + `modpackId` + `version` + `emptyClientPack` + `(clientArchiveSize ?: -1)` + `clientArchiveSha1.orEmpty()` + 按`path`字典序排列的全部`"$path\u0000$size\u0000$sha1\u0000${side?.name.orEmpty()}\n"`。
   - **权威`installRevision`与本地可选集区分**：
     - 服务端在`ModpackVersionMutationLock`内一次读取当前`Modpack.Version`与`clientManifest`，计算并返回权威`installRevision`（覆盖域前缀`"RDI-PACK-INSTALL-V1\0"` + `manifestRevision` + 规范排序的全部`client_installable(mods)` + 规范排序的全部`clientExtras`）；即使[KotlinModMigration.kt:24](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/KotlinModMigration.kt#L24)修改`mods`而保留`version.time`，`installRevision`仍会确定性变化。
     - **快照一致性闭环**：客户端通过新增接口`GET /modpack/{modpackId}/version/{verName}/install-snapshot`单次拉取完整快照（消除分两次请求`/version`与`/manifest/client`之间的竞态）；提交/确认更新前如检测到`installRevision`已变化则自动重新规划。本地基线同时记录`installRevision`（服务端完整版本修订）与`includeExtras: Boolean`（本次实际勾选的可选材质光影集合）。
   - [ModpackManifestService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt)读取旧版JSON若缺少`revision`或（对client清单）缺少`clientArchiveSize`且`!emptyClientPack`时，在版本锁内懒刷新并原子重写。
2. **新增`ModpackClientDeltaRequest`**：`common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackClientDelta.kt`（含`val sha1s: List<String>`）。
3. **扩展`Modpack.BriefVo`**（[Modpack.kt](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/Modpack.kt)）：增加`val latestVersion: String? = null`（由[ModpackQueryService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackQueryService.kt)填入最后一个`status == OK`的版本名）。
4. **扩展`TarZstArchiveWriter`**（[ArchiveIO.kt](../common/archive/src/main/kotlin/calebxzhou/rdi/common/archive/ArchiveIO.kt)）：支持写入任意`OutputStream`与压缩级别（默认level 3）。

### 3.2 服务端CAS Blob存储与主动失效缓存（`ModpackClientBlobStore`）

新增文件：`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackClientBlobStore.kt`。

```text
<MODPACK_DATA_DIR>/
├── <modpackId>/
│   ├── <ver>.tar.zst
│   ├── <ver>-client.tar.zst          # 保留（合法空包可无此文件）
│   ├── <ver>-manifest-client.json
│   └── <ver>-manifest-full.json
├── .blobs/
│   ├── .tmp/                         # 原子写入临时文件与Delta溢出临时文件，启动清理
│   └── <sha1[0..2]>/<sha1>           # 不可变raw内容
└── .blobs-trash/                     # 未来自动GC隔离区
```

- **构建单趟入库 + 历史按需懒补齐**：新版本构建时单趟扫描`clientPackFile`产出清单并入库`.blobs/`（合法空包跳过）；存量历史版本保持不展开，首次被请求缺失Blob时在版本`Mutex`下懒补齐；命中已有Blob时`touch`刷新`lastModified`；写入期持有`ActiveBlobWriterGuard`计数。
- **有界LRU摘要索引缓存 + 主动失效**：
  - 缓存最多256个版本，键为`(modpackId, versionName)`，值包含`manifestLastModified`、`revision`、`clientArchiveSize`、`clientArchiveSha1`与`bySha1: Map<String, Entry>`；
  - 读取时同时校验`manifestLastModified`未变；**并在[ModpackManifestService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt)的`generate()`/`deleteManifests()`及[ModpackVersionService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackVersionService.kt)的`deleteVersion()`/`deleteModpack()`完成后主动调用`invalidate(modpackId, versionName)`**，彻底避免同秒内重建`mtime`未变导致的脏缓存。

### 3.3 HTTP Range响应、配额计费与不可重试错误码（解决P0-4 & P1-6）

新增公共工具：`server/master/src/main/kotlin/calebxzau/rdi/server/http/RangeFileResponse.kt`（复用[HostWorldDownloadRoute.kt](../server/master/src/main/kotlin/calebxzau/rdi/server/service/hostworlddownload/HostWorldDownloadRoute.kt#L76)与[HostWorldDownloadContent.kt](../server/master/src/main/kotlin/calebxzau/rdi/server/service/hostworlddownload/HostWorldDownloadContent.kt#L47)的分段输出，不依赖未安装的`PartialContent`插件）：

- **Range语义**：
  - 无`Range`头 → `200 OK`全量；
  - 合法单段`bytes=<start>-[<end>]`且`0 <= start < length` → `206 Partial Content` + `Content-Range: bytes <start>-<end>/<length>`；
  - 越界Range（`start >= length`或`end < start`）→ `416 Range Not Satisfiable` + `Content-Range: bytes */<length>`（免扣配额）；
  - 多段Range → 回退`200 OK`全量。
- **配额预扣口径**：
  - **`HEAD`请求**：校验身份与白名单后返回`Content-Length`、`ETag`、`Accept-Ranges: bytes`，**免扣配额**；
  - **`GET`单字节探测（`count <= 1`）**：返回1字节`206`，**免扣配额**；
  - **`GET`正常响应**：按本次**服务端受理的响应区间长度`count`**预扣`DownloadQuotaService.reserve(uid, count)`；网络中途断流不事后退款（当前客户端并发分段为1MiB，而单连接续传或完整`GET`会按本次请求的剩余/完整区间预扣，与服务端受理出站口径一致）。
- **配额不足不可重试错误契约**：
  - `DownloadQuotaService.reserve`配额不足时抛出专用异常`DownloadQuotaExceededException(remainingBytes, message)`；
  - 在[RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt#L315)的`StatusPages`为该异常统一返回 **HTTP `403 Forbidden`** + 响应头 **`X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`** + 标准JSON错误体（含中文提示）；
  - 同步改造现有`GET /modpack/{modpackId}/version/{verName}/client`接入`RangeFileResponse`并新增`HEAD .../client`（合法空包时`GET/HEAD .../client`返回404，客户端先看清单`clientArchiveSize == 0`不请求此端点）。
  - 客户端[download.rs](../client/launcher/src/download.rs#L190)在HTTP `429`重试分支之前新增致命错误拦截：检测到`X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`立即返回`FatalError`，**直接中止当前分段与并发组，禁止分段重试、禁止删临时文件回退单连接、禁止外层5次重试**。

### 3.4 新增增量与快照路由（`ModpackRoute.kt`）

1. **`GET /modpack/{modpackId}/version/{verName}/install-snapshot`**：
   - 在版本锁协调下一次返回`ModpackInstallSnapshot`（`manifest`、`mods`、`clientExtras`、权威`installRevision`），供客户端预览、规划与提交前复核。
2. **`HEAD /modpack/{modpackId}/version/{verName}/client/blob/{sha1}`** 与 **`GET .../client/blob/{sha1}`**：
   - 校验`status == OK`与40位小写hex`sha1`；查内存索引`bySha1[sha1]`，未命中返回`404`；
   - `ModpackClientBlobStore.resolveOrMaterialize`获取文件；返回`Content-Type: application/octet-stream`、`ETag: "\"$sha1\""`、`Cache-Control: private, max-age=31536000, immutable`；走3.3节`HEAD`/Range/配额逻辑。
3. **`POST /modpack/{modpackId}/version/{verName}/client/delta`**：
   - **前置请求限额（去重前+去重后）**：
     - 原始HTTP请求体大小上限`<= 512KiB`；
     - 去重前`sha1s.size`必须为`1..=8000`；去重后`1..=4000`；
     - 每条必须是40位hex（转小写）且存在于当前版本`bySha1`中；
     - 单条文件原始大小`<= 16MiB`，去重后原始总大小`<= 16MiB`。
   - **自适应缓冲打包与配额**：
     - 并发`Semaphore(16)`控制同时打包数；
     - 按`sha1`字典序用`TarZstArchiveWriter(level = 3)`写入自适应缓冲（`<= 4MiB`在内存，超过`4MiB`自动溢出至`.blobs/.tmp/delta-{uuidv7}.tar.zst`并在响应结束`finally`删除），彻底避免两份8MiB难压缩文件叠加Tar头超过16MiB内存上限的问题；
     - 得到精确`compressedBytes`后调用`DownloadQuotaService.reserve(uid, compressedBytes)`（不足则按3.3节返回HTTP `403` + `DOWNLOAD_QUOTA_EXCEEDED`）；
     - 响应`Content-Type: application/zstd`（避开[RDI.kt:365](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt#L365)的`Compression`二次压缩）、精确`Content-Length`、`X-Delta-Blob-Count`。

### 3.5 服务端容量监控与只读GC先行（`ModpackBlobGcService`）

- 第一版默认**只读模式（`dryRun = true`）**：启动后异步扫描一次+每日一次，输出总对象数/大小、`<256KiB`小文件占比、活跃引用量、孤立对象量（区分`<24h`与`>=24h`）及与`client.tar.zst`盘占对比。
- 未来开启自动回收（移入`.blobs-trash/`超7天再删）的硬前提：无`WAIT`/`BUILDING`版本、`ActiveBlobWriterGuard == 0`、全部`OK`版本清单可读、仅清理`lastModified < now - 24h`（且命中时已`touch`续期）的孤立对象。

---

## 4. 客户端设计与数据安全机制（`client/launcher`）

### 4.1 统一并发门禁：`PackMutationLease`与`BlockedVersions`

废弃用UI滞后快照`deps.running.blocks()`作写门禁。在[play/mod.rs](../client/launcher/src/play/mod.rs)的`Sessions`互斥锁内，将`deleting_packs`升级为：
- `mutating_packs: HashMap<String, MutationKind>`（`Install` / `Upgrade` / `Repair` / `Remove` / `ContentInstall` / `SaveDownload` / `SaveImport` / `RdiPack2` / `LaunchOptionsSave`）
- `blocked_versions: HashMap<String, String>`（未决/受损/需人工确认的WAL或运行期失败的修复事务持续占用，值为原因描述，**即使恢复或修复任务退出释放临时锁也继续阻止一切操作**，直到恢复/续修成功或人工解除）
- `global_destructive_ops_frozen: bool`（当`versions/.rdi-tx/`存在无法解析`version_id`的损坏日志，或`running_games.json`严格读取失败/schema未知时置`true`，**全局冻结全部破坏性目录操作与`remove_leftovers`**，直至人工确认）

`Sessions::reserve_pack_mutation(&self, version_ids: &[&str], kind: MutationKind) -> Result<PackMutationLease>`在同一把锁内原子检查`!global_destructive_ops_frozen`（对破坏性操作）、所有涉及版本无`alive() || restarting`、不在`mutating_packs`、不在`blocked_versions`后一次性登记，并在`admit_kind`与`restart`入口严格拦截。接入全部7类入口：游戏启停重启、安装/更新/修复/回收、房间存档下载、存档导入标记准备与上传、内容页自装Mod/材质/光影、`.rdipack2`导入导出，以及[packs.rs:678](../client/launcher/src/packs.rs#L678)的`pack_options::save()`启动参数保存。

### 4.2 基线结构、可信度分级与三档权限矩阵（解决32/43修复校验与P0-3）

#### 本地基线结构（`.rdi/installed-manifest.json`）
为同时支撑三方合并与同版本修复校验（解决32/43真实样本因`config/fancymenu/options.txt`和`options.txt`被启动器改写及平台Mod多算法摘要导致校验不通过的问题），基线清晰拆分为四组信息，**不将文件归属策略固化写死在磁盘JSON中**（策略始终由当前版本`policy.rs`动态判定）：
1. **修订与可选集元数据**：`schemaVersion`、`modpackId`、`version`、`manifestRevision`、`installRevision`、`emptyClientPack`、`includeExtras: Boolean`。
2. **官方原始文件摘要（`officialClientFiles`）**：来自服务端`manifest.files`的原始`(path, size, sha1)`，用于三方合并判断作者是否改动。
3. **启动器转换/生成文件记录（`launcherGeneratedFiles`）**：仅记录启动器在安装时主动覆盖或合并生成的极少数文件（目前即`config/fancymenu/options.txt`与`options.txt`的初始合并后`sha1`），用于区分“启动器自带转换”与“文件损坏”。
4. **平台Mod与Extras多算法摘要清单（`officialMods` / `officialExtras`）**：记录每个实际安装的Mod与Extra的`relativePath`、`algorithm`（`Murmur2` / `Sha1` / `Sha256`，对齐[mods.rs:132](../client/launcher/src/pack_install/mods.rs#L132)）与`digest`，以及被归档优先覆盖而跳过的Extra路径，供修复校验与官删识别。

#### 三档基线权限矩阵

| 基线级别 | 来源条件 | 本地资源复用 | 个人数据迁移 | 自动回收旧版（`ReplaceOld`） |
|---|---|---|---|---|
| **`Exact`** | 本机安装/升级/完整修复生成且校验通过的`.rdi/installed-manifest.json`（含`manifestRevision`与`installRevision`） | 允许 | 完整两阶段三方合并迁移 | **允许**（需额外满足：目标目录不存在、无活跃`MarkingRecord`、`migrate_user_data == true`、阶段4验收放行） |
| **`Approximate`** | 无本地可信基线，但从服务端拉取到旧版本快照（含从`.rdipack2`导入的包） | 允许 | **保守迁移**：官方二进制按目标恢复；`OfficialManagedConfig`中疑似玩家改过或官删文件均优先保留/备份；未知非官方`mods/*.jar`仅在明确不冲突且用户勾选时按记录迁移，不破坏性清理旧目录 | **禁止**（强制降级为保留旧版并存） |
| **`Missing`** | 无本地基线且服务端查不到旧版本 | 允许 | **严格白名单迁移**（先于一切普通旧目录遍历执行，见4.4） | **禁止**（强制降级为保留旧版并存） |

**`.rdipack2`双端基线剥离**：
- 导出（[rdipack2.rs](../client/launcher/src/rdipack2.rs)）：`excluded()`排除`.rdi/installed-manifest.json`、`.rdi/update-backups`、`.rdi/installing`、`.rdi/repair-*`、`.rdi/tx-commit.marker`、`.rdi/retired.json`、`rdi-save-import-staging`；
- 导入（[rdipack2.rs](../client/launcher/src/rdipack2.rs)）：显式忽略归档内任何`.rdi/installed-manifest.json`（防旧版或手打归档注入伪造基线）；导入完成的包默认视为无本地可信基线，仅当后续完成一次与服务端快照按策略校验一致的修复/登记后才可晋升为`Exact`。

### 4.3 6类互不重叠文件归属与路径安全校验（`policy.rs` + `manifest.rs`）

- **全量路径安全校验**：对服务端清单、本地基线、事务日志及修复日志中的所有路径执行[normalize_safe_path](../client/launcher/src/pack_install/archive.rs#L353)、重复路径、Windows大小写冲突、文件/目录前缀冲突及条目数/单文件/总大小上限校验；`.rdi/`为保留管理命名空间，禁止官方清单条目或普通用户迁移写入受管元数据文件。
- **6类文件归属**：
  1. **`OfficialImmutableBinary`**：官方清单中`mods/*.jar`、`resourcepacks/*.zip`、`shaderpacks/*.zip`（**严格排除`shaderpacks/*.zip.txt`**）。允许与`<data>/dlc`硬链接；永远校验修复到新版目标摘要，绝不保留损坏Jar。
  2. **`PersonalPreference`（`Preserve`）**：`options.txt`（合并RDI必需键）、`optionsof.txt`、`optionsshaders.txt`、`servers.dat`、`servers.dat_old`、`shaderpacks/*.zip.txt`、JEI/EMI/Embeddium/Sodium/Rubidium/Iris/Oculus/Xaero客户端配置。独立拷贝，**优先级高于官方修改与官方删除**。
  3. **`WorldDirectory`**：`saves/<worldName>`（完整世界目录为最小原子单位）。绝不拆单文件合并，永不因官方删除而丢弃；与新版官方预置世界同名时保留玩家原名，官方预置改名为`saves/<worldName> (版本{newVer}预置)`（自动递增后缀）。
  4. **`UserExplorationDir`**：`xaero/`、`XaeroWaypoints/`、`XaeroWorldMap/`、`journeymap/`、`voxelmap/`。保留玩家全部文件，官方预置仅作`InstallIfMissing`补齐；若官方清单含该目录条目则标记为**混合目录**（禁止整体`rename`）。
  5. **`OfficialManagedConfig`**：其余官方配置与脚本（`config/*`、`defaultconfigs/*`、`kubejs/*`、`scripts/*`、`local/*`等；`config/fancymenu/options.txt`由启动器固定写入）。独立拷贝，严格三方合并（双方冲突→新版+备份玩家版；**官删且玩家改过→备份玩家版后删除**）。
  6. **`UserData & HistoryBackup & Excluded`**：保留纯用户数据及最近5次更新的`.rdi/update-backups/**`；排除`logs/`、`crash-reports/`、`.mixin.out/`、`dynamic-data-pack-cache/`、`tacz_backup/`、`natives/`、`webcache/`、`jcef/`、`*.log`、`*.log.gz`、`mods/X$_*`、`mods/rdi-5-mc-client-*.jar`、`.rdi/installing`、`.rdi/repair-*`、`rdi-save-import-staging/`。

### 4.4 两阶段三方合并引擎与四来源路径冲突总检（`diff.rs`）

#### Phase 1：内容决策（`decide_content`）
1. **若基线为`Missing`，优先进入独立白名单分支**（绝不落入未知`config/`或未知`mods/`扫描）：
   - 仅保留旧目录中的`WorldDirectory`（跳过`MarkingRecord.copy_path`标记副本）、`UserExplorationDir`、`PersonalPreference`、`screenshots/`、`schematics/`、`litematica/`、`blueprints/`、`replay_recordings/`、`hotbar.nbt`、历史`.rdi/update-backups/**`，以及旧`.rdi/content-installations.json`中登记且在磁盘实际存在的`ResourcePack`/`ShaderPack`/`Mod`（经与新版官方Mod冲突去重）；
   - 新版`.rdi/content-installations.json`严格只写入本次实际成功迁移的条目，确保记录与磁盘一致。
2. **若基线为`Exact`或`Approximate`**：
   - `saves/`按完整子世界处理（跳过`MarkingRecord.copy_path`副本），同名保留玩家世界并重命名新版预置；
   - `UserExplorationDir`保留玩家全部文件，官方预置仅`InstallIfMissing`；
   - 新版清单条目：`PersonalPreference`保留本地、`OfficialImmutableBinary`永远`NeedOfficial`、`OfficialManagedConfig`按三方合并（冲突时备份玩家旧版至`.rdi/update-backups/{oldVer}/{p}`）；
   - 旧目录不在新版清单的条目：`PersonalPreference`保留、`Excluded`丢弃、`.rdi/update-backups/**`保留最近5次、旧官方`OfficialManagedConfig`若被玩家改过则备份后删除、旧官方`mods`/`extras`交新版重新物化；玩家自装Mod按`projectId`/`slug`/`fileName`/`jar_meta::mod_id`与新版官方去重（`Approximate`基线下对无法确认来源的未记录Jar不从旧目录删除，因旧目录本身已被禁止回收）。
3. **四来源优先级裁决与最终路径冲突总检（硬门禁，物化前必执行，兼容[pack_install/tests.rs:234](../client/launcher/src/pack_install/tests.rs#L234)）**：
   - 汇总全部最终计划输出路径：`clientFiles`决策输出 + `version.mods`目标路径 + `version.clientExtras`目标路径 + 迁移的用户文件/自装内容，**先按确定优先级表裁决，再校验最终零冲突**：
     - **官方归档 vs `clientExtras`同路径**：延续现有“归档优先”规则（保留归档文件并跳过重复Extra下载，兼容`shaderpacks/kept.zip`已有用例）；
     - **官方来源同路径且内容摘要相同**：合并为单次写入；
     - **不同官方Mod争用同一路径（或官方归档与不同内容官方Mod冲突）**：明确报错中止；
     - **玩家自装文件与官方文件同路径冲突**：以新版官方为准，若玩家文件内容与官方不同则**必须备份玩家旧版至`.rdi/update-backups/{oldVer}/{p}`**，并从新版`.rdi/content-installations.json`剔除对应自装记录；
   - 裁决完成后按Windows大小写不敏感键核验最终输出**零重复路径、零文件/目录前缀冲突、零越权写入`.rdi/`受管文件**。

#### Phase 2：来源决策与Delta响应完整性验签（`resolve_sources` + `delta.rs`）
仅对Phase 1锁定的`NeedOfficial(p, N)`条目寻找字节来源：
1. **先查整包缓存**：若`new_manifest.clientArchiveSha1`命中`<data>/dlc/{sha1}.sha1`且经`content_store`校验SHA-1通过 → 全部`NeedOfficial`直接本地整包按需提取（客户端包0网络下载）；
2. **逐条查`<data>/dlc/{N.sha1}.sha1`**：命中且**经`content_store`完整校验SHA-1通过** → `FromDlc`（`OfficialImmutableBinary`硬链接，其余独立拷贝）；
3. **查旧目录同路径`D`及同SHA-1重命名`D'`**：先比`size`再并行算SHA-1，命中则`FromOldDir`；
4. **分流打包与90%择优**：缺失唯一`sha1`按2.2节划分`blob_downloads`与`delta_batches`（8MiB普通批+8～16MiB单文件批），对比`est_delta`与`clientArchiveSize * 0.90`，超阈值则切换整包下载并照常完成Phase 1的全部数据迁移；
5. **Delta响应严格完整性校验（恢复硬约束）**：解包`POST .../client/delta`返回的`tar.zst`时，必须逐条校验：
   - 仅接受普通文件（拒绝符号链接、硬链接、特殊/稀疏条目与非法路径）；
   - 条目名必须为40位小写hex且属于本批请求的`sha1`集合，拒绝重复条目与额外条目；
   - 每个条目的实际展开大小与流式计算的SHA-1必须严格等于声明值；
   - 整批结束后核对收到的`sha1`集合与请求集合**完全相等（无缺失）**；全部校验通过前不得登记入`<data>/dlc`或写入正式目标目录。

### 4.5 持久化WAL事务状态机与崩溃恢复（`tx.rs`，解决P0-1 & P0-2）

#### 目标目录与历史遗留目录保护（阶段2、3、4统一强制）
- **跨版本安装/并存/替换一律要求`target_dir`不存在**（`symlink_metadata(&target_dir)`必须为`NotFound`）。如果`target_dir`已存在（无论是否有`mods/`），拒绝覆盖，提示用户检查残缺目录或走同版本修复；
- **彻底移除跨版本WAL中的`replaced_dir`分支**；
- **硬保护[remove_leftovers](../client/launcher/src/pack_install/mod.rs#L348)**：
  1. 凡被`versions/.rdi-tx/`下任何未决事务引用的`staging_dir`/`old_dir`/`target_dir`，严禁自动清理；
  2. **不再仅凭命名和UUID自动删除历史遗留的`.replaced-*`**（兼容旧启动器在[commit()](../client/launcher/src/pack_install/mod.rs#L722)移开原目录后崩溃留下的无WAL现场）：启动发现遗留`.replaced-*`时保留现场（若检测到内含`saves/`等用户数据则移入`versions/.rdi-recovery/legacy-<name>/`并提示玩家检查，绝不静默删除）。

#### 持久化WAL文件结构（`versions/.rdi-tx/tx-{txId}.json`，写`.tmp`+`sync_all()`+原子`rename`）
包含：`schemaVersion`、`txId`（UUIDv7）、`installRevision`、`oldVersionId`、`newVersionId`、`oldDir`、`stagingDir`、`targetDir`、**`launchOptionsSnapshot: Option<pack_options::Record>`**（`Prepared`阶段即从`data.db`捕获并落盘）、完整`moves: Vec<MoveOp>`、主状态`phase`、`postCommit`分步完成位图（`launchOptionsCloned`、`oldDirRetired`、`oldDirTrashed`、`oldLaunchOptionsDeleted`）、`retiredDir: Option<PathBuf>`与`blockedReason`（移除冗余`commitMarkerRemoved`，由`Completed`终态单一保证）。

#### `moves`生成边界（解决P1-4混合目录冲突）
- **仅当`staging_dir.join(rel)`完全不存在**时，才允许把该目录作为整体加入`moves`执行原子`rename`：
  - `saves/`：按逐个不冲突的子世界目录`saves/<worldName>`加入`moves`（阶段A已在`staging_dir`预创建`saves/`，即使`staging_dir/saves/`里已有新版官方预置世界也零碰撞）；
  - 纯玩家顶层目录（如`screenshots`、`schematics`、`litematica`、`blueprints`、`replay_recordings`，以及官方清单中**完全不含该前缀**时的`xaero`/`journeymap`/`voxelmap`）：加入`moves`；
  - **混合目录**（官方清单含该目录下条目，如自带预置的`journeymap/`、`xaero/`、`local/`）：**禁止加入整体`moves`**，在阶段A按逐个文件/不冲突子目录复制迁移到`staging_dir`！

#### 跨版本`ReplaceOld`状态转移（无`replaced_dir`）
前置硬门禁：持有`PackMutationLease(&[old, new], Upgrade)` + `Exact`基线 + `migrate_user_data == true` + `target_dir`不存在 + `<data>/save-import-marking.json`中无任何记录的`copy_path`/`identity_backup_path`落在`old_dir`下 + 同文件系统且非符号链接/重解析点。

```text
[阶段A: 无副作用准备]
  staging_dir 完成官方文件、小配置、混合目录复制、冲突备份、.rdi/installed-manifest.json、
  .rdi/content-installations.json、.rdi/tx-commit.marker(内容=txId)。(old_dir 零改动)
         │
         ▼
[1. Prepared] ── 持久化 tx-{txId}.json（含完整 moves 与 launchOptionsSnapshot）
                 并解除 install() 外层无条件 remove_tree(&staging)
         │
         ▼
[2. MovingUserData] ── 持久化 phase=MovingUserData，逐条 rename(old/rel, staging/rel)
         │             (任一失败 -> phase=RollingBack -> 按磁盘两端实态逆序移回)
         ▼
[3. SwappingTarget] ── 复核 target_dir 仍不存在 -> 持久化 phase=SwappingTarget
         │             -> 执行 rename(staging_dir, target_dir)
         │             (失败 -> phase=RollingBack -> 逆序移回 moves)
         ▼
[4. PostCommit] ── 持久化 phase=PostCommit（按位图严格幂等推进）：
         │          (a) 若 !launchOptionsCloned：用日志中 launchOptionsSnapshot 幂等 upsert
         │              newVersionId 启动参数 -> 持久化 launchOptionsCloned=true
         │          (b) 若 !oldDirRetired：将已抽走个人数据的 old_dir 原子 rename 至
         │              versions/.rdi-retired/{oldVersionId}-{txId}（立即移出已安装列表，
         │              杜绝回收站失败留下含 mods/ 的空壳被误启动！）-> 持久化 oldDirRetired=true；
         │              若因占用无法 rename，写入 old_dir/.rdi/retired.json（local_packs 与
         │              state_in 识别为已退役待清理空壳并禁止启动）并告警
         │          (c) 若 !oldDirTrashed：对 retiredDir（或 old_dir）尝试 trash::delete；
         │              成功或已不存在 -> 持久化 oldDirTrashed=true；
         │              失败 -> 记录告警，保留空壳于 .rdi-retired/（或带 retired.json），跳至(e)
         │          (d) 若 (oldDirTrashed || oldDirRetired) && !oldLaunchOptionsDeleted：
         │              删除 data.db 中 oldVersionId 启动参数 -> 持久化 oldLaunchOptionsDeleted=true
         │          (e) 持久化 phase=Completed 并 sync_all()
         ▼
[5. Completed] ── 删除 target_dir/.rdi/tx-commit.marker -> 删除 tx-{txId}.json
```

#### 启动崩溃恢复与`RecoveryBlocked`闭环（解决P0-1 & P0-2）
1. **调用顺序**：`startup::lock_instance()`之后、**在`play.recover()`可能调用`persist()`覆写`running_games.json`之前**执行严格检查，且早于任何`local_packs::load`/`remove_leftovers`/新安装。
2. **专用严格运行记录读取（`recovery::read_strict()`）**：
   - 不沿用[play/recovery.rs:39](../client/launcher/src/play/recovery.rs#L39)对未知schema返回`Ok(vec![])`的宽松路径，也不允许`play.recover()`覆写损坏或未知schema的`running_games.json`原件；
   - 文件缺失返回`Ok(vec![])`；读取失败、JSON损坏或`schema != SCHEMA`均返回明确错误 → 置`global_destructive_ops_frozen = true`，保留原始`running_games.json`不动，暂挂全部未决事务并登记`blocked_versions`，提示用户确认游戏已全部退出后再重试；
   - 若某存活进程无法确认身份（`identity(pid)`检查异常）或确认仍存活 → 暂挂涉及版本的破坏性操作。
3. **损坏事务日志全局冻结**：扫描`versions/.rdi-tx/`时若任一日志无法读取、JSON损坏或无法解析`version_id` → 置`global_destructive_ops_frozen = true`，**全局禁止所有破坏性目录操作与`remove_leftovers`**，直至人工核对确认。
4. **按`phase`+磁盘实态恢复（可容忍恢复期间再次崩溃）**：
   - `Prepared`：删除`staging_dir`与事务日志；
   - `MovingUserData` / `RollingBack`：倒序遍历预设完整`moves`，核对`(old/rel, staging/rel)`实态（仅目标存在则迁回；仅源存在则跳过；两端同存/同缺或`rename`失败 → 置`RecoveryBlocked`并登记`blocked_versions`，**禁止任何自动清理**）；全部迁回后删除`staging_dir`与日志；
   - `SwappingTarget`：检查`target_dir/.rdi/tx-commit.marker == txId`；匹配则推进至`PostCommit`继续幂等收尾，否则转`RollingBack`；
   - `PostCommit`：严格按位图跳过已完成子步，继续剩余步骤直到`Completed`；
   - `Completed`：幂等删除残留`target_dir/.rdi/tx-commit.marker`与`tx-{txId}.json`。
5. **`RecoveryBlocked`安全解锁流程（解决P0-1现场被误删漏洞）**：
   - **`重试恢复`**：重新核查活游戏与磁盘两端实态，再次执行回滚或`PostCommit`；成功后自动解除`blocked_versions`；
   - **`人工解锁`（二次确认）**：解锁前**必须先把残留的`staging_dir`原子移入独立目录`versions/.rdi-recovery/<txId>/`**（完全脱离`.installing-*`/`.replaced-*`命名空间，确保后续再次安装同版本时`remove_leftovers`绝不可能误删现场！），再将事务日志归档至`versions/.rdi-tx/resolved/`并解除`blocked_versions`；若迁入`.rdi-recovery/`失败则拒绝解锁。

### 4.6 同版本持久化原地修复（`repair.rs`，解决32/43修复校验与P1-5）

针对`old_version_id == new_version_id`的“修复/重新下载”，独立于目录swap运行，全程不触碰`saves/`：

1. 持有`PackMutationLease(&[version_id], Repair)`，拉取统一安装快照`ModpackInstallSnapshot`并按4.4节算出与目标`installRevision`不一致/缺失/损坏的官方文件与平台Mod列表；
2. 在`<version_dir>/.rdi/repair-{txId}/`下载/复用到位，**按各自算法完成前置校验**（客户端归档文件验SHA-1，平台Mod与Extras按各自`Digest`算法验Murmur2/SHA-1/SHA-256）；
3. 持久化修复日志`versions/.rdi-tx/repair-{txId}.json`（含`versionId`、`targetInstallRevision`、`includeExtras`、分层目标校验清单、待替换项列表、待移除旧官方Mod/配置列表、`phase: Preparing | Applying | Verifying | Completed`）；
4. `Applying`：逐文件执行同目录临时文件原子替换（`copy/link to <target>.rdi-tmp -> rename`），按现有安装规则写入`config/fancymenu/options.txt`并保留合并`options.txt`，待移除且用户改过的配置先备份到`.rdi/update-backups/`再删；每批推进日志进度；
5. `Verifying`（**按文件策略分层最终验收**）：
   - `OfficialImmutableBinary`：严格校验磁盘文件匹配目标SHA-1；
   - 平台Mod与已勾选`clientExtras`（剔除被归档优先覆盖的条目）：严格按各自`Digest`（Murmur2/SHA-1/SHA-256）校验磁盘文件匹配；
   - 启动器生成/转换文件：`config/fancymenu/options.txt`严格验证等于内置`FANCYMENU_OPTIONS`；`options.txt`验证已包含RDI必需合并键值（不要求等于官方原始字节）；
   - `PersonalPreference`及按策略保留的用户配置：验证目标文件存在（不强制覆盖为官方原始摘要）；
   - `saves/`：**完全不参与官方文件摘要一致性校验**；
   - **旧Mod清除核验**：确认所有计划移除的旧官方Mod文件已不存在于`mods/`中，杜绝两套Mod共存；
6. 全部通过后原子更新`.rdi/installed-manifest.json`（写入四组基线信息），置`phase = Completed`，清理`.rdi/repair-{txId}/`与修复日志。
7. **运行期与重启中断保护**：无论是在**运行期间修复中途失败**，还是重启发现未完成的`repair-{txId}.json`，均**立即**将`version_id`持续登记入`blocked_versions`（严禁启动混装状态整合包），直至用户续修完成`Verifying`全量通过！

---

## 5. UI交互、自动续接进服与MCP契约

- **升级弹窗**（[install_dialog.slint](../client/launcher/ui/components/install_dialog.slint)、[app.slint](../client/launcher/ui/app.slint)）：
  - 异步估算并诚实展示`预计需下载约XX MB（估算，复用本地约XXX MB）`；触发整包缓存命中显示`客户端包已缓存，仅同步所需模组与设置`（避免承诺平台Mod一定0下载）；触发90%整包回退提示`改动较大将整包下载，个人数据仍会自动保留`。
  - **互斥校验**：取消勾选“保留个人数据与设置”时，自动取消并禁用“更新后将旧版本移入回收站”；`Approximate`/`Missing`基线或存在活跃`MarkingRecord`时同样禁用并说明原因；阶段4验收通过前仅开放并存模式。
  - 并存模式下旧版含`saves/`时展示子选项`同时复制单人存档（约XX MB，自动跳过存档导入标记副本）`。
- **房间进服自动续接**（[app.rs](../client/launcher/src/app.rs#L1358)）：
  - `room_pages_ui.rs:700`的`waiting`保留专用于房间存档下载；
  - `app.rs`维护`PendingRoomEnter { run_id, account_session_epoch, host_id, modpack_id, version, allow_duplicate }`：在安装任务提交拿到具体`run_id`后绑定；在账号切换/登出（`connect()`）、用户点击其他房间、关闭弹窗、取消任务或任务失败时立即撤销；仅当该`run_id`成功完成且上下文仍一致时自动调用`start_room`。
- **我的整合包更新角标**（[local_packs.rs](../client/launcher/src/local_packs.rs)、[packs.rs](../client/launcher/src/packs.rs)）：读取`BriefVo.latestVersion`，未装最新版展示更新提示与`CircleIconButton`（`hint: "增量更新至{latestVersion}"`）。
- **Launcher MCP**（[mcp/tools.rs](../client/launcher/src/mcp/tools.rs)）：`host_modpack_install`默认仅启用本地资源复用、不迁移不删除旧版；显式传参时同样校验`!(remove_old_version && !migrate_user_data)`、目标目录不存在、`Exact`基线与`MarkingRecord`约束。

---

## 6. 五阶段实施路线与准入门禁

| 阶段 | 交付范围 | 放行准入门禁 |
|---|---|---|
| **阶段1：协议、快照、基线结构、Range计费与共享锁** | `ModpackFileManifest`（`revision`/`emptyClientPack`/`clientArchiveSize`/`clientArchiveSha1`、独立从现有`clientPackFile`生成清单、`buildClientPack`仅统计普通文件）、`ModpackInstallSnapshot`与`GET .../install-snapshot`、`installRevision`双端测试向量、`ModpackClientDeltaRequest`、`BriefVo.latestVersion`、`TarZstArchiveWriter`流输出、`RangeFileResponse`（含`HEAD`/单字节免扣/`416`、`DownloadQuotaExceededException`返回HTTP `403`+`DOWNLOAD_QUOTA_EXCEEDED`）、清单LRU缓存+主动失效、`download.rs`致命配额中断、`PackMutationLease`+`BlockedVersions`+`global_destructive_ops_frozen`覆盖全部7类入口（含`pack_options::save`）、四组基线结构（`manifest.rs`+`policy.rs`含32/43样本回归单测） | 实施时将新增服务端测试类加入[build.gradle.kts:130](../server/master/build.gradle.kts#L130)的`modpackServiceTest`筛选并核对实际执行清单，且`modpackServiceTest`与`cargo test`全绿 |
| **阶段2：服务端CAS与客户端增量下载（纯只读复用）** | `ModpackClientBlobStore`（构建单趟入库、历史懒补齐、命中`touch`、`ActiveBlobWriterGuard`）、`GET/HEAD .../client/blob/{sha1}`、`POST .../client/delta`（8MiB普通批+8～16MiB单文件批、超4MiB溢出临时文件、去重前限额）；客户端Phase 2来源决策（`dlc`整包缓存优先、`FromDlc`强制SHA-1校验、90%择优回退、整包大文件`adopt`入`dlc`、完整Delta响应验签、目标目录存在保护、写入`.rdi/installed-manifest.json`） | 旧版本目录全程0写入；实测小更新省流量>90%、整包缓存命中客户端包0下载、大改动自动回退整包、Delta篡改/缺条目单测全过 |
| **阶段3：两阶段三方合并与“并存模式”迁移** | `diff.rs`完整两阶段引擎（三档基线权限矩阵、`Missing`白名单分支优先、世界目录原子保留与官方预置改名、官方二进制强修、`Preserve`高于官删、官删用户改过配置备份、保留历史`.rdi/update-backups`、自装Mod去重、四来源优先级裁决+冲突备份+路径总检、跳过`MarkingRecord`副本）；`pack_options::clone_options`与并发保存保护；`.rdipack2`双端剥离基线；并存模式数据复制交付 | 全部三方合并与多来源裁决单测通过；旧目录字节级零改动 |
| **阶段4：WAL事务、崩溃恢复、同版本原地修复与旧版回收** | `tx.rs`持久化WAL状态机（无`replaced_dir`、`Prepared`存`launchOptionsSnapshot`、混合目录禁止整体`rename`、`PostCommit`先移入`.rdi-retired/`再回收、`Completed`终态、`RecoveryBlocked`重试与迁入`.rdi-recovery/`再解锁、历史`.replaced-*`保留与未决事务禁删、`recovery::read_strict()`早于`play.recover()`执行、损坏日志全局冻结）；`repair.rs`持久化同版本原地修复、运行期失败立即锁定与分层最终验收 | **全部进程强杀故障注入测试（每步`rename`前后、恢复中二次强杀、人工解锁后再安装、旧启动器`.replaced-*`升级兼容、运行记录损坏/未知schema、修复中断续修）100%通过后方开放替换旧版功能** |
| **阶段5：UI、MCP、自动续接进服、只读GC与总验收** | `InstallPackDialog`增量视图与诚实估算、“我的整合包”更新角标、`app.rs`完整生命周期`PendingRoomEnter`、MCP安全默认值、`ModpackBlobGcService`只读容量报告上线；`slint-ui` MCP与`cargo-zigbuild`三平台构建验收 | 本地Master端到端实测+UI截图验收+三平台构建通过 |

---

## 7. 测试与验收清单

### 7.1 服务端测试（`server/master`执行`.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin`，实施时须将新增测试类加入[build.gradle.kts:130](../server/master/build.gradle.kts#L130)并核对测试报告中实际执行的类名）

- **快照、空包与缓存**：`GET .../install-snapshot`原子返回`manifest`+`mods`+`clientExtras`+`installRevision`（改Mod不改`version.time`时`installRevision`必变）；合法空包（`emptyClientPack=true`/`files=[]`/`clientArchiveSize=0`）、仅有`clientPackFile`无原包的历史版本独立生成清单、仅含空目录归档规范化、与异常缺包区分；`rebuild`/删除后LRU缓存主动失效。
- **Range与配额**：`HEAD`免扣、`bytes=0-0`探测免扣、64段`1MiB`并发Range总扣精确`64MiB`、越界Range返回`416`免扣；配额不足在`/client`、`/client/blob/{sha1}`、`/client/delta`均返回HTTP `403`+`X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`。
- **Delta与CAS**：8～16MiB单文件独立请求成功；两份8MiB难压缩文件触发溢出临时文件并成功返回精确`Content-Length`与`application/zstd`且结束后临时文件已删；超过去重前8000条或512KiB请求体拒绝；历史版本并发懒补齐无损坏；只读GC准确汇报活跃/孤立统计且`BUILDING`期跳过。

### 7.2 客户端测试（`client/launcher`执行`cargo test`）

- **基线结构、两阶段三方合并与多来源裁决**：
  - **32/43样本回归**：含官方`options.txt`与`config/fancymenu/options.txt`以及CurseForge（Murmur2）/Modrinth（SHA-1）/GitHub（SHA-1/SHA-256）平台Mod的完整包安装后立即执行修复验收，100%通过且不误报损坏；
  - 官方Jar损坏强制恢复；官删玩家改过配置备份后删；官删`options.txt`/光影`*.zip.txt`仍保留且独立拷贝不硬链接；官方未改+玩家改配置+他处有官方原文件仍保留玩家改动；连续升级保留历史`.rdi/update-backups/`；
  - 官方预置`saves/<world>`同名冲突保留玩家原名并改名安装官方世界；官方删除旧预置世界仍保留玩家世界；混合`journeymap/`/`xaero/`走逐项复制不进整体`moves`；
  - 四来源裁决：归档与`clientExtras`同路径延续归档优先（兼容`shaderpacks/kept.zip`）、不同官方Mod撞路径报错、玩家自装文件与官方冲突时官方优先且**必备份内容不同的玩家文件**；
  - `Exact`允许`ReplaceOld`，`Approximate`与`Missing`强制禁止`ReplaceOld`；`Missing`白名单先于未知Mod且`.rdi/content-installations.json`与磁盘一致；`.rdipack2`导入/导出均剥离`.rdi/installed-manifest.json`；存在`MarkingRecord`的旧版禁止替换且并存复制跳过标记副本。
- **下载决策、缓存命中、Delta验签与配额中断**：
  - `<data>/dlc`存在`clientArchiveSha1`完整整包缓存 → 客户端包0下载按需提取；`FromDlc`缓存被篡改时被SHA-1校验拦截重下；
  - Delta响应验签：篡改内容、缺失条目、重复条目、额外条目、非法路径及符号链接条目均被拒绝且不污染`dlc`和目标目录；
  - **两类独立真实场景夹具**：(1) 不可压缩大Jar/ZIP变动（模拟`3.5→3.6`）触发90%整包回退且照常完成迁移；(2) `8~16MiB`大JSON（模拟`11.98MiB world-gen.json`）单文件独立成批走`POST .../client/delta`；
  - 模拟服务端返回HTTP `403`+`DOWNLOAD_QUOTA_EXCEEDED` → 验证`download.rs`立即中止，零分段重试、零单连接回退。
- **WAL进程强杀注入、同版本续修与并发门禁**：
  - *验证边界说明*：自动化故障注入测试覆盖**进程强杀/崩溃恢复（`SIGKILL`/状态机断点中止）**；真实整机突然断电涉及操作系统/磁盘写缓存重排，仅通过写`.tmp`+`sync_all()`+原子`rename`尽力降低窗口，不在纯进程单测中宣称等价于硬件断电验证。
  - 目标目录已存在（含无`mods/`残缺目录）→ 跨版本安装/并存/替换一律拒绝覆盖；
  - 在`Prepared`、每次`rename`前后、`SwappingTarget`前后、`PostCommit`每步（含移入`.rdi-retired/`、回收站失败、删旧参数、置`Completed`后删marker）注入崩溃，以及恢复中再次崩溃，验证`saves/`与启动参数100%无损且回收站失败不会留下可误启动的旧壳；
  - **人工解锁与旧启动器遗留测试**：`RecoveryBlocked`人工解锁后目录已迁入`.rdi-recovery/<txId>/`，随后再次安装同一目标版本验证`remove_leftovers`绝不删除现场；模拟旧启动器崩溃遗留`.replaced-*`升级新版启动器验证默认保留；
  - `running_games.json`读取失败/未知schema（验证不覆写原件且暂停破坏性操作）与WAL日志损坏无法解析`version_id`（验证全局冻结破坏性操作与`remove_leftovers`）；
  - 同版本修复运行期失败立即锁定版本，第10/20个Mod强杀后重启禁止启动、自动续修并通过分层最终验收且`saves/`零触碰；
  - `PackMutationLease`与`BlockedVersions`并发互斥覆盖全部7类入口（含`pack_options::save()`并发保存测试）。

### 7.3 端到端与UI验收（仅针对本地Master，不触碰生产rdi6）

1. 本地Master分别验证常规小更新、合法空客户端包、含官方预置`saves/`+混合`journeymap/`+光影`*.zip.txt`+`11MiB`大JSON的复合更新包；
2. 验收`slint-ui` MCP（`cargo preview-run`）弹窗估算文案、互斥勾选、更新角标、`RecoveryBlocked`提示条与`app.rs`进服自动续接撤销/触发全路径；
3. 使用`cargo-zigbuild`验证macOS与Linux交叉编译通过。

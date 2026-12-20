# 整合包增量更新与旧版资源复用实施计划 v2.1

2026-12-20 · **v2.1定稿版（已封闭二轮评审全部3个P0、6个P1及协议/空包/测试边界细节）** · 演进自v1（`f9c4eea6`）与v2（`bba61605`） · 涵盖`common`、`server/master`、`client/launcher`

---

## 1. 目标、已确认决策与v2→v2.1核心修正

### 1.1 已确认架构决策

1. **路线A确定**：保留`mc/versions/{modpackId}_{verName}`目录命名约定，与[local_packs.rs](../client/launcher/src/local_packs.rs)、[play/room.rs](../client/launcher/src/play/room.rs)、[rdipack2.rs](../client/launcher/src/rdipack2.rs)及`data.db`完全兼容。
2. **兼容边界**：兼容首次及择优整包下载，不兼容老启动器（强制更新最新版）；仅改造`common`、`server/master`与Rust Slint启动器（`client/launcher`）。
3. **冲突配置策略**：受控玩法配置三方冲突时以新版为准并备份玩家旧版至`.rdi/update-backups/{oldVer}/`；个人偏好文件（`options.txt`、光影`*.zip.txt`、JEI/EMI/渲染设置等）保留玩家版。
4. **分阶段放行纪律**：先交付阶段1（协议与共享锁）、阶段2（纯只读复用增量下载）与阶段3（并存模式迁移）；**阶段4（替换旧版与回收）仅在全部WAL/修复故障注入验收通过后开放**。

### 1.2 v2→v2.1核心修正总览

| 编号 | v2遗留问题 | v2.1定稿修正 |
|---|---|---|
| **P0-1** | 跨版本`ReplaceOld`允许`target_dir`存在并在提交后永久删除`replaced_dir`，会抹掉目标版本已有存档 | 跨版本安装/并存/替换**一律要求`target_dir`不存在**（提交前复核），目标已存在则拒绝覆盖或转入独立修复；**彻底移除跨版本WAL的`replaced_dir`分支**；UI/MCP均禁止“不迁移数据+自动回收旧版”；阶段2/3不沿用旧`commit()`的`remove_tree` |
| **P0-2** | `PostCommit`重放会在删除旧参数或marker后失效；`RecoveryBlocked`缺后续恢复闭环；`play/mod.rs:354`读失败静默返回空列表 | `Prepared`阶段即持久化`launchOptionsSnapshot`；`PostCommit`记录逐项完成标记并引入`Completed`终态（先置`Completed`再删marker）；未决/阻塞/损坏事务持续锁住相关版本且禁用`remove_leftovers`；定义`RecoveryBlocked`重试与人工解锁流程；事务恢复直接读取`recovery::read()`的`Result`，失败即暂挂不推定无活游戏 |
| **P0-3** | `Approximate`基线仍允许自动回收旧版；`.rdipack2`导出/导入未剥离他机`.rdi/installed-manifest.json` | 建立严格三档权限矩阵：**仅本机可信完整的`Exact`允许自动回收旧版**，`Approximate`（保守迁移）与`Missing`（白名单迁移）一律禁止自动回收；`.rdipack2`导入与导出双端剥离`.rdi/installed-manifest.json` |
| **P1-1** | 8～16MiB可压缩真实文件（如11.98MiB `world-gen.json`）被8MiB批次上限卡死；两份8MiB文件Tar+Zstd后可略超16MiB缓冲 | 普通批次上限8MiB，**`8MiB < size <= 16MiB`可压缩文件允许单文件独立成批**；服务端Delta打包超4MiB内存阈值自动溢出到临时文件（响应后清理），并限制去重前原始请求体与条数 |
| **P1-2** | 漏查`<data>/dlc`中的完整客户端归档缓存（8.1a本可0下载却下7.47MiB）；`FromDlc`弱化了摘要校验 | Phase 2发起网络前**优先检查`<data>/dlc`的`clientArchiveSha1`整包缓存**，命中则0下载按需提取；所有`FromDlc`强制复用[content_store.rs](../client/launcher/src/content_store.rs#L300)完整SHA-1校验 |
| **P1-3** | `revision`漏了`mods`/`clientExtras`，且[KotlinModMigration.kt:24](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/KotlinModMigration.kt#L24)改Mod保留`version.time` | 保留`manifestRevision`，新增覆盖全部安装内容的`installRevision`（含`manifestRevision`+规范化`mods`+`clientExtras`），全链路绑定同一版本快照 |
| **P1-4** | `journeymap/`、`xaero/`含官方预置文件时，整体`rename`撞目录失败 | 仅**目标在staging完全不存在**的纯玩家目录（及逐个不冲突世界目录`saves/<world>`）走整体`rename`；混合目录采用逐项迁移/独立复制 |
| **P1-5** | 同版本原地修复缺少中断恢复，断电可能残留混装两套Mod仍允许启动 | 新增持久化修复日志`repair-{txId}.json`，修复未完成前持续阻止启动，重启自动续修并在提交前对全部目标文件做最终摘要一致性校验 |
| **P1-6** | `RequestError`默认HTTP 200且[download.rs:195](../client/launcher/src/download.rs#L195)会重试429并在[L576](../client/launcher/src/download.rs#L576)删临时文件回退单连接 | 明确按受理响应区间预扣计费；配额不足返回**HTTP `403` + `X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`**，`download.rs`识别为不可重试致命错误，立即中止分段与单连接回退 |
| **细节收口** | 空客户端包语义、仅mtime失效LRU、四来源路径争用、`Missing`基线顺序、自动进服绑定弱、`modpackServiceTest`筛选与大JSON测试 | 明确空包/非空/缺包三态；rebuild/delete主动失效缓存；物化前四来源统一路径冲突校验；`Missing`白名单分支优先；自动进服绑定`run_id+账号会话+房间+版本`；新测试纳入[build.gradle.kts:130](../server/master/build.gradle.kts#L130)；拆分Jar整包回退与大JSON单批测试 |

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

1. **合法空客户端包三态语义**（对齐[ModpackServiceArchiveTest.kt:168](../server/master/src/test/kotlin/calebxzhou/rdi/master/service/ModpackServiceArchiveTest.kt#L168)）：
   - **合法空客户端包**：`manifest.files.isEmpty()`、`clientArchiveSize == 0L`、`clientArchiveSha1 == null`。磁盘不存在`clientPackFile`完全正常；客户端跳过客户端归档下载，仅物化`version.mods`与`clientExtras`并照常执行个人数据迁移。
   - **正常非空客户端包**：`manifest.files.isNotEmpty()`、`clientArchiveSize > 0L`、`clientArchiveSha1 != null`。
   - **异常缺包**：`manifest.files.isNotEmpty()`但服务端`clientPackFile`缺失 → 服务端返回明确错误，提示管理员/作者重建版本。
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

1. **扩展`ModpackFileManifest`**（[ModpackFileManifest.kt](../common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackFileManifest.kt)）：
   ```kotlin
   @Serializable
   data class ModpackFileManifest(
       val modpackId: String,
       val version: String,
       val files: List<Entry>,
       /** 仅覆盖客户端/完整文件清单与归档内容的确定性SHA-1。 */
       val revision: String? = null,
       /** 仅client清单填充：合法空包为0，非空包为clientPackFile.length()。 */
       val clientArchiveSize: Long? = null,
       /** 仅client清单填充：合法空包为null，非空包为clientPackFile.sha1。 */
       val clientArchiveSha1: String? = null,
   )
   ```
   - `revision`计算覆盖：域前缀`"RDI-PACK-MANIFEST-V2\0"` + `modpackId` + `version` + `(clientArchiveSize ?: -1)` + `clientArchiveSha1.orEmpty()` + 按`path`字典序排列的全部`"$path\u0000$size\u0000$sha1\u0000${side?.name.orEmpty()}\n"`。
   - **完整安装修订标识`installRevision`**（新增共享纯函数于`common/model`，Rust端镜像实现并由测试向量对齐）：
     - 覆盖域前缀`"RDI-PACK-INSTALL-V1\0"` + `manifestRevision` + 按`(platform, projectId, fileId, hash, slug)`规范序排列的全部`client_installable(version.mods)`字段 + 按`(path, platform, type, projectId, fileId, hash)`规范序排列的全部`version.clientExtras`字段，输出40位小写SHA-1。
     - 即便[KotlinModMigration.kt:24](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/KotlinModMigration.kt#L24)修改`mods`而保持`version.time`不变，`installRevision`也会确定性变化。
   - [ModpackManifestService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt)读取旧版JSON若缺少`revision`或（对client清单）缺少`clientArchiveSize`时，在版本锁内懒刷新并原子重写。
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
  - **`GET`正常响应**：按本次**服务端受理的响应区间长度`count`**预扣`DownloadQuotaService.reserve(uid, count)`；网络中途断流不事后退款（单段上限1MiB，与受理出站语义一致）。
- **配额不足不可重试错误契约**：
  - `DownloadQuotaService.reserve`配额不足时抛出专用异常`DownloadQuotaExceededException(remainingBytes, message)`；
  - 在[RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt#L315)的`StatusPages`为该异常统一返回 **HTTP `403 Forbidden`** + 响应头 **`X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`** + 标准JSON错误体（含中文提示）；
  - 同步改造现有`GET /modpack/{modpackId}/version/{verName}/client`接入`RangeFileResponse`并新增`HEAD .../client`（合法空包时`GET/HEAD .../client`返回404，客户端先看清单`clientArchiveSize == 0`不请求此端点）。
  - 客户端[download.rs](../client/launcher/src/download.rs#L190)在HTTP `429`重试分支之前新增致命错误拦截：检测到`X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`立即返回`FatalError`，**直接中止当前分段与并发组，禁止分段重试、禁止删临时文件回退单连接、禁止外层5次重试**。

### 3.4 新增增量路由（`ModpackRoute.kt`）

1. **`HEAD /modpack/{modpackId}/version/{verName}/client/blob/{sha1}`** 与 **`GET .../client/blob/{sha1}`**：
   - 校验`status == OK`与40位小写hex`sha1`；查内存索引`bySha1[sha1]`，未命中返回`404`；
   - `ModpackClientBlobStore.resolveOrMaterialize`获取文件；返回`Content-Type: application/octet-stream`、`ETag: "\"$sha1\""`、`Cache-Control: private, max-age=31536000, immutable`；走3.3节`HEAD`/Range/配额逻辑。
2. **`POST /modpack/{modpackId}/version/{verName}/client/delta`**：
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
- `mutating_packs: HashMap<String, MutationKind>`（`Install` / `Upgrade` / `Repair` / `Remove` / `ContentInstall` / `SaveDownload` / `SaveImport` / `RdiPack2`）
- `blocked_versions: HashMap<String, String>`（未决/受损/需人工确认的WAL或修复事务持续占用，值为原因描述，**即使启动恢复结束释放了临时锁也继续阻止一切操作**，直到恢复成功或人工解除）
- `leftover_cleanup_frozen: bool`（当`versions/.rdi-tx/`存在无法读取/损坏日志或`running_games.json`读取失败时置`true`，全局禁止`remove_leftovers`删除任何临时目录）

`Sessions::reserve_pack_mutation(&self, version_ids: &[&str], kind: MutationKind) -> Result<PackMutationLease>`在同一把锁内原子检查所有涉及版本无`alive() || restarting`、不在`mutating_packs`、不在`blocked_versions`后一次性登记，并在`admit_kind`与`restart`入口严格拦截。接入全部6类入口：游戏启停重启、安装/更新/修复/回收、房间存档下载、存档导入标记准备与上传、内容页自装Mod/材质/光影、`.rdipack2`导入导出。

### 4.2 基线可信度分级与三档权限矩阵（解决P0-3）

| 基线级别 | 来源条件 | 本地资源复用 | 个人数据迁移 | 自动回收旧版（`ReplaceOld`） |
|---|---|---|---|---|
| **`Exact`** | 本机安装/升级/完整修复生成且校验通过的`.rdi/installed-manifest.json`（含`manifestRevision`与`installRevision`） | 允许 | 完整两阶段三方合并迁移 | **允许**（需额外满足：目标目录不存在、无活跃`MarkingRecord`、`migrate_user_data == true`、阶段4验收放行） |
| **`Approximate`** | 无本地可信基线，但从服务端拉取到旧版本清单与`mods`/`clientExtras`（含从`.rdipack2`导入的包） | 允许 | **保守迁移**：官方二进制按目标恢复；`OfficialManagedConfig`中疑似玩家改过或官删文件均优先保留/备份；未知非官方`mods/*.jar`仅在明确不冲突且用户勾选时按记录迁移，不破坏性清理旧目录 | **禁止**（强制降级为保留旧版并存） |
| **`Missing`** | 无本地基线且服务端查不到旧版本 | 允许 | **严格白名单迁移**（先于一切普通旧目录遍历执行，见4.4） | **禁止**（强制降级为保留旧版并存） |

**`.rdipack2`双端基线剥离**：
- 导出（[rdipack2.rs](../client/launcher/src/rdipack2.rs)）：`excluded()`排除`.rdi/installed-manifest.json`、`.rdi/update-backups`、`.rdi/installing`、`.rdi/repair-*`、`.rdi/tx-commit.marker`、`rdi-save-import-staging`；
- 导入（[rdipack2.rs](../client/launcher/src/rdipack2.rs)）：显式忽略归档内任何`.rdi/installed-manifest.json`（防旧版或手打归档注入伪造基线）；导入完成的包默认视为无本地可信基线，仅当后续完成一次与服务端清单逐文件摘要校验一致的修复/登记后才可晋升为`Exact`。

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
3. **四来源统一最终目标路径冲突校验（硬门禁，物化前必执行）**：
   - 汇总全部最终计划输出路径：`clientFiles`决策输出 + `version.mods`目标路径 + `version.clientExtras`目标路径 + 迁移的用户文件/自装内容；
   - 按Windows大小写不敏感键校验**零重复路径、零文件/目录前缀冲突、零写入`.rdi/`受管文件**；若自装内容与新版官方文件撞路径，优先以新版官方为准并将玩家自装项记为冲突跳过（或备份）并从新版`.rdi/content-installations.json`剔除，确保记录与磁盘一致。

#### Phase 2：来源决策（`resolve_sources`）
仅对Phase 1锁定的`NeedOfficial(p, N)`条目寻找字节来源：
1. **先查整包缓存**：若`new_manifest.clientArchiveSha1`命中`<data>/dlc/{sha1}.sha1`且经`content_store`校验SHA-1通过 → 全部`NeedOfficial`直接本地整包按需提取（0网络下载）；
2. **逐条查`<data>/dlc/{N.sha1}.sha1`**：命中且**经`content_store`完整校验SHA-1通过** → `FromDlc`（`OfficialImmutableBinary`硬链接，其余独立拷贝）；
3. **查旧目录同路径`D`及同SHA-1重命名`D'`**：先比`size`再并行算SHA-1，命中则`FromOldDir`；
4. **分流打包与90%择优**：缺失唯一`sha1`按2.2节划分`blob_downloads`与`delta_batches`（8MiB普通批+8～16MiB单文件批），对比`est_delta`与`clientArchiveSize * 0.90`，超阈值则切换整包下载并照常完成Phase 1的全部数据迁移。

### 4.5 持久化WAL事务状态机与崩溃恢复（`tx.rs`，解决P0-1 & P0-2）

#### 目标目录保护（阶段2、3、4统一强制）
- **跨版本安装/并存/替换一律要求`target_dir`不存在**（`symlink_metadata(&target_dir)`必须为`NotFound`）。如果`target_dir`已存在（无论是否有`mods/`），拒绝覆盖，提示用户检查残缺目录或走同版本修复；
- **彻底移除跨版本WAL中的`replaced_dir`分支**！

#### 持久化WAL文件结构（`versions/.rdi-tx/tx-{txId}.json`，写`.tmp`+`sync_all()`+原子`rename`）
包含：`schemaVersion`、`txId`（UUIDv7）、`installRevision`、`oldVersionId`、`newVersionId`、`oldDir`、`stagingDir`、`targetDir`、**`launchOptionsSnapshot: Option<pack_options::Record>`**（`Prepared`阶段即从`data.db`捕获并落盘）、完整`moves: Vec<MoveOp>`、主状态`phase`、`postCommit`分步完成位图（`launchOptionsCloned`、`oldDirTrashed`、`oldLaunchOptionsDeleted`、`commitMarkerRemoved`）与`blockedReason`。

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
         │          (b) 若 !oldDirTrashed：若 oldDir 存在则尝试 trash::delete(oldDir)；
         │              成功或已不存在 -> 持久化 oldDirTrashed=true；
         │              回收站失败 -> 记录告警，保留 oldDir 空壳与旧启动参数，跳至(d)
         │          (c) 若 oldDirTrashed && !oldLaunchOptionsDeleted：删除 data.db 中
         │              oldVersionId 启动参数 -> 持久化 oldLaunchOptionsDeleted=true
         │          (d) 持久化 phase=Completed 并 sync_all()
         ▼
[5. Completed] ── 删除 target_dir/.rdi/tx-commit.marker -> 删除 tx-{txId}.json
```

#### 启动崩溃恢复与`RecoveryBlocked`闭环
1. **调用顺序**：`startup::lock_instance()`之后、任何`local_packs::load`/`remove_leftovers`/新安装之前。
2. **可靠活游戏核查**：直接调用`play::recovery::read(&recovery::path())`读取`Result<Vec<Entry>>`（**不复用[play/mod.rs:354](../client/launcher/src/play/mod.rs#L354)吞错返回空列表的逻辑**）：
   - 若读取失败 → 置`leftover_cleanup_frozen = true`，把所有未决事务涉及版本登记入`blocked_versions`，拒绝自动恢复并提示用户先确认游戏退出；
   - 若读取成功且事务涉及的`oldVersionId`/`newVersionId`仍有存活Java进程 → 暂挂该事务并登记`blocked_versions`。
3. **损坏事务日志保护**：扫描`versions/.rdi-tx/`时若任一日志无法读取或JSON损坏 → 置`leftover_cleanup_frozen = true`，禁止`remove_leftovers`清理任何`.installing-*`/`.replaced-*`/`.repair-*`，在启动器顶部警示人工检查。
4. **按`phase`+磁盘实态恢复（可容忍恢复期间再次崩溃）**：
   - `Prepared`：删除`staging_dir`与事务日志；
   - `MovingUserData` / `RollingBack`：倒序遍历预设完整`moves`，核对`(old/rel, staging/rel)`实态（仅目标存在则迁回；仅源存在则跳过；两端同存/同缺或`rename`失败 → 置`RecoveryBlocked`并登记`blocked_versions`，**禁止任何自动清理**）；全部迁回后删除`staging_dir`与日志；
   - `SwappingTarget`：检查`target_dir/.rdi/tx-commit.marker == txId`；匹配则推进至`PostCommit`继续幂等收尾，否则转`RollingBack`；
   - `PostCommit`：严格按位图跳过已完成子步，继续剩余步骤直到`Completed`；
   - `Completed`：幂等删除残留`target_dir/.rdi/tx-commit.marker`与`tx-{txId}.json`。
5. **`RecoveryBlocked`恢复操作**：UI顶部横幅与整合包卡片持久显示原因与目录路径，提供两个显式操作：
   - **`重试恢复`**：重新核查活游戏与磁盘两端实态，再次执行回滚或`PostCommit`；成功后自动解除`blocked_versions`；
   - **`打开目录人工核对` + `确认已保住存档，解除锁定`（二次确认）**：将事务日志归档至`versions/.rdi-tx/resolved/`并解除`blocked_versions`（不自动删除`staging_dir`，由用户核对后自行清理）。

### 4.6 同版本持久化原地修复（`repair.rs`，解决P1-5）

针对`old_version_id == new_version_id`的“修复/重新下载”，独立于目录swap运行，全程不触碰`saves/`：

1. 持有`PackMutationLease(&[version_id], Repair)`，按4.4节算出与目标`installRevision`不一致/缺失/损坏的官方文件与平台Mod列表；
2. 在`<version_dir>/.rdi/repair-{txId}/`下载/复用到位并**全部先通过SHA-1校验**；
3. 持久化修复日志`versions/.rdi-tx/repair-{txId}.json`（含`versionId`、`targetInstallRevision`、完整目标官方文件摘要清单、待替换项列表、待备份移除列表、`phase: Preparing | Applying | Verifying | Completed`）；
4. `Applying`：逐文件执行同目录临时文件原子替换（`copy/link to <target>.rdi-tmp -> rename`），待移除且用户改过的配置先备份到`.rdi/update-backups/`再删；每批推进日志进度；
5. `Verifying`：**对本次版本全部官方文件与平台Mod执行最终摘要一致性校验**（确保绝不混装两套Mod）；
6. 全部通过后原子更新`.rdi/installed-manifest.json`，置`phase = Completed`，清理`.rdi/repair-{txId}/`与修复日志。
7. **断电/崩溃恢复**：启动恢复发现未完成的`repair-{txId}.json`时，立即将`version_id`登记入`blocked_versions`（**严禁启动混装状态的整合包**），并引导/自动触发续修直至`Verifying`全部通过！

---

## 5. UI交互、自动续接进服与MCP契约

- **升级弹窗**（[install_dialog.slint](../client/launcher/ui/components/install_dialog.slint)、[app.slint](../client/launcher/ui/app.slint)）：
  - 异步估算并诚实展示`预计需下载约XX MB（估算，复用本地约XXX MB）`；触发整包缓存命中显示`已命中本地整包缓存，无需下载`；触发90%整包回退提示`改动较大将整包下载，个人数据仍会自动保留`。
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
| **阶段1：协议、修订标识、Range计费与共享锁** | `ModpackFileManifest`（`revision`/`clientArchiveSize`/`clientArchiveSha1`与合法空包语义）、`installRevision`共享纯函数与双端测试向量、`ModpackClientDeltaRequest`、`BriefVo.latestVersion`、`TarZstArchiveWriter`流输出、`RangeFileResponse`（含`HEAD`/单字节免扣/`416`、`DownloadQuotaExceededException`返回HTTP `403`+`DOWNLOAD_QUOTA_EXCEEDED`）、清单LRU缓存+主动失效、`download.rs`致命配额中断、`PackMutationLease`+`BlockedVersions`覆盖全部6类入口、`manifest.rs`+`policy.rs` | `modpackServiceTest`（已将新增测试类加入[build.gradle.kts:130](../server/master/build.gradle.kts#L130)）与`cargo test`全绿 |
| **阶段2：服务端CAS与客户端增量下载（纯只读复用）** | `ModpackClientBlobStore`（构建单趟入库、历史懒补齐、命中`touch`、`ActiveBlobWriterGuard`）、`GET/HEAD .../client/blob/{sha1}`、`POST .../client/delta`（8MiB普通批+8～16MiB单文件批、超4MiB溢出临时文件、去重前限额）；客户端Phase 2来源决策（`dlc`整包缓存优先、`FromDlc`强制SHA-1校验、90%择优回退、整包大文件`adopt`入`dlc`、目标目录存在保护、写入`.rdi/installed-manifest.json`） | 旧版本目录全程0写入；实测小更新省流量>90%、整包缓存命中0下载、大改动自动回退整包 |
| **阶段3：两阶段三方合并与“并存模式”迁移** | `diff.rs`完整两阶段引擎（三档基线权限矩阵、`Missing`白名单分支优先、世界目录原子保留与官方预置改名、官方二进制强修、`Preserve`高于官删、官删用户改过配置备份、保留历史`.rdi/update-backups`、自装Mod去重、四来源统一路径冲突总检、跳过`MarkingRecord`副本）；`pack_options::clone_options`；`.rdipack2`双端剥离基线；并存模式数据复制交付 | 全部三方合并单测通过；旧目录字节级零改动 |
| **阶段4：WAL事务、崩溃恢复、同版本原地修复与旧版回收** | `tx.rs`持久化WAL状态机（无`replaced_dir`、`Prepared`存`launchOptionsSnapshot`、混合目录禁止整体`rename`、`PostCommit`位图+`Completed`终态、`RecoveryBlocked`重试与人工解锁、`running_games.json`严检与损坏日志冻结清理）；`repair.rs`持久化同版本原地修复与最终摘要一致性校验 | **全部故障注入测试（每步`rename`前后强杀、恢复中二次崩溃、恢复占用阻塞、运行记录损坏、修复断电续修）100%通过后方开放替换旧版功能** |
| **阶段5：UI、MCP、自动续接进服、只读GC与总验收** | `InstallPackDialog`增量视图与诚实估算、“我的整合包”更新角标、`app.rs`完整生命周期`PendingRoomEnter`、MCP安全默认值、`ModpackBlobGcService`只读容量报告上线；`slint-ui` MCP与`cargo-zigbuild`三平台构建验收 | 本地Master端到端实测+UI截图验收+三平台构建通过 |

---

## 7. 测试与验收清单

### 7.1 服务端测试（`server/master`执行`.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin`，新测试类全部显式加入[build.gradle.kts:130](../server/master/build.gradle.kts#L130)）

- **清单、空包与缓存**：`manifestRevision`/`installRevision`确定性（含改Mod不改`version.time`时`installRevision`必变）；合法空客户端包（`files=[]`、`clientArchiveSize=0`、`clientArchiveSha1=null`）与异常缺包区分；`rebuild`/删除后LRU缓存主动失效（不依赖`mtime`）。
- **Range与配额**：`HEAD`免扣、`bytes=0-0`探测免扣、64段`1MiB`并发Range总扣精确`64MiB`、越界Range返回`416`免扣；配额不足在`/client`、`/client/blob/{sha1}`、`/client/delta`均返回HTTP `403`+`X-RDI-Error-Code: DOWNLOAD_QUOTA_EXCEEDED`。
- **Delta与CAS**：8～16MiB单文件独立请求成功；两份8MiB难压缩文件触发溢出临时文件并成功返回精确`Content-Length`与`application/zstd`且结束后临时文件已删；超过去重前8000条或512KiB请求体拒绝；历史版本并发懒补齐无损坏；只读GC准确汇报活跃/孤立统计且`BUILDING`期跳过。

### 7.2 客户端测试（`client/launcher`执行`cargo test`）

- **两阶段三方合并与三档基线**：
  - 官方Jar损坏强制恢复；官删玩家改过配置备份后删；官删`options.txt`/光影`*.zip.txt`仍保留且独立拷贝不硬链接；官方未改+玩家改配置+他处有官方原文件仍保留玩家改动；连续升级保留历史`.rdi/update-backups/`；
  - 官方预置`saves/<world>`同名冲突保留玩家原名并改名安装官方世界；官方删除旧预置世界仍保留玩家世界；混合`journeymap/`/`xaero/`走逐项复制不进整体`moves`；
  - `Exact`允许`ReplaceOld`，`Approximate`与`Missing`强制禁止`ReplaceOld`；`Missing`白名单先于未知Mod且`.rdi/content-installations.json`与磁盘一致；`.rdipack2`导入/导出均剥离`.rdi/installed-manifest.json`；
  - 四来源目标路径冲突统一校验；存在`MarkingRecord`的旧版禁止替换且并存复制跳过标记副本。
- **下载决策、缓存命中与配额中断**：
  - `<data>/dlc`存在`clientArchiveSha1`完整整包缓存 → 0下载按需提取；`FromDlc`缓存被篡改时被SHA-1校验拦截重下；
  - **两类独立真实场景夹具**：(1) 不可压缩大Jar/ZIP变动（模拟`3.5→3.6`）触发90%整包回退且照常完成迁移；(2) `8~16MiB`大JSON（模拟`11.98MiB world-gen.json`）单文件独立成批走`POST .../client/delta`；
  - 模拟服务端返回HTTP `403`+`DOWNLOAD_QUOTA_EXCEEDED` → 验证`download.rs`立即中止，零分段重试、零单连接回退。
- **WAL故障注入、同版本续修与并发门禁**：
  - 目标目录已存在（含无`mods/`残缺目录）→ 跨版本安装/并存/替换一律拒绝覆盖；
  - 在`Prepared`、每次`rename`前后、`SwappingTarget`前后、`PostCommit`每步（含删旧参数后、置`Completed`后删marker后）注入强杀，以及恢复中再次强杀，验证`saves/`与启动参数100%无损且终态收敛；
  - `running_games.json`读取失败或事务日志损坏 → 冻结`remove_leftovers`并持续锁定涉及版本；`RecoveryBlocked`支持重试与人工解锁；
  - 同版本修复替换第10/20个Mod时强杀 → 重启禁止启动该版本、自动续修并验收全部目标摘要一致、`saves/`零触碰；
  - `PackMutationLease`与`BlockedVersions`并发互斥覆盖全部6类入口。

### 7.3 端到端与UI验收（仅针对本地Master，不触碰生产rdi6）

1. 本地Master分别验证常规小更新、合法空客户端包、含官方预置`saves/`+混合`journeymap/`+光影`*.zip.txt`+`11MiB`大JSON的复合更新包；
2. 验收`slint-ui` MCP（`cargo preview-run`）弹窗估算文案、互斥勾选、更新角标、`RecoveryBlocked`提示条与`app.rs`进服自动续接撤销/触发全路径；
3. 使用`cargo-zigbuild`验证macOS与Linux交叉编译通过。

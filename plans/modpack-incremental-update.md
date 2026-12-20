# 整合包增量更新与旧版资源复用实施计划

2026-12-20 · **正式实施计划（路线A：保留`{modpackId}_{verName}`目录+三方清单原子升级迁移）** · 涵盖`common`、`server/master`、`client/launcher`

---

## 1. 背景、目标与已确认决策

### 1.1 现状问题

当前整合包体系中，平台匹配的Mod（`version.mods`）与资源包/光影包（`version.clientExtras`）已经通过启动器`<data>/dlc`内容寻址缓存实现去重与硬链接复用，但仍存在两大痛点：

1. **客户端整包重复下载**：[pack_install/mod.rs](../client/launcher/src/pack_install/mod.rs)每次安装新版本都拉取完整归档`GET /modpack/{id}/version/{ver}/client`（`{ver}-client.tar.zst`）。包内的大量`config/`、脚本、结构NBT及未匹配到平台的私有/内嵌`mods/*.jar`只要改动任意1个文件，整包SHA-1即变化，玩家必须重新全量下载并全额扣除每日4GB下载配额（[DownloadQuotaService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/DownloadQuotaService.kt)）。
2. **旧版数据只能手动迁移**：本地目录`mc/versions/{modpackId}_{verName}`同时承担“整合包版本文件”与Minecraft `--gameDir`角色，启动参数（`data.db`中的`modpack_launch_options`）也以`{modpackId}_{verName}`为主键。更新版本会创建全新空目录，玩家的`options.txt`、单人存档`saves/`、小地图数据（`xaero/`、`journeymap/`等）、截图、投影蓝图、自装材质/光影/客户端Mod与启动参数无法自动延续，且缺少官方基线清单区分“旧版已删除的废弃官方文件”与“玩家个人文件”。

同时，服务端[ModpackManifestService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt)已经在每次构建时生成并暴露了`GET /modpack/{modpackId}/version/{verName}/manifest/client`（包含每个文件的`path`、`size`、`sha1`），可直接作为增量更新与三方比对的基础设施。

### 1.2 已确认设计决策

| 决策项 | 确认结论 | 影响范围 |
|---|---|---|
| **本地目录模型** | **路线A**：保留`mc/versions/{modpackId}_{verName}`目录约定，引入三方清单合并引擎与原子升级/数据迁移流程；默认“替换旧版本（自动迁移个人数据并移入回收站清理旧版）”，同时允许“保留旧版本并存”以支持同时游玩不同版本房间 | 与[local_packs.rs](../client/launcher/src/local_packs.rs)、[play/room.rs](../client/launcher/src/play/room.rs)、[rdipack2.rs](../client/launcher/src/rdipack2.rs)、`data.db`完全兼容 |
| **兼容策略** | **兼容首次整包下载，不兼容老启动器**（启动器采用强制更新至最新版机制）；仅维护Rust Slint启动器（`client/launcher`），不修改已退役方向的`client/ui` | 服务端保留`{ver}-client.tar.zst`供首次全新安装（及缺失率过高时回退）使用；无需为老启动器维护额外兼容分支 |
| **配置冲突策略** | 普通`config/`等受控文件若作者与玩家同时修改，**默认以新版为准，并将玩家旧版备份至`.rdi/update-backups/{oldVer}/`**；`options.txt`与已知纯客户端偏好文件默认保留玩家版 | 兼顾整合包玩法正确性与玩家数据可找回性 |

### 1.3 设计原则与边界

- **正确性与数据安全优先**：升级过程在临时目录组装校验，替换旧版移动大型玩家目录时采用事务日志+逆序回滚，中断或崩溃绝不损坏旧版或丢失玩家存档。
- **硬链接与可写文件严格隔离**：不可变二进制资产（`mods/*.jar`、`resourcepacks/*`、`shaderpacks/*`等）可与`<data>/dlc`硬链接实现零拷贝零重复占位；可写文件（`config/*`、`defaultconfigs/*`、`kubejs/*`、`scripts/*`、`options.txt`等）**严禁与`dlc`或旧版本共享硬链接**，防止游戏运行时改写污染缓存或串改旧版本。
- **用户术语友好**：界面面向Minecraft玩家表述（如“增量更新”、“复用本地文件”、“保留存档与设置”），不暴露CAS、Blob、Tar等底层实现术语。

---

## 2. 总体架构

```text
                        ┌─────────────────────────────────────────────┐
                        │               server/master                 │
                        │                                             │
                        │  ModpackBuildService                        │
                        │    ├─ buildClientPack -> {ver}-client.tar.zst
                        │    ├─ ModpackManifestService -> manifest-client.json
                        │    └─ ModpackClientBlobStore -> .blobs/aa/<sha1>
                        │                                             │
                        │  HTTP API:                                  │
                        │    GET  .../manifest/client   (现有, JSON+Zstd)
                        │    GET  .../client/blob/{sha1} (大文件Range/单拉)
                        │    POST .../client/delta       (小文件批量tar.zst)
                        │    GET  .../client             (首次整包回退)
                        └──────────────────────┬──────────────────────┘
                                               │
                        ┌──────────────────────▼──────────────────────┐
                        │           client/launcher (Rust)            │
                        │                                             │
                        │  1. 拉取新版 manifest-client.json + mods/extras
                        │  2. 扫描本地旧版目录 + 基线清单 (本地或服务端回退)
                        │  3. 三方比对 diff.rs -> 生成确定性 UpdatePlan
                        │       ├─ 本地复用: <data>/dlc -> 旧版同路径 -> 旧版同SHA-1
                        │       ├─ 缺失>=80%且无旧版 -> 回退整包下载 + 大文件adopt进dlc
                        │       └─ 增量下载: >=256KiB走blob/{sha1}进dlc
                        │                    <256KiB分批走POST .../client/delta
                        │  4. 在 .installing-{new}-{run} 组装新版 + 同步mods/extras
                        │  5. 迁移个人数据/自装内容/冲突备份/启动参数(data.db)
                        │  6. 持COMMIT锁事务提交 (替换模式rename移入saves -> 原子落位 -> 回收旧版)
                        └─────────────────────────────────────────────┘
```

---

## 3. 服务端设计与接口契约（`common` + `server/master`）

### 3.1 共享模型变更（`common/model`）

遵循`AGENTS.md`先改`common`、新建包使用`calebxzau.*`的规则：

1. **新增增量下载请求DTO**：`common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackClientDelta.kt`
   ```kotlin
   package calebxzau.rdi.common.model

   import kotlinx.serialization.Serializable

   @Serializable
   data class ModpackClientDeltaRequest(
       val sha1s: List<String>,
   )
   ```
   > **为什么请求和打包均按`sha1`而非`path`？**
   > 真实整合包中大量不同路径的配置文件内容完全相同（如多个生物刷新配置共用同一SHA-1）。按去重后的`sha1`请求并在返回的`tar.zst`中直接以40位小写hex`sha1`作为条目名：
   > - 同内容多路径仅传输1次，客户端解包后按`manifest-client.json`映射到全部目标路径；
   > - 条目名恒为40字节纯ASCII，彻底消除PAX长文件名头、Windows大小写冲突与路径穿越风险。

2. **扩展`Modpack.BriefVo`**（[Modpack.kt](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/Modpack.kt)）：
   - 增加可空默认字段`val latestVersion: String? = null`（由[ModpackQueryService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackQueryService.kt)填入该整合包最后一个`status == Modpack.Status.OK`的版本名）。
   - 用途：启动器“我的整合包”列表原本就会批量调用`POST /modpack/infos`，无需新增接口即可直接检测并展示“有新版本可更新”角标。

### 3.2 服务端CAS Blob存储（`ModpackClientBlobStore`）

新增文件：`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackClientBlobStore.kt`（与现有`ModpackManifestService`同包，可直接复用`internal`扩展与锁）。

#### 存储布局
```text
<MODPACK_DATA_DIR>/
├── <modpackId>/
│   ├── <ver>.tar.zst
│   ├── <ver>-client.tar.zst          # 保留，供首次整包下载与懒重建blob
│   ├── <ver>-manifest-client.json
│   └── <ver>-manifest-full.json
├── .blobs/                           # 全局内容寻址Blob池（不可变raw文件）
│   ├── .tmp/                         # 原子写入临时目录
│   └── <sha1[0..2]>/
│       └── <sha1>                    # 原始未压缩字节，大小与manifest.size完全一致
└── .blobs-trash/                     # GC移入的待清理孤立Blob
```

> **为什么统一raw存储？**
> - 大文件（`.jar`/`.zip`/`.png`/`.ogg`）本身已压缩，直存raw即可直接用Ktor `call.respondFile(file)`实现零拷贝与HTTP `Range`断点续传；
> - 小文本文件全局去重后总盘占很小，直存raw免去双格式分支，在`POST .../client/delta`响应时用Zstd level 3统一跨文件流式压缩即可获得更高压缩率。

#### 核心行为与并发安全
1. **构建时同步入库**：在[ModpackBuildService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBuildService.kt)的`生成文件清单`之后增加步骤（或合并进清单生成阶段，单趟读取`clientPackFile`即可同时算出SHA-1并入库Blob，避免扫两遍tar.zst！）：
   - 流式遍历`version.clientPackFile`每个非目录条目；
   - 计算SHA-1的同时写入`.blobs/.tmp/{uuidv7}.tmp`；
   - 核对写入字节数`== entry.size`；若目标`.blobs/{prefix}/{sha1}`已存在且大小一致则直接删除tmp，否则`ATOMIC_MOVE`（回退`REPLACE_EXISTING`）落位；
   - 所有落位文件不可变，永不原地修改。
2. **存量历史版本懒补齐（`ensureMaterialized(version)`）**：
   - 对于上线前已构建完成、仅有`{ver}-client.tar.zst`而`.blobs/`尚未入库的历史版本，当客户端请求`blob/{sha1}`或`client/delta`发现任一所需blob缺失时，在版本级`Mutex`（key为`"{modpackId}/{verName}"`）内流式扫描一次`version.clientPackFile`将该版本全部条目批量写入`.blobs/`；
   - 若`clientPackFile`不存在，返回明确`RequestError("客户端整合包文件缺失，请重新构建该版本")`。
3. **启动与版本删除清理**：
   - 启动时清理`.blobs/.tmp/`下所有遗留临时文件；
   - [ModpackVersionService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackVersionService.kt)的`deleteVersion()`和`deleteModpack()`不直接删除`.blobs/`中的共享对象，交由GC统一回收，避免误删其他版本或其他整合包仍引用的同内容文件。

### 3.3 服务端新增HTTP路由（`ModpackRoute.kt`）

在[ModpackRoute.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackRoute.kt)的`/modpack/{modpackId}/version/{verName}`下新增两个端点（均在现有`authenticate("auth-jwt")`保护下）：

#### 1) 单文件大Blob下载：`GET /modpack/{modpackId}/version/{verName}/client/blob/{sha1}`
- **校验顺序**：
  1. `ctx.version.status == Modpack.Status.OK`，否则报错`此版本未准备好或构建失败`；
  2. 校验`sha1`为40位小写十六进制（不合规则抛`ParamError`）；
  3. 读取`ModpackManifestService.clientManifest(ctx.version)`，查找`files.firstOrNull { it.sha1 == sha1 }`；**未命中必须返回404**（严格白名单隔离，防止跨包或任意hash探测）；
  4. `ModpackClientBlobStore.resolveOrMaterialize(ctx.version, sha1, entry.size)`获取文件；
  5. `DownloadQuotaService.reserve(ctx.player._id, file.length())`（仅扣该单文件字节）；
  6. 响应头：`Content-Type: application/octet-stream`、`ETag: "\"$sha1\""`、`Cache-Control: private, max-age=31536000, immutable`、`Accept-Ranges: bytes`；调用`call.respondFile(file)`。

#### 2) 小文件批量增量打包：`POST /modpack/{modpackId}/version/{verName}/client/delta`
- **请求体**：`ModpackClientDeltaRequest`（JSON，`{"sha1s": ["..."]}`）。
- **硬限额校验（全部在读取磁盘前完成）**：
  - 请求列表去重后必须非空，且条数`<= 4000`；
  - 每条必须为40位十六进制（自动转小写）；
  - 每条必须存在于该版本`manifest-client.json`中（任一条不存在抛`RequestError`，拒绝响应）；
  - 单文件原始大小限制`<= 16 MiB`（客户端仅将`< 256 KiB`小文件走此接口，16MiB为服务端安全上限）；
  - 本批去重后所有文件原始总大小`<= 16 MiB`（客户端默认按每批原始`<= 8 MiB`或`<= 2000`条分批请求）。
- **打包与配额精确扣减流程**：
  1. 用并发`Semaphore(16)`限制同时进行Delta打包的请求数，防止突发高并发挤占内存与CPU；
  2. 确保所需blob均已在`.blobs/`落位（缺失则懒补齐）；
  3. 将去重后的`sha1`按字典序排序，用`TarArchiveOutputStream` + `ZstdOutputStream(level = 3)`写入临时缓冲（内存上限`16 MiB`或临时文件），每个tar条目路径为`<sha1>`、大小`entry.size`、`mtime = 0`（确定性打包）；
  4. 得到精确压缩后体积`compressedBytes`，调用`DownloadQuotaService.reserve(ctx.player._id, compressedBytes)`——**玩家只为真实网络字节扣配额，且配额不足时能干净返回JSON错误，不发送半截损坏流**；
  5. 响应：`Content-Type: application/zstd`（[RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt#L365-L386)中的`Compression`插件不匹配`application/zstd`，绝不会二次压缩）、精确`Content-Length`、`X-Delta-Blob-Count: <n>`。

> **注**：`common/archive`的`TarZstArchiveWriter`当前接收`File`构造（[ArchiveIO.kt](../common/archive/src/main/kotlin/calebxzhou/rdi/common/archive/ArchiveIO.kt)），可为其增加一个接受`OutputStream`（及可选`level: Int = 3`）的次构造器或工厂函数，直接复用其`addFileStreaming`逻辑。

### 3.4 服务端Blob垃圾回收（`ModpackBlobGcService`）

新增文件：`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBlobGcService.kt`，参照[UnusedModPurgeService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/UnusedModPurgeService.kt)风格：

- **触发时机**：在[RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt)启动后异步执行一次，之后每24小时执行一次。
- **并发与安全期保护**：
  1. 查询MongoDB所有`Modpack`文档；若存在任一处于`WAIT`或`BUILDING`状态的版本，跳过本轮GC（避免与正在入库的构建竞态）；
  2. 汇总全部现存`OK`版本的`clientManifestFile`（缺失时先不误删，直接记告警并跳过本轮GC），得到活集合`liveSha1s`；
  3. 遍历`.blobs/<2位前缀>/<sha1>`：仅当`sha1 !in liveSha1s`且`file.lastModified() < now - 24h`（安全缓冲期，防懒补齐竞态）时，移入`.blobs-trash/<yyyyMMdd>/<sha1>`；
  4. 清理`.blobs-trash/`中超过7天的历史目录。

---

## 4. 客户端设计与核心模块（`client/launcher`）

### 4.1 模块拆分规划

在`client/launcher/src/pack_install/`下新增4个职责单一的子模块，保持[pack_install/mod.rs](../client/launcher/src/pack_install/mod.rs)清爽可读：

| 模块 | 职责 |
|---|---|
| `pack_install/manifest.rs` | `ClientManifest`模型、`.rdi/installed-manifest.json`基线清单读写、旧版本基线服务端回退拉取、旧目录扫描与SHA-1惰性计算 |
| `pack_install/policy.rs` | 文件分类与策略规则（不可变资产/可写受控配置/客户端个人偏好/纯用户数据/运行时排除目录），集中维护并单元测试 |
| `pack_install/diff.rs` | **纯函数三方比对引擎**：输出确定性`InstallPlan`与`DiffSummary`（下载量、复用量、新增/更新/删除数、冲突数、用户数据列表） |
| `pack_install/delta.rs` | 大文件`blob/{sha1}`经`content_store`并发下载、小文件分批`POST .../client/delta`拉取与流式验签解包、首次安装整包回退与大文件`adopt`入缓存 |
| `pack_install/migrate.rs` | 用户数据迁移、冲突配置备份、自装内容（`.rdi/content-installations.json`+手动放入Mod）去重迁移、`options.txt`保护合并、`data.db`启动参数迁移、原子提交事务日志与启动崩溃恢复 |

### 4.2 本地基线记录格式（`.rdi/installed-manifest.json`）

每次通过安装或升级落位成功后，在目标版本目录写入`.rdi/installed-manifest.json`：

```json
{
  "schemaVersion": 1,
  "modpackId": "6aa755485477402ef6622397",
  "version": "0.3.1",
  "installedAt": 1797740000000,
  "clientFiles": [
    { "path": "config/a.toml", "size": 1024, "sha1": "..." }
  ],
  "officialModFileNames": [
    "jei_cf_123456.jar"
  ],
  "officialExtraPaths": [
    "resourcepacks/foo_mr_abcdef.zip"
  ]
}
```

- **老版本兼容**：若本地旧版本目录不存在`.rdi/installed-manifest.json`（上线前已安装的旧包），升级前先向服务端并发请求：
  - `GET /modpack/{id}/version/{oldVer}/manifest/client`
  - `GET /modpack/{id}/version/{oldVer}`（提取`mods`和`clientExtras`）
  动态还原出等价的`InstalledBaseline`。
- **兜底**：如果旧版本在服务端已经被删除导致拉不到旧基线，仍可利用旧目录的文件SHA-1做**资源复用省下载**，但在数据迁移上采用保守模式（仅迁移明确的白名单用户目录`saves/`、`screenshots/`、`xaero/`、`journeymap/`、`voxelmap/`、`schematics/`、`litematica/`、`options.txt`、`servers.dat`与`.rdi/content-installations.json`，不盲拷未知`config/`和`mods/`，并在弹窗提示原因）。

### 4.3 文件分类与策略规则（`pack_install/policy.rs`）

所有路径均归一化为POSIX小写键做匹配，保留原大小写写盘：

1. **不可变资产（允许与`<data>/dlc`硬链接）**：
   - 仅限`mods/`、`resourcepacks/`、`shaderpacks/`下的文件允许与`<data>/dlc`建立硬链接；
   - 其余所有路径（包含`config/`、`defaultconfigs/`、`kubejs/`、`scripts/`及根目录配置文件等）一律独立拷贝写入，彻底杜绝游戏运行时改写文件污染`dlc`缓存或串改旧版本。
2. **纯客户端个人偏好（`Preserve`——双方冲突时保留玩家版）**：
   - 根目录：`options.txt`（额外应用RDI的`merge_options`）、`optionsof.txt`、`optionsshaders.txt`、`servers.dat`、`servers.dat_old`
   - 配置目录精确/前缀匹配：
     - `config/jei/bookmarks.ini`、`config/jei/jei-client.ini`、`config/emi.json`
     - `config/embeddium-options.json`、`config/sodium-options.json`、`config/rubidium-options.json`
     - `config/iris.properties`、`config/oculus.properties`
     - `config/xaerominimap.txt`、`config/xaeroworldmap.txt`、`config/xaeropatrons.txt`
     - `config/fancymenu/options.txt`除外（由RDI启动器固定写入）
3. **默认迁移的纯玩家数据目录（不在官方清单中时自动迁移）**：
   - 顶层目录：`saves`、`screenshots`、`schematics`、`litematica`、`xaero`、`XaeroWaypoints`、`XaeroWorldMap`、`journeymap`、`voxelmap`、`local`、`blueprints`、`replay_recordings`
   - 顶层文件：`options.txt`、`optionsof.txt`、`optionsshaders.txt`、`servers.dat`、`hotbar.nbt`
   - 其他不在`old_baseline`也不在排除列表中的自定义文件/目录（例如玩家自行加入的未登记材质包、光影包或第三方小工具数据）均视为玩家数据迁移。
4. **明确排除的运行时临时/缓存垃圾（永不迁移）**：
   - 顶层目录：`logs`、`crash-reports`、`.mixin.out`、`dynamic-data-pack-cache`、`tacz_backup`、`natives`、`webcache`、`jcef`
   - 顶层文件/后缀：`*.log`、`*.log.gz`、`hs_err_pid*.log`、`replay_*.log`
   - RDI受管临时/动态文件：`mods/X$_*`（房间附加Mod由进服时[mods_sync.rs](../client/launcher/src/play/mods_sync.rs)自动同步）、`mods/rdi-5-mc-client-*.jar`（启动时自动部署）、`.rdi/installing`、`.rdi/installed-manifest.json`、`.rdi/update-backups`

### 4.4 三方比对决策矩阵（`pack_install/diff.rs`）

对于新版`manifest-client.json`中的每一个条目`N`（路径`p`，大小`N.size`，摘要`N.sha1`），结合旧基线`O`与旧目录磁盘文件`D`：

| 情况 | 判定条件 | 写入新版的来源 | 冲突备份 |
|---|---|---|---|
| **1. 玩家保留偏好且本地存在** | `p`属于`Preserve`且`D`存在 | 保留`D`（独立拷贝；`options.txt`再合并RDI默认键） | 无 |
| **2. 新版与本地完全一致** | `D`存在且`D.size == N.size`且`sha1(D) == N.sha1` | 本地复用（`dlc`命中则从`dlc`；否则从`D`硬链接或独立拷贝） | 无 |
| **3. 新版在旧版中发生重命名/移动** | `D`不存在或内容不同，但旧目录中存在其他路径`D'`满足`sha1(D') == N.sha1` | 从`D'`（或`dlc`）本地复用，0字节下载 | 若`D`曾被玩家改过且属于受控配置，备份`D` |
| **4. 官方更新、玩家未改** | `O`存在、`O.sha1 != N.sha1`、`D`存在且`sha1(D) == O.sha1` | 下载新版`N`（若`dlc`已有`N.sha1`则秒命中） | 无 |
| **5. 官方未改、玩家改过** | `O`存在、`O.sha1 == N.sha1`、`D`存在且`sha1(D) != O.sha1` | **保留玩家版`D`**（独立拷贝，不覆盖玩家改动） | 无 |
| **6. 双方同时修改（三方冲突）** | `O`存在、`O.sha1 != N.sha1`、`D`存在且`sha1(D) != O.sha1`且`sha1(D) != N.sha1` | 下载/复用新版`N`覆盖 | **复制`D`到`.rdi/update-backups/{oldVer}/{p}`** |
| **7. 新版新增，但旧目录同名已存在** | `O`不存在、`D`存在且`sha1(D) != N.sha1` | 若`p`属于`Preserve`保留`D`；否则采用新版`N` | 若采用新版，备份`D`到`.rdi/update-backups/{oldVer}/{p}` |
| **8. 新版新增且本地无** | `D`不存在 | `dlc`命中则复用，否则加入增量下载清单 | 无 |

对于仅存在于旧目录`D`、不在新版`manifest-client.json`中的文件：
- **在`O.clientFiles`或`O.officialModFileNames`或`O.officialExtraPaths`中** → 属于旧版官方已删除文件，**直接丢弃（不迁移）**。
- **在排除目录/黑名单中** → 丢弃。
- **在`mods/`下的玩家自装Mod**（记录于`.rdi/content-installations.json`或玩家手动拖入的非官方Jar）：
  - 提取其`projectId`、`slug`、`fileName`以及用`upload/jar_meta.rs`读取的`mod_id`；
  - 若与新版官方`version.mods`或新版`manifest-client.json`的`mods/*.jar`冲突 → 自动跳过并记录到`skipped_user_mods`（完成后在摘要中告知玩家“新版已内置，已自动去重”）；
  - 否则迁移到新版`mods/`，并保留对应`.rdi/content-installations.json`记录。
- **其余纯玩家文件/目录**（如`saves/`、`xaero/`、`screenshots/`、自装光影/材质）：进入用户数据迁移清单。

> **性能优化（避免全盘无意义算SHA-1）**：
> - 先比文件`size`再算SHA-1：大小与`O.size`、`N.size`均不等时可直接判定内容已变化，无需计算哈希；
> - 仅对同路径`size`命中`O.size`或`N.size`的文件计算SHA-1；若仍有未命中本地复用的`N`条目，再仅对旧目录中`size`落入剩余未命中`N.size`集合的候选文件算SHA-1以检测重命名/移动；
> - `saves/`、`screenshots/`、`xaero/`等纯用户目录与排除目录完全不参与哈希扫描；
> - 使用多线程并行计算本地SHA-1，典型700个小文件+15个内嵌Jar在SSD上扫描耗时`< 300ms`。

### 4.5 下载策略与首次整包回退（`pack_install/delta.rs`）

1. **下载分流阈值**：
   - `LARGE_BLOB_THRESHOLD = 256 * 1024`（256KiB）
   - `DELTA_BATCH_MAX_BYTES = 8 * 1024 * 1024`（每批原始字节上限8MiB）
   - `DELTA_BATCH_MAX_COUNT = 2000`（每批最多2000个去重SHA-1）
   - `FULL_PACK_FALLBACK_RATIO = 0.80`、`FULL_PACK_FALLBACK_MIN_BYTES = 1024 * 1024`
2. **首次整包回退判定**：
   - 当`source_version.is_none()`（全新安装）且待下载字节`>= 1MiB`且`missing_bytes / new_manifest_total_bytes >= 0.80`时：
     - 沿用现有`fetch_client_pack`下载`{ver}-client.tar.zst`并解压到staging；
     - **解压完成后立即`adopt`不可变大文件**：将manifest中`size >= 256KiB`且属于不可变资产的文件调用`content_store::adopt`以SHA-1硬链接登记进`<data>/dlc/{sha1}.sha1`，为后续版本更新铺好缓存。
3. **增量下载执行**：
   - **大文件（`>= 256KiB`）**：构造`content_store::Request`（`digests: [Sha1]`，URL指向`server.file_url("/modpack/{id}/version/{ver}/client/blob/{sha1}")`），调用`deps.store.fetch`并发下载入库`dlc`（自动享受单飞去重、断点续传、SHA-1校验），再按资产类型硬链接或独立拷贝到staging对应路径（支持1个SHA-1映射到多个目标路径）。
   - **小文件（`< 256KiB`）**：按去重后的`sha1`切分为若干批次，每批调用`POST /modpack/{id}/version/{ver}/client/delta`（并发度2，超时120s，使用`server.file_url`+`auth_headers`）。
     - 流式解码`zstd -> tar`，校验每个条目名是本批请求的40位小写`sha1`、字节数匹配`entry.size`、且计算出的SHA-1与条目名完全一致（任一不符立即报错中止，绝不落盘脏文件）；
     - 校验确认收齐本批全部请求的`sha1`（缺一不可），写入staging所有引用该`sha1`的目标路径。
   - **平台Mod与ClientExtras**：沿用现有步骤4/5通过`deps.store.materialize`处理（未变Mod直接`dlc`硬链接0下载，新增/更新Mod自动下载，旧版删除Mod自然不出现）。

### 4.6 原子升级事务与崩溃恢复（`pack_install/migrate.rs`）

#### 运行态与并发门禁
- 升级源`old_version_id`或目标`new_version_id`任一正在运行（`deps.running.blocks(...)`）时，拒绝开始或提交，提示“请先关闭正在运行的整合包后再更新”。
- `task_key`在升级任务启动时同时检查旧版卸载任务/新版安装任务互斥。

#### 两种升级模式的数据迁移机制

1. **替换旧版本模式（默认，`ReplaceOld`）—— 零双倍空间原子事务**：
   - **阶段A（无副作用准备）**：在`.installing-{newId}-{run}`中完成全部新版官方文件、小体量玩家配置、冲突备份、`.rdi/installed-manifest.json`、`.rdi/content-installations.json`的写入；此时`old_dir`只读未动，取消或失败只需删staging。
   - **阶段B（持`COMMIT`锁执行迁移事务）**：
     1. 确定需要从`old_dir`整体移入`staging`的大型用户顶层目录/文件（如`saves`、`screenshots`、`xaero`、`journeymap`、`voxelmap`、`schematics`、`litematica`、`replay_recordings`），校验均为非符号链接、非重解析点；
     2. 写入事务日志`versions/.migrating-{run}.json`（含`old_dir`、`staging`、`target_dir`、`moved_items`列表、`old_version_id`、`new_version_id`）并`sync_all()`；
     3. 逐项执行同盘原子`rename(old_dir/<item>, staging/<item>)`（瞬时完成，哪怕10GB单人存档也无需额外磁盘空间）；每项成功后更新`moved_items`（或按序记录已尝试项）；若任一项失败（如文件占用），按逆序`rename`回`old_dir/<item>`，删除事务日志与staging，旧版本完整保留；
     4. 执行`rename(staging, target_dir)`（若`target_dir`原本已存在，即同版本修复场景，按现有逻辑先移至`.replaced-*`）；若失败，按逆序将大型用户目录移回`old_dir`并恢复`.replaced-*`；
     5. 迁移启动参数：在`data.db`的`modpack_launch_options`中将`old_version_id`的配置行复制/upsert至`new_version_id`（[pack_options.rs](../client/launcher/src/pack_options.rs)新增`clone_options(db, from_id, to_id)`）；
     6. 删除`.migrating-{run}.json`；
     7. 将已抽离个人数据的`old_dir`空壳通过`trash::delete`移入系统回收站，并清除`old_version_id`的`modpack_launch_options`行（若回收站操作失败，仅记日志并在完成通知提示用户可手动删除旧版目录，不回滚已成功落位的新版）。
   - **启动器崩溃恢复（Startup Recovery）**：
     - 在启动器启动扫描`versions_dir`时（[local_packs.rs](../client/launcher/src/local_packs.rs)或启动初始化阶段）检查是否存在残留`.migrating-*.json`：
       - 若`target_dir`已存在且含`mods/`：说明步骤4已完成，删除残留日志即可；
       - 若`target_dir`不存在且`staging`存在：说明进程在步骤3~4之间异常中断，按日志把`staging/<item>`自动逆序`rename`回`old_dir/<item>`，清理`staging`与日志，自动保全玩家存档并恢复旧版！

2. **保留旧版本并存模式（`KeepOld`）**：
   - `old_dir`全程只读不改；
   - 小体量玩家数据（`options.txt`、小地图、截图、自装材质/光影/Mod、`data.db`启动参数）拷贝或硬链接到新版staging；
   - 大型`saves/`目录默认**不复制**（避免双倍空间与两版本存档分叉），但在升级对话框中若检测到旧版有`saves/`，提供可选勾选框“同时复制单人存档（约XX MB）”由玩家决定。

3. **同版本“重新下载/修复”（`source == target`）**：
   - 改为走增量校验与修复：自动保留玩家个人数据（`saves/`、`options.txt`、小地图等），仅重下缺失或损坏的官方文件，彻底消灭旧版重装误删玩家单人存档的隐患；同时在确认框保留“彻底清除并全新安装”次级选项。

---

## 5. UI交互与业务入口改动（`client/launcher`）

遵守`AGENTS.md`第3条（`CircleIconButton`、`hint: "..."`、无多余空格中文文案）与第1条（Minecraft玩家术语）。

### 5.1 升级确认弹窗（[install_dialog.slint](../client/launcher/ui/components/install_dialog.slint) & [app.slint](../client/launcher/ui/app.slint)）

扩展`InstallPackDialog`支持增量更新步骤（如`step == 4`）：
- **触发条件**：任一安装入口请求安装`(modpack_id, target_version)`时，先扫描本地同`modpack_id`的已安装旧版本。若存在至少1个本地旧版本，优先进入增量更新视图（否则保持现有首次安装流程不变）。
- **异步差异预览（不阻塞UI线程）**：
  - 打开弹窗立即展示目标版本名与来源旧版本（如`从1.0更新至1.1`），后台线程异步拉取清单与扫描本地，约0.3~1秒内刷出精确统计：
    - `预计下载12.4MB（复用本地123.6MB，节省91%）`
    - `新增3个、更新14个、移除2个文件`（若需额外下载新Mod亦一并计入提示）
  - 预览计算期间允许玩家直接点“立即更新”（任务启动后会重新执行完整比对，无需强等预览结束）。
- **用户可选项**：
  - 若本地存在多个旧版本，提供来源版本下拉/切换（默认选最新已安装版本）；
  - `[x] 保留个人数据与设置（存档、小地图、按键与启动参数）`
  - `[x] 更新后移入回收站清理旧版本`（取消勾选时若旧版存在`saves/`，出现子勾选项`[ ] 同时复制单人存档（约XX MB）`）
  - `[ ] 下载此包材质光影`（沿用`include-extras`；若旧版已有对应材质光影则提示或默认继承）
- **按钮**：主按钮`立即更新`；次按钮`切换其他下载方式`（可切回原有朋友分享/群文件/全新下载流程）与`取消`。

### 5.2 三大用户触达入口

1. **房间进服自动引导升级**（[play/room.rs](../client/launcher/src/play/room.rs)、[room_pages_ui.rs](../client/launcher/src/room_pages_ui.rs)）：
   - 房间切换整合包版本后，玩家点“开始游戏”触发`pack_check`返回`Missing(PackNeeded)`；
   - `packs.rs`的`prompt_install`自动识别本地已有该整合包旧版本，直接弹出增量更新弹窗；更新完成后沿用现有`room_pages_ui`的`waiting`自动续接进服流程。
2. **“我的整合包”列表更新角标**（[local_packs.rs](../client/launcher/src/local_packs.rs)、[packs.rs](../client/launcher/src/packs.rs)）：
   - 读取`POST /modpack/infos`新增的`BriefVo.latestVersion`；
   - 对同`modpackId`本地尚未安装`latestVersion`的卡片显示可更新提示（如`新版本1.1`角标+`CircleIconButton`更新按钮，`hint: "增量更新至1.1"`），点击直接弹出增量更新弹窗。
3. **整合包广场版本页**（[plaza.rs](../client/launcher/src/plaza.rs)）：
   - 点击未安装的新版本时，若本地存在该包旧版本，同样自动弹出增量更新弹窗。

### 5.3 任务步骤与完成摘要（[pack_install/mod.rs](../client/launcher/src/pack_install/mod.rs)）

增量更新任务使用独立标题与步骤列表（全新整包安装保留原有7步）：
- **任务标题**：`更新整合包 <名称> <旧版本>→<新版本>`
- **7个可见步骤**：
  1. `比对版本差异`
  2. `准备更新目录`
  3. `下载变动文件`
  4. `复用本地资源`
  5. `同步模组与材质光影`
  6. `迁移个人数据与设置`
  7. `完成更新`
- **完成摘要**：展示实际下载量、本地复用量、迁移情况、冲突备份路径（如有）以及自动去重的自装Mod列表（如有）。

### 5.4 Launcher MCP与`.rdipack2`适配

- **MCP工具**（[mcp/tools.rs](../client/launcher/src/mcp/tools.rs)）：`install_host_modpack`在调用`pack_install::start`时自动启用同包旧版检测与增量复用，默认开启“保留个人数据+替换清理旧版”，并支持可选参数覆盖（`migrate_user_data`、`remove_old_version`、`source_version`）。
- **`.rdipack2`导出**（[rdipack2.rs](../client/launcher/src/rdipack2.rs)）：`excluded()`新增排除`.rdi/update-backups`和`.rdi/installing`，避免把冲突备份打进分享包。

---

## 6. 分阶段实施路线与改动文件清单

### 阶段1：服务端CAS Blob存储与增量下发闭环

**改动范围**：
- `common/model`：
  - 新增`common/model/src/main/kotlin/calebxzau/rdi/common/model/ModpackClientDelta.kt`
  - 修改[Modpack.kt](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/Modpack.kt)（`BriefVo`新增`latestVersion: String? = null`）
- `common/archive`：
  - 修改[ArchiveIO.kt](../common/archive/src/main/kotlin/calebxzhou/rdi/common/archive/ArchiveIO.kt)（`TarZstArchiveWriter`支持输出到任意`OutputStream`与指定压缩级别）
- `server/master`：
  - 新增`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackClientBlobStore.kt`
  - 新增`server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBlobGcService.kt`
  - 修改[ModpackManifestService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackManifestService.kt)（生成清单时支持联动单趟入库Blob）
  - 修改[ModpackBuildService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackBuildService.kt)（构建时入库Blob）
  - 修改[ModpackQueryService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackQueryService.kt)（填充`BriefVo.latestVersion`）
  - 修改[ModpackRoute.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/modpack/ModpackRoute.kt)（注册`GET .../client/blob/{sha1}`与`POST .../client/delta`）
  - 修改[RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt)（启动清理`.blobs/.tmp`、启动+每日调度`ModpackBlobGcService`）

**阶段1交付标准**：
- 服务端构建新版本自动产出`client.tar.zst`、`manifest-client.json`并入库`.blobs/`；
- 历史旧版本首次被请求增量时自动懒补齐`.blobs/`；
- 两个新接口具备完整权限白名单校验、限额保护与精确配额扣减；
- 跑通`.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin`全部通过。

### 阶段2：客户端增量下载、三方合并引擎与原子数据迁移

**改动范围**：
- `client/launcher`：
  - 新增`src/pack_install/manifest.rs`
  - 新增`src/pack_install/policy.rs`
  - 新增`src/pack_install/diff.rs`
  - 新增`src/pack_install/delta.rs`
  - 新增`src/pack_install/migrate.rs`
  - 修改[src/pack_install/mod.rs](../client/launcher/src/pack_install/mod.rs)（扩展`InstallRequest`支持增量升级参数、接入差异比对/分流下载/整包回退+大文件`adopt`/事务提交）
  - 修改[src/pack_options.rs](../client/launcher/src/pack_options.rs)（新增`clone_options`支持把旧版启动参数复制到新版）
  - 修改[src/rdipack2.rs](../client/launcher/src/rdipack2.rs)（导出排除`.rdi/update-backups`和`.rdi/installing`）
  - 修改[src/startup.rs](../client/launcher/src/startup.rs)（启动时调用`.migrating-*.json`崩溃恢复）
  - 修改[src/mcp/tools.rs](../client/launcher/src/mcp/tools.rs)（适配新`InstallRequest`）

**阶段2交付标准**：
- 无UI改动前即可通过单元测试与Rust集成测试验证完整增量下载、本地三级复用、三方合并冲突备份、自装Mod去重、启动参数迁移与崩溃回滚。

### 阶段3：Slint启动器交互与更新入口打通

**改动范围**：
- `client/launcher`：
  - 修改[src/local_packs.rs](../client/launcher/src/local_packs.rs)（解析`BriefVo.latestVersion`，提供同`modpackId`本地旧版本查找与是否可更新标记）
  - 修改[src/packs.rs](../client/launcher/src/packs.rs)（新增增量预览异步计算、增量更新弹窗状态绑定、更新确认调用、`我的整合包`更新操作）
  - 修改[src/plaza.rs](../client/launcher/src/plaza.rs)、[src/room_pages_ui.rs](../client/launcher/src/room_pages_ui.rs)（打通广场版本页与房间进服自动识别本地旧版）
  - 修改[ui/components/install_dialog.slint](../client/launcher/ui/components/install_dialog.slint)、[ui/app.slint](../client/launcher/ui/app.slint)及整合包列表卡片Slint组件（新增增量更新弹窗视图与`我的整合包`更新角标）

**阶段3交付标准**：
- 玩家在房间进服、整合包广场、我的整合包三个入口均可一键触发增量更新，直观看到“预计下载量/复用节省量”，更新完成直接游玩且个人数据完整保留；
- 通过`slint-ui` MCP（`cargo preview-run`）验证所有弹窗状态与中文排版。

### 阶段4（后续可选扩展，不阻塞上线）

1. **房间服务端切版本增量同步**：利用已有的`manifest-full.json`，改造[HostInstallService.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/host/HostInstallService.kt#L397-L413)的`cleanForV2Install`，让房间切换版本时自动保留房主在文件管理器里修改过的服务端`config/`。
2. **作者端增量上传新版本**：在[upload/publish.rs](../client/launcher/src/upload/publish.rs)复用服务端CAS Blob池，上传新版本前先提交文件清单、仅上传服务端缺失的Blob。
3. **旧版本整包归档策略**：当线上Blob池稳定运行一段时间后，可选只为每个整合包最新2个版本保留`{ver}-client.tar.zst`，更旧版本首次下载直接走`blob + delta`，进一步释放服务端磁盘。

---

## 7. 测试与验收清单

### 7.1 服务端自动化测试（Windows `pwsh.exe`下于`server/master`运行`.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin`）

- **Blob入库与懒补齐**：
  - 构建新版本后`manifest-client.json`内所有文件的SHA-1均已存在于`.blobs/`且内容/大小一致；
  - 同内容多路径仅存1份Blob；
  - 模拟历史版本（仅有`client.tar.zst`无`.blobs/`）请求单文件或delta，自动懒补齐并成功响应；
  - 并发请求同一未物化版本不出现文件损坏或临时文件残留。
- **接口安全与配额**：
  - `GET .../client/blob/{sha1}`：请求其他整合包存在的SHA-1返回404；非法格式返回400；支持`Range`请求；扣减精确字节配额；
  - `POST .../client/delta`：重复SHA-1去重只打包1份；返回`application/zstd`且无二次压缩；超过4000条或单文件/总大小超16MiB返回错误；配额不足返回JSON错误而非半截流；
  - `POST /modpack/infos`正确返回最新`OK`版本的`latestVersion`（跳过`BUILDING`/`FAIL`版本）。
- **Blob GC安全**：
  - 删除旧版本后，被其他版本共用的Blob保留，孤立Blob在24小时内不被删、超24小时后移入`.blobs-trash/`；
  - 存在`WAIT`/`BUILDING`版本时跳过本轮GC。

### 7.2 客户端自动化测试（Windows `pwsh.exe`下于`client/launcher`运行`cargo test`）

- **三方合并引擎（`diff.rs`纯单测）**：
  - 完整覆盖4.4节8种场景+官方删文件丢弃+纯玩家数据保留+`Preserve`白名单+三方冲突备份路径；
  - 校验同SHA-1跨路径移动/重命名能命中本地复用；
  - 校验自装Mod与新版官方`version.mods` / 内嵌`mods/*.jar`按`projectId`/`slug`/`modId`自动去重。
- **下载分流与硬链接隔离（`delta.rs`本地mock HTTP测试）**：
  - `>= 256KiB`走`blob/{sha1}`并入库`dlc`，不可变资产硬链接、可写`config/`独立拷贝（修改目标文件不影响`dlc`和旧版）；
  - `< 256KiB`按8MiB/2000条自动分批走`POST .../client/delta`，篡改任一条目内容或缺失条目均被验签拒绝；
  - 首次安装缺失率`>= 80%`自动回退整包下载，解压后`>= 256KiB`不可变大文件成功`adopt`入`dlc`；
  - 任务中途取消清理staging、保留已下载`dlc`缓存，下次重试直接命中缓存。
- **原子提交、迁移与崩溃恢复（`migrate.rs`）**：
  - 替换模式下大型`saves/`通过`rename`零拷贝迁入新版，`data.db`中`modpack_launch_options`正确复制至新版，旧版空壳移入回收站；
  - 注入中途`rename`失败错误，验证已移目录100%逆序移回旧版目录，旧版无损；
  - 模拟进程强杀留下`.migrating-*.json`，验证重启恢复自动将`saves/`移回旧版目录；
  - 保留旧版并存模式下`old_dir`字节级零改动，可选是否复制`saves/`；
  - 旧版运行中禁止开始/提交迁移。

### 7.3 端到端与UI验收（仅针对本地Master，不触碰生产rdi6）

1. 在本地Master构建某测试整合包的`1.0`与`1.1`（`1.1`仅修改3个`config`、更新1个内嵌Jar、删除1个旧内嵌Jar、新增1个平台Mod）；
2. 用Slint启动器全新安装`1.0`（验证走整包回退且大文件已登记进`dlc`）；
3. 启动`1.0`写入测试单人存档、修改按键与画质`options.txt`、改动1个官方`config`制造冲突、放入小地图目录、自装1个光影包和1个客户端Mod、配置自定义内存与JVM参数；
4. 触发从`1.0`增量更新至`1.1`：
   - 验证实际下载流量仅含变动文件（较整包下降>85%）；
   - 验证旧内嵌Jar已清除，新Mod与新配置生效，冲突旧配置已备份到`.rdi/update-backups/1.0/`；
   - 验证单人存档、按键、`xaero/`、自装光影/Mod与`data.db`启动参数完整保留，且`1.0`已移入回收站；
5. 通过`slint-ui` MCP（`cargo preview-run`）核验增量更新弹窗、多旧版切换、并存模式提示与“我的整合包”更新角标。
6. 跨平台编译检查：按`AGENTS.md`用`cargo-zigbuild`检查macOS/Linux构建（尤其是`trash`与跨文件系统`rename`回退处理）。

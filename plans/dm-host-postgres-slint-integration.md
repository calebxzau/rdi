# DM Host 全面整合实施计划（PostgreSQL + Slint 启动器 + 1.21.1 客户端 Mod）

> **文档用途**：本计划面向独立执行编码任务的 Coding Agent，完整自包含（不依赖历史对话）。实施前请通读全文与项目根目录 [AGENTS.md](../AGENTS.md)。

---

## 1. 背景与根因分析

### 1.1 当前系统现状与问题根因
RDI 的分布式多人游戏（DM, Distributed Multiplayer）底层能力已经相当完整（`dm-gateway` 反向 TCP 隧道、`dm-master` 世界增量 checkpoint / 同步区块 / 房主接管选举 / 注册表 Mod 指纹、`client/mc/1.21.1-neoforge` 托管与接管），但**产品闭环与存储层存在 5 个结构性断点**：

1. **管理入口缺失（新版启动器未接入）**：
   * DM 房间列表和删除只存在于旧版 Compose 启动器（`client/ui`，已停止新增功能）；Windows 玩家自 2026-12-09 已切换至新版 Rust+Slint 启动器（`client/launcher`），但 `client/launcher` 目前仅在启动游戏时注入 `-Drdi.dm.server=<scheme>://<host>:15566`（`client/launcher/src/play/room.rs:124-128, 604`），无列表、无管理、无一键开玩。
2. **文件存储瓶颈与未来后端迁移冲突**：
   * `server/dm-master` 目前将元数据散落在 `data/hosts/<id>/{host.json, mods.json, sync-chunks.json}` 中，`list_created_by` 与 `check_room_limit` 每次都要全盘遍历 `data/hosts/*` 逐个解析 JSON（`server/dm-master/src/store.rs:88-122`）。
   * 未来后端将逐步向 Rust 的 `dm-master` 迁移，且 `server/master` 已经部署了 PostgreSQL（含 `public.account` 和 `public.base_world`，均使用原生 UUID / `uuidv7()`）。项目负责人已确认DM功能尚未正式发布，线上没有存量DM房间，本次直接使用PostgreSQL。世界由托管玩家本机Minecraft的集成服务器运行，RDI客户端Mod负责托管，按现有强制更新机制使用最新版。
3. **缺少整合包归属，无法一键启动与展示**：
   * `dm-master` 现有 `HostRecord` 仅有 `id`、`name`、`creator_id`、`last_host_id`（`server/dm-master/src/model.rs:45-54`），不知道房间属于哪个整合包及版本，导致启动器无法展示整合包图标/版本，也无法左键直接启动对应整合包并自动进入/托管。
4. **缺少成员与邀请体系，权限模型不闭环**：
   * `GET /hosts` 只返回创建者自己的房间，受邀好友在启动器里看不到房间；且任何持有房间 UUID 的陌生人都能调用 `GET /hosts/{id}`、下载存档、申请接管，甚至拿主服签发的 `join` 票据直连在线房主。
5. **创建入口割裂且受限于整合包魔改世界创建**：
   * 许多整合包魔改了原版建图界面、自带预置地图/数据包/自定义世界预设，不能在 Slint 表单里硬造世界；但游戏内命令 `/dm create <名称>` 隐蔽且无整合包信息透传。

### 1.2 已锁定的架构与产品决策（执行期不可擅自变更）
1. **统一命名**：英文标识符、表名、类型名中「房间」统一叫 **`Host`**，不叫 `Room`（`RoomMods` 重命名为 `HostMods`；不重命名 `client/launcher` 既有的 `rooms`/`Rooms` 模块，遵循 `AGENTS.md`）。
2. **存储边界（PostgreSQL `public` schema，不带 `dm` 前缀）**：
   * 既有云端房间存储在 MongoDB，PostgreSQL 中无 `host` 表冲突，直接建 `host`、`host_member`、`host_mods`、`sync_chunk` 4张业务表，另建 `host_cleanup` 保存待清理目录的旧房间UUID（`server/master` 用 Flyway `flyway_schema_history`，`dm-master` 用 `sqlx` `_sqlx_migrations`，互不冲突）。
   * **不冗余存整合包展示字段**：`host` 表只存 `modpack_id UUID NOT NULL`（与 `account.id` 相同的 zero-ended ObjectId→UUID 编码：12 字节 ObjectId + 4 字节 `00000000`）和 `pack_ver TEXT NOT NULL`。Slint 通过既有批量接口 `POST /modpack/infos` 获取最新名称与图标。
   * **去掉不必要的 `Option<Uuid>`**：`host.creator_id`、`host.last_host_id`（创建时直接等于 `creator_id`）、`host_mods.updated_by`、checkpoint `Metadata.host_player_id` 全部改为必填 `Uuid` / `NOT NULL`。
   * **硬删除**：玩家在Slint输入房间名确认后，后端在同一PG事务中删除房间、级联删除子记录并将旧房间UUID写入 `host_cleanup`。提交后返回成功，后台按UUID删除 `data/hosts/<id>`。
   * **磁盘保留项**包括 `world-init.zip` 和 `world-checkpoint/{state.json, world/, journal/, staging/}`。世界应用成功后，在同一PG事务中写入checkpoint摘要与本次上传携带的Mod指纹。确认事务提交后才删除对应journal。
   * **内存保留项**：`presence`（网关在线态）和 `takeover`（接管选举租约）继续留内存。
3. **创建约束与流程**：
   * **不在 Slint 提供 DM 创建表单**；主菜单点击「创建房间」**只弹出 DM 创建引导框**（1. 打开对应整合包单机模式 → 2. 创建或进入存档 → 3. 输入 `/rdi host create` 创建房间，完成后回到启动器管理并邀请好友）。
   * 房间名不由玩家手动输入，创建时自动命名为 **`{playerName}的{modpackName前四个字}`**（与 `client/launcher/src/rooms/form.rs:90-97` 规则一致；若整合包名为空则 `{playerName}的世界`）。
   * **每玩家每整合包限建 1 个 DM host**：通过 PG 唯一约束 `UNIQUE (creator_id, modpack_id)` 硬限制（删除后可重建；受邀加入他人的同整合包房间不受此限制）。
4. **管理与展示（全部收口到 Slint，避免跨 MC 版本写 UI）**：
   * DM 房间与普通房间**合并展示**在主菜单「多人房间」磁贴及「全部房间」列表，**排在普通房间前面**，展示名称末尾追加 **`.dm`**。
   * 左键磁贴直接启动对应整合包并自动进房/托管（未安装则走既有安装确认弹窗）；右键磁贴（或「全部房间」点击）打开 DM 房间详情页（复用 `ui/rooms.slint`）。
   * 详情页支持：**查看状态与成员列表、按 QQ 号直接邀请好友（无需对方同意，上限固定 20 人）、房主踢人、成员退出、房主重命名房间、房主输入房间名二次确认永久删除、开始游玩**。
   * 本轮**不做** Slint 同步区块列表 UI（仅把 `sync_chunk` 落库与游戏内命令收编）。
5. **游戏内命令收编**：
   * 创建、状态、同步区块命令统一为 `/rdi host create`（无参）、`/rdi host status`、`/rdi host chunk add|del|list [page]`（移除旧 `/dm` 顶层命令，减少入口分裂）。

---

## 2. 数据库 DDL（`server/dm-master/migrations/0001_init.sql`）

执行前确认 `public.account(id UUID PRIMARY KEY)` 已由 `server/master` Flyway `V1` 创建（本地测试若独立建测试库，测试夹具需先建 `account` 表）。

```sql
CREATE TABLE host (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    name                TEXT NOT NULL,
    creator_id          UUID NOT NULL REFERENCES account(id),
    last_host_id        UUID NOT NULL REFERENCES account(id),
    modpack_id          UUID NOT NULL,
    pack_ver            TEXT NOT NULL,

    sync_chunk_revision BIGINT NOT NULL DEFAULT 0,
    baseline_complete   BOOLEAN NOT NULL DEFAULT FALSE,
    checkpoint_sequence BIGINT NOT NULL DEFAULT 0,
    checkpoint_cycle_id UUID,
    world_bytes         BIGINT NOT NULL DEFAULT 0,

    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT host_creator_modpack_uniq UNIQUE (creator_id, modpack_id),
    CONSTRAINT host_name_valid CHECK (char_length(BTRIM(name)) > 0 AND char_length(name) <= 256),
    CONSTRAINT host_pack_ver_valid CHECK (char_length(BTRIM(pack_ver)) > 0),
    CONSTRAINT host_sync_chunk_rev_nonneg CHECK (sync_chunk_revision >= 0),
    CONSTRAINT host_checkpoint_seq_nonneg CHECK (checkpoint_sequence >= 0),
    CONSTRAINT host_world_bytes_nonneg CHECK (world_bytes >= 0)
);

CREATE INDEX host_creator_idx ON host (creator_id);

-- 清理任务在房间删除后持续存在，主键取自被删除的房间。
CREATE TABLE host_cleanup (
    host_id UUID PRIMARY KEY
);

CREATE TABLE host_member (
    host_id    UUID NOT NULL REFERENCES host(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES account(id),
    role       TEXT NOT NULL,
    joined_at  TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (host_id, account_id),
    CONSTRAINT host_member_role_valid CHECK (role IN ('OWNER', 'MEMBER'))
);

CREATE INDEX host_member_account_idx ON host_member (account_id);

CREATE TABLE host_mods (
    host_id      UUID PRIMARY KEY REFERENCES host(id) ON DELETE CASCADE,
    overall_hash TEXT NOT NULL,
    fingerprint  JSONB NOT NULL,
    updated_by   UUID NOT NULL REFERENCES account(id),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT host_mods_hash_valid CHECK (overall_hash ~ '^[0-9a-f]{40}$')
);

CREATE TABLE sync_chunk (
    host_id        UUID NOT NULL REFERENCES host(id) ON DELETE CASCADE,
    dimension_id   TEXT NOT NULL,
    chunk_x        INTEGER NOT NULL,
    chunk_z        INTEGER NOT NULL,
    owner_id       UUID NOT NULL REFERENCES account(id),
    added_revision BIGINT NOT NULL DEFAULT 0,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (host_id, dimension_id, chunk_x, chunk_z),
    CONSTRAINT sync_chunk_dim_valid CHECK (char_length(BTRIM(dimension_id)) > 0),
    CONSTRAINT sync_chunk_rev_nonneg CHECK (added_revision >= 0)
);
```

---

## 3. HTTP 契约定义（`server/dm-master`）

所有应用响应沿用 HTTP 200 + `{"code":0,"msg":"","data":...}` / `{"code":-1,"msg":"...","data":...}`；鉴权缺失/票据失效返回 HTTP 401；ZIP 下载成功返回 `application/zip`。

### 3.1 玩家路由（`Authorization: Bearer <api ticket>`）

| 方法与路径 | 权限 | 请求 | 响应 `data` |
| --- | --- | --- | --- |
| `GET /hosts` | 已登录玩家 | 无 | `Vec<HostBriefData>`（按 `host.id DESC` 倒序，含当前玩家创建及受邀的所有房间）：`{ id, name, state, creatorId, role, modpackId, packVer, memberCount }` |
| `POST /hosts` | 已登录玩家 | `multipart/form-data`：`name`、`modpackId`(UUID)、`packVer`、`modFingerprint`(JSON, 可选)、`worldInit`(ZIP) | `CreatedHostData`: `{ id, name, modpackId, packVer }` |
| `GET /hosts/{hostId}` | `host_member` | 无 | `HostData`: `{ id, name, state, gamePort?, creatorId, lastHostId, role, modpackId, packVer, checkpointSequence, checkpointCycleId?, modFingerprint?, takeover? }` |
| `PATCH /hosts/{hostId}` | `OWNER` | JSON `{ "name": "..." }` | `{ id, name }` |
| `DELETE /hosts/{hostId}` | `OWNER`（且房间 `Offline`、无接管中、无 checkpoint 占用） | 无 | 空（`code: 0`） |
| `GET /hosts/{hostId}/members` | `host_member` | 无 | `Vec<HostMemberData>`（`OWNER` 在前，其余按 `joined_at ASC`）：`{ id, name, role, skin, isSlim, joinedAt }`（**不返回 `qq`**） |
| `POST /hosts/{hostId}/members` | `OWNER` | JSON `{ "qq": "..." }` | `HostMemberData`（上限固定 20 人） |
| `DELETE /hosts/{hostId}/members/{accountId}` | `OWNER` 踢非己成员；或 `MEMBER` 退出自己，当前托管者须先保存退出 | 无 | 空 |
| `GET /hosts/{hostId}/mods` | `host_member` | 无 | `HostMods`（或 `data` 缺失） |
| `GET /hosts/{hostId}/world-init` | `host_member` | 无 | `application/zip` |
| `GET /hosts/{hostId}/world-checkpoint/download` | `host_member` | 无 | `application/zip` + `X-DM-Checkpoint-Sequence` / `X-DM-Checkpoint-Cycle` |
| `PUT /hosts/{hostId}/candidates/{candidateId}` | `host_member` | 现有 `CandidateMetrics` JSON | 空 |
| `POST /hosts/{hostId}/takeover` | `host_member` | `{ candidateId }` | 现有 `TakeoverData` |
| `PUT/DELETE /hosts/{hostId}/takeover/{claimId}` | `host_member` | 无 | 空 |

> **安全注意**：非成员访问任何 `{hostId}` 玩家路由统一返回 `"房间不存在或无权访问"`，不暴露该 UUID 是否存在。

### 3.2 会话路由（`X-DM-Session: <UUID>`）
* 现有 `/hosts/{hostId}/leaving`、`/world-checkpoint/*`、`/sync-chunks` 保持不变。
* 新增 `GET /hosts/{hostId}/session/members/{accountId}`。校验 `X-DM-Session` 属于该房间的当前托管会话，每次从PG查询指定账号，成功响应的 `data` 为布尔值。无效会话和查询失败返回错误。

### 3.3 网关路由（`Authorization: Bearer $DM_GATEWAY_TOKEN`）
* `POST /gateway/hosts/{hostId}/registration`：
  1. 验签 `tunnel` 票据 → 失败返 `RegistrationRefusal::Ticket`；
  2. 查 PG `host` 与 `host_member`：房间不存在返 `"host not found"`，玩家不在 `host_member` 返 `RegistrationRefusal::NotOwner`；
  3. 若 `claim_id.is_none()` 且 `record.last_host_id != player.id` 返 `RegistrationRefusal::NotOwner`；
  4. 校验 `takeovers.authorize_registration(...)` → 失败返 `RegistrationRefusal::Claim`；
  5. 更新 PG `host.last_host_id = player.id`，返回 `{"allowed": true}`。
* `server/dm-gateway` **无需任何改动**。

---

## 4. 涉及文件清单

### 阶段 1：`server/dm-master`
* **新增**：
  * `server/dm-master/migrations/0001_init.sql`（上述 DDL）
  * `server/dm-master/src/db.rs`（PostgreSQL 连接池、`sqlx::migrate!`、`PgHostRepo`：`host` / `host_member` / `host_mods` / `sync_chunk` 全部 CRUD 与事务）
* **修改**：
  * `server/dm-master/Cargo.toml`（新增 `sqlx`、`chrono`；保留已有依赖）
  * `server/dm-master/src/lib.rs`（注册 `pub mod db;`；移除已退役的 `pub mod world_snapshots;` 或确保不再被 `AppState` 引用）
  * `server/dm-master/src/config.rs`（新增 `database_url: String`，支持 `--database-url` 和 `DATABASE_URL` 环境变量；新增常量 `MAX_MEMBERS_PER_HOST: usize = 20`）
  * `server/dm-master/src/main.rs`（初始化PG、迁移、恢复目录清理任务，并用保留的checkpoint journal完成恢复）
  * `server/dm-master/src/model.rs`（去掉 `creator_id`/`last_host_id` 的 `Option`；新增 `HostRole`、`HostBriefData` 新字段、`HostData` 新字段、`HostMemberData`、`RenameHostRequest`、`AddMemberRequest`）
  * `server/dm-master/src/mods.rs`（`RoomMods` → `HostMods`，`updated_by: Uuid` 非空；移除 `mods.json` 文件读写函数，只保留 `ModFingerprint` / `HostMods` 校验与模型）
  * `server/dm-master/src/store.rs`（精简为纯磁盘存储 `HostDiskStore`：管理 `data/hosts/<id>/`、`data/staging/`、`world-init.zip` 校验/发布、按已提交的清理任务异步删除旧房间目录；删除 `host.json`、`deleted-hosts/`、目录扫描逻辑）
  * `server/dm-master/src/sync_chunks.rs`（切到 `PgHostRepo` 的 PG 事务实现，删掉 `sync-chunks.json` 文件锁逻辑；保留 `SyncChunkSnapshot` / `MutationOutcome` / `MutationError` 契约）
  * `server/dm-master/src/world_checkpoints.rs`（`Metadata.host_player_id: Uuid`，存档根目录由磁盘层提供。接受上传时核对托管账号，保存可恢复的journal，拆开世界应用和PG提交后的journal清理）
  * `server/dm-master/src/http.rs`（改造 `AppState` 与全部 handler 切 PG + 成员权限校验 + 新增 `PATCH /hosts/{id}`、`/members` CRUD、`GET /hosts/{hostId}/session/members/{accountId}`；清理未挂载的 `world_snapshots` 死代码）
  * `server/dm-master/README.md`（同步最新 CLI 参数、PostgreSQL 要求、路由与权限说明）
* **清理**：
  * `server/dm-master/src/world_snapshots.rs`（已退役且路由已下线，移除避免残留 `host.json` 依赖）

### 阶段 2：`client/launcher`（Rust + Slint）
* **新增**：
  * `client/launcher/src/api/dm.rs`（DM 客户端：推导 `<scheme>://<host>:15566`、缓存与自动刷新 `POST /player/dm-ticket` `aud=api` 票据、封装全部 DM HTTP 请求与 `DmHostBrief`/`DmHostDetail`/`DmHostMember`/`DmPresenceState` DTO）
* **修改**：
  * `client/launcher/src/api/mod.rs`（导出 `pub mod dm;`）
  * `client/launcher/src/pack_options.rs`（L14 `RESERVED_JVM_ARGUMENTS` 增加 `"-Drdi.dm.pack="` 与 `"-Drdi.dm.open="`）
  * `client/launcher/src/play/mod.rs`（`Relaunch` 新增 `DmHost { host_id: String, name: String, modpack_id: String, pack_ver: String }`）
  * `client/launcher/src/play/restart.rs`（处理 `Relaunch::DmHost` 重启）
  * `client/launcher/src/play/room.rs`：
    * 抽出 `pub fn dm_master_base(server_base: &str) -> Result<String>`（供 `api/dm.rs` 和 `dm_jvm_arg` 复用）；
    * 抽出 `pub fn uuid_of(uid: &str) -> Result<String>`（若当前非 `pub`，改为 `pub(crate)`，供整合包 24-hex ObjectId → zero-ended UUID 转换）；
    * `Prepared` 增加 `dm_host_name: Option<String>` 和 `dm_open_host: Option<String>`；
    * `run()` 在注入 `-Drdi.dm.server=...` 旁增加注入 `-Drdi.dm.pack=<base64(JSON { modpackId, modpackName, packVer })>`（对 `start_solo` 和 `start_dm` 均生效），以及当 `dm_open_host.is_some()` 时注入 `-Drdi.dm.open=<hostId>`；窗口标题优先用 `dm_host_name`；
    * 新增 `DmStart`、`pack_check_dm`、`enter_dm`、`start_dm`（复用 `Entered::{Started, Duplicate, NeedInstall, Installing, JavaMissing}`）。
  * `client/launcher/src/hosts.rs`（维护 `pub dm_items: Vec<DmHostBrief>` 与 `replace_dm(...) -> bool`，保持 DM 顺序独立于 `BTreeMap`）
  * `client/launcher/src/app.rs`：
    * 缓存 `dm_pack_briefs: HashMap<String, crate::play::room::Brief>`（key 为小写 24-hex ObjectId）；
    * `load_menu` 与 `fetch_mine` 并发拉取 `dm::list_hosts`（DM 服务不可用时只打 warn 日志、不阻断普通房间加载），并按需对缺失的 `modpack_id`（经 `uuid_object_id` 转换）批量调 `POST /modpack/infos`；
    * `entries(0)` 与 `refresh()`（`host_list_rows`）将 DM 房间**排在普通房间前面**，显示名称为 `format!("{}.dm", host.name)`，图标与副标题取 `dm_pack_briefs`，状态圆点映射 `Online => 1`、`Leaving => 2`、`Offline|Unavailable => 0`，`ArtSource.owner` 经 `uuid_object_id` 转换；
    * `on_tile_action`、`play_host`、`start_dm_host`、`on_confirm_duplicate`、`App::tick`（`rooms.take_play()`、`rooms.take_hosts_changed()`）全部支持按 UUID 分流 DM 房间；
    * 引导弹窗点「前往整合包」时切换到主菜单 `tab = 1`（整合包页签）。
  * `client/launcher/src/rooms_ui.rs`：
    * 新增 `is_uuid(value: &str) -> bool`，`"open"` 与 `"play"` 同时接受 `hex_id(value)`（普通房间）与 `is_uuid(value)`（DM 房间）；
    * 支持 DM 房间详情加载（`GET /hosts/{id}` + `GET /hosts/{id}/members` + `POST /modpack/infos`）、成员头像/3D 人物加载（成员 UUID 经 `uuid_object_id` 转 24-hex 用于渲染，原始 UUID 保留给踢人/退出接口）；
    * 移除成员失败时，详情页原样显示服务端提示并保留成员条目。
    * 成员菜单对 DM 房间仅开放 `Kick`（房主踢非己）和 `Quit`（成员退出自己）；
    * 接入 `"invite-ok"`（调 `POST /hosts/{id}/members` 传 `qq`）、`"rename"` / `"rename-cancel"` / `"rename-ok"`（调 `PATCH /hosts/{id}`）、`"delete-confirm"`（`needs_name = true`，校验输入名等于原始 `host.name`，调 `DELETE /hosts/{id}`）；
    * `"guide-go"` 关闭弹窗并通知 `App` 切到「整合包」页签。
  * `client/launcher/ui/rooms.slint`：
    * `RoomInfo` 新增 `is-dm: bool`、`dm-status: string`；
    * `Rooms` global 新增 `rename-open: bool`、`rename-text: string`、`renaming: bool`，把 `self.rename-open` 加入 `Rooms.under`；
    * `RoomDetails` 顶部对 DM 房间显示状态文案、房主显示「重命名」`CircleIconButton`（隐藏普通房间的「设置」和无用 `wid`）；底部按钮栏在 `is-dm` 时只保留「开始游玩」，隐藏「模组/存档/后台/启动/发送命令/重启/停止/强制停止」；
    * `RoomDialogs` 更新 `Rooms.guide` 为 DM 创建三步指引，新增重命名 `DialogCard`。
  * `client/launcher/ui/theme.slint` & `client/launcher/ui/components/card_hint.slint`：
    * （可选但推荐）若需要在悬浮提示里区分 DM 状态文本，`TileData.detail` 直接显示 `"{modpackName} · {状态}"`，`TileData.version` 显示 `packVer`，左右键提示复用「开玩 / 详情 设置」（或 `is-dm` 时右键显示「详情 管理」）。

### 阶段 3：`client/mc/1.21.1-neoforge`
* **新增**：
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmPackContext.kt`（解析 `-Drdi.dm.pack` Base64 JSON：`modpackId: UUID`、`modpackName: String`、`packVer: String`；实现 `defaultHostName(playerName, modpackName)`；解析 `-Drdi.dm.open` UUID）
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmAutoOpenService.kt`（处理 `-Drdi.dm.open=<hostId>` 启动后一次性的自动进入/托管/接管分流逻辑）
* **修改**：
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzhou/rdi/mc/client/RDIMain.kt`（在 `/rdi` 顶层命令下合并挂载 `host` 子命令分支，避免两个监听器重复注册 `Commands.literal("rdi")` 产生覆盖）
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmClientEvents.kt`：
    * 提供构建 `/rdi host` 子命令的方法（`/rdi host create` 无参、`/rdi host status`），移除旧 `/dm` 注册；
    * 在 `onScreenOpening`（`TitleScreen`）记录启动后标记待自动打开的 `-Drdi.dm.open`，在首个 `onClientTick` 且 `minecraft.overlay == null && minecraft.screen is TitleScreen` 时调用 `DmAutoOpenService.startIfPending()`。
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/syncchunk/SyncChunkIntegratedCommands.kt`（将命令树改为 `/rdi host chunk add|del|list [page]`）
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmHostCreationService.kt`（`create()` 改为无参，读取 `DmPackContext.fromSystemProperty()`；若缺失返回 `"请从启动器打开整合包单机模式后再创建房间"`；使用 `DmPackContext.defaultHostName(RDI.PLAYER_NAME, pack.modpackName)`，把 `pack.modpackId` 和 `pack.packVer` 传给 `DmHttpClient.createHost`）
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmHttpClient.kt`：
    * `DmHostInfo` 增加 `creatorId: UUID?`、`lastHostId: UUID?`、`modpackId: UUID?`、`packVer: String?`；
    * `createHost` 新增 multipart 字段 `modpackId`、`packVer`；
    * 新增 `isSessionMember(hostId: UUID, sessionId: UUID, accountId: UUID): Result<Boolean>`，凭当前托管会话查询单个访客。
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmJoinGate.kt` & `DmHostService.kt`：
    * 每次新登录和重连都使用本次已验签的玩家UUID查询成员资格。房主端只保存当前托管会话上下文。
  * `client/mc/1.21.1-neoforge/src/main/java/calebxzhou/rdi/mc/client/mixin/mProtocol.java`（DM访客登录等待异步核验完成，再按结果继续或拒绝连接）
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldCheckpointService.kt` & `DmWorldCheckpointArchive.kt`（确保 `hostPlayerId` 必填非空，从 `DmModFingerprints.playerId() ?: RDI.PLAYER_ID` 取值）
  * `client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmJoinScreen.kt`（可选优化：无感支持从 `DmAutoOpenService` 传入 `autoJoin = true` 自动连接）
* **单元测试**：
  * 新增 `DmPackContextTest.kt`、`DmAutoOpenServiceTest.kt`（纯逻辑分流测试）；更新 `DmHostCreationService` / `DmHttpClient` / `DmJoinTicketVerifierTest.kt` 相关测试。

---

## 5. 具体实现步骤（按依赖顺序）

### 阶段 1：实施 `server/dm-master`

1. **接入 `sqlx` 与配置**
   * `Cargo.toml` 添加：
     * `sqlx = { version = "0.8", default-features = false, features = ["runtime-tokio", "tls-rustls-ring", "postgres", "uuid", "json", "chrono", "migrate", "macros"] }`
     * `chrono = { version = "0.4", features = ["serde"] }`
   * `config.rs` 新增 `pub database_url: String`（CLI `--database-url`，回退 `DATABASE_URL` 环境变量；生产启动必须提供，缺失则 `bail!`）。
   * 编写 `migrations/0001_init.sql`（第 2 节完整 DDL）。

2. **实现 `src/db.rs`（`PgHostRepo`）**
   * `connect_and_migrate(database_url: &str) -> Result<PgHostRepo>`：创建 `PgPoolOptions::new().max_connections(10)` 并运行 `sqlx::migrate!("./migrations").run(&pool).await`。
   * 实现以下方法（全部显式处理 `sqlx::Error`）：
     * `check_create_preconditions(creator_id: Uuid, modpack_id: Uuid, max_hosts: usize) -> Result<()>`：
       * 先查是否存在 `(creator_id, modpack_id)` → 存在返回业务错误 `"你已为该整合包创建过房间“{name}”，请先在启动器删除旧房间后再创建"`；
       * 再查 `COUNT(*) FROM host WHERE creator_id = $1` → `>= max_hosts` 返回 `"你最多只能创建{max_hosts}个房间"`。
     * `insert_host(record, mods: Option<&ModFingerprint>) -> Result<HostRecord>` 在事务内锁定创建者的账号行，重新检查该账号建房总数，再插入 `host`（`last_host_id = creator_id`）、`host_member(role = 'OWNER')`、可选 `host_mods(updated_by = creator_id)`；捕获 PG 错误码 `23505`（constraint `host_creator_modpack_uniq`）转换为明确中文提示。
     * `list_for_member(account_id: Uuid) -> Result<Vec<HostBriefRow>>`：联表 `host` + `host_member`（并统计 `member_count`），按 `host.id DESC` 排序。
     * `get_for_member(host_id: Uuid, account_id: Uuid) -> Result<Option<(HostRecord, HostRole)>>`：联表校验成员资格并返回房间行与角色。
     * `get_by_id(host_id: Uuid) -> Result<Option<HostRecord>>`（供网关与内部 checkpoint 使用）。
     * `is_member(host_id: Uuid, account_id: Uuid) -> Result<bool>` 查询当前成员关系，供托管会话核验指定访客。
     * `list_members(host_id: Uuid) -> Result<Vec<HostMemberData>>`：联表 `host_member JOIN account ON account.id = host_member.account_id`，按 `role = 'OWNER' DESC, joined_at ASC` 排序。
     * `add_member_by_qq(host_id: Uuid, qq: &str, max_members: usize) -> Result<HostMemberData>`：单事务锁 `host` 行（`SELECT id FROM host WHERE id = $1 FOR UPDATE`），查 `account WHERE qq = $1`（找不到返 `"未找到该QQ对应的账号"`），查当前人数（`>= 20` 返 `"房间成员已达上限（20人）"`），查是否已在成员表（已存在返 `"该玩家已经是房间成员"`），插入 `host_member(MEMBER)` 并返回成员信息。
     * `remove_member(host_id: Uuid, target_account_id: Uuid) -> Result<bool>`（拒绝删除 `OWNER`）。
     * `rename_host(host_id: Uuid, name: &str) -> Result<HostRecord>`（校验非空、`<= 256`、无换行）。
     * `set_last_host(host_id: Uuid, player_id: Uuid) -> Result<()>`。
     * `delete_host(host_id: Uuid) -> Result<bool>` 在同一事务中执行 `DELETE FROM host WHERE id = $1 RETURNING id`，仅将返回的UUID插入 `host_cleanup`。
     * `get_mods(host_id: Uuid) -> Result<Option<HostMods>>`、`upsert_mods(host_id: Uuid, fingerprint: &ModFingerprint, updated_by: Uuid) -> Result<()>`。
     * `commit_checkpoint` 在一个事务内锁定房间行，依序写入 `baseline_complete`、序号、cycle和 `world_bytes`。本次携带指纹时同步更新 `host_mods` 和已核验的上传账号。重复提交同一序号与cycle视为成功，同序号不同cycle报告冲突。
     * `read_sync_chunks(host_id: Uuid)` & `mutate_sync_chunk(host_id, request, delete, max_total)`：单事务 `SELECT sync_chunk_revision FROM host WHERE id = $1 FOR UPDATE` 校验 `expected_revision`，执行增/删/上限 256/owner 校验并 `sync_chunk_revision + 1`。

3. **重构 `store.rs`、`mods.rs`、`world_checkpoints.rs`、`sync_chunks.rs`**
   * `store.rs` 精简为 `HostDiskStore`：
     * `open(root)` 创建 `hosts/` 和 `staging/`。
     * `publish_world_init(id: Uuid, upload: &Path)` 校验 ZIP 并原子移入 `hosts/<id>/world-init.zip`；
     * 后台读取已提交的清理任务，根据旧房间UUID构造路径并删除 `hosts/<id>`。目录已不存在也算成功，成功后从 `host_cleanup` 删除对应任务。
     * 删除失败时记录错误并退避重试，进程启动时继续处理遗留任务。
   * 删除 `world_snapshots.rs` 及其在 `lib.rs` / `http.rs` 中的死代码。
   * `world_checkpoints.rs` 接受上传时将journal中的 `host_player_id` 与当前会话已验证的托管账号核对。按房间顺序应用并提交checkpoint，前一序号完成PG提交后再推进下一序号。恢复时扫描所有保留的journal，包括世界已应用的序号。只对尚未应用的世界重放，再核对PG序号与cycle，补交摘要和可选指纹。已确认提交的journal可直接清理。

4. **更新 `http.rs` 路由与处理器**
   * `create_host`：解析 multipart `name`、`modpackId`（`Uuid::parse_str`）、`packVer`、`modFingerprint`、`worldInit` → 先 `repo.check_create_preconditions` 再收文件流（超过 `max_upload_bytes` 立即中断删 staging）→ 校验 ZIP → `disk.publish_world_init(id, &upload)` → `repo.insert_host(...)`。从发布目录到提交全程使用同一本次建房UUIDv7。发布前持久记录待核对UUID，成功后清除记录。若提交失败、响应丢失或进程重启，先确保该事务已结束（与创建路径按同一创建者锁串行），再从PG主库按本次UUID核对。行存在则保留世界并认定创建成功，确认行不存在才清理本次目录，数据库暂不可查则保留目录和待核对记录，恢复后重试。
   * `delete_host` 持 `commit_gate` 检查OWNER权限、房间离线、无接管且checkpoint空闲，确保事务提交前不会开始新的存档操作。执行删房与登记清理任务的PG事务，提交后清理内存中的 `takeovers` 和 `host_upload_slots` 并返回成功。后台独立处理磁盘清理任务。
   * `commit_world_checkpoint` 应用世界后调用 `repo.commit_checkpoint`。PG写入失败或提交结果未知时保留journal，返回可重试的存储错误。重试或重启后按同一套恢复逻辑核对，确认提交后才清理journal。清理失败记日志并在后续恢复时重试。
   * 为所有 `{host_id}` 玩家路由接入 `host_member` 校验；补齐 `PATCH /hosts/{host_id}`、`/members` CRUD、`GET /hosts/{hostId}/session/members/{accountId}`。

---

### 阶段 2：实施 `client/launcher`（Rust + Slint）

1. **封装 `src/api/dm.rs`**
   * 定义模型：
     * `DmPresenceState`（`Online`, `Offline`, `Leaving`, `Unavailable`）
     * `DmHostRole`（`Owner`, `Member`）
     * `DmHostBrief`（`id`, `name`, `state`, `creator_id`, `role`, `modpack_id`, `pack_ver`, `member_count`）
     * `DmHostDetail`（`id`, `name`, `state`, `game_port`, `creator_id`, `last_host_id`, `role`, `modpack_id`, `pack_ver`, `checkpoint_sequence`, `checkpoint_cycle_id`, `mod_fingerprint`）
     * `DmHostMember`（`id`, `name`, `role`, `skin`, `is_slim`, `joined_at`）
   * 票据管理：在 `DmClient` 内用 `Arc<tokio::sync::Mutex<Option<CachedTicket>>>` 缓存 `aud=api` 票据（15 分钟刷新，收到 HTTP 401 清空缓存并重试 1 次），通过 `server_api.post::<String>("/player/dm-ticket", &json!({"aud": "api"}))` 获取，校验非空。
   * 使用 `crate::play::room::dm_master_base(&server.base())` 拼接请求 URL，复用 `server.http`，解析 `{"code":0,"msg":"","data":...}`。

2. **改造启动参数透传与 DM 一键开玩（`src/play/room.rs`、`src/play/mod.rs`、`src/play/restart.rs`、`src/pack_options.rs`）**
   * `pack_options.rs:14` 保留 `"-Drdi.dm.pack="` 和 `"-Drdi.dm.open="`。
   * 构造 `-Drdi.dm.pack=`：在 `play/room.rs::run()` 中，将 `{"modpackId": uuid_of(&p.pack.id)?, "modpackName": p.pack.name, "packVer": p.version_name}` JSON 序列化后标准 Base64 编码，推入 `jvm`。
   * 新增 `DmStart { host_id: String, name: String, modpack_object_id: String, pack_ver: String, window: (u32, u32), allow_duplicate: bool }` 与 `enter_dm` / `start_dm`：
     * 校验 Java → `pack_install::state_in` 检查是否安装（缺失时查 `GET /modpack/{id}/version/{ver}` 返回 `Entered::NeedInstall`；安装中返 `Entered::Installing`）；
     * 已安装则拉取 `POST /modpack/infos` 验证 `supported(&pack)`（必须为 1.21.1 NeoForge，否则明确报错 `"当前仅1.21.1 NeoForge整合包支持DM房间"`）；
     * `admit_room(&format!("游玩 {}.dm", req.name), &version_id, req.allow_duplicate)`，设置 `Relaunch::DmHost { ... }`；
     * `Prepared` 设置 `dm_host_name = Some(req.name)`、`dm_open_host = Some(req.host_id)`，`run()` 注入 `-Drdi.dm.open=<host_id>`。

3. **合并列表展示（`src/hosts.rs`、`src/app.rs`）**
   * `Hosts` 新增 `pub dm_items: Vec<DmHostBrief>` 与 `replace_dm(&mut self, items: Vec<DmHostBrief>) -> bool`。
   * `App` 新增 `dm_pack_briefs: HashMap<String, crate::play::room::Brief>`，在 `load_menu`、`fetch_mine`、以及 `rooms.take_hosts_changed()` 时并发拉取 `dm.list_hosts()`：
     * 收集所有尚未缓存的 `modpack_id`（`uuid_object_id` 转 24-hex），一次 `POST /modpack/infos` 批量补全；
     * DM 服务出错时仅 `tracing::warn!`，不覆写普通房间错误提示。
   * `entries(0)`（主菜单「多人房间」磁贴）：
     * **先**遍历 `self.hosts.dm_items`，生成 `Entry`：
       * `name`: `format!("{}.dm", dm.name)`
       * `initial`: `host_placeholder(&dm.name, pack_name)`
       * `detail`: `format!("{} · {}", pack_name, dm.state.label())`（如 `"空岛整合包 · 房主在线"`）
       * `version`: `dm.pack_ver.clone()`
       * `playable`: `true`
       * `art`: `ArtSource { id: dm.id.clone(), url: pack_icon, owner: uuid_object_id(&dm.creator_id), heads: vec![] }`
       * `status`: `Online => 1, Leaving => 2, Offline | Unavailable => 0`
     * **再**拼接原有 `self.hosts.shown(false)`。
   * `refresh()` 中的 `host_list_rows`（「全部房间」页）：
     * 同样先遍历 `self.hosts.dm_items`（`id: dm.id`, `name: format!("{}.dm", dm.name)`, `modpack: format!("{} · {} · {}", pack_name, dm.pack_ver, dm.state.label())`, `icon` 走同一 `lookup_art`），再接 `self.hosts.shown(true)`。
   * 点击与重启分流：
     * `on_tile_action`（左键）与 `App::tick`（`rooms.take_play()`）与 `on_confirm_duplicate`：若 `id` 为 UUID（`is_uuid(id)`），查 `self.hosts.dm_items` 走 `start_dm_host(&ui, dm, allow_duplicate)`；否则走既有 `start_room`。

4. **引导弹窗 & DM 房间详情页（`ui/rooms.slint`、`src/rooms_ui.rs`、`src/app.rs`）**
   * **主菜单「创建房间」引导（`Rooms.guide`）**：
     * 弹窗标题 `"创建DM房间"`，步骤文案：
       1. `"1.前往「整合包」，启动对应整合包的单机模式"`
       2. `"2.创建或进入想要联机的单人存档"`
       3. `"3.进入世界后输入 /rdi host create 即可创建房间"`
       4. `"创建完成后回到此处管理房间并邀请好友"`
     * 主按钮 `"前往整合包"`，点击触发 `"guide-go"` → 关闭弹窗并切到主菜单整合包页签（`tab = 1`）。
   * **DM 房间详情页（复用 `RoomDetails` 与 `RoomDialogs`）**：
     * `rooms_ui.rs` 区分 `HostTarget::Regular(String)` / `HostTarget::Dm(String)`（`"open"` 和 `"play"` 同时接受 `hex_id` 与 `is_uuid`）；
     * 加载 DM 详情并发请求 `dm.get_host(id)` + `dm.list_members(id)`，并用 `uuid_object_id(&detail.modpack_id)` 调 `POST /modpack/infos` 获取整合包名/图标；
     * `RoomInfo` 填充：`name` 填原始 `detail.name`（界面标题渲染 `info.is-dm ? info.name + ".dm" : info.name`，这样删除二次确认框里的 `Rooms.delete-name == Rooms.info.name` 匹配原始房间名，提示清晰无歧义）、`is-dm: true`、`dm-status: detail.state.label()`、`is-owner: detail.role == Owner`、`can-view-members: true`、`can-play: true`、`needs-name: true`、`hid: detail.id`、`mid: modpack_object_id`；
     * 成员列表：用 `dm_member.skin`（或 `uuid_object_id` 走现有 3D 人物加载）渲染卡片，记录 `uuid_by_member_id` 映射；`Rooms.can-invite` 在 `is-owner && members.len() < 20` 时为 `true`；
     * 成员菜单：DM 模式下 `OWNER` 点他人仅显示「踢出」，`MEMBER` 点自己仅显示「退出房间」；
     * 按钮显隐：DM 模式下隐藏「设置」「模组」「存档」「后台」「启动」「发送命令」「重启」「停止」「强制停止」，对 `OWNER` 在标题栏显示「重命名」按钮（点击开 `rename-open` 弹窗）和「删除房间」按钮（点击开 `delete-open` 输入房间名确认弹窗），底部仅显示「开始游玩」；
     * 重命名、邀请、踢人、退出、删除成功后同步刷新详情/成员，并在重命名/退出/删除时置 `self.hosts_changed = true` 触发主菜单立即刷新。

---

### 阶段 3：实施 `client/mc/1.21.1-neoforge`

1. **新增 `DmPackContext.kt`**
   * 解析 `-Drdi.dm.pack`（Base64 UTF-8 JSON → `modpackId: UUID`, `modpackName: String`, `packVer: String`），无效格式打错误日志并返回 `Result.failure`。
   * 提供 `defaultHostName(playerName: String, modpackName: String): String`：
     ```kotlin
     val prefix = modpackName.trim().take(4)
     return if (prefix.isEmpty()) "${playerName}的世界" else "${playerName}的${prefix}"
     ```
   * 解析 `-Drdi.dm.open`（`UUID.fromString`）。

2. **统一命令到 `/rdi host ...`**
   * `RDIMain.kt` 中 `RegisterClientCommandsEvent` 注册 `Commands.literal("rdi")` 时同时挂载：
     * `.then(Commands.literal("preview")...)`（原有）
     * `.then(DmClientEvents.hostCommandBranch())`（当 `!SyncChunkIntegratedNeoForge.marking` 且 `DmConfig` 有效时提供 `create`（无参）与 `status`）。
   * `DmClientEvents.kt` 移除原有的 `registerCommands`（不再注册 `/dm`）。
   * `SyncChunkIntegratedCommands.kt` 将 `Commands.literal("dm").then(Commands.literal("chunk")...)` 改为 `Commands.literal("rdi").then(Commands.literal("host").then(Commands.literal("chunk")...))`。

3. **改造创建流程（`DmHostCreationService.kt` + `DmHttpClient.kt`）**
   * `DmHostCreationService.create()` 改为无参：
     * 读取 `DmPackContext.fromSystemProperty()`，若缺失返回失败 `"请从启动器打开整合包单机模式后再创建房间"`；
     * 读取玩家名（`Minecraft.getInstance().user.name.ifBlank { RDI.PLAYER_NAME }`），通过 `DmPackContext.defaultHostName` 生成房间名；
     * `DmHttpClient.createHost(name, modpackId, packVer, archive, mods, onProgress)` 附加 multipart 文本字段 `modpackId` 和 `packVer`；
     * 服务端返回业务错误（如已为该整合包创建过房间、超过总上限）时，在聊天栏清晰展示服务端中文消息。
   * `DmWorldCheckpointService.kt` 中 `hostPlayerId` 改为必传 `DmModFingerprints.playerId() ?: RDI.PLAYER_ID`。

4. **在线房主侧成员闸门（`DmJoinGate.kt` + `DmHostService.kt` + `DmHttpClient.kt`）**
   * `DmHttpClient.isSessionMember` 以 `X-DM-Session` 调用 `GET /hosts/{hostId}/session/members/{accountId}`，解析布尔结果，传播超时和服务错误。
   * `DmHostService` 在 `onReady` 保存房间ID、配置与会话ID，停止托管时清除上下文。
   * `DmJoinGate` 对每次DM访客登录或重连验签一次，使用签名中的玩家UUID异步查询当前资格。登录在查询期间挂起，结果返回时核对连接和托管会话仍有效，仅在结果为真时继续。非成员提示“你不是该房间成员”，查询失败或超时提示“暂时无法验证房间成员，请稍后重试”。房主本机连接沿用现有路径。

5. **一键自动进房/托管（`DmAutoOpenService.kt` + `DmClientEvents.kt`）**
   * `DmClientEvents.onScreenOpening` 在 `event.newScreen is TitleScreen` 且 `!SyncChunkIntegratedNeoForge.marking` 时，先执行 `DmParticipantSession.recordStartup()`，再标记待处理的 `-Drdi.dm.open` UUID（一次性 `AtomicBoolean`，后续退回主菜单不再重复触发）。
   * 在 `onClientTick` 中，待 `minecraft.overlay == null && minecraft.screen is TitleScreen` 时触发 `DmAutoOpenService.begin(hostId, titleScreen)`：
     * 后台线程调用 `client.getHost(hostId)`：
       1. 房间在线且有游戏端口时自动加入。正在保存退出（`Leaving`）或接管租约有效时，等待并重新查询。新托管者上线后加入，确认离线且租约已结束后才评估本地世界。网关状态未知（`Unavailable`）、网络错误或状态字段不完整时提示重试，查询失败显示具体原因并允许返回。
       2. 房间离线且本账号是上次托管者时，检查接管缓存与单人存档的房间UUID。缓存须已完整发布。服务端已有checkpoint时，只有本地记录的已确认或待确认cycle与服务端最新cycle一致才可直开。选中存档后、开始托管前再核对房间状态与最新cycle。
       3. 本地无法确认匹配或由其他账号接管时，走接管流程获取最新checkpoint。仅在服务端明确确认尚无checkpoint时才允许使用初始世界，或由上次托管者打开与该房间关联的原始单人存档。服务端仍有journal待应用或待写入PG时，等待恢复并重查。下载失败提示重试。

---

## 6. 边界条件与异常场景清单

1. **同一玩家为同一整合包重复创建**：
   * 正常路径：上传前预检拦截，返回 `"你已为该整合包创建过房间“xxx”，请先在启动器删除旧房间后再创建"`；
   * 并发双击路径：PG `host_creator_modpack_uniq` 兜底（SQLSTATE `23505`），按本次建房UUID核对后清理失败请求的目录，并返回同一提示；
   * 删除后重建：硬删除释放唯一约束，可立即重新创建。
2. **创建者删房与网关上线竞态**：
   * `delete_host` 与 `gateway_online` 共享 `commit_gate` 锁，删除前检查 `presence == Offline`、`takeovers.state == None`、`world_checkpoints.try_while_idle`。PG事务回滚时保留房间、子记录与磁盘目录。
3. **成员权限边界**：
   * 房主不能踢出自己、不能退出自己（只能删除房间）；
   * 成员满 20 人时邀请返回 `"房间成员已达上限（20人）"`；
   * 邀请不存在的 QQ 返回 `"未找到该QQ对应的账号"`；重复邀请已存在成员返回 `"该玩家已经是房间成员"`；
   * 移除成员时由dm-master核对当前托管会话。B正在托管或保存退出时，A点“踢出”会收到“该玩家正在托管房间，请等对方保存退出后再移除”。保留B的成员资格和会话，确认B离线后允许移除。对B自己退出成员列表执行同一保护。网关状态未知时提示稍后重试。成员移除与网关注册、上线及状态同步须串行核对，覆盖注册获准到上线之间的窗口。历史 `last_host_id` 单独不能证明玩家正在托管。
   * 被踢出的成员：若房间离线，无法再查/下存档/接管；若房间在线，无法通过房主端 `DmJoinGate` 成员核验重连（如已在游戏内，房主可在游戏内踢出或待其断线后无法重连）。
4. **整合包信息在主服缺失或网络短暂失败**：
   * Slint `POST /modpack/infos` 失败或整合包已下架时，DM 房间卡片仍可显示（名称 `"{name}.dm"`、副标题回退 `"未知整合包"`），仍支持打开详情页和删除。
5. **非 1.21.1 NeoForge 整合包**：
   * 启动器仅在 `1.21.1 NeoForge` 支持 DM；点击旧版本整合包的 DM 房间（理论不会产生）或从非 RDI 本地导入包执行 `/rdi host create` 时给出明确中文提示，不崩溃。
6. **Windows 路径与编码约束**：
   * `-Drdi.dm.pack` 必须用 Base64(UTF-8 JSON) 传递，严禁裸传中文参数；
   * Windows文件占用导致清理失败时保留PG任务并记录错误，后台稍后重试。玩家可立即重建，新房间使用新UUID。
7. **老世界缓存 vs 单人存档目录**：
   * 创建者原本的单人存档在 `<gameDir>/saves/<世界名>`，接管下来的世界在 `<gameDir>/rdi/dm/<hostId>/world`。`DmAutoOpenService` 本地直开时需两处都检查 `rdi/host.json` 与最新cycle。服务端已有checkpoint而旧档缺少标记时，走下载接管流程。
8. **房主自己从单人世界列表手动打开已被删除的 DM 存档**：
   * `DmHostService.autoStartIfAssociated()` 查 `GET /hosts/{id}` 失败（房间不存在）时，按现有逻辑在聊天栏提示原因、不阻塞玩家进入单人世界。

---

## 7. 技术约束与项目规范

严格遵守根目录 [AGENTS.md](../AGENTS.md)：
* **生产保护**：严禁连接或修改生产库/线上主服/`\\rdi6`，所有数据库与联调测试仅针对本地 PostgreSQL 与本地服务。
* **行尾格式**：所有文本文件使用 **LF**（`*.bat`/`*.cmd` 除外）。
* **中文排版**：中文与数字/英文之间不加多余空格（如 `最多20人`、`删除房间`、`1.21.1 NeoForge整合包`）。
* **Kotlin 规范**：4 空格缩进、`UpperCamelCase` 枚举、字符串模板紧贴中文加花括号（`"${playerName}的${prefix}"`）、可失败操作返回 `Result<T>`、新增包名用 `calebxzau.*`、已有包保留原名。
* **Slint 规范**：图标按钮优先 `CircleIconButton`、悬浮提示用 `hint:`（不用 Slint `Tooltip`）、`HostTile` 内避免给容器加 `clip`/`opacity`（femtovg 离屏层开销）。
* **工具链命令**：
  * `server/dm-master`：在 `server/dm-master/` 目录运行 `cargo fmt --check`、`cargo test`；
  * `client/launcher`：通过 Windows `pwsh.exe` 在 `client/launcher/` 目录运行 `cargo test`、`cargo check`，界面核验通过 `slint-ui` MCP + `cargo preview-run`；
  * `client/mc/1.21.1-neoforge`：通过 Windows `pwsh.exe` 运行 `.\gradlew.bat test --no-daemon`。

---

## 8. 验收标准与测试方法

### 8.1 阶段 1 验收（`server/dm-master`）
* **自动化测试**：
  * 在 `server/dm-master` 目录配置本地测试 PostgreSQL（例如 `DM_TEST_DATABASE_URL=postgres://rdi@127.0.0.1:5432/rdi_dm_test`，测试夹具自动建临时 schema 或建 `account` 测试表并跑 `0001_init.sql`），运行：
    ```bash
    cargo fmt --check
    cargo test
    ```
  * **必覆盖测试用例**：
    1. 创建房间成功写入 `host`、`host_member(OWNER)`、`host_mods`，`last_host_id == creator_id`；
    2. 同一玩家对同一 `modpack_id` 重复创建被拒绝（含并发冲突）；删除后可重建；另一玩家对同一 `modpack_id` 可创建；
    3. 按 QQ 邀请好友成功，被邀请者在 `GET /hosts` 能看到房间（`role = MEMBER`）；达到 20 人上限时拒绝；不存在的 QQ / 重复邀请返回明确中文错误；
    4. 非成员调用 `GET /hosts/{id}`、下载 `world-init` / `world-checkpoint`、申请 `takeover`、`gateway/registration` 全部被拒；
    5. 房主重命名（`PATCH /hosts/{id}`）成功，成员重命名被拒；
    6. 房主踢出成员成功，踢自己被拒；成员退出自己成功，退出他人被拒；
    7. 房主删除离线房间后，房间及子记录随事务删除。覆盖事务回滚、提交后清理前重启、目录已不存在及磁盘暂时占用。重启或重试后旧目录及任务均被移除，立即重建的新房间仍可使用。在线、退出中及接管中拒绝删除。
    8. `sync_chunk` 增删、乐观锁冲突、owner 校验、256 上限在 PG 事务下全部通过；
    9. 验证世界已应用、PG提交前重启，以及PG提交后、journal删除前重启。分别断言摘要、指纹、上传账号正确，重试不重复应用世界或覆盖新数据，最终删除journal。另测无指纹上传保留已有指纹。
    10. 当前托管会话查询指定账号，邀请和移除后分别返回真、假。失效会话和其他房间的会话被拒绝。
    11. 模拟建房事务提交成功但响应丢失、事务回滚、目录发布后进程重启及数据库暂不可查。核对时仅清理已确认无房间行的本次UUID目录。剩一个名额时并发创建两个不同整合包的房间，恰好一个成功。
    12. B托管和保存退出期间，验证移除B被拒且最终checkpoint能提交，B离线后可移除。覆盖网关注册与移除并发。

### 8.2 阶段 2 验收（`client/launcher`）
* **自动化测试**（Windows `pwsh.exe`）：
  ```powershell
  cargo test
  ```
  * **必覆盖单元测试**：
    1. `api/dm.rs`：票据缓存与 401 刷新重试、各接口反序列化、错误信封解析；
    2. `hosts.rs`：`dm_items` 更新检测与排序（DM 始终排在普通房间前面）；
    3. `play/room.rs`：`-Drdi.dm.pack` Base64 编码内容正确、`-Drdi.dm.open` 注入正确、`pack_options` 保留参数拦截生效；
    4. `rooms_ui.rs`：UUID 识别、`needs_name` 删除确认校验（必须匹配原始 `name`）、DM 成员菜单权限（仅踢人/退出）、重命名状态流转。
* **界面核验**：
  * 启动 `cargo preview-run`，通过 `slint-ui` MCP 核验：
    1. 主菜单「多人房间」与「全部房间」中 DM 房间排在普通房间前面，名称带 `.dm`，显示整合包图标与状态圆点；
    2. 点击主菜单「创建房间」只弹出 DM 引导框，点击「前往整合包」切到整合包页签；
    3. 右键 `.dm` 瓷砖打开详情页：隐藏普通房间专属按钮，显示成员列表、QQ 邀请弹窗、重命名弹窗、输入房间名二次确认删除弹窗、「开始游玩」按钮。

### 8.3 阶段 3 验收（`client/mc/1.21.1-neoforge`）
* **自动化测试**（Windows `pwsh.exe`）：
  ```powershell
  .\gradlew.bat test --no-daemon
  ```
  * **必覆盖单元测试**：
    1. `DmPackContextTest`：`-Drdi.dm.pack` 正常解码、中文整合包名无乱码、`defaultHostName` 前 4 字截断与空串回退、非法 Base64/UUID 报错；
    2. `DmHttpClient` 测试覆盖建房multipart字段、详情字段、`isSessionMember` 的账号参数、会话头及布尔响应。
    3. `DmJoinGate` 测试覆盖邀请后首次登录成功、曾登录成员被移除后持新票重连被拒、查询失败或超时被拒、会话更换时丢弃旧查询结果。
    4. `DmAutoOpenServiceTest` 覆盖在线加入、保存退出或租约有效时等待、状态未知时重试、cycle匹配直开、旧档无标记或标记不匹配时下载。覆盖下载失败、明确无checkpoint以及选档后服务端cycle发生变化。

### 8.4 端到端联调验收清单（本地 master + 本地 PG + 本地 dm-master + 本地 dm-gateway）
1. 启动本地 PG、`server/master`、`dm-master`、`dm-gateway` 与 Slint 启动器；
2. 账号 A 在启动器点「创建房间」看到 DM 引导框 → 去「整合包」选 1.21.1 NeoForge 包点「单机玩」→ 建新世界进入 → 执行 `/rdi host create` → 聊天栏显示建房成功并托管，名称为 `{A}的{包名前4字}`；
3. 再进另一单人档执行 `/rdi host create` → 被拦截提示已为该整合包创建过房间；
4. 切回 Slint 启动器：主菜单和「全部房间」最前面出现 `{A}的{包名前4字}.dm`（绿点在线、带整合包图标）；
5. 右键打开详情页 → 重命名成功 → 按 QQ 邀请账号 B（直接加入成员列表）；
6. 账号 B 登录启动器：主菜单最前面自动出现该 `.dm` 房间 → 左键点击（未装包时弹安装确认；已装包直接启动游戏）→ 进主菜单后自动连接加入账号 A 的世界；
7. B退出访客连接，A在启动器移除B。B从在线房间持新票重连时收到非成员提示。A再次邀请B，B随即可以重连。
8. A退出游戏，待房间离线后，B从Slint启动房间并接管最新checkpoint。A尝试踢出正在托管的B，核对提示并确认B仍可保存世界。B退出，待最终checkpoint提交且房间离线后，A成功移除B。
9. 账号A输入房间名确认删除后，确认旧房间业务记录已删除且可立即为同一整合包重建。等待后台清理后，确认旧UUID的目录及清理任务均已删除，新房间可正常使用。

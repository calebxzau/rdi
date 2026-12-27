# Modpack V2 PostgreSQL存储与内容架构设计方案

**MCP上传默认使用Modpack V1，只有玩家明确要求V2时才使用Modpack V2。** V2目前仅支持Minecraft 1.21.1 NeoForge，可单机游玩和DM联机，默认向所有具备上传资格的玩家开放新版本投稿。V2上传前要求进入单人世界后连续正常响应10秒，无需独立服务端进房测试。已有包不迁移。

## 服务边界

V2业务不放进`server/master`。下文按**建议方案**展开，首版在`server/dm-master`内增加独立的Rust模块，沿用同一进程、PostgreSQL和SQLx迁移。单机玩家也可访问整合包接口，无需建房、加入房间或启动游戏。

| 组件 | 职责 |
|---|---|
| `server/master` | 继续负责账号、签发DM票据、V1整合包和云端房间。保留现有通用下载服务 |
| `server/dm-master` | 在独立的`modpack`模块内处理V2查询、投稿、修订、权限、安装清单、覆盖文件传输和回收。建房事务直接校验并锁定目标修订 |
| `client/launcher` | 广场与MCP共用查询、分流和分页逻辑。按来源直连对应服务。复用DM选路与API票据刷新，上传大文件单独处理超时和续传 |
| `server/dm-gateway` | 维持游戏连接转发，整合包文件不经过游戏连接 |

- **身份与权限**。在[玩家路由](../server/dm-master/src/http.rs)下挂载独立的`/modpacks`路由组，沿用`/player/dm-ticket`签发的API票据。现有[票据](../server/dm-master/src/tickets.rs)验证玩家身份，未提供微软账号绑定状态或管理员角色。建议由数据库提供仅返回账号ID与绑定状态的只读视图，管理员按受控配置中的账号UUID识别。预检和提交都检查上传资格，账号镜像缺失时提示重试，禁止信任客户端自报权限。票据过期后同账号续传沿用上传会话和发布标识。不得用房间会话或网关凭据发布整合包。
- **流量与故障隔离**。V2使用独立的文件目录、数据库连接预算、上传与校验队列及并发上限。清单请求和流式Blob请求分设大小限制，保持房间路由原有限制。覆盖文件传输、压缩及清理不能占用房间存档上传的许可或长时间持有数据库事务。服务繁忙或空间不足时优先保障存档提交和接管。共用进程仍会共同重启，SQLx迁移失败也会阻止DM启动。上线前在本地验证迁移和并发负载。
- **平台Mod由启动器直连平台下载**。V2不使用RDI服务端的Mod加速缓存。dm-master提供清单，不缓存或代理分发平台Mod。V1现有下载与缓存机制保持不变。

## 上传分流与共存

玩家通过聊天表达传包意图，Agent全程调用启动器MCP完成草稿、分析、测试、提交和结果核验。RDI负责判定系统归属、查重、鉴权和执行。先确定玩家要新建整合包还是给已有包发版本，再选择测试流程和发布接口。下文的Version、Rev、双快照及CAS规则仅适用于V2。

| 上传目标 | 系统 | 上传前测试 | 房间 |
|---|---|---|---|
| 新建，未指定系统或指定V1，包括1.21.1 NeoForge | V1 | 沿用V1现有测试规则 | 沿用V1支持范围 |
| 新建，玩家明确要求V2，且为1.21.1 NeoForge | V2 | 单人世界加载 | 仅DM |
| 已有V1包，包括1.21.1 NeoForge | V1 | 沿用V1现有测试规则 | 保留原有房间及建房能力 |
| 已有V2包，发布新Version或新Rev | V2 | 单人世界加载 | 仅DM |

- **创建草稿**时，`modpack_upload_draft_manage action=create`的`args.source`默认为`v1`。只有玩家明确要求Modpack V2时，Agent才传`args.source=v2`。启动器从元数据识别MC版本和加载器以检查兼容性。指定V2但运行环境不兼容时直接拒绝。
- **更新只查目标系统**。创建更新草稿时，目标ID须与所选系统一致。只提供V2包的UUID不会自动选择V2。V1更新仅在V1查找整合包和版本，V2更新仅在V2查找整合包、版本和修订。另一系统的同名包或同名版本不参与匹配，也不阻止更新。目标不存在、无权限或查询失败时返回明确结果，禁止转查另一系统、自动新建或改投另一系统。
- **目标切换**由Agent根据玩家意图显式发起。复用草稿前核对来源。恢复草稿、修改普通表单字段和重试提交都沿用原系统。切换系统时用`action=edit`传入`args.source`和目标包的`args.update_modpack_id`或独立首发的`args.confirmed_new=true`，重新预检和测试。
- **接口兼容**。V1新建预检与`POST /modpack/from-upload`接受1.21.1 NeoForge，沿用账号、运行环境、名额、包名和资料校验。给已有V1包更新仍使用原ObjectId和版本名。提交超时重试须沿用原目标和发布标识。
- **统一浏览**覆盖广场、我的整合包、可上传列表、房间选包与Agent工具。启动器并行查询两个服务，保留各自的分页位置和未消费行，用来源与原生ID区分同名包。时间等可比字段按统一顺序归并，相关性分数不可比时按各自排名交错展示。单侧异常时标明缺失来源，禁止把缺页当作目标不存在。更新目标尚不明确时，Agent在聊天中消除歧义。更新查重不得使用跨系统聚合列表。云端房间选包只展示符合条件的V1包，云端建房接口拒绝V2引用。
- **存储隔离**沿用V1的MongoDB、归档、增量清单、实例目录和Blob回收规则。V2使用独立的PostgreSQL表和CAS目录。两套系统分别检查权限、房间占用和删除范围，旧实例和房间无需改名或重绑。

## 1. 设计原则与三层领域模型

Modpack V2将展示信息、玩家可见的版本和不可变修订分为三层。创建修订时引用平台内容快照与覆盖文件清单。发布失败满7天或管理员永久删除修订后，解除内容引用，保留发布记录和修订编号。

```text
modpack (UUIDv7) —— 整合包门面（名称、上传者、概要、介绍、画廊、分类、权限、统计）
 └── modpack_version (UUIDv7) —— 玩家可见的语义版本（如 1.2.1、1.2.2，绑定 mc_version、loader、changelog）
      └── modpack_rev (PK: (version_id, id=1,2,3...)) —— 不可变修订快照（created_at、loader_version）
           ├──► modpack_content_snapshot (UUIDv7) ── modpack_content_item（平台内容：Mod / 材质 / 光影）
           └──► modpack_file_manifest    (UUIDv7) ── modpack_file_entry（覆盖文件）──► modpack_blob（SHA-1 CAS）
```

以《洪荒修仙录》的两次版本发布为例。

```text
洪荒修仙录 (modpack.id = UUIDv7)
├── versionId: 019a...001 (name: 1.2.1, mc_version: 1.21.1, loader: neoforge)
│   └── rev: 1  初次发布
└── versionId: 019a...002 (name: 1.2.2, mc_version: 1.21.1, loader: neoforge)
    ├── rev: 1  初次发布        → content_snapshot #1, file_manifest #1
    ├── rev: 2  更新平台Mod     → content_snapshot #2, 复用 file_manifest #1
    └── rev: 3  调整配置        → 复用 content_snapshot #2, file_manifest #2
```

### 核心设计决策

1. **ID与时间策略**
   - `modpack`、`modpack_gallery`、`modpack_version`、`modpack_content_snapshot`、`modpack_file_manifest`主键均采用PostgreSQL 18原生`UUIDv7`（`DEFAULT uuidv7()`），**不额外存`created_at`**，时间按需通过`uuid_extract_timestamp(id)`或应用层位运算提取。
   - `modpack_rev`不使用独立UUID，采用复合主键`(version_id, id)`，其中`id`为同一`version_id`内从`1`递增的整数（`1, 2, 3...`），并显式记录`created_at TIMESTAMPTZ`。
   - `modpack`不存`updated_at`，整合包的最后内容更新时间从下属`status = 'ready'`的`modpack_rev.created_at`推断，避免修改简介或画廊时错误刷新“最近更新”排序。
2. **归属与权限语义**
   - **新建整合包首发成功才取得包名和包主身份**。校验期间及首发失败后，`modpack.status = 'unpublished'`且`owner_id IS NULL`，由首个Rev记录提交者。首发失败立即允许任何有建包资格的账号使用同一包名，失败记录不占建包名额。成功后将首发账号写入`modpack.owner_id`。外部原作者或原发布页通过`source_url`记录。
   - **整合包状态**。V2不提供整合包归档功能。首发成功后，`listed`表示公开展示，`unlisted`表示隐藏。玩家可导出`.rdipack3`文件分享隐藏包，也可直接加入有权限的DM房间。切换展示状态保留包名、建包名额、投稿设置和房间绑定。Version和Rev的撤回规则见第4.3节。
   - **默认开放新Version投稿**。沿用现有上传账号资格，所有符合资格的玩家都能给开放投稿的包发布新Version，无需先成为维护者。包主可像V1一样收紧投稿范围。关闭开放投稿后，仅包主和指定维护者可投稿。广场和MCP均显示实际贡献者。
   - **首发失败后立即开放同一版本号**。在已有整合包下，某个Version从未成功发布且校验已失败时，任何当前有权投稿新Version的玩家均可立即用该版本号重新投稿。包主和指定维护者也可接手。失败Rev的内容仍保留7天，期间不独占版本号。首次成功者成为该Version的原投稿者，整合包归属不变。
   - **包主和指定维护者有整包的版本维护权**。可上传、修改该包下的所有Version和Rev，包括其他玩家贡献的版本及修订。修改已发布内容时以目标修订为基线创建新Rev，保留原始记录。每次修订用`modpack_rev.uploader_id`记录实际提交者。仅包主和管理员可撤回版本或修订、管理维护者及投稿范围。紧急封禁仅限管理员。
   - **永久删除已发布的Rev**仅限管理员，且必须没有DM房间绑定该Rev。包主、维护者和投稿者均不因这些身份获得永久删除权。
   - **普通投稿者可继续修订自己发布的Version**。原投稿者由首次成功发布该Version的账号确定，记录在`modpack_version.uploader_id`。只要仍具备上传资格且该包开放投稿，原投稿者就可以继续发布新Rev。包主或维护者代修后，原投稿者身份不变。关闭投稿或失去上传资格后，普通投稿者不能再提交修订。重新满足条件后恢复权限。投稿不授予修改他人Version、撤回修订或管理整包的权限。
   - V2按`owner_id`独立计算每个普通账号拥有的整合包数量，上限10个。向别人的包贡献版本不占用自己的建包名额。已取得包主身份的V2包名在去除首尾空格、忽略大小写后唯一，允许与V1重名。版本名在所属包内按同样规则查重。
3. **MC版本与Loader归属**
   - `modpack_version`记录`mc_version`和`loader`。当前V2仅接受`1.21.1`与`neoforge`的组合。整合包自己的版本名不参与分流。
   - `modpack_rev.loader_version`记录本次测试和安装所用的NeoForge具体版本号。更换加载器小版本需要重新测试并发布新Rev。
4. **平台内容与覆盖文件分表 + 双不可变快照复用**
   - **平台内容（`modpack_content_item`）**：仅包含`mod`、`respack`、`shaderpack`三类，支持`curseforge`、`modrinth`、`github`三家平台。**不设平台DataPack**，因为绝大多数整合包的数据包均为魔改/自写，直接归入覆盖文件（如`kubejs/data/`、`global_packs/`、`config/openloader/`、`datapacks/`）。
   - **平台决定Hash算法**。平台内容只保存一份`hash`，算法由`platform`确定。发布、安装、修复、分享包导入导出和本地缓存复用均按该算法核对文件及`file_size`，无需额外的统一摘要字段。
     - `curseforge`使用Murmur2（UInt32十进制字符串，`0..4294967295`），沿用启动器的[平台指纹算法](../client/launcher/src/digests.rs#L49)。
     - `modrinth`使用SHA-1（40位小写十六进制）。
     - `github`使用SHA-256（64位小写十六进制）。
   - **GitHub下载地址规则**：不额外存`download_url`，约定`project_id`为`owner/repo`、`file_id`为`tag/assetName`，由服务端/客户端确定性拼出`https://github.com/${project_id}/releases/download/${file_id}`。
   - **覆盖文件**由`modpack_file_manifest`、`modpack_file_entry`和`modpack_blob`保存。配置、KubeJS脚本、魔改数据包和自制Mod等非平台文件采用全局SHA-1 CAS去重。
   - **平台Mod只保存清单记录**。平台Mod文件不写入覆盖文件CAS。启动器优先复用玩家本地校验通过的文件，缺失或损坏时按清单从CurseForge、Modrinth或GitHub获取指定文件并核对Hash和大小。保留历史Rev及其清单不保证第三方文件永久可下载。
   - **双快照复用**允许更新平台Mod时复用旧`file_manifest_id`，修改配置时复用旧`content_snapshot_id`。读取指定修订无需回放历史差异。
5. **单机和DM共用一份安装清单**
   - V2保留作者客户端包中标为`server`的Mod。单人世界和DM依靠内置服务器运行结构生成等逻辑。测试、发布和安装共用一份清单，按文件覆盖关系和已知不兼容规则选取Mod，忽略`client`、`server`、`both`和`unknown`标签。V2不接收独立服务端包，也不合并`server-overrides`。
   - **世界初始化由整合包决定**。V2沿用作者提供的Mod、配置、脚本、数据包和内置地图。玩家通过单人“创建世界”进入作者设计的开局，RDI不覆盖生成器设置。必须打开现成存档的整合包按第4.1节处理。
   - **V2不依赖BaseWorld**。无需单独创建、上传、选择或绑定地图模板。V1继续使用现有地图模板系统。DM建房上传房主实际打开的世界，进房和接管使用DM保存的世界快照。更新或修复整合包不得覆盖玩家存档或房间世界。

### Version与Rev的选择

| 玩家意图 | 处理 |
|---|---|
| 仅改简介、图标、分类或广场展示状态 | 更新资料，不创建Rev，不重测 |
| 投稿尚未使用的版本号 | 创建新Version，首个Rev从1开始 |
| 同一版本号此前只有失败记录 | 按新Version投稿权限受理，沿用Version ID并递增Rev号 |
| 修配置、增删或升级Mod、更换NeoForge小版本 | 默认在目标Version下提交新Rev |
| 重传已成功发布过的版本号 | Agent说明将产生新Rev，玩家确认且有修订权限后再提交 |
| 回滚内容 | 拷贝指定历史快照作为新Rev的基线，记录原因，重新测试并发布 |

Agent结合玩家意图提出建议，提交前展示目标包、Version、操作类型和内容变更。玩家可另选有权限的目标。V2所有内容变更均经过草稿和单人测试。已发布清单不可原地修改，V1的直接编辑和重建接口不得用于V2。

### 隐藏包与文件分享

- **公开查询**。dm-master在分页和统计前只选取`listed`包。广场、公开搜索、推荐、房间公开选包和MCP的公开查询遵守相同规则。隐藏包即使开放投稿，也不进入面向所有玩家的可投稿列表。包主和指定维护者仍可在个人管理列表找到该包。
- **文件分享**。公开包和隐藏包均通过启动器从已安装实例导出完整的`.rdipack3`文件。包内带齐平台Mod，接收者可直接使用校验通过的文件，避免逐个从平台下载。默认分享该Rev发布时的原始内容。玩家明确选择“包含本地修改”后，可附带自装Mod和修改过的配置。玩家自行传递文件，接收者通过启动器导入。V2不提供链接式分享或精简导出。导出文件无需重新发布或上传至dm-master。文件可转发，隐藏功能不提供私有访问控制。持有文件不授予投稿、管理或DM房间成员权限。
- **DM联机**。有权加入房间的玩家无需事先取得或导入`.rdipack3`。启动器按房间绑定的包ID、Version和Rev获取清单，继续执行第4.3节的成员、修订状态和指纹检查。
- **包名查重**。V2建包查重包含隐藏包。与隐藏包重名时只向玩家和Agent提示包名已占用，不返回隐藏包ID或作者资料，也不自动转成向该包投稿。

### 默认安装版本

**未指定版本时，默认安装最近发布且当前可用的Version，所有投稿者一视同仁。** 版本列表及安装确认显示版本号、原投稿者和当前修订提交者。玩家明确指定的目标和DM房间绑定优先。

1. 在至少有一个`ready`修订的Version中按首次成功发布时间`published_at`倒序选择，时间相同按Version ID稳定排序。版本名仅作展示，不按字符串或语义版本号排序。
2. 选中Version后取其编号最大的`ready`修订。记录安装目标，传输途中不追随新发布。没有可用Version时明确提示。
3. 例如包主发布1.2.0后，普通玩家投稿1.3.0并通过校验，默认安装1.3.0。维护者随后修复1.2.0会刷新包的“最近更新”时间，默认安装仍为1.3.0。若1.3.0全部撤回，新的默认安装才回到1.2.0。已有DM房间保持原绑定。

---

## 2. PostgreSQL 18 DDL

### 2.1 dm-master整合包表（建议SQLx迁移`0003_modpack_v2.sql`）

```sql
-- =========================================================
-- 1. 整合包门面层（展示、分类、画廊、权限、统计）
-- =========================================================

CREATE TABLE modpack (
    id          UUID PRIMARY KEY DEFAULT uuidv7(),
    owner_id    UUID REFERENCES account(id), -- 首发成功时填写
    name        TEXT NOT NULL,
    summary     TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    icon_url    TEXT,
    source_url  TEXT,
    open_contributions BOOLEAN NOT NULL DEFAULT TRUE,
    status      TEXT NOT NULL DEFAULT 'unpublished',

    CONSTRAINT modpack_name_not_blank CHECK (char_length(BTRIM(name)) > 0),
    CONSTRAINT modpack_icon_url_not_blank CHECK (icon_url IS NULL OR char_length(BTRIM(icon_url)) > 0),
    CONSTRAINT modpack_source_url_not_blank CHECK (source_url IS NULL OR char_length(BTRIM(source_url)) > 0),
    CONSTRAINT modpack_status_valid CHECK (status IN ('unpublished', 'listed', 'unlisted')),
    CONSTRAINT modpack_owner_status CHECK ((status = 'unpublished') = (owner_id IS NULL))
);

CREATE INDEX idx_modpack_owner ON modpack (owner_id) WHERE owner_id IS NOT NULL;
CREATE UNIQUE INDEX uq_modpack_name ON modpack (lower(btrim(name))) WHERE owner_id IS NOT NULL;
CREATE INDEX idx_modpack_listed ON modpack (id DESC) WHERE status = 'listed';

CREATE TABLE modpack_category (
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    category   TEXT NOT NULL,

    PRIMARY KEY (modpack_id, category),
    CONSTRAINT modpack_category_not_blank CHECK (char_length(BTRIM(category)) > 0)
);

CREATE INDEX idx_modpack_category_cat ON modpack_category (category, modpack_id);

CREATE TABLE modpack_gallery (
    id          UUID PRIMARY KEY DEFAULT uuidv7(),
    modpack_id  UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    url         TEXT NOT NULL,
    title       TEXT,
    description TEXT,
    featured    BOOLEAN NOT NULL DEFAULT FALSE,
    ordering    INT NOT NULL DEFAULT 0,

    CONSTRAINT modpack_gallery_url_not_blank CHECK (char_length(BTRIM(url)) > 0)
);

CREATE INDEX idx_modpack_gallery_modpack ON modpack_gallery (modpack_id, ordering, id);
CREATE UNIQUE INDEX uq_modpack_gallery_featured ON modpack_gallery (modpack_id) WHERE featured;

CREATE TABLE modpack_maintainer (
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES account(id) ON DELETE CASCADE,

    PRIMARY KEY (modpack_id, account_id)
);

CREATE INDEX idx_modpack_maintainer_account ON modpack_maintainer (account_id);

CREATE TABLE modpack_stats (
    modpack_id    UUID PRIMARY KEY REFERENCES modpack(id) ON DELETE CASCADE,
    play_count    BIGINT NOT NULL DEFAULT 0 CHECK (play_count >= 0),
    play_time_sec BIGINT NOT NULL DEFAULT 0 CHECK (play_time_sec >= 0)
);

CREATE INDEX idx_modpack_stats_popular ON modpack_stats (play_time_sec DESC, play_count DESC);

-- =========================================================
-- 2. 不可变内容快照与CAS-Blob层
-- =========================================================

-- 平台内容不可变快照头（Mod / 材质 / 光影）
CREATE TABLE modpack_content_snapshot (
    id         UUID PRIMARY KEY DEFAULT uuidv7(),
    item_count INT NOT NULL DEFAULT 0 CHECK (item_count >= 0),
    total_size BIGINT NOT NULL DEFAULT 0 CHECK (total_size >= 0)
);

CREATE TABLE modpack_content_item (
    snapshot_id UUID NOT NULL REFERENCES modpack_content_snapshot(id) ON DELETE CASCADE,
    platform    TEXT NOT NULL,
    type        TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    file_id     TEXT NOT NULL,
    slug        TEXT NOT NULL,
    hash        TEXT NOT NULL,
    file_size   BIGINT NOT NULL CHECK (file_size >= 0),
    required    BOOLEAN NOT NULL DEFAULT TRUE,
    target_path TEXT,

    PRIMARY KEY (snapshot_id, platform, project_id, file_id),
    CONSTRAINT modpack_content_platform_valid CHECK (platform IN ('curseforge', 'modrinth', 'github')),
    CONSTRAINT modpack_content_type_valid CHECK (type IN ('mod', 'respack', 'shaderpack')),
    CONSTRAINT modpack_content_ids_not_blank CHECK (
        char_length(BTRIM(project_id)) > 0 AND
        char_length(BTRIM(file_id)) > 0 AND
        char_length(BTRIM(slug)) > 0
    ),
    CONSTRAINT modpack_content_target_path_not_blank CHECK (
        target_path IS NULL OR char_length(BTRIM(target_path)) > 0
    ),
    -- GitHub约定 project_id = owner/repo, file_id = tag/assetName，直接拼出Release URL
    CONSTRAINT modpack_content_github_identity CHECK (
        platform <> 'github' OR (
            project_id ~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$' AND
            file_id ~ '^[^/\s]+/[^/\s]+$'
        )
    ),
    -- 按平台强校验Hash算法格式：CF=Murmur2(UInt32), MR=SHA-1, GH=SHA-256
    CONSTRAINT modpack_content_hash_format CHECK (
        (platform = 'curseforge' AND hash ~ '^[0-9]{1,10}$' AND hash::bigint BETWEEN 0 AND 4294967295) OR
        (platform = 'modrinth'   AND hash ~ '^[0-9a-f]{40}$') OR
        (platform = 'github'     AND hash ~ '^[0-9a-f]{64}$')
    )
);

-- 全局CAS Blob元数据。SHA-1与raw_size按最终安装文件计算，stored_size为实际编码后的字节数
CREATE TABLE modpack_blob (
    sha1        BYTEA PRIMARY KEY CHECK (octet_length(sha1) = 20),
    raw_size    BIGINT NOT NULL CHECK (raw_size >= 0),
    stored_size BIGINT NOT NULL CHECK (stored_size >= 0),
    codec       SMALLINT NOT NULL CHECK (codec IN (0, 1, 2)), -- 0 = raw, 1 = zstd, 2 = zstd_delta
    zip_profile SMALLINT CHECK (zip_profile = 1), -- NULL = 原样，1 = ZIP和JAR共用STORE + Zstd传输、Deflate安装规则
    base_sha1   BYTEA REFERENCES modpack_blob(sha1) ON DELETE RESTRICT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    trashed_at  TIMESTAMPTZ, -- 移入回收站的时间，NULL表示在用目录中的文件
    CHECK ((codec = 2) = (base_sha1 IS NOT NULL)),
    CHECK (zip_profile IS NULL OR codec IN (1, 2)),
    CHECK (base_sha1 IS NULL OR base_sha1 <> sha1)
);

CREATE INDEX idx_modpack_blob_created_at ON modpack_blob (created_at) WHERE trashed_at IS NULL;
CREATE INDEX idx_modpack_blob_trashed_at ON modpack_blob (trashed_at) WHERE trashed_at IS NOT NULL;
CREATE INDEX idx_modpack_blob_base ON modpack_blob (base_sha1) WHERE base_sha1 IS NOT NULL;

-- 覆盖文件不可变清单头（config / kubejs / 魔改数据包 / 自制文件）
CREATE TABLE modpack_file_manifest (
    id             UUID PRIMARY KEY DEFAULT uuidv7(),
    file_count     INT NOT NULL DEFAULT 0 CHECK (file_count BETWEEN 0 AND 50000),
    total_raw_size BIGINT NOT NULL DEFAULT 0 CHECK (total_raw_size >= 0), -- 按本次发布的授权上限校验，清单可跨Rev复用
    manifest_sha1  BYTEA CHECK (manifest_sha1 IS NULL OR octet_length(manifest_sha1) = 20)
);

CREATE TABLE modpack_file_entry (
    manifest_id UUID NOT NULL REFERENCES modpack_file_manifest(id) ON DELETE CASCADE,
    path        TEXT NOT NULL CHECK (char_length(BTRIM(path)) > 0),
    blob_sha1   BYTEA NOT NULL REFERENCES modpack_blob(sha1), -- 默认RESTRICT，防止误GC仍在使用的Blob
    policy      SMALLINT NOT NULL DEFAULT 0 CHECK (policy IN (0, 1)), -- 0 = managed, 1 = if_missing

    PRIMARY KEY (manifest_id, path)
);

CREATE INDEX idx_modpack_file_entry_blob ON modpack_file_entry (blob_sha1);

-- =========================================================
-- 3. 版本与修订层
-- =========================================================

CREATE TABLE modpack_version (
    id         UUID PRIMARY KEY DEFAULT uuidv7(),
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE RESTRICT,
    uploader_id UUID REFERENCES account(id), -- 首次成功发布该Version的账号，后续Rev不改写
    published_at TIMESTAMPTZ,
    name       TEXT NOT NULL,
    mc_version TEXT NOT NULL,
    loader     TEXT NOT NULL,
    changelog  TEXT NOT NULL DEFAULT '',

    CONSTRAINT modpack_version_first_publication CHECK ((published_at IS NULL) = (uploader_id IS NULL)),
    CONSTRAINT modpack_version_name_not_blank CHECK (char_length(BTRIM(name)) > 0),
    CONSTRAINT modpack_version_runtime_valid CHECK (mc_version = '1.21.1' AND loader = 'neoforge')
);

CREATE UNIQUE INDEX uq_modpack_version_name ON modpack_version (modpack_id, lower(btrim(name)));
CREATE INDEX idx_modpack_version_published ON modpack_version (modpack_id, published_at DESC, id DESC)
    WHERE published_at IS NOT NULL;
-- 同时作为DM房间校验版本归属的复合外键目标。
CREATE UNIQUE INDEX uq_modpack_version_modpack ON modpack_version (modpack_id, id DESC);
CREATE INDEX idx_modpack_version_filter ON modpack_version (mc_version, loader, modpack_id);

CREATE TABLE modpack_rev (
    version_id          UUID NOT NULL REFERENCES modpack_version(id) ON DELETE RESTRICT,
    id                  INT NOT NULL CHECK (id > 0),
    publication_id      UUID NOT NULL UNIQUE,
    uploader_id         UUID NOT NULL REFERENCES account(id), -- 本次Rev的实际提交者
    note                TEXT NOT NULL DEFAULT '',
    loader_version      TEXT NOT NULL,
    content_snapshot_id UUID REFERENCES modpack_content_snapshot(id),
    file_manifest_id    UUID REFERENCES modpack_file_manifest(id),
    status              TEXT NOT NULL DEFAULT 'building',
    fail_reason         TEXT,
    failed_at           TIMESTAMPTZ,
    purged_at           TIMESTAMPTZ,
    purged_by           UUID REFERENCES account(id),
    parent_version_id   UUID,
    parent_rev_id       INT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (version_id, id),
    CONSTRAINT modpack_rev_loader_version_not_blank CHECK (char_length(BTRIM(loader_version)) > 0),
    CONSTRAINT modpack_rev_status_valid CHECK (status IN ('building', 'ready', 'failed', 'yanked', 'blocked', 'purged')),
    CONSTRAINT modpack_rev_purge_valid CHECK (
        (status = 'purged' AND purged_at IS NOT NULL AND purged_by IS NOT NULL)
        OR
        (status <> 'purged' AND purged_at IS NULL AND purged_by IS NULL)
    ),
    CONSTRAINT modpack_rev_content_refs CHECK (
        (status <> 'purged' AND content_snapshot_id IS NOT NULL AND file_manifest_id IS NOT NULL)
        OR
        (status IN ('failed', 'purged') AND content_snapshot_id IS NULL AND file_manifest_id IS NULL)
    ),
    CONSTRAINT modpack_rev_failure_valid CHECK (
        (status = 'failed' AND failed_at IS NOT NULL AND fail_reason IS NOT NULL AND BTRIM(fail_reason) <> '')
        OR
        (status <> 'failed' AND failed_at IS NULL AND fail_reason IS NULL)
    ),
    CONSTRAINT modpack_rev_parent_pair CHECK ((parent_version_id IS NULL) = (parent_rev_id IS NULL)),
    CONSTRAINT modpack_rev_parent_fk FOREIGN KEY (parent_version_id, parent_rev_id)
        REFERENCES modpack_rev(version_id, id) ON DELETE SET NULL
);

CREATE UNIQUE INDEX uq_modpack_rev_building ON modpack_rev (version_id) WHERE status = 'building';
CREATE INDEX idx_modpack_rev_ready ON modpack_rev (version_id, id DESC) WHERE status = 'ready';
CREATE INDEX idx_modpack_rev_created ON modpack_rev (created_at DESC) WHERE status = 'ready';
CREATE INDEX idx_modpack_rev_content_snapshot ON modpack_rev (content_snapshot_id);
CREATE INDEX idx_modpack_rev_failed_cleanup ON modpack_rev (failed_at)
    WHERE status = 'failed' AND file_manifest_id IS NOT NULL;
CREATE INDEX idx_modpack_rev_file_manifest ON modpack_rev (file_manifest_id);
```

### 2.2 DM房间绑定（建议SQLx迁移`0004_host_modpack_v2.sql`）

现有DM表仅变更[`host`](../server/dm-master/migrations/0001_init.sql)，保留[`0002_world_v3.sql`](../server/dm-master/migrations/0002_world_v3.sql)中的存档版本和建房回执字段。无需回填已有房间。

| `host`字段 | V1整合包 | V2整合包 |
|---|---|---|
| `modpack_id`（已有） | ObjectId转换的UUID | 原生整合包UUID |
| `pack_ver`（已有） | 用于定位的版本名 | 从目标Version取得的展示名称 |
| `modpack_version_id`（新增） | NULL | `modpack_version.id` |
| `modpack_rev_id`（新增） | NULL | 该Version下的`modpack_rev.id` |

```sql
ALTER TABLE public.host
    ADD COLUMN modpack_version_id UUID,
    ADD COLUMN modpack_rev_id INT,
    ADD CONSTRAINT host_modpack_version_fk
        FOREIGN KEY (modpack_id, modpack_version_id)
        REFERENCES public.modpack_version (modpack_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT host_modpack_rev_fk
        FOREIGN KEY (modpack_version_id, modpack_rev_id)
        REFERENCES public.modpack_rev (version_id, id) MATCH FULL ON DELETE RESTRICT;

CREATE INDEX host_modpack_rev_idx
    ON public.host (modpack_version_id, modpack_rev_id)
    WHERE modpack_version_id IS NOT NULL;
```

- 两个新增字段同时为空时按V1读取，禁止仅填一个。两个复合外键分别保证版本属于该整合包、修订属于该版本，并阻止删除仍被房间引用的行。外键无法阻止将修订状态更新为`purged`，建房、换版和永久删除须按第4.3节锁定同一修订行。保留现有`UNIQUE (creator_id, modpack_id)`，同一创建者对同一整合包仍限一个房间。
- 建房请求按来源校验字段，V2缺少修订引用时拒绝创建。首次建房只接受可用的`ready`修订，将引用与初始世界、成员和Mod指纹一同提交。相同请求重试先查原回执，避免改绑最新修订。存档检查点和接管不改变整合包引用。
- `host_mods`继续存运行时指纹。`host_member`、`sync_chunk`、`host_cleanup`职责不变。这四张表均无需修改DDL。
- 既有`account`继续由`server/master`的Flyway维护。沿用[`grant-startup.sql`](../server/dm-deploy/grant-startup.sql)的账号外键权限，另授予上传资格视图的读取权限。V2无需加载地图模板表、申请其权限或访问模板目录。dm-master沿用[启动迁移](../server/dm-master/src/db.rs)，先建V2表再给房间加外键，两个迁移由同一角色管理。保留已应用的迁移文件。

---

## 3. CAS-Blob存储与压缩规范

DM的`config.toml`新增可选的`[modpack]`配置段。覆盖文件根目录默认使用`./modpack`，最低剩余空间默认为10GiB。省略整个配置段或其中任一字段时使用相应默认值。

```toml
[modpack]
data_dir = './modpack'
min_free_mib = 10240
```

- **路径解析**沿用[DM配置规则](../server/dm-deploy/README.md#配置核对)，支持绝对路径，相对路径以dm-master进程的工作目录为基准。`master.data_dir`继续管理DM存档，两个目录独立配置。更换路径时需同步迁移已有文件。
- **磁盘空间**。V2不设存储总容量上限。`modpack.min_free_mib`以MiB为单位，默认10,240MiB（10GiB）。与DM存档共用磁盘时，这部分余量优先供存档写入。
- **并发写入**。dm-master在同一文件系统上统一检查并预留写入空间。从当前可用字节数中扣除其他任务已预留但尚未写入的字节，以及本次上传、校验和编码期间预计新增的峰值占用。已落盘的临时文件和回收站文件不重复扣减。预计剩余空间恰好达到阈值时允许写入，低于阈值时拒绝新增文件并通过MCP报告空间不足。已有文件仍可下载和复用。需要扩大预留时重新检查，任务完成、中断或失败时释放未用额度。
- **每日上传量**。V2对所有账号均不设每日上传字节数上限。同一账号当天可连续上传多个Rev，每个Rev独立校验大小和文件数。并发上限和磁盘余量检查仍然生效。
- **单个Rev的大小**。完整覆盖文件清单默认上限为1GiB（1,073,741,824字节）。作者预制地图与其他覆盖文件一起按最终安装路径累加`raw_size`，包括复用的旧文件。同一内容出现在两个路径时计两次。平台内容不计入。单个文件可占满本次发布的有效上限。
- **管理员单独放宽**。仅管理员可为本次发布指定更高的字节上限。dm-master在服务端上传会话中记录批准人、时间和批准额度，绑定`publication_id`、上传账号、发布目标及最终清单摘要。相同请求重试沿用批准，更换目标、修改清单或另发Rev均不继承。客户端不能自行指定额度。放宽仅影响总字节数，文件数、磁盘余量及玩家存档保护规则保持不变。
- **单个Rev的文件数**。完整覆盖文件清单最多包含50,000个文件。按最终安装路径计数，复用的旧文件也计入，同一Blob在不同路径分别计数。每个ZIP或JAR仅计一个文件，内部条目、平台内容和空目录均不计入。
- **实际磁盘占用**。所有V2整合包、Version和Rev按文件内容共享Blob。仅更新平台Mod时复用覆盖文件清单。改动覆盖文件时保存新的完整清单，文件改名可以复用原Blob。首版支持服务端Zstd二进制差分（Delta），全局缺失的文件可独立存储或仅保存相对基础文件的差分。历史Rev及差分引用的文件继续保留。
- **配置兼容**。dm-master和dm-gateway共用`server/dm-config`，均会拒绝未知字段。先升级读取同一份配置的两个程序，再显式添加`[modpack]`。只有dm-master读写整合包文件。
- **物理路径**。在`modpack.data_dir`下，按SHA-1小写40位十六进制将文件存入`blobs/<sha1[0..2]>/<sha1[2..4]>/<sha1>`。回收站`trash/`沿用相同的两级目录和文件名，上传临时文件存入`staging/<publication_id>/`。三个目录须位于同一文件系统，以便原子重命名。
- **回收站占用**。符合第4.4节回收条件的Blob移入回收站后保留7天。移动无需复制文件，仍占用磁盘空间，实际删除后才释放。空间不足时按磁盘余量规则限制新增文件，不提前清空回收站。过期上传的临时文件直接清理。
- **中断续传**。dm-master自最后一次有效上传活动起保留未提交会话和临时文件24小时。服务端持久化最后活动时间、已接收进度及会话关联的Blob。创建会话时开始计时，成功写入新分片或完成文件校验后重新计时。查询进度、刷新票据和重复请求不延长保留期。服务重启后按原进度和时间恢复。
- **文件身份**。先按原始文件识别平台内容。平台文件直接使用平台原件。覆盖文件的`sha1`和`raw_size`统一按单人测试及最终安装使用的文件字节计算。标准化后的归档允许与作者原件的整体Hash不同。
- **非平台ZIP和JAR共用一套流程**（`zip_profile = 1`）。启动器在草稿阶段将归档内各条目以STORE模式重打包，再对整个归档做Zstd压缩，以`.zip.zst`或`.jar.zst`传输。单人测试和玩家安装均解开外层Zstd，再用相同规则将条目重新压缩为Deflate，保留原安装路径及`.zip`或`.jar`文件名。玩家的源包不变。
  - **签名和嵌套文件**。签名不影响流程选择。`META-INF`中的清单、签名文件和其他条目均保留原始内容。嵌套ZIP和JAR按普通条目原样保留，不递归重打包。
  - **确定性**。启动器和dm-master共用带版本的Rust实现，明确条目顺序、文件名编码、时间戳、附加字段、Deflate实现和参数。保留条目名称、顺序及内容。规则变更时分配新版本并保留旧版读取能力。不得因系统或依赖升级而改变历史安装结果。
  - **校验与回退**。在草稿测试前检查条目、展开大小和临时空间，限制内存和实际解压输出。无法无损保留条目或无法稳定重建时，在测试前回退到按原件处理。服务端独立验证传输内容，按相同规则生成最终安装字节并核对Hash和大小。安装校验失败时明确报错，不得改用其他规则。
- **其他文件独立存储**（`zip_profile IS NULL`）。可直接保存原件（`codec = 0`）或使用普通Zstd（`codec = 1`）。文本和脚本尝试Zstd等级3~6，压缩后小于原大小的95%才采用。图片和音频等已压缩媒体默认保存原件。其他归档可对原件尝试普通Zstd。
- **服务端Delta**（`codec = 2`）。首版仅优化服务器落盘。启动器上传完整的缺失文件，下载时由dm-master还原完整传输内容。标准化ZIP和JAR均以STORE归档字节计算差分，独立存储和传输均使用外层Zstd。其他文件以安装字节计算差分。客户端无需持有旧版。
  - **基础文件**。dm-master从同一整合包已授权的基线修订中按安装路径查找旧Blob。若旧Blob为Delta，直接使用它引用的独立基础文件。生成差分前保护基础文件免受GC，直至登记完成。写入时在事务内确认`base_sha1`指向`trashed_at IS NULL`、`codec IN (0, 1)`且`zip_profile`相同的可用文件，禁止多层差分。
  - **选择编码**。初始建议对超过8MiB且有基础文件的覆盖文件尝试Zstd差分，差分小于独立存储大小的70%才采用。生成后先还原并核对SHA-1和大小。无合适基础、收益不足或压缩资源不足时采用独立存储。限制压缩和还原的并发、内存及临时空间，确保已写入的差分能在读取预算内还原。
  - **不可变性**。服务端先将上传内容流式写入临时文件，校验后在事务外完成编码。取得目标Blob的互斥锁后再次查重，仅复用在用目录中的可用文件。命中回收站时按第4.4节恢复。新文件原子落盘后登记编码、大小和基础引用。释放锁前持久化上传会话对该文件的引用。并发上传不得覆盖已有文件。落盘后若登记失败，需先清理或隔离未登记文件再重试，防止磁盘内容与编码记录不一致。
- **文件同步策略（`modpack_file_entry.policy`）**：
  - `0 = managed`：由整合包完全接管，版本/rev更新时强制同步为新清单内容，从新清单移除则删除。
  - `1 = if_missing`仅在目标文件不存在时写入，保留玩家已有的个人设置。

---

## 4. 核心业务流程与校验不变量

### 4.0 V2传包时判别地图来源

在启动器[传包提示词](../client/launcher/src/plaza/upload_guide.rs)中引导Agent先分析草稿。V2的`modpack_upload_draft_query action=analyze`发现地图候选时返回以下提示，沿用现有工具分组。V1保持现有规则。

> 只随包发布作者为整合包预制的地图。根据作者说明、原始发行包中的文件、任务或开局脚本的引用判断每张地图的来源。仅凭目录名、地图名称或存在`level.dat`无法确认来源。玩家自己创建、游玩、备份或从DM同步的世界和测试存档全部排除。即使玩家从预制地图开局，也只能选用作者发布的原始副本。不要把游玩后的副本清理一下再上传。来源不明时默认排除。如果该地图是开局必需的，请通过聊天向玩家索取作者原包或可核实的来源，找到原始副本后再测试和提交。

- **本地分析**。在发送文件清单、Hash或内容前，启动器从待上传源包中列出可能的世界目录和归档内地图，包括非标准路径、备份和ZIP/JAR内的存档。向Agent返回候选ID、来源、相对路径、大小和可核对的说明或配置引用。世界文件特征用于发现候选，来源由Agent判别。无需读取或展示玩家位置、背包和聊天等私人数据。
- **按整张地图筛选**。候选默认不进入发布清单。Agent通过`modpack_upload_draft_manage action=edit`指定确认属于作者预制地图的候选ID及依据。启动器校验候选属于当前草稿和源文件摘要，按整个存档目录纳入或排除。归档内混有个人存档且无法安全分离时，排除该归档，若为必需文件则要求干净原件。保留源包，不修改本地世界。
- **提交前复核**。先应用筛选，再计算清单和大小、准备隔离测试实例。仅从筛选后的清单预检和上传Blob。测试和提交前复核候选内容，来源或文件变化后重新判别并重测。管理员放宽大小限制不能使玩家存档进入发布清单。

### 4.1 V2上传前的单人世界加载测试

新建包、发新版本和上传修订都使用同一项本地测试。启动器和Agent共用测试结果。V2无需启动独立服务端、连接测试房间或创建DM房间。V1保留现有测试和豁免规则。

1. **准备实例**。启动器检查筛选后的覆盖文件数量，完成第3节的ZIP和JAR标准化，按最终安装文件生成清单。超过50,000个文件或本次发布的有效大小上限时，通过MCP返回实际值和上限，暂不启动测试。仅大小超限时可由管理员单独放宽，重新预检通过后继续原草稿。使用与安装相同的还原流程在隔离目录组装客户端，使用目标MC和NeoForge版本。测试世界与玩家存档分开，测试生成的世界、日志和配置变动不回写草稿。
2. **按作者设计的方式开局**。默认走游戏内单人“创建世界”流程，保留整合包的默认选项和自定义开局逻辑，禁止用通用空白世界或已有测试存档替代。若作者要求打开随包提供的现成存档，Agent根据说明和MCP列出的源包内容识别目标，启动器从待发布内容组装隔离副本并加载。必需存档缺失或加载失败时阻止提交。
3. **连续正常响应10秒**。确认玩家进入目标世界、内置服务器正常推进且客户端能响应后开始计时。加载时间不计入，失去响应时中断计时，恢复后重新累计连续10秒。该时长只适用于V2。
4. **记录结果**。绑定草稿目标、测试类型、开局方式、所用内置存档（如有）、运行库版本和最终安装清单摘要。崩溃、超时、取消或未能确认进世界时阻止提交，向玩家和Agent返回失败阶段、原因及可用日志。
5. **提交前复核**。修改开局方式、目标存档、Mod、覆盖文件或加载器版本后重新测试。仅编辑简介等展示信息可复用结果。切换目标后重新核对测试类型和内容，V1进房测试与V2单人测试不可互认。同次发布的网络重试复用匹配的结果和发布标识。

单人测试只证明该清单能加载单人世界。DM建房、加入和接管由产品集成测试覆盖，无需玩家每次上传都执行。

RDI运行库已提供`zstd-jni`。V2上传测试、单人游玩和DM联机共用[剥离逻辑](../client/launcher/src/modpack_v2/zstd_jni.rs)，按NeoForge JarJar坐标`com.github.luben:zstd-jni`移除内嵌JAR和对应声明。仅替换有冲突的运行副本，保留源包、草稿、DLC缓存和发布清单中的原件。

正式实例在`.rdi`目录[记录原件和运行副本](../client/launcher/src/modpack_v2/zstd_jni/session.rs)。多开共用运行副本，最后一个游戏退出后恢复原件。启动器异常退出后，下次启动、安装、修复或导出前会检查恢复记录。玩家自行替换或删除的Mod保留当前状态，旧原件留在`.rdi/v2-backups/`。

### 4.2 发布新Rev

1. **权限和目标校验**。先验证账号身份。原请求重试先按`publication_id`核对账号、目标、操作和内容，已有回执时直接返回，避免后来的同名包或名额变化干扰重试。新请求由dm-master复核上传资格、目标系统及MC与加载器组合。
   - 新建包时仅对`owner_id IS NOT NULL`的V2包查重，按当前账号持有的包数预检名额。预检和校验期间均不预留包名或名额。`unpublished`记录不进入广场、我的整合包、可投稿列表或房间选包，禁止以其ID作为已有包更新。提交者可凭原发布标识查询进度和回执。
   - 向已有包发新Version时检查开放投稿设置和版本名。对已成功发布的Version，包主和指定维护者可以发布新Rev。普通投稿者还须同时满足`modpack.open_contributions = TRUE`和`modpack_version.uploader_id = 当前账号ID`。最新Rev的提交者不参与这项判断。可上传列表、预检和提交执行相同的授权规则，MCP分别返回可执行的操作。
2. **预检缺失Blob**。调用方仅提交筛选后的清单摘要和逐路径的`[(sha1, raw_size)]`。dm-master按第3节取得有效上限，在去重前检查文件数和申报总大小，超过50,000个文件或有效大小上限时拒绝上传。通过后按SHA-1去重并批量查询`modpack_blob`。在与GC互斥的保护下复核文件状态，按第4.4节恢复命中回收站的文件，为可复用文件登记上传会话引用，仅返回仍缺失的`sha1`列表。
3. **并发上传缺失Blob**。调用方仅上传缺失文件，按第3节标明传输格式和归档规则版本。可附上基线修订和对应安装路径供服务端核验并选择差分基础。服务端校验最终安装文件的SHA-1与大小后选择编码，原子写入CAS目录并入库。断线后同一账号凭原发布标识恢复匹配的会话，只补传缺失部分。提交结果不明时先查原发布回执。确认未提交且会话已过期后，重新预检并复用仍可用的Blob。
4. **原子提交Rev**。在单个PostgreSQL事务内执行以下操作。
   - 用上传会话UUIDv7作为`publication_id`。确认账号、目标、操作和内容一致后，同次提交重试返回已有回执，不重复建包、发版本或分配Rev。标识冲突且请求不一致时拒绝。
   - 新建包时建立独立的`unpublished`记录、首个Version和Rev1。首发失败后再建同名包须使用新的`publication_id`和新的包及版本ID，原失败记录只关联原请求。即使同名包已由他人发布，原请求重试仍只返回原回执。
   - 对已有包先锁定整合包行并确认`owner_id IS NOT NULL`。新Version投稿按包ID及去除首尾空格、忽略大小写的版本名查重，命中时锁定对应版本行，未命中时创建版本行。修订已有Version时按包ID和Version ID锁定目标版本行。修改投稿范围或维护者名单时也须先锁定同一整合包行。取得锁后复核权限、测试结果及预期基线，失去权限时拒绝提交且不分配Rev号。
   - 同一Version同时只允许一个`building`修订。若已有修订正在校验、草稿基线已过期，或预检后同名Version已首次发布成功，向新投稿请求返回冲突及当前状态。禁止自动将首发投稿转成对他人Version的修订。
   - 若同名Version的`published_at IS NULL`且已有Rev均为`failed`，允许按新Version投稿权限使用新的`publication_id`提交。沿用原版本行，版本说明采用本次投稿的内容。其他投稿者须提交自己的草稿及测试结果，不能借此读取或继承他人的失败草稿、清单或授权。曾成功发布的Version即使已无`ready`修订，仍按修订权限处理。
   - 校验所有引用的`blob_sha1`均对应`trashed_at IS NULL`的可用文件，上传会话或已有清单须持续保护这些文件直至事务提交。新清单由服务端按安装路径计数并汇总已校验的`raw_size`，写入`file_count`和`total_raw_size`。复用清单时读取其已校验的文件数和总大小。dm-master按最终内容复算清单摘要并复核本次授权。超过50,000个文件或有效大小上限时拒绝提交。
   - 校验所有`path`和`target_path`。统一使用`/`，禁止绝对路径、Windows盘符、空段、`.`、`..`和NUL字符。
   - 排除`logs/`、`crash-reports/`、`.rdi/`、`options.txt`和`servers.dat`等运行时或玩家专属路径。默认排除`saves/`，仅接受第4.0节选定且与测试清单一致的作者预制地图。禁止将玩家存档混入其他目录或压缩包上传。
   - 保留已确认的作者预制地图，包括ZIP和JAR内的区块数据。V2不沿用V1将存档区块写为空文件或提示另建地图模板的处理。大型地图沿用同一套CAS和差分存储规则。
   - 合并平台内容的最终安装路径与覆盖文件路径，拒绝重复路径、大小写冲突和文件与目录冲突。
   - 若本次提交未变更平台内容，则直接复用传入的`content_snapshot_id`（需确认存在且属于合法基线）；否则写入新`modpack_content_snapshot`与`modpack_content_item`。
   - 若本次提交未变更覆盖文件，则直接复用传入的`file_manifest_id`；否则写入新`modpack_file_manifest`与`modpack_file_entry`（同时计算排序后条目的`manifest_sha1`）。
   - 持有版本行锁期间，根据该Version已分配的最大Rev号加1，首个Rev为1。插入`modpack_rev(status = 'building')`并保存发布标识。分配时计入所有状态的Rev，包括内容已清理的失败修订和永久删除的修订。
5. **异步校验**。dm-master校验CurseForge、Modrinth与GitHub文件的身份、Hash和大小，确认可生成与测试内容一致的安装清单。优先核对平台元数据，需要读取文件时流式校验，不保留平台Mod副本。外部校验完成后再开启结果事务，依次锁定包、版本及目标Rev，复核发布标识及`building`状态，忽略已处理的回调。
   - **新包首发**。校验通过后，在事务内按提交账号串行处理建包名额，取得账号级事务锁后重新计数并复核包名。普通账号已有10个包时拒绝发布。通过后将`owner_id`设为首发提交者，按草稿选定的展示状态直接发布为`listed`或`unlisted`，未指定时默认`listed`。隐藏包在首发过程中也不得短暂出现在广场。不同账号并发提交同名包时由部分唯一索引保证只有一个成功。使用事务保存点处理包名冲突，以便回退本次归属变更并记录失败回执。
   - **发布成功**。在同一事务内将Rev置为`ready`。该Version首次成功时填写`modpack_version.published_at`，将`modpack_version.uploader_id`设为本次成功Rev的提交者，后续修订保留这两个值。
   - **发布失败**。校验失败、包名被占用或名额已满时，将Rev置为`failed`并记录`fail_reason`和`failed_at`。新包保持`unpublished`且无包主，失败内容按第4.4节保留7天。已有包的Version或Rev发布失败不改变包名和归属，旧的可用修订继续对外服务。

### 4.3 单机安装与DM联机

- **同一Version原地增量更新**。dm-master按`(version_id, rev_id)`读取两个快照，合并为一份安装清单。启动器按V2的`version_id`定位主实例，记录当前已安装的`rev_id`。更新任务固定目标Rev，比较新旧清单并复用校验通过的文件，只补齐缺失或变化的文件，按同步策略处理移除项。连续更新沿用同一目录，不为每个历史Rev保留完整实例。不同Version各自独立。
- **DM需要其他Rev时单独保留**。房间锁定的Rev与主实例一致时可直接复用。更新主实例前，若已知玩家仍有DM房间锁定当前Rev，先为该修订保留独立实例。之后加入或接管其他修订的房间时，按`(version_id, rev_id)`查找或安装对应实例，禁止为进房改写主实例。多个房间锁定同一修订时可复用安装文件，各房间的世界独立。建立独立实例时只复用校验通过的包文件，不复制玩家单人存档，不共享可写配置。
- **本地DM旧Rev无人引用满7天后自动清理**。仅适用于启动器为DM单独保留的实例。启动器首次在线确认使用该实例的本机账号均已没有房间锁定该Rev时，在本地记录`unreferenced_since`，重启后沿用。离线房间仍计入引用。任一房间重新引用该Rev时清空计时，下次无人引用时重新计算168小时。
  - **清理前复核**。到期后，启动器须在线核对完整的房间绑定，确认仍无引用。启动器离线、查询不完整或账号状态不明时保留原计时并暂缓清理。取得实例锁后再检查本地引用和占用，跳过正在运行、进房、安装、修复或等待中断恢复的实例。
  - **只清理受管文件**。依照本地安装清单逐文件核对，仅删除内容仍与安装记录一致的受管文件。保留所有存档、个人配置、自装Mod、备份、本地修改和归属不明的文件，禁止递归删除实例目录。清理后标记该Rev需要重新安装。主实例、服务端Rev和CAS均不受影响。
- **更新中断保护**。游戏运行或有其他安装任务占用实例时禁止改写。先暂存并校验所需文件，确认需要保留的DM实例已就绪，再按更新日志逐项应用变更。准备失败时原实例保持可用。应用中断后先恢复未完成任务，完成校验后才提交本地修订号并允许启动。临时文件、冲突备份和DM独立实例会额外占用玩家磁盘空间。
- **ZIP和JAR还原**。下载响应标明实际传输格式和`zip_profile`。启动器按第3节的共用流程生成Deflate归档，校验最终SHA-1和大小后原子替换。玩家实例只保留最终ZIP或JAR。命中已有Blob时沿用其实际编码。
- **平台文件失效**。若必需Mod在本地没有可用副本且平台下载失败，停止该Rev的安装或修复。向Agent返回缺失的Mod、平台、项目和文件ID，保留原实例及存档，禁止静默换文件、换Rev或跳过必需Mod。已有DM房间也遵守此规则。
- **玩家自装Mod和配置**。允许玩家在本地增添Mod和调整配置。保留个人设置，更新受管文件前备份有冲突的本地修改。DM建房、加入及托管仍检查目标Rev与运行时指纹。指纹不能覆盖所有脚本或配置改动。影响世界内容的改动要成为房间标准，必须先发布正式Rev并走房主升级流程。
- **内置存档**。作者随包提供的独立存档仅用于初始化。建议沿用`if_missing`并按整个世界目录判断是否存在，首次安装时复制完整副本。已有同名世界时跳过整个目录，更新和修复均不得向玩家已游玩的存档补写、替换或删除文件。
- **建房**。房主按整合包的开局方式创建或打开单人世界，再通过DM上传当前世界和Mod指纹。DM无需选择模板或重新生成世界。V1云端房间的建房和换版流程维持原样。
- **版本引用**。启动器、游戏端`DmPackContext`、DM建房请求、房间存储及详情统一传递整合包来源、原生ID和版本信息。V2使用原生UUID与`(version_id, rev_id)`，版本名仅供展示。只有旧包使用ObjectId转换逻辑。DM校验修订属于该整合包，并保护房间引用的修订免遭物理删除。
- **加入和接管**。按房间锁定的修订安装或修复，保留DM运行时Mod指纹检查。单人测试结果不能替代该检查。发布新Rev或撤回旧Rev都不自动切换房间修订。
- **房间升级**。同Version换Rev和跨Version升级均须房主主动确认。普通成员、临时托管者和自动接管均无权改绑。V2禁止用现有“按我现在的Mod更新房间”直接改写房间标准，客户端与DM服务端都要校验。首版可暂缓升级入口，期间保留原修订。开放升级时先备份世界，在副本验证目标修订，成功后一起切换世界、版本引用和Mod指纹，失败保留原状。

#### 启动器导出与导入`.rdipack3`

V2只导出完整包。平台Mod、资源包和光影使用平台原件，非平台覆盖文件使用第3节确定的最终安装字节。分享包只在外层压缩文件，导出和导入均不重打包JAR或ZIP。完整包包含安装该Rev所需的整合包文件，接收者仍需联网向dm-master核对Rev状态。dm-master不缓存平台Mod。

**本地修改选项**

| 导出选项 | 导出内容 | 导入后的归属 |
|---|---|---|
| 仅已发布内容（默认） | 带齐已安装Rev的原始文件，排除自装Mod和本地配置修改 | 受管文件按服务端清单登记 |
| 包含本地修改（玩家明确选择） | 在完整包的基础上单独携带玩家选择的自装Mod和修改过的配置 | 额外内容登记为本地修改，不创建新Rev，不改变DM房间标准 |

导出期间与更新、修复互斥。默认导出从发布清单出发，只复用校验通过的本地文件。受管配置被改写时，从缓存或对应来源取得原件，在临时目录组装，禁止回写玩家实例或把修改件冒充原件。需要随包提供的原件无法取得时，列出缺失项并停止导出。

两种模式都排除玩家存档、DM同步世界、备份、日志、截图、账号凭据、个人设置和启动器内部记录。作者预制地图只接受符合发布清单的原始副本。包含本地修改时，仅收集已选Mod和配置，跳过含私人信息或用途不明的文件。启动器向玩家或Agent展示拟附带的文件路径、数量和大小，隐藏配置值。导出后返回文件位置与实际包含的修改摘要。

**格式兼容与文件结构**

V1沿用`.rdipack2`和`tar.zst`，保留现有[根目录解析](../client/launcher/src/rdipack2.rs#L34)和[导出流程](../client/launcher/src/rdipack2.rs#L411)。V2使用独立的`.rdipack3`格式。启动器按扩展名选择解析器，并检查内容与格式是否一致。格式不匹配时明确报错，禁止按同名包跨系统回退。

```text
示例.rdipack3
├── manifest.json
├── base/              已发布Rev的完整文件，含平台Mod
└── local/             可选的本地修改
```

- `manifest.json`作为第一个普通文件，记录格式版本、系统来源、`modpack_id`、`version_id`、`rev_id`、导出选项及两组文件的相对路径、大小和摘要。格式版本独立于整合包业务版本。包名和版本名仅作展示。未知格式或损坏的清单明确报错，不降级到V1。
- 平台条目沿用发布清单中的`platform`、`project_id`、`file_id`、`hash`和`file_size`。以dm-master返回的目标Rev清单为准，禁止由归档自行选择校验算法。非平台覆盖文件继续使用安装清单中的SHA-1和大小。
- 两组文件分别校验。同一路径只有在已声明的本地配置覆盖原配置时才允许跨组出现。仅分享原版时省略`local/`。服务端CAS、Delta和临时文件均不随包传递。

**容器与压缩**

使用支持ZIP64的ZIP容器，按需启用ZIP64扩展。首个条目`manifest.json`用STORE，其余文件逐条目使用Zstd（方法93），默认导出等级7。压缩等级只影响导出，导入端按压缩方法解码。按[ZIP规范](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT)由中央目录定位文件，无需另建偏移表或外层分帧索引。导入完整包时按文件在包内的顺序读取。需要单个Mod时直接读取对应条目。启动器的[`zip`依赖](../client/launcher/Cargo.toml#L24)需启用`zstd`特性。首版使用普通文件读取，`mmap`作为可选优化。

| 备选结构 | 优势 | 代价 |
|---|---|---|
| ZIP64逐条目Zstd或STORE | 直接访问清单和单个文件，便于选择性导入及并行提取 | 无法跨文件压缩，读取超大压缩条目中段仍需从该条目开头解码 |
| STORE ZIP64整体再用单帧Zstd压缩 | 顺序解码简单，可在压缩窗口内复用相邻文件的内容 | 读取靠后的文件一般要解码此前的数据，普通ZIP读取器无法直接访问内层中央目录 |
| STORE ZIP64整体再用[Seekable Zstd](https://github.com/facebook/zstd/blob/dev/contrib/seekable_format/zstd_seekable_compression_format.md)分帧压缩 | 可按未压缩偏移读取局部范围，支持大文件内部随机读取 | 需要解析尾部索引、映射ZIP偏移并缓存解压帧。小文件可能连带解压同帧的相邻数据 |

**容器体积实测**

从本机`rdi5ship/mc/versions`选取4个1.21.1 NeoForge实例，按导出范围模拟完整包。保留Mod、配置、脚本、数据包、资源包、光影和随包元数据，原样收录JAR和ZIP。排除玩家存档、日志、缓存、账号文件和启动器注入的Mod。样本使用实例现有文件和模拟清单，未按正式Rev核对原件，也未覆盖预制地图、可选的`local/`或触发ZIP64扩展的大包。

各方案按相同路径顺序收录相同的文件和清单。下表为Zstd 1.5.7等级3的体积，单位为MiB。文件数不含模拟清单。单帧和分帧压缩同一份STORE ZIP，分帧列含Seekable Zstd索引。逐文件列由Rust `zip 2.4.2`生成，首项清单用STORE，其余条目均用方法93。三个方案均通过完整解码校验。

| 实例 | 文件数 | `mods/`以外的原始文件 | STORE ZIP | 整体单帧 | 4MiB分帧 | 逐文件 | 逐文件比单帧大 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Sky Frogs 1.8.1 | 605 | 1.26 | 220.11 | 173.49 | 173.73 | 173.73 | 0.14% |
| Infinity Legacy II 3.3.2-hotfix | 11,044 | 159.84 | 743.66 | 606.39 | 608.81 | 622.10 | 2.59% |
| FTB Skies 2 1.13.0 | 11,479 | 46.90 | 913.25 | 778.62 | 780.85 | 784.55 | 0.76% |
| All the Mods 10 8.1 | 4,087 | 131.63 | 1587.64 | 1326.74 | 1330.75 | 1330.43 | 0.28% |
| 各包独立压缩后合计 | 27,215 | 339.63 | 3464.66 | 2885.24 | 2894.14 | 2910.81 | 0.89% |

早期仅测449个原始JAR时，等级3逐文件比单帧仅大0.29MiB。完整包的差距取决于文件数量和相邻内容的重复程度。Infinity Legacy II有8,806个不足4KiB的文件，逐文件比单帧大15.71MiB。单独对照其`mods/`以外的文件内容，逐文件压缩比按相同顺序拼接后压缩多约11.07MiB。把清单也改为方法93只能再省1.51MiB。

等级9下，单帧、分帧和逐文件的合计体积分别为2854.45、2871.16和2884.04MiB。对相同的27,215个文件补测逐文件等级7，固定模拟清单和ZIP结构开销，合计2891.76MiB。等级7比等级3少19.05MiB，升至等级9可再省7.72MiB。模拟清单的摘要用于确认测试输入一致，正式格式按平台规则校验。测试未覆盖启动器的实际导出、落盘和安装。

**JAR和ZIP内部条目转为STORE后的压缩实测**

沿用上表的4个完整包，包含1,522个JAR和40个ZIP。对每个归档只重打包一层，保留条目名称、顺序及内容，统一时间戳，去除注释和附加字段。嵌套归档保持原样。按文件实测压缩字节数并逐字节校验解压结果，沿用上表的清单和外层ZIP结构开销。等级3对照逐包复现了上表的字节数。以下合计体积未计入为恢复原件可能需要的额外数据。

| 归档处理方式 | JAR和ZIP的Zstd等级 | 其他文件的Zstd等级 | 4包合计（MiB） | 比原件等级3节省 |
|---|---:|---:|---:|---:|
| 保留原件 | 3 | 3 | 2910.81 | — |
| 保留原件 | 22 | 22 | 2864.13 | 1.60% |
| 全部转STORE | 3 | 3 | 2456.62 | 15.60% |
| 全部转STORE | 9 | 3 | 2343.16 | 19.50% |
| 全部转STORE | 22 | 3 | 2235.03 | 23.22% |
| 全部转STORE | 22 | 22 | 2231.25 | 23.35% |
| 保留带CF/MR标记的原件，其余归档转STORE | 22 | 22 | 2838.78 | 2.47% |

Zstd 1.5.7的最高等级为22。其他文件固定为等级3时，归档转STORE后从等级9升到22再省108.13MiB。按每个文件出现的次数累计，归档的Zstd压缩和解压校验所耗CPU时间约为等级9的36.7倍。测试复用了相同文件的测量值，累计CPU时间不能直接当作玩家等待时间。

全部转STORE的实验包含平台Mod。将这些归档统一按Deflate等级6重建后，1,562个归档的条目名称、顺序和内容均一致，整份文件的字节均与原件不同。直接重打包无法满足当前平台原件校验要求。最后一行按文件名估算平台范围，保留全部1,487个带标记的JAR，其中1,482个通过文件名摘要校验。未按正式Rev核对平台归属或进行游戏启动测试。

**导入与修复**

1. 扩展[启动器导入校验](../client/launcher/src/rdipack2_ui.rs#L40)。V2按固定的包、Version和Rev向dm-master核对归属、状态及安装清单，按下表执行新安装规则。不得自动换到最新修订或同名V1包。即使归档带齐文件，按当前设计仍需联网核对修订状态。
2. 在临时目录校验路径、条目类型、数量、解压总量和文件摘要。禁止未声明的文件和路径冲突。归档中的摘要用于核对传输内容，受管文件须另外与服务端安装清单一致。完整包校验通过后直接安装其中的平台Mod，无需再次请求平台。若归档缺件或损坏，明确报告受影响的文件，禁止静默转为平台批量下载。禁止直接采信归档内的安装记录。
3. 整包校验通过后，使用启动器的[`content_store::adopt`](../client/launcher/src/content_store.rs#L64)把正式清单中已核验的平台Mod、资源包和光影登记到V1与V2共用的本地`dlc`缓存。按平台分别登记为`<hash>.murmur2`、`<hash>.sha1`、`<hash>.sha256`。禁止仅凭文件名、归档声明或`local/`中的内容登记平台缓存。缓存写入失败时告警，仍可使用校验通过的文件完成安装。
4. 后续安装或修复其他整合包时，按目标平台的算法和Hash查找缓存，重新核对文件大小和平台Hash。命中后直接复用，无需重新下载。不可变文件优先使用硬链接，无法硬链接时复制。更新时替换文件，避免原地修改影响其他实例。
5. 先建立已发布Rev的安装基线，再单独处理本地修改。导入前展示额外Mod和配置变更，允许跳过。对同名实例及已有个人文件执行冲突保护，禁止覆盖玩家存档。后续更新和修复按“玩家自装Mod和配置”规则处理。DM沿用房间绑定和运行时指纹检查。

#### 修订撤回、封禁与永久删除

| 状态 | 普通新安装、新建房间 | 已锁定该Rev的DM房间成员安装或修复 |
|---|---|---|
| `ready` | 允许 | 允许 |
| `yanked`普通撤回 | 禁止 | 校验成员及房间绑定后允许 |
| `blocked`管理员紧急封禁 | 禁止 | 禁止，保留世界数据恢复途径 |
| `purged`管理员永久删除 | 禁止 | 有房间绑定时禁止永久删除 |

未指定修订的新安装和新建房间选择该Version下最新的`ready`修订，无可用项时明确提示。已指定修订或房间锁定的修订不可自动换版。撤回整个Version时仅撤回其可用Rev，已封禁和已永久删除的Rev保持原状态。

- **保护房间绑定**。仅管理员可永久删除`ready`、`yanked`或`blocked`的Rev。dm-master在事务内用`SELECT ... FOR UPDATE`锁定目标修订行，取得锁后再查询`host`。只要有房间绑定该修订就拒绝删除，包括离线房间。建房和换版也须先锁定目标修订行，再检查`ready`状态并写入绑定，直至提交才释放锁。
- **保留发布记录**。同一事务内将状态改为`purged`，记录管理员与删除时间，清空平台快照和覆盖文件清单引用。保留原修订行、提交者、修订号和`publication_id`。永久删除不可撤销，原发布请求重试只返回已删除的回执，不能恢复内容或复用编号。
- **玩家影响**。已永久删除的Rev无法再安装、修复、建房或作为回滚基线。明确指定该Rev时返回已永久删除，默认安装继续按可用修订选择规则处理。服务端永久删除操作不会触发本地实例或存档删除。DM独立实例仍按本节的7天规则清理。服务器只通过第4.4节的GC回收无引用内容。

### 4.4 并发安全GC

已发布过的Rev默认长期保留。普通撤回、封禁和没有DM房间绑定都不会触发自动删除。未提交的上传会话和已提交但发布失败的Rev分别计时。GC和上传对同一Blob的落盘、登记及回收互斥。外键只能保护数据库引用，避免在上传者重新登记同一Blob后删掉新文件还需要协调磁盘操作。

1. **清理过期上传**。未提交会话闲置满24小时后，取得会话锁并复核最后活动时间。跳过正在写入、校验或提交的会话。确认过期后移除该会话的临时文件并释放其Blob引用。已提交的会话在清单引用和发布回执持久化后即可清理临时文件。会话清理不得删除发布回执或直接删除CAS文件。
2. **发布失败的Rev保留7天**。从服务端记录的`failed_at`起保留平台快照和覆盖文件清单168小时，供排查和修复后复用。到期后锁定修订行，复核`status = 'failed'`且`failed_at <= now() - interval '168 hours'`，在同一事务内清空两个引用。保留`failed`状态、失败时间和原因、提交者、发布回执、`publication_id`及修订编号。原请求重试只返回原失败结果，不延长保留期。修复后以新发布标识提交，新包首发失败后重新建包，已有包沿用原Version并递增Rev号。
3. **清理孤立快照与清单**。删除未被任何`modpack_rev`引用、且UUIDv7时间戳早于宽限期（如24小时前）的`modpack_content_snapshot`与`modpack_file_manifest`（级联删除其明细行）。
4. **孤立Blob移入回收站**。按SHA-1取得互斥锁，复核文件创建已超过24小时、`trashed_at IS NULL`、没有有效上传会话、文件清单或Delta引用，且没有在途读写。将文件从`blobs/`原子移到`trash/`，成功后记录服务端实际移入时间`trashed_at`。保留编码、大小和`base_sha1`，回收站内的Delta仍保护基础文件。禁止直接从回收站提供下载或选取差分基础。
5. **相同内容再次上传**。在同一把锁下重新检查记录。若回收站文件仍在，按原编码还原并核对最终安装文件的SHA-1和大小，通过后原子移回`blobs/`，在同一事务内清空`trashed_at`并登记上传会话引用。校验失败时隔离异常文件并报错。若已完成清理，按缺失文件重新上传。复用文件不恢复已永久删除的Rev。
6. **满7天后彻底清理**。从本次移入回收站起独立计算168小时。取得同一把锁后复核`trashed_at`与扫描时一致且满足`trashed_at <= now() - interval '168 hours'`，再次确认没有引用和在途读写。只删除`trash/`下的对应文件，成功后删除该行，最后释放锁。删除失败保留记录并重试。恢复后再次移入须重新计时，旧任务不得删除新文件或操作`blobs/`。

**中断恢复**。文件移动和数据库提交之间可能发生重启。重启后或操作失败时，在同一把锁下先核对记录与两个目录，再允许复用或回收。若仅一处有文件且位置与已提交状态不符，校验通过后移回记录指定的目录。若到期清理已删文件但记录尚在，复核第6步条件及两处均无文件后补删记录。其他异常（如两处都有文件、在用文件丢失）停止处理该Blob并告警，禁止覆盖或盲删。

### 4.5 运维备份与恢复

备份由现有运维系统统一负责。备份位置、频率、保留期和恢复演练由运维管理。dm-master提供一致性备份所需的写入协调和恢复校验，不内置定时备份或额外保存一份整合包。

- **同一恢复点**。支持文件系统快照时，建议由dm-master短暂暂停V2文件写入、回收和恢复操作，等待在途文件变更及相应数据库提交完成。运维在此期间取得PostgreSQL一致性快照和`modpack.data_dir`文件系统快照，标记为同一批次后恢复写入，后续复制从快照读取。任一快照失败或等待超时均解除暂停，本批次作废。DM存档提交和接管不等待V2在线备份。缺少文件系统快照能力时，可沿用[DM停服维护流程](../server/dm-deploy/README.md)，在停写期间一并备份数据库和文件。
- **范围**。数据库保留整合包、版本、修订、发布回执、清单、Blob元数据及DM房间绑定。文件快照保留`blobs/`和`trash/`，包括所有Delta依赖的基础文件。平台Mod只备份来源和校验信息。若运维排除`staging/`，灾备恢复后须使缺少临时文件的未提交会话失效，重新预检并补传。正常重启仍按24小时续传规则处理。
- **恢复校验**。在隔离环境配对恢复同批次的数据库与文件，先核对房间绑定、清单引用、文件位置、编码、大小和Delta依赖，再还原并校验安装文件的SHA-1。缺件、损坏或批次不匹配时报告受影响的Rev，暂停相关文件的GC和分发。整体恢复DM数据库时，运维还须配套恢复与房间记录一致的DM存档。

---

## 5. 常用查询模式

- **获取有权浏览的包的默认安装目标**。与投稿者角色无关，仅在玩家未指定版本、没有房间绑定时使用。
  ```sql
  SELECT v.id AS version_id, v.name, v.uploader_id AS version_uploader_id,
         r.id AS rev_id, r.uploader_id AS rev_uploader_id
  FROM modpack_version v
  JOIN LATERAL (
      SELECT id, uploader_id
      FROM modpack_rev
      WHERE version_id = v.id AND status = 'ready'
      ORDER BY id DESC
      LIMIT 1
  ) r ON TRUE
  WHERE v.modpack_id = $1 AND v.published_at IS NOT NULL
  ORDER BY v.published_at DESC, v.id DESC
  LIMIT 1;
  ```
- **获取某Version当前生效Rev**：
  ```sql
  SELECT *
  FROM modpack_rev
  WHERE version_id = $1 AND status = 'ready'
  ORDER BY id DESC
  LIMIT 1;
  ```
- **按“最近更新”分页查询公开整合包（推断更新时间，且支持按MC版本/Loader/分类筛选）**：
  ```sql
  SELECT m.*, latest.last_updated_at
  FROM modpack m
  JOIN LATERAL (
      SELECT MAX(r.created_at) AS last_updated_at
      FROM modpack_version v
      JOIN modpack_rev r ON r.version_id = v.id
      WHERE v.modpack_id = m.id
        AND r.status = 'ready'
  ) latest ON latest.last_updated_at IS NOT NULL
  WHERE m.status = 'listed'
    -- 可选：按MC版本/Loader筛选
    AND EXISTS (
        SELECT 1
        FROM modpack_version v
        JOIN modpack_rev r ON r.version_id = v.id AND r.status = 'ready'
        WHERE v.modpack_id = m.id
          AND v.mc_version = $1
          AND v.loader = $2
    )
    -- 可选：按分类筛选
    AND EXISTS (
        SELECT 1
        FROM modpack_category c
        WHERE c.modpack_id = m.id AND c.category = $3
    )
  ORDER BY latest.last_updated_at DESC, m.id DESC
  LIMIT $4 OFFSET $5;
  ```

---

## 6. 建议实施顺序

首版聚焦Agent传包、安装修复和DM建房、加入及接管。画廊、多维护者协作界面、历史Rev差异展示、跨Version世界迁移、DM跨版本升级和高级统计暂缓。保留相应数据结构。V1功能照常运行，无法处理V2的旧客户端给出升级提示。

1. **阶段1　Schema与共享模型**
   - 在`common/`定义共享的Rust DTO和协议样例，供启动器和dm-master复用。游戏端只需识别建房、加入及接管所需的来源、原生ID与版本引用。用相同样例验证跨语言字段和分流。
   - 在`server/dm-master/migrations/`新增`0003_modpack_v2.sql`和`0004_host_modpack_v2.sql`。启动前核对实际迁移编号、账号依赖和授权。
2. **阶段2　存储层与仓库实现**
   - 在`server/dm-master/src/modpack/`实现独立的SQLx仓库和CAS存储，处理流式校验、Zstd压缩、单层Delta生成和还原、原子落盘、清单复用、回收站和GC中断恢复。与现有`src/mods.rs`的DM运行时指纹逻辑分开。
   - 按第4.5节提供运维备份时的写入协调和恢复校验，确认备份失败或超时能够自动恢复写入。
   - 用隔离的本地PostgreSQL 18执行SQLx集成测试，覆盖迁移、各平台Hash约束、并发Rev分配、首次发布和外键保护。
3. **阶段3　发布、测试与联机**
   - dm-master实现V2整合包管理、权限校验、缺失Blob预检和上传、Rev提交、异步平台校验与清单生成。启动器统一查询V1与V2，按来源分发操作。
   - 启动器为V2单独选择平台Mod下载源，覆盖草稿准备、单人测试、安装和修复。现有[`mods::sources`](../client/launcher/src/pack_install/mods.rs)即使关闭`prefer_mirror`也会追加RDI下载地址，V2须明确排除`/mod/download/`。
   - 参考启动器现有的[同版本修复流程](../client/launcher/src/pack_install/repair.rs)，适配V2主实例与DM独立实例的定位、冲突备份和中断恢复。按实例互斥写入，更新、修复和进房任务均显式指定目标Rev。启动器持久化DM独立实例的无引用时间，按第4.3节复核并清理。
   - 启动器在`modpack_upload_draft_query action=analyze`返回目标系统和所需测试。`modpack_upload_draft_manage action=test`按目标选择测试流程，`modpack_upload_draft_submit`与草稿移交使用同一份校验规则。V2诊断聚焦客户端和内置服务器，移除要求补充服务端包或执行独立进房测试的提示。V2通过草稿处理已发布版本的内容修改，沿用独立提交入口。
   - 对接启动器单机安装、`.rdipack3`完整包导出与导入、DM建房、加入与接管。启动器与MCP共用导出范围、文件预览和校验流程。MCP未指定导出选项时只导出已发布内容，传包草稿可指定广场展示状态。DM房间表的修订引用由`server/dm-master`自身的SQLx迁移管理。
4. **阶段4　本地共存验收**
   - 在本地启动`server/master`和`server/dm-master`验证启动器和Agent的分流。同一份1.21.1 NeoForge包，默认新建只写入V1，明确选择V2只写入V2。新建1.20.1 Forge、1.20.1 Fabric包默认只写入V1，指定V2应拒绝。修改版本号、恢复草稿后系统保持不变。
   - 给已有1.21.1 NeoForge的V1包发新版，核对原ID、原测试规则、编辑Mod、重建、安装修复和房间操作均保留。向已有V2包提交不适用的运行环境时，两边都不得新增记录。
   - 准备跨系统同名包及同名版本，分别通过MCP更新V1和V2。核对匹配、查重、提交和重试只查询目标系统的整合包数据。另一侧停服不影响目标侧查重。仅另一侧存在目标时应报目标不存在，禁止跨系统匹配或新建。
   - 验证V2在没有地图模板表、服务和目录时也能完成迁移、发布、安装及DM建房。验证V1模板选择和强制绑定保持原样。
   - 分别测试作者自定义的单人“创建世界”流程和必须打开内置存档的流程。验证ZIP和JAR中的地图区块完整，必需存档缺失时不得改测空白世界，安装、更新、修复均不改动已游玩的世界。
   - 用作者原始地图、同名游玩副本、DM同步世界、测试存档和压缩备份混合的草稿验证Agent判别。仅原始地图可进入预检和上传。验证无依据时默认排除、必需地图来源不明时阻止提交、选定后替换源文件会使原判别和测试结果失效。
   - 覆盖V2进入世界后连续正常响应10秒通过、未满10秒不通过、中断后重新计时、停留在标题界面、加载失败、崩溃、超时和取消。确认整个上传测试未启动独立服务端、未建房、未改动玩家存档。验证开局方式或内容改动后必须重测，草稿跨系统切换时不复用错误的结果。
   - 验证包主和指定维护者可修改任意投稿者的所有Version和Rev，保留原修订和原投稿者。普通玩家默认可贡献新Version，收紧投稿范围后立即生效。确认投稿不授予整包管理或撤回权。同名重传不得绕过Rev权限。测试V2独立名额及包名、版本名的大小写和首尾空格冲突。
   - 普通投稿者发布Rev1，包主或维护者代修Rev2，原投稿者基于Rev2提交Rev3应成功，其他普通玩家提交应被拒绝。核对Version原投稿者和各Rev提交者。覆盖代修后旧草稿冲突、预检后关闭投稿或失去上传资格、恢复权限后重试，以及移除维护者后只保留其符合条件的原投稿者权限。核对MCP可执行操作与服务端授权一致。
   - 甲投稿1.2.0的Rev1失败，乙可立即用同一版本号提交Rev2。验证只存在一个Version，乙成功后成为原投稿者，甲重试原请求仍得到Rev1失败回执。覆盖两人同时接手、重复校验回调、投稿关闭、包主或维护者接手，以及曾成功发布后所有Rev均被撤回时拒绝普通第三方按首发投稿。
   - 甲已有9个包，新建第10个包首发失败后仍持有9个包。乙可立即使用同名新建并取得独立ID，甲的原请求重试只能取得失败回执。验证未发布记录无法被选作投稿、安装或建房目标。覆盖两账号同时首发同名包、同一账号并发争用最后一个名额、重复回调和失败内容满7天清理，确认已取得的包名和归属不受影响。
   - 验证整合包状态只接受`unpublished`、`listed`和`unlisted`。切换广场展示状态后，包主、包名和已用建包名额保持不变。
   - 直接首发隐藏包，确认广场、公开搜索、推荐、公开选包及MCP公开列表和总数均排除该包。验证包主与维护者能管理，同名查重只提示占用。另一玩家可以导入该包的`.rdipack3`，DM房间成员无需接收文件也能按锁定Rev加入。
   - 分别导入V1的`.rdipack2`和V2的`.rdipack3`，验证按来源分流。导出Rev1后改名并发布Rev2，另一台启动器仍按Rev1校验和安装。覆盖中文文件名、同名V1包、受管文件被修改、目标实例已存在、指定修订撤回或封禁。确认玩家存档和DM同步世界未被导出，作者预制地图保持原样，导入文件不能授予房间权限。
   - 在平台不可达、dm-master可达且接收端无缓存的环境中导入完整包，核对平台Mod逐字节一致且平台请求数为零。覆盖超过4GiB的包、超过65,535个条目、改扩展名、缺件、截断和摘要不匹配，记录导出及导入用时、内存峰值和临时磁盘占用。
   - 分别用CurseForge、Modrinth、GitHub原件验证导入后按平台摘要登记`dlc`。另一整合包以不同文件名引用相同平台文件时应命中缓存且无需下载。覆盖错误平台、大小或摘要不符、缓存不可写和本地修改冒充平台原件的情况。整包校验失败时不得登记新缓存。
   - 在同一实例中新增自装Mod、修改受管配置，并放入个人设置和存档。验证默认导出仅含原件，明确选择后修改件单独保存，两次均不改动源实例。导入时分别应用和跳过修改，核对安装基线相同、后续修复可识别差异。覆盖无法取得原件、伪造基线、未声明文件及同名配置冲突。
   - 验证普通玩家发布新Version后成为默认安装目标，失败或仍在校验的版本不生效。旧Version发布新Rev不改变默认Version。最新Version无可用Rev时回退，显式选择与DM锁定不受影响。
   - 同一Version连续更新10次，确认无DM旧修订需求时始终只有一个主实例，未变文件无需重下。覆盖游戏运行中更新、磁盘不足、平台文件下架和应用中途重启，确认不会启动混合修订，玩家存档、个人设置和冲突备份完整。
   - 让两个DM房间锁定Rev1，主实例更新至Rev2后仍能加入或接管两个旧房间。核对仅额外保留一份Rev1安装，主实例仍为Rev2，各世界互不影响。另测更新后首次加入锁定其他Rev的房间，按需安装失败时保留主实例。
   - 验证退出房间、删除房间及房主升级后，仅最后一个本地关联房间解除引用才开始计时。满167小时59分仍保留，满168小时且在线复核通过后自动清理。覆盖离线房间、多账号共享、查询失败、重启、重新引用后重新计时及清理与进房并发。逐文件核对玩家数据、修改过的受管文件和主实例均保持原样。
   - 验证默认上限和管理员放宽后的上限。单文件或多文件合计恰好达到有效上限时通过，超出1字节时拒绝。验证普通账号不能自提额度，原请求重试可复用授权，更换目标、清单或发布标识后授权失效，复用超大清单也要复核本次额度。验证同一内容多路径按路径计入上限，跨包和跨Rev只存一份Blob。只改一个配置文件后仅新增该文件的新内容，旧Rev仍可安装。
   - 验证省略配置时默认预留10GiB，显式设置`min_free_mib`后按配置生效。模拟预计余量恰好达到阈值和少1字节，分别允许和拒绝新增写入。覆盖并发上传争用、编码临时空间、失败释放预留、断点续传重新检查，以及低于阈值时仍可下载和复用已有文件。
   - 验证50,000个覆盖文件时通过，50,001个时草稿分析、上传预检和提交均拒绝。覆盖多个路径引用同一Blob、复用清单、ZIP和JAR内部多条目、平台内容及空目录的计数规则。
   - 用同一批ZIP和JAR在Windows、Linux和macOS验证草稿测试、服务端复核、安装及修复产生完全一致的Deflate文件。覆盖有无签名两种JAR，验证签名条目及嵌套归档字节保持不变。验证源包内容不变、旧规则可重放、异常归档处理、展开上限及Rev额度按最终安装大小计算。
   - 验证原样文件逐字节还原，标准化ZIP和JAR独立存储与差分存储得到同一安装文件。覆盖连续更新仍只有一层差分、基础文件使用普通Zstd、收益不足时独立存储、并发上传同一内容、基础损坏时明确报错，以及仅剩差分引用时GC保留基础文件。
   - 验证上传中断后23小时59分可续传，成功接收新分片后重新计时，闲置满24小时才过期。覆盖服务重启、续传与清理并发、多个会话共享Blob、提交成功但回执丢失。确认活动会话和已发布内容均不受过期清理影响。
   - 验证失败满168小时前完整保留内容，到期后仅解除失败Rev的引用。覆盖创建与失败时间不同、重复清理、原请求重试、修复后分配新编号，以及成功Rev、活动上传和Delta仍引用相同文件的情况。
   - 验证孤立Blob移入回收站后167小时59分仍占用空间，满168小时才允许彻底清理。覆盖回收站内Delta保护基础文件、同一内容重新上传免传、再次移入重新计时、旧清理任务与恢复并发，以及移动或删除后数据库提交前重启。确认过期临时文件不进入回收站，恢复文件不会恢复已永久删除的Rev。
   - 在本地并发上传、回收和恢复Blob时创建备份，在隔离目录恢复同批次数据，核对房间锁定的Rev及其文件能完整还原。覆盖快照失败和超时、跨批次混用、缺失Delta基础文件、排除临时文件及恢复后重新预检。
   - 让V2覆盖文件并发上传、下载和GC与DM存档提交及接管同时运行，核对存档提交延迟、错误率、磁盘余量及重启恢复。覆盖缺少账号镜像、无上传资格、票据刷新、旧客户端直传V1。
   - 验证V2在不同镜像偏好下均不请求RDI的Mod下载接口，平台Mod不会写入服务端缓存或覆盖文件CAS。模拟平台文件下架，验证本地文件校验通过时仍可安装，本地缺少必需文件时明确失败。验证普通撤回允许原房间成员修复，紧急封禁拒绝修复且可恢复世界数据。
   - 使用本地DM服务和两台客户端验证V2建房、加入和接管使用同一Rev，发布新Rev后旧房间仍锁定原修订。验证兼容的玩家自装Mod可保留，手动托管和自动接管均不能改写锁定修订或擅自接受不匹配的Mod指纹。验证云端房间入口排除V2，已有V1房间仍可用。
   - 在已有V1房间的本地DM库应用新增迁移，验证旧行两列均空且可读写。验证缺少一列、跨包版本、不存在的修订和删除已绑定修订均被拒绝，删除房间后解除相应引用。
   - 验证非管理员不能永久删除Rev，管理员也不能删除仍有离线房间绑定的Rev。并发执行建房或换版与永久删除，确保不会绑定已删除的Rev。验证删除后原发布请求重试、下一修订编号、默认安装回退、共享清单及Delta基础文件保留、本地存档不受影响。
   - 验证广场及可上传列表的权限、排序、分页和同名目标选择。覆盖旧客户端新建、提交超时重试和单侧服务失败，确认无跨系统重复发布。验证删除保护和垃圾回收互不越界。

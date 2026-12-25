# Modpack V2 PostgreSQL存储与内容架构设计方案

**当前只有新建的Minecraft 1.21.1 NeoForge整合包使用Modpack V2。** V2支持单机游玩和DM联机，上传前要求通过单人世界加载测试，取消独立服务端进房测试。其他MC版本或加载器的新包继续走Modpack V1。已有包不迁移。

## 上传分流与共存

玩家通过聊天表达传包意图，Agent全程调用启动器MCP完成草稿、分析、测试、提交和结果核验。RDI负责判定系统归属、查重、鉴权和执行。先确定玩家要新建整合包还是给已有包发版本，再选择测试流程和发布接口。下文的Version、Rev、双快照及CAS规则仅适用于V2。

| 上传目标 | 系统 | 上传前测试 | 房间 |
|---|---|---|---|
| 新建，MC 1.21.1且加载器为NeoForge | V2 | 单人世界加载 | 仅DM |
| 新建，其他MC版本或加载器 | V1 | 沿用V1现有测试规则 | 沿用V1支持范围 |
| 已有V1包，包括1.21.1 NeoForge | V1 | 沿用V1现有测试规则 | 保留原有房间及建房能力 |
| 已有V2包，发布新Version或新Rev | V2 | 单人世界加载 | 仅DM |

- **新建**时，启动器从整合包元数据识别MC版本和加载器，将`V211`等内部枚举规范化为`1.21.1`，加载器规范化为`neoforge`等标准值。Master复核这两个字段。其他组合交给V1执行现有支持范围校验，V1不支持时明确提示。缺失或相互矛盾的元数据须先纠正。
- **更新只查目标系统**。已有包按来源和原生ID确定归属，优先于新建分流规则。V1更新仅在V1查找整合包和版本，V2更新仅在V2查找整合包、版本和修订。从名称匹配、同名候选、版本查重到提交复核都遵守同一范围。另一系统的同名包或同名版本不参与匹配，也不阻止更新。目标不存在、无权限或查询失败时返回明确结果，禁止转查另一系统、自动新建或改投另一系统。
- **目标切换**由Agent根据玩家意图显式发起。即使上传文件为1.21.1 NeoForge，给已有V1包更新仍使用原ObjectId和版本名。向V2包提交其他MC版本或加载器时拒绝提交，提示可另建V1包。
- **接口兼容**方面，`POST /modpack/from-upload`继续接受应走V1的新包。旧客户端通过该接口新建1.21.1 NeoForge包时收到升级提示。`POST /modpack/{id}/version/{verName}/from-upload`继续接受已有V1包的新版本。草稿切换目标后重新确定系统与测试要求。提交超时重试须沿用原目标和发布标识。
- **统一浏览**覆盖广场、我的整合包、可上传列表、房间选包与Agent工具。Master对两套系统的可见结果统一排序和分页，返回来源、原生ID及可用操作。更新目标尚不明确时，Agent在聊天中消除歧义。更新查重不得使用跨系统聚合列表。云端房间选包只展示符合条件的V1包，云端建房接口拒绝V2引用。
- **存储隔离**沿用V1的MongoDB、归档、增量清单、实例目录和Blob回收规则。V2使用独立的PostgreSQL表和CAS目录。两套系统分别检查权限、房间占用和删除范围，旧实例和房间无需改名或重绑。

## 1. 设计原则与三层领域模型

Modpack V2将展示信息、玩家可见的版本和不可变修订分为三层。每个修订引用平台内容快照与覆盖文件清单。

```text
modpack (UUIDv7) —— 整合包门面（名称、上传者、概要、介绍、画廊、分类、权限、统计）
 └── modpack_version (UUIDv7) —— 玩家可见的语义版本（如 1.2.1、1.2.2，绑定 mc_version、loader、changelog）
      └── modpack_rev (PK: (version_id, id=1,2,3...)) —— 不可变修订快照（created_at、loader_version、base_world）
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
   - `modpack.owner_id`代表该整合包在RDI上的**上传者/拥有者**（`REFERENCES account(id)`）；外部原作者/原发布页通过`source_url`记录。
   - 支持协作维护：通过`modpack_maintainer(modpack_id, account_id)`授权其他账号发布新版本/新rev，每次修订在`modpack_rev.uploader_id`记录实际提交者。
3. **MC版本与Loader归属**
   - `modpack_version`记录`mc_version`和`loader`。当前V2仅接受`1.21.1`与`neoforge`的组合。整合包自己的版本名不参与分流。
   - `modpack_rev.loader_version`记录本次测试和安装所用的NeoForge具体版本号。更换加载器小版本需要重新测试并发布新Rev。
4. **平台内容与覆盖文件分表 + 双不可变快照复用**
   - **平台内容（`modpack_content_item`）**：仅包含`mod`、`respack`、`shaderpack`三类，支持`curseforge`、`modrinth`、`github`三家平台。**不设平台DataPack**，因为绝大多数整合包的数据包均为魔改/自写，直接归入覆盖文件（如`kubejs/data/`、`global_packs/`、`config/openloader/`、`datapacks/`）。
   - **按平台强绑定Hash算法**：
     - `curseforge`：Murmur2（UInt32十进制字符串，`0..4294967295`）
     - `modrinth`：SHA-1（40位小写十六进制）
     - `github`：SHA-256（64位小写十六进制）
   - **GitHub下载地址规则**：不额外存`download_url`，约定`project_id`为`owner/repo`、`file_id`为`tag/assetName`，由服务端/客户端确定性拼出`https://github.com/${project_id}/releases/download/${file_id}`。
   - **覆盖文件**由`modpack_file_manifest`、`modpack_file_entry`和`modpack_blob`保存。配置、KubeJS脚本、魔改数据包和自制Mod等非平台文件采用全局SHA-1 CAS去重。
   - **双快照复用**允许更新平台Mod时复用旧`file_manifest_id`，修改配置时复用旧`content_snapshot_id`。读取指定修订无需回放历史差异。
5. **单机和DM共用一份安装清单**
   - 导入时可使用源包的侧别信息排除独立服务端专用文件，保留单人世界和内置服务器需要的Mod、脚本与配置。V2不接收或生成独立服务端包，不按侧别分发文件。
   - 预设存档字段保留用于初始化单人世界。DM建房上传玩家实际打开的世界，进房和接管使用DM保存的世界快照。更新整合包不得用预设存档覆盖房间世界。

---

## 2. PostgreSQL 18 DDL

### 2.1 Master整合包表（Flyway `V4__create_modpack_v2_schema.sql`）

```sql
-- =========================================================
-- 1. 整合包门面层（展示、分类、画廊、权限、统计）
-- =========================================================

CREATE TABLE modpack (
    id          UUID PRIMARY KEY DEFAULT uuidv7(),
    owner_id    UUID NOT NULL REFERENCES account(id),
    name        TEXT NOT NULL,
    summary     TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    icon_url    TEXT,
    source_url  TEXT,
    status      TEXT NOT NULL DEFAULT 'listed',

    CONSTRAINT modpack_name_not_blank CHECK (char_length(BTRIM(name)) > 0),
    CONSTRAINT modpack_icon_url_not_blank CHECK (icon_url IS NULL OR char_length(BTRIM(icon_url)) > 0),
    CONSTRAINT modpack_source_url_not_blank CHECK (source_url IS NULL OR char_length(BTRIM(source_url)) > 0),
    CONSTRAINT modpack_status_valid CHECK (status IN ('listed', 'unlisted', 'archived'))
);

CREATE INDEX idx_modpack_owner ON modpack (owner_id);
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

-- 全局CAS Blob元数据（实体字节存于磁盘/对象存储，hash基于原始未压缩字节算SHA-1）
CREATE TABLE modpack_blob (
    sha1        BYTEA PRIMARY KEY CHECK (octet_length(sha1) = 20),
    raw_size    BIGINT NOT NULL CHECK (raw_size >= 0),
    stored_size BIGINT NOT NULL CHECK (stored_size >= 0),
    codec       SMALLINT NOT NULL CHECK (codec IN (0, 1)), -- 0 = raw, 1 = zstd
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_modpack_blob_created_at ON modpack_blob (created_at);

-- 覆盖文件不可变清单头（config / kubejs / 魔改数据包 / 自制文件）
CREATE TABLE modpack_file_manifest (
    id             UUID PRIMARY KEY DEFAULT uuidv7(),
    file_count     INT NOT NULL DEFAULT 0 CHECK (file_count >= 0),
    total_raw_size BIGINT NOT NULL DEFAULT 0 CHECK (total_raw_size >= 0),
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
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    mc_version TEXT NOT NULL,
    loader     TEXT NOT NULL,
    changelog  TEXT NOT NULL DEFAULT '',

    UNIQUE (modpack_id, name),
    CONSTRAINT modpack_version_name_not_blank CHECK (char_length(BTRIM(name)) > 0),
    CONSTRAINT modpack_version_runtime_valid CHECK (mc_version = '1.21.1' AND loader = 'neoforge')
);

-- 同时作为DM房间校验版本归属的复合外键目标。
CREATE UNIQUE INDEX uq_modpack_version_modpack ON modpack_version (modpack_id, id DESC);
CREATE INDEX idx_modpack_version_filter ON modpack_version (mc_version, loader, modpack_id);

CREATE TABLE modpack_rev (
    version_id          UUID NOT NULL REFERENCES modpack_version(id) ON DELETE CASCADE,
    id                  INT NOT NULL CHECK (id > 0),
    uploader_id         UUID NOT NULL REFERENCES account(id),
    note                TEXT NOT NULL DEFAULT '',
    loader_version      TEXT NOT NULL,
    content_snapshot_id UUID NOT NULL REFERENCES modpack_content_snapshot(id),
    file_manifest_id    UUID NOT NULL REFERENCES modpack_file_manifest(id),
    base_world_id       UUID REFERENCES base_world(id),
    base_world_required BOOLEAN NOT NULL DEFAULT FALSE,
    status              TEXT NOT NULL DEFAULT 'building',
    fail_reason         TEXT,
    parent_version_id   UUID,
    parent_rev_id       INT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (version_id, id),
    CONSTRAINT modpack_rev_loader_version_not_blank CHECK (char_length(BTRIM(loader_version)) > 0),
    CONSTRAINT modpack_rev_status_valid CHECK (status IN ('building', 'ready', 'failed', 'yanked')),
    CONSTRAINT modpack_rev_base_world_req CHECK (base_world_id IS NOT NULL OR base_world_required = FALSE),
    CONSTRAINT modpack_rev_fail_reason CHECK (status = 'failed' OR fail_reason IS NULL),
    CONSTRAINT modpack_rev_parent_pair CHECK ((parent_version_id IS NULL) = (parent_rev_id IS NULL)),
    CONSTRAINT modpack_rev_parent_fk FOREIGN KEY (parent_version_id, parent_rev_id)
        REFERENCES modpack_rev(version_id, id) ON DELETE SET NULL
);

CREATE INDEX idx_modpack_rev_ready ON modpack_rev (version_id, id DESC) WHERE status = 'ready';
CREATE INDEX idx_modpack_rev_created ON modpack_rev (created_at DESC) WHERE status = 'ready';
CREATE INDEX idx_modpack_rev_content_snapshot ON modpack_rev (content_snapshot_id);
CREATE INDEX idx_modpack_rev_file_manifest ON modpack_rev (file_manifest_id);
```

### 2.2 DM房间绑定（建议新增SQLx迁移`0003_host_modpack_v2.sql`）

DM侧仅变更[`host`](../server/dm-master/migrations/0001_init.sql)，保留[`0002_world_v3.sql`](../server/dm-master/migrations/0002_world_v3.sql)中的存档版本和建房回执字段。无需新建DM表或回填已有房间。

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

- 两个新增字段同时为空时按V1读取，禁止仅填一个。两个复合外键分别保证版本属于该整合包、修订属于该版本，并阻止物理删除仍被房间引用的内容。保留现有`UNIQUE (creator_id, modpack_id)`，同一创建者对同一整合包仍限一个房间。
- 建房请求按来源校验字段，V2缺少修订引用时拒绝创建。首次建房只接受可用的`ready`修订，将引用与初始世界、成员和Mod指纹一同提交。相同请求重试先查原回执，避免改绑最新修订。存档检查点和接管不改变整合包引用。
- `host_mods`继续存运行时指纹。`host_member`、`sync_chunk`、`host_cleanup`职责不变。这四张表均无需修改DDL。
- 迁移顺序为Master在同库完成Flyway建表，管理员按[`grant-startup.sql`](../server/dm-deploy/grant-startup.sql)的方式给DM角色补充上述外键目标列的`REFERENCES`及读取版本名、归属和修订状态所需的列级`SELECT`，然后由dm-master应用新增SQLx迁移。保留现有迁移文件。DM测试库也需先加载Master的账号、预设存档和整合包表。

---

## 3. CAS-Blob存储与压缩规范

- **物理路径**：按SHA-1小写40位十六进制做两级目录散列，例如`<data_dir>/modpack-blobs/<sha1[0..2]>/<sha1[2..4]>/<sha1>`。
- **不可变性**：Blob永远只写一次、永不原地修改；写入流程为`流式写临时文件 → 服务端重算SHA-1校验 → 原子rename落盘 → INSERT INTO modpack_blob ... ON CONFLICT DO NOTHING`。
- **压缩策略**：
  - `sha1`与`raw_size`始终针对**原始未压缩文件内容**计算，确保未来调整压缩策略不改变Blob身份。
  - 已压缩格式（`.jar`、`.zip`、`.png`、`.jpg`、`.webp`、`.avif`、`.ogg`、`.mp3`、`.gz`、`.7z`等）直接按`codec = 0 (raw)`存储。
  - 文本与脚本类（`.json`、`.toml`、`.cfg`、`.properties`、`.js`、`.zs`、`.mcmeta`、`.txt`等）尝试Zstd（level 3~6）压缩；仅当`stored_size < raw_size * 0.95`时采用`codec = 1 (zstd)`，否则退回`codec = 0 (raw)`。
- **文件同步策略（`modpack_file_entry.policy`）**：
  - `0 = managed`：由整合包完全接管，版本/rev更新时强制同步为新清单内容，从新清单移除则删除。
  - `1 = if_missing`仅在目标文件不存在时写入，保留玩家已有的个人设置。

---

## 4. 核心业务流程与校验不变量

### 4.1 V2上传前的单人世界加载测试

新建包、发新版本和上传修订都使用同一项本地测试。启动器和Agent共用测试结果。V2无需启动独立服务端、连接测试房间或创建DM房间。V1保留现有测试和豁免规则。

1. **准备实例**。按待发布清单在隔离目录组装客户端，使用目标MC和NeoForge版本。测试世界与玩家存档分开，测试生成的世界、日志和配置变动不回写草稿。
2. **进入世界**。启动客户端并创建或加载临时单人世界。确认内置服务器正常运行、玩家已进入目标世界且游戏可响应后才通过。仅到达标题界面、开始加载或进程仍存活都不算通过。
3. **记录结果**。绑定草稿目标、测试类型、运行库版本和最终安装清单摘要。崩溃、超时、取消或未能确认进世界时阻止提交，向玩家和Agent返回失败阶段、原因及可用日志。
4. **提交前复核**。修改Mod、覆盖文件、加载器版本等影响安装内容的字段后重新测试。仅编辑简介等展示信息可复用结果。切换目标后重新核对测试类型和内容，V1进房测试与V2单人测试不可互认。同次发布的网络重试复用匹配的结果和发布标识。

单人测试只证明该清单能加载单人世界。DM建房、加入和接管由产品集成测试覆盖，无需玩家每次上传都执行。

### 4.2 发布新Rev

1. **权限和目标校验**。Master复核上传资格、目标系统及MC与加载器组合。新建时将上传者设为拥有者。已有V2包要求当前账号是`modpack.owner_id`或在`modpack_maintainer`中。
2. **预检缺失Blob**。调用方提交覆盖文件的`[(sha1, raw_size)]`，Master批量查询`modpack_blob`，仅返回缺失的`sha1`列表。
3. **并发上传缺失Blob**。调用方仅上传缺失文件，服务端校验SHA-1与大小后原子写入CAS目录并入库。
4. **原子提交Rev**。在单个PostgreSQL事务内执行以下操作。
   - 校验所有引用的`blob_sha1`均已存在于`modpack_blob`。
   - 校验所有`path`和`target_path`。统一使用`/`，禁止绝对路径、Windows盘符、空段、`.`、`..`和NUL字符。
   - 排除`saves/`、`logs/`、`crash-reports/`、`.rdi/`、`options.txt`和`servers.dat`等运行时或玩家专属路径。
   - 合并平台内容的最终安装路径与覆盖文件路径，拒绝重复路径、大小写冲突和文件与目录冲突。
   - 若本次提交未变更平台内容，则直接复用传入的`content_snapshot_id`（需确认存在且属于合法基线）；否则写入新`modpack_content_snapshot`与`modpack_content_item`。
   - 若本次提交未变更覆盖文件，则直接复用传入的`file_manifest_id`；否则写入新`modpack_file_manifest`与`modpack_file_entry`（同时计算排序后条目的`manifest_sha1`）。
   - 执行`SELECT id FROM modpack_version WHERE id = ? FOR UPDATE`锁定该版本行，分配`next_id = COALESCE(MAX(id), 0) + 1`并插入`modpack_rev(status = 'building')`。
5. **异步校验**。Master校验CurseForge、Modrinth与GitHub文件的身份、Hash和大小，确认可生成与测试内容一致的安装清单。全部通过后将`modpack_rev.status`置为`ready`。失败置为`failed`并写入`fail_reason`，旧的可用修订继续对外服务。

### 4.3 单机安装与DM联机

- **安装与修复**。Master按`(version_id, rev_id)`读取两个快照，合并为一份安装清单。启动器按具体修订识别实例和任务，避免同名版本的不同修订互相覆盖。增量更新复用已校验的文件，修复时仍检查本机缺失或损坏的文件。
- **建房**。V2入口引导玩家启动整合包并打开单人世界，通过DM上传初始世界和Mod指纹。云端Host模型、安装和换版流程维持原样。
- **版本引用**。启动器、游戏端`DmPackContext`、DM建房请求、房间存储及详情统一传递整合包来源、原生ID和版本信息。V2使用原生UUID与`(version_id, rev_id)`，版本名仅供展示。只有旧包使用ObjectId转换逻辑。DM校验修订属于该整合包，并保护房间引用的修订免遭物理删除。
- **加入和接管**。按房间锁定的修订安装或修复，保留DM运行时Mod指纹检查。单人测试结果不能替代该检查。发布新Rev或撤回旧Rev都不自动切换房间修订。
- **异常撤回**。将缺陷修订标为`yanked`后，新安装和新建房间默认选择同版本最新的`ready`修订。无可用修订时明确提示。也可以基于旧修订发布修复Rev并注明原因。

### 4.4 并发安全GC

GC任务按依赖顺序分两步执行，依靠PostgreSQL外键`RESTRICT`兜底，确保绝不误删仍在引用的数据：

1. **清理孤立快照与清单**：删除未被任何`modpack_rev`引用、且UUIDv7时间戳早于宽限期（如24小时前）的`modpack_content_snapshot`与`modpack_file_manifest`（级联删除其明细行）。
2. **清理孤立Blob**：查出`created_at < now() - interval '24 hours'`且在`modpack_file_entry`中`NOT EXISTS`的`modpack_blob`记录，先删数据库行（若并发刚被引用会被`RESTRICT`安全拦住），删除成功后再删对应磁盘CAS文件。

---

## 5. 常用查询模式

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

1. **阶段1　Schema与共享模型**
   - 在`common/model`定义`ModpackV2`、`ModpackVersion`、`ModpackRev`、平台内容与清单模型，以及目标引用和分流规则。启动器与Master共用分流测试用例。
   - 新增Flyway迁移`server/master/src/main/resources/db/migration/V4__create_modpack_v2_schema.sql`。
2. **阶段2　存储层与仓库实现**
   - 在`server/master`实现本地SHA-1 CAS-Blob存储服务（流式校验、Zstd自动判定、原子落盘与流式读取）。
   - 实现Exposed数据库仓库与事务逻辑（含`FOR UPDATE`递增rev分配、双快照复用、GC查询）。
   - 编写基于Testcontainers PostgreSQL 18的仓库与约束集成测试（覆盖各平台Hash约束、并发rev分配、外键防误GC）。
3. **阶段3　发布、测试与联机**
   - 实现整合包管理、权限校验、缺失Blob预检和上传、Rev提交、异步平台校验与清单生成。接入V1和V2统一查询与操作分发。
   - 启动器在草稿分析时返回目标系统和所需测试。`modpack_upload_draft_test`按目标选择测试流程，`modpack_upload_draft_submit`与草稿移交使用同一份校验规则。V2诊断聚焦客户端和内置服务器，移除要求补充服务端包或执行独立进房测试的提示。
   - 对接启动器单机安装、DM建房、加入与接管。DM房间表的修订引用由`server/dm-master`自身的SQLx迁移管理。
4. **阶段4　本地共存验收**
   - 在本地Master验证启动器和Agent的分流。新建1.21.1 NeoForge包只写入V2。新建1.20.1 Forge、1.20.1 Fabric包只写入V1。1.21.1配其他加载器或其他MC版本配NeoForge均走V1校验，不支持时明确拒绝。
   - 给已有1.21.1 NeoForge的V1包发新版，核对原ID、原测试规则、编辑Mod、重建、安装修复和房间操作均保留。向已有V2包提交不适用的运行环境时，两边都不得新增记录。
   - 准备跨系统同名包及同名版本，分别通过MCP更新V1和V2。核对匹配、查重、提交和重试只查询目标系统的整合包数据。另一侧停服不影响目标侧查重。仅另一侧存在目标时应报目标不存在，禁止跨系统匹配或新建。
   - 覆盖V2单人世界加载成功、停留在标题界面、世界加载失败、崩溃、超时和取消。确认整个上传测试未启动独立服务端、未建房、未改动玩家存档。验证改动内容后必须重测，草稿跨系统切换时不复用错误的结果。
   - 使用本地DM服务和两台客户端验证V2建房、加入和接管使用同一Rev，发布新Rev后旧房间仍锁定原修订。验证云端房间入口排除V2，已有V1房间仍可用。
   - 在已有V1房间的本地DM库应用新增迁移，验证旧行两列均空且可读写。验证缺少一列、跨包版本、不存在的修订和删除已绑定修订均被拒绝，删除房间后解除相应引用。
   - 验证广场及可上传列表的权限、排序、分页和同名目标选择。覆盖旧客户端新建、提交超时重试和单侧服务失败，确认无跨系统重复发布。验证删除保护和垃圾回收互不越界。

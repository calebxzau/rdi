# RDI账号迁移计划

**目标**　`server/dm-master`成为唯一的RDI账号JWT和DM票据签发方，独立完成账号认证、资料管理和游戏皮肤查询。老玩家沿用原密码、原游戏UUID和原存档，新玩家从注册起使用UUIDv7。切换后，即使`server/master`停机，已更新的启动器与Core也能登录、重新认证、开DM房间、邀请、进房和加载皮肤。旧版升级所需的公开下载服务另见[第6.4节](#64-旧版升级和公开更新服务)。

**状态**　2026-12-26起草，2026-12-27按账号、登录和旧版升级决策修订。尚未实施，未查验生产数据。优先在Modpack V2正式上线前完成。旧Master仍提供V1整合包、旧房间、更新分发及尚未迁走的服务。本次不迁移整合包、世界文件或整个MongoDB。

阅读顺序建议先看[决定与理由](#1-已定方案与理由)和[身份规则](#3-身份表结构与兼容规则)。安排开发看[实施顺序](#8-实施顺序)和[并行分工](#81-并行分工建议)，演练时按[切换和回滚步骤](#9-从mongodb切换到postgresql)及[验收清单](#10-验收清单)逐项核对。

## 1. 已定方案与理由

| 决定 | 原因和代价 |
|---|---|
| 在Rust的dm-master内设账号和认证模块，PostgreSQL的`public.account`为唯一账号主表 | DM已有数据库、账号外键、HTTPS和玩家路由。复用同一服务可消除旧Master对登录和签票的依赖，少维护一个进程。切换后PostgreSQL故障会影响登录 |
| 老账号保留ObjectId末尾补零得到的UUID，新账号生成UUIDv7和同一秒的ObjectId | 游戏按UUID读取玩家数据。重发老UUID会把老玩家识别成新角色。新账号遵循项目UUIDv7约定，旧业务还能用ObjectId |
| 映射存到`account.id`和`account.legacy_oid` | 一个账号只有一对永久ID。同一行写入、两列唯一，按任一ID都能查到另一端，避免另建映射表和双写 |
| 舍弃`score`、`inviter`、`allowUploadModpack` | 三个字段已废弃。不迁移、不参与鉴权。沿用目前各业务的实际上传资格、作者及协作者规则 |
| Access JWT有效期60分钟，启动器约第55分钟自动重新认证，取消RDI Refresh Token | 启动器已决定保留密码，可复用登录能力，省去独立刷新会话及轮换逻辑。代价是需要重复提交密码，无法单独吊销某台设备的无状态JWT |
| 允许多设备登录。退出登录保留本机账号和密码，关闭自动登录。另提供移除本机账号 | 方便切换常用账号。共享电脑上需要明确区分退出和移除，退出后本机仍可选中该账号登录 |
| 启动器将RDI密码**明文保存**到本机`data.db`，一次性导入`local_credentials.json` | 沿用已有SQLite机制，保留多账号、最近登录排序和自动登录，省去各平台密钥管理。能读取数据库或其副本的人可以直接获得所有已保存的RDI密码 |
| 服务端`account.pwd`使用可配置密钥的AES-GCM对称加密 | 按本项目选择保留可逆密码，沿用简单的配置文件管理。数据库和密钥同时泄露时原密码可被恢复，详见第4节 |
| 仅dm-master签发Ed25519账号JWT和独立的DM短期票据。旧Master只用公钥验JWT | 两端共用同一玩家身份，无需双签发或共享私钥。游戏经IPC取短期票据，无需获取账号密码或账号JWT |
| 改密、找回密码或退出后，已签发JWT自然过期。不建撤销表，不增加账号认证版本 | 改密或重置使旧密码立即失效。退出只清当前设备的会话。已签发JWT最长仍可用约60分钟，已有票据和连接另计 |
| 本期沿用资料修改的身份验证规则，暂缓原密码复核和换QQ邮箱验证 | 保持现有操作流程。持有效JWT的人仍可改密码或换QQ，QQ还能用于找回密码。后续单独评估加强验证 |
| 每次启动器成功建立登录会话记录一次IP和可用的`HwSpec`，新记录保留90天 | 便于排查玩家环境问题。后台续登不重复采集或写入，避免长时间游戏产生大量重复记录 |
| 启动器与Core配套更新，保留匿名更新通道和旧登录升级提示 | 旧客户端依赖登录响应回传密码和ObjectId推算UUID。玩家须能在无法登录时更新，旧Master无需继续签发JWT |
| QQ邮件只收不发，dm-master接管回执。皮肤查询和写入一起迁移 | 沿用玩家主动发信、启动器查询结果的流程。旧Master停机时仍能注册、找回密码和显示游戏衣肤 |
| 离线工具采用`audit → migrate --apply → verify` | 小规模系统优先在维护窗口内冻结写入、单事务切换。省去暂存表及断点恢复逻辑，实际耗时以本地演练为准 |
| 切换后MongoDB旧账号集合只读保留30天，届时另行确认清理 | 留出核对和恢复时间。30天到期只触发复核，不自动删除。旧库从切换开始就会落后 |

以下路由和字段名称、工具入口、密钥文件组织及分阶段发布方式为实施建议。实现时保持上述行为，接口变动同步更新调用方和测试向量。QQ回执的可查询期限暂按30天设计，与已确定的90天登录记录保留期及30天MongoDB只读观察期分别管理。

## 2. 当前依赖与目标边界

### 2.1 已有基础

- [PlayerService](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/PlayerService.kt)从MongoDB的`account`集合读取并验证密码，注册、改密、重置、绑定和衣肤修改写回MongoDB。[JwtService](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/JwtService.kt)使用HS256，`uid`是ObjectId十六进制字符串。[HttpUtils](../server/master/src/main/kotlin/calebxzhou/rdi/master/net/HttpUtils.kt)据此提供`call.uid`。
- [PostgresServices](../server/master/src/main/kotlin/calebxzau/rdi/server/infra/PostgresServices.kt)启动后和每小时全量扫描，循环重试`account_mirror_pending`。[AccountMirrorService](../server/master/src/main/kotlin/calebxzau/rdi/server/account/AccountMirrorService.kt)与[PgAccountRepo](../server/master/src/main/kotlin/calebxzau/rdi/server/account/PgAccountRepo.kt)按UUID补齐和修正记录。镜像存在延迟，冲突可能积压，单向扫描也不能识别所有仅存在于PostgreSQL的行。**现有镜像能减少搬运量，切换前仍须逐条对账。**
- [DM签发器](../server/master/src/main/kotlin/calebxzau/rdi/server/service/dmticket/DmTicketIssuer.kt)在旧Master。启动器和Core拿登录JWT调用`POST /player/dm-ticket`。[dm-master](../server/dm-master/src/tickets.rs)目前只验签。单迁JWT会留下签票依赖，单迁签票会留下登录依赖。
- [启动器登录](../client/launcher/src/api/server.rs)要求响应带`_id`和`pwd`。[登录后的加载流程](../client/launcher/src/app.rs)把玩家资料和旧房间列表`/host/my`放在同一个失败路径。两处都要改，否则旧Master停机仍会阻断玩家进入主界面。

### 2.2 切换后的调用关系

```text
启动器 ── 账号密码、注册、找回、资料 ──▶ dm-master 账号模块 ──▶ PostgreSQL.account
       ◀─ 玩家资料、双ID、60分钟JWT ───┘
       ├─ 账号JWT ──▶ dm-master /player/dm-ticket ──▶ api、tunnel、join票据
       ├─ api票据 ──▶ dm-master 房间、存档、成员及后续Modpack V2
       ├─ 账号JWT ──▶ server/master 验签 ──▶ 旧业务及只读账号查询
       ├─ 匿名请求 ──▶ 旧Master公开更新服务 ──▶ 启动器和Core发行文件
       └─ 已绑定的IPC连接 ◀──▶ Core按需取短期票据 ──▶ DM网关或托管玩家
Core ── 公开游戏档案与衣肤查询 ──▶ dm-master
```

| 组件 | 接管或保留的职责 |
|---|---|
| dm-master | 唯一账号写入方。处理登录、登录记录、资料、微软验证、QQ收信与回执、玩家查询、Yggdrasil衣肤、签发账号JWT及DM票据。数据库故障明确返回服务暂不可用 |
| server/master | 继续处理V1包、旧房间、预设存档、站内信、崩溃报告及公开更新。用公钥验新JWT，按UUID或legacy_oid查询允许读取的账号字段。旧登录只提示升级，停止签发、账号写入、镜像和收信 |
| dm-gateway、托管端Core | 保留原隧道和进房验票，以及在线成员检查。网关管理凭据、房间会话、玩家票据各自限定用途 |
| 启动器 | 管理本机密码和内存JWT，固定每次启动所属账号，负责重新认证、获取票据和路由分流。微软正版登录凭据继续走独立流程 |
| Agent与运维工具 | 工具执行确定性的预检、比对、迁移和验收，输出脱敏计数和逐项错误。Agent可解释差异、整理修复建议，不凭昵称猜测账号归属或自动合并冲突 |

[Modpack V2方案](modpack2-postgres-design.md)中旧Master负责账号和签票的描述适用于切换前。切换后V2继续沿用DM API票据和账号UUID，上传资格从主表的受限投影读取。已有V1包仍可发版本、开房及管理成员。

## 3. 身份、表结构与兼容规则

### 3.1 两种来源，一种游戏身份

| 账号来源 | PostgreSQL的`id`，同时是RDI游戏UUID | `legacy_oid` |
|---|---|---|
| 切换前已存在的MongoDB账号，包括最后一轮注册 | 按现有[转换函数](../common/misc/src/main/kotlin/calebxzhou/rdi/common/util/Utils.kt)取ObjectId的12个原始字节，**末尾补4个零字节**，共16字节。已有值逐条核对后保持不动 | 原`_id`的24位小写十六进制文本 |
| 切换后由dm-master注册 | 新生成的UUIDv7，直接作为角色、JWT主体、DM成员和存档所有者ID | 同次注册生成的标准ObjectId，单独保存 |

老账号示例为`66a000000000000000000001` → `66a00000-0000-0000-0000-000100000000`。不修改版本位或变体位，不重排字节，不重命名任何历史`playerdata/<uuid>.dat`、统计或进度文件。

新注册由同一段服务端逻辑处理所有来源，包括微软注册和QQ邮件注册。

1. 验证注册信息和来源凭证。取一次时间，生成UUIDv7，使用该UUID编码的Unix毫秒数整除1000作为ObjectId的秒值。由标准BSON实现提供其余随机和计数部分，禁止只用时间生成ID。[UUIDv7规范](https://www.rfc-editor.org/rfc/rfc9562.html#section-5.7)和[ObjectId规范](https://www.mongodb.com/docs/manual/reference/bson-types/#objectid)的时间精度分别为毫秒和秒。
2. 在同一事务写入两个ID和全部账号字段。ID碰撞可有限次重新生成整对ID，名称、QQ、微软账号唯一冲突按业务错误返回。重复提交已成功的同一注册操作时复用结果，不能重复创建。新账号无需在MongoDB插入占位文档。
3. 提交成功才返回。改名、换QQ、绑定微软账号、改密或切换设备都不改变任一ID。微软资料UUID保持在`msid`，与RDI角色UUID分开。

新账号测试样本可固定为`id=01a2ce8b-d541-7345-8abc-5f23ac19105f`和`legacy_oid=6b36ec80c0804a2bd5000001`。UUIDv7的毫秒值为`1798761600321`，ObjectId前4字节表示`1798761600`秒。老算法会算出`6b36ec80-c080-4a2b-d500-000100000000`，应在登录、游戏启动、签票和存档导入测试中断言这个错误值不会被用作该玩家的身份。

**运行时只相信主表映射。** 时间戳、UUID版本、末尾四字节都不能判定账号归属。同一秒可注册多人，外部UUID也可能符合这些形状。只有导入历史账号时允许从原ObjectId计算期望值。禁止对新账号补零、截取UUID前12字节，或查询失败后临时伪造另一个身份。

### 3.2 账号主表

在[现有account表](../server/master/src/main/resources/db/migration/V1__create_account_schema.sql)上增量修改。保留[DM外键](../server/dm-master/migrations/0001_init.sql)和[预设存档外键](../server/master/src/main/resources/db/migration/V2__create_base_world_schema.sql)，不删表重建。

| MongoDB来源 | PostgreSQL最终字段 | 转换和校验 |
|---|---|---|
| `_id` | `id UUID PRIMARY KEY`、`legacy_oid VARCHAR(24) NOT NULL UNIQUE` | 检查`legacy_oid ~ '^[0-9a-f]{24}$'`，反查必须回到同一UUID。主键和唯一索引分别支持两个方向 |
| `name`、`qq` | `name TEXT UNIQUE NOT NULL`、`qq TEXT UNIQUE NOT NULL` | 保留原值和既有比较规则，QQ保持字符串。空名、格式错误、重复值进入冲突报告 |
| `pwd` | `pwd TEXT NOT NULL` | 迁移时加密，解密后与来源逐条比对。原`account_password_length`仅适用于明文，切换事务中替换成密文格式检查 |
| `msid` | `msid UUID UNIQUE`，可空 | 校验非空值的唯一性。不按微软ID自动合并账号 |
| `cloth.isSlim/skin/cape` | `is_slim/skin/cape` | 沿用[AccountRecord](../server/master/src/main/kotlin/calebxzau/rdi/server/account/AccountRecord.kt)与[RAccount](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/RAccount.kt)的默认衣肤和披风字符串`"null"`处理 |
| `score/inviter/allowUploadModpack` | 无 | 已废弃。旧数据反序列化仍须能读，迁移结果和新接口均不带这些字段 |

保留原账号ID直至所有旧引用退役。只有在V1、旧房间、站内信、备份目录、导入协议和历史恢复工具都不再依赖ObjectId之后，才另行评估删除`legacy_oid`。清理MongoDB账号集合不等于解除这些依赖。

### 3.3 PostgreSQL辅助表

三张表和`public.account`放在同一数据库，由账号迁移脚本创建。下列字段为拟定结构，时间统一使用`TIMESTAMPTZ`。旧Master、DM房间连接和网关均不需要直接读取这些表。

| 表 | 字段与约束 | 用途和保留规则 |
|---|---|---|
| `public.receipt` | `receipt_id VARCHAR(24) PRIMARY KEY`，校验24位小写十六进制。另存`mailbox TEXT`、`uidvalidity BIGINT`、`imap_uid BIGINT`、`operation TEXT`、`status TEXT NOT NULL`、`msg TEXT`、`created_at`、`finished_at`、`expires_at`。建`UNIQUE(mailbox, uidvalidity, imap_uid)`和到期索引 | 沿用邮件标题中的回执ID，和玩家账号ID无关。邮箱标识包含收件账号及文件夹。新邮件三项标识齐全，历史回执缺少IMAP信息时三项均为空。状态为处理中、成功或失败。仅返回兼容旧版的结果文案，不存邮件正文、密码或操作码 |
| `public.auth_log` | `id UUID PRIMARY KEY`用UUIDv7，`account_id UUID NOT NULL REFERENCES public.account(id)`、`logged_at TIMESTAMPTZ NOT NULL`、`ip INET NOT NULL`、`spec JSONB NULL`。按时间及`(account_id, logged_at)`建索引 | 每个成功登录会话一条。按服务端时间每天清理已满90天的记录，停机后补清。硬件信息缺失允许为空。历史MongoDB登录日志不迁移、不随此任务清理 |
| `public.account_crypto_meta` | 单行，`id SMALLINT PRIMARY KEY CHECK (id = 1)`。保存账号结构版本`schema_version`、密文版本`format_version`、`key_id`、`kdf`、`kdf_params JSONB`、`salt BYTEA`、`canary BYTEA`、`updated_at` | 随账号库一起备份。盐和已知校验值的加密结果用于启动验证，校验记录包含独立nonce与认证标签。仅迁移或换密钥时写入，不存配置口令、派生密钥、JWT私钥 |

**回执清理建议**　成功或失败后保留可查询结果30天，届时清空`msg`等展示内容并停止对外返回结果。只留回执ID、IMAP防重键、处理状态和必要时间，避免旧邮件被重新标为未读后再次重置密码。未完成的回执单独排查，不按到期时间直接删除。防重键和消息分开处理的理由见[第5.3节](#53-qq邮件收取与回执)。

## 4. 密码、配置与数据库权限

### 4.1 服务端

以下示例属于dm-master独享的`secrets.toml`。沿用现有[配置](../server/dm-deploy/config.example.toml)的`[auth]`命名，不把账号秘密并入网关共用的文件。这里的加密仅适用于服务端PostgreSQL的`account.pwd`。本机SQLite按[第6.1节](#61-本地账号迁移)明文保存。

```toml
[auth]
password_key = "__rdi__"
access_token_minutes = 60
```

- `__rdi__`为约定的默认配置值，可覆盖。它是短口令，不能直接当作AES原始密钥。建议使用成熟库将配置口令和每个部署独立生成、持久保存的随机盐派生为固定长度密钥，记录格式版本、派生参数和密钥版本。启动时派生一次。生产配置建议覆盖为高熵随机值，严禁把生产密钥写入仓库、日志或客户端。
- 采用库提供的AES-256-GCM，每次加密使用同一密钥下唯一的96位nonce，保留认证标签。建议以格式版本和账号UUID为附加认证数据，将版本、密钥编号、nonce、密文和标签编码进`pwd`。同一密码重复写入也要产生不同密文，跨账号调换密文应解密失败。
- 迁移、新注册、改密、重置共享同一套加解密实现。新设密码沿用原6～16字符校验，覆盖Kotlin与Rust长度计算差异。旧密码按原字节验证，不裁剪、不改大小写、不擅自修复。解密失败和密码输入错误分开记录，外部不给出密文或账号存在性线索。
- 迁移或空库初始化时创建`account_crypto_meta`。配置口令单独备份，盐、参数和校验记录随数据库恢复。启动时先验证`canary`，缺失或错配时账号服务不得就绪或写入，也不得自动生成新盐。换密钥时用旧密钥解密再用新密钥重加密，逐条校验并在同一事务更新元数据。直接替换配置无法读取已有密文，禁止失败后尝试明文或默认口令。

**风险边界**　[OWASP密码存储指南](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html)建议登录校验使用单向密码哈希。此项目已选择可逆加密，按[认证加密和密钥管理建议](https://cheatsheetseries.owasp.org/cheatsheets/Cryptographic_Storage_Cheat_Sheet.html)落实。默认口令已知，能取得数据库及派生参数的人也可恢复原密码。密文不等于密码哈希。旧MongoDB集合和备份在保留期内仍含原密码，应限制读取和导出。

### 4.2 权限及迁移归属

- **dm-master使用两个连接池。** 房间模块沿用[启动授权脚本](../server/dm-deploy/grant-startup.sql)约束的`rdi_dm`，不能读`pwd`或修改账号。账号模块另用受限角色，授予账号查询、注册、可变字段更新、回执处理、登录记录写入和过期清理权限，对密钥元数据只读。运行角色不得改写两个ID、删除账号或变更账号表结构。分池防止房间业务误用账号权限，两个连接的凭据仍在同一进程内。
- **所有权独立。** 迁移时检查实际表主，由具备权限的迁移角色执行`ALTER TABLE public.account OWNER TO rdi_account_owner`，辅助表同属该独立角色。运行角色不得为超级用户或能切换到所有者。[PostgreSQL所有者可重新授予权限](https://www.postgresql.org/docs/18/ddl-priv.html)，因此还需核查角色继承、`PUBLIC`、表级和列级授权，并用各运行身份实测。
- **旧Master只读账号。** [PgAccountRepo](../server/master/src/main/kotlin/calebxzau/rdi/server/account/PgAccountRepo.kt)停止全列查询，按业务读取公开资料、双ID和绑定状态。QQ查找限于有权限的入口。保留其他业务表原有权限，不能通过镜像或辅助表读写密码。
- **配置隔离。** [dm-config](../server/dm-config/src/lib.rs)会拒绝未知字段。保留网关共用主配置的格式，dm-master单独加载账号数据库口令、密码密钥、IMAP凭据、JWT及DM票据私钥。部署限制`secrets.toml`仅dm-master服务身份可读（Unix权限`0600`或等效ACL），网关不得获得该文件。更新发布脚本和示例，日志只打印非敏感检查结果。
- [旧Master的Flyway](../server/master/src/main/kotlin/calebxzhou/rdi/master/infra/postgres/DatabaseProvider.kt)和[DM的SQLx](../server/dm-master/src/db.rs)都会自动迁移。保留已应用的历史和校验值。建议把账号表后续变更集中到显式执行、带版本记录的账号迁移步骤，由表所有者执行。旧Flyway停止演进账号表，继续维护它拥有的其他表。不要让常规启动触发账户主库切换、扫描MongoDB或重加密。
- 现有库从Flyway建好的账号表升级。全新DM独立库先用同一账号基线和增量脚本初始化最终结构，再执行依赖`account(id)`的DM迁移。需要与旧Master共存的新库先应用其Flyway历史，不能二次建表。更新SQLx测试中仅加载V1和插入明文`testonly`的夹具。两种安装路径的最终字段、约束、索引、权限要一致。

### 4.3 预设存档并发控制

[BaseWorldService.create](../server/master/src/main/kotlin/calebxzau/rdi/server/service/baseworld/BaseWorldService.kt)在生成地图及上传已有地图两条路径都调用`accounts.lock(ownerId)`。当前实现对账号行使用`SELECT … FOR UPDATE`，[需要该表至少一列的UPDATE权限](https://www.postgresql.org/docs/18/sql-select.html)。撤权之前把两条路径统一改成以下顺序。

1. 在创建地图模板的同一数据库事务里，先执行`SELECT pg_advisory_xact_lock(hashtextextended('baseworld:creator:' || $1::uuid::text, 0))`，参数为真实账号UUID。用固定前缀区分[DM建房锁](../server/dm-master/src/db.rs)的键，所有模板创建者都走同一套取锁逻辑。[事务级咨询锁](https://www.postgresql.org/docs/18/functions-admin.html#FUNCTIONS-ADVISORY-LOCKS)随事务结束释放。
2. 取得锁后用独立查询确认账号存在，再计数、检查普通玩家最多3个模板的限制并插入。保留现有管理员例外和失败后的目录清理。不得为取锁重新授予账号写权限。
3. 以旧Master真实受限角色并发测试两种创建方式，确认同一普通玩家已有2个模板时最多再成功创建1个，其他玩家可以独立创建。测试回滚后可继续创建。

## 5. 账号接口和签票

### 5.1 迁移入口

优先保留已有路径和[响应信封](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/Response.kt)的`code/msg/data`字段。除特别注明的遗留入口外，下表均由dm-master提供。Yggdrasil保留游戏要求的原始响应格式。

**地址和凭据**　[ServerApi](../client/launcher/src/api/server.rs)目前从旧Master地址拼出端口15566。新增独立的dm-master直连地址配置，保留现有生产默认值，开发和测试允许指定回环地址及端口。生产只走HTTPS。登录密码和微软凭据只发往指定认证端，JWT只发往受信任的dm-master及旧Master。携带上述凭据的请求显式使用[`reqwest::redirect::Policy::none()`](https://docs.rs/reqwest/latest/reqwest/redirect/struct.Policy.html#method.none)，拒绝3xx。不得在请求发出后才比对最终URL。禁止经[DM选路](../client/launcher/src/api/dm_route.rs)、任意第三方下载地址或房间地址转发账号凭据。

| 入口 | 目标行为与验证重点 |
|---|---|
| `POST /player/login` | 保留`usr/pwd`和可选`spec`。合法ObjectId只按ID查，其他先查QQ再查昵称。续登按明确的账号UUID和密码校验，避免改名、换QQ后误登其他账号。无效凭据统一提示 |
| `POST /player/jwt` | 清点脚本和工具调用方并切换到统一登录。停用旧HS256签发，移除重复登录入口 |
| `POST /player/register`、`POST /player/bind-ms`、`POST /player/reset-pwd/msa` | 服务器向正版资料服务验证会话并核对所报微软UUID。保留唯一绑定、绑定时的皮肤和披风处理。并发绑定以数据库约束为准 |
| QQ邮件注册、找回密码、`GET /receipt/{receiptId}` | 迁走[邮件操作处理](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/EmailService.kt)与[回执查询](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/ReceiptService.kt)。保留[启动器邮件协议](../client/launcher/src/account/mail_op.rs)，核验发件人归属和目标QQ。收件任务在任一时刻只有一个消费者。保留在途回执，用稳定邮件标识防重复处理，回执成功必须晚于账号事务提交 |
| `PUT /player/profile`、`POST/DELETE /player/skin` | 以JWT主体为准。改名、换QQ时复用注册的昵称和QQ格式校验及唯一约束，保留密码长度和衣肤URL校验。变更后刷新本机资料和缓存，改密后更新本机凭据并重新登录 |
| `/player/{uid}/name`、`/player/{uid}/skin`、`/player/{uid}/info`、`/player/infos`、`/player/unique-skin-list` | 迁移资料与批量查询，旧接口按legacy_oid解析，新增按UUID批量查公开资料的能力。区分查无此人、无权限和数据库不可用 |
| `/player/by-qq/{qq}`、`/player/msid-match` | 保留[存档导入查询](../server/master/src/main/kotlin/calebxzau/rdi/server/service/player/PlayerLookupService.kt)的鉴权、QQ限流和批量上限。返回匹配所需的玩家双ID和公开字段，不泄露额外账号资料 |
| `POST /player/dm-ticket` | 保持`aud`及旧协议字段`room`。只用已验证的账号UUID和服务端最新名字签发，禁止客户端指定票据主体 |
| `GET /session/minecraft/profile/{uuid}`、`GET /mc-profile/{uuid}/clothes`、`POST /minecraft/profile/lookup/bulk/byname` | 迁移[YggdrasilService](../server/master/src/main/kotlin/calebxzhou/rdi/master/ygg/YggdrasilService.kt)的三个公开入口。保留无横线及标准UUID、`textures`、披风、slim模型和`authlibVer=4`与默认版本的响应差异。按实际账号UUID生成游戏档案，未知账号沿用原有显示降级 |
| 旧Master的`POST /player/crash-report` | 暂留旧Master，沿用旧ID和报告格式。通过只读账号查询取得必要资料，不再依赖MongoDB账号集合。提交失败不阻塞登录或游戏 |

登录成功继续返回`jwt`和`X-RDI-DM-List-Enabled`响应头。`data`保留`_id`为legacy_oid，新增`uuid`为账号UUID，另含本人需要的`name/qq/msid/cloth`及到期时间。使用专用响应DTO，禁止序列化含`pwd`的数据库记录。启动器使用本次输入或本机`data.db`中的密码，服务端不回传密码。

- **验证范围。** 改名、改密码、换QQ和衣肤仍凭有效JWT办理。绑定微软账号继续验证JWT和微软会话。找回密码继续走QQ邮件或已绑定微软账号验证。本期不增加输入原密码、换QQ时验证新邮箱等步骤，也不新增换QQ界面。格式和唯一性检查照常执行。
- **登录记录。** 手动登录、启动时自动登录和切换账号成功各记录一次。启动器明确区分建立会话与后台重新认证，同一次登录重试沿用同一登录事件UUIDv7，以`auth_log.id`去重。沿用[硬件采集](../client/launcher/src/hwspec.rs)和服务端字段限制，采集超时仍记录时间、账号和来源IP。`spec`为空不能作为续登的判据。第55分钟续登、唤醒恢复、401补登和资料变更后的会话刷新都不再采集或写日志。新记录保留90天，历史日志、站内信和崩溃报告不随账号清理。
- **限流。** 主要按账号和来源IP累计认证失败，成功登录和正常续登不消耗失败额度。共用出口的多名玩家同时续登应通过。续登仍校验密码、统计失败，不能通过伪报请求用途绕过限制。
- **请求格式。** 按[启动器账号请求](../client/launcher/src/account/requests.rs)和[签票请求](../client/launcher/src/dm/identity.rs)建立逐接口样本。登录、资料变更、微软验证和签票用JSON，兼容登录中字符串形式的`spec`。批量查询保留`GET /player/infos`的`ids/names`查询参数。旧Core发出的表单签票请求随IPC升级退出，不要求Axum全局兼容旧Master的混合参数解析。明确拒绝不支持的Content-Type，密码和JWT不放入URL。

### 5.2 JWT与DM票据分工

| 凭据 | 签发与校验 | 使用范围 |
|---|---|---|
| Access JWT | dm-master持独立Ed25519私钥。旧Master和账号模块按公钥验签，`exp = iat + 3600`秒 | 账号操作、换取DM票据、访问受信任的旧Master |
| DM `api` | 保留现有两段式Ed25519票据，有效期1800秒，不带房间 | DM玩家接口。可沿用15分钟尝试更新、临近到期停止复用的缓存策略 |
| DM `tunnel`、`join` | 有效期各60秒，绑定用途、账号及具体房间 | 分别供隧道注册和进房。进房继续核对当前成员资格 |
| 网关管理凭据、`X-DM-Session` | 保留现有独立校验 | 仅管理或已注册的托管会话，不可登录、改资料或发布整合包 |

1. dm-master从同一行读取两个ID，签发含固定`iss`、明确`aud`、账号UUID字符串`sub`、`iat/exp`和`uid=legacy_oid`的JWT。受众包含两个Master，各自检查自己的受众。固定类型、算法和可信公钥集合，按配置内的`kid`选公钥。拒绝过期、签名不符、错误用途和主体不一致。客户端提交的身份字段不可覆盖认证主体。参考[RFC 8725](https://www.rfc-editor.org/rfc/rfc8725.html#section-3.12)。
2. 旧Master保留路由的`authenticate("auth-jwt")`名称，改用Ktor自定义`AuthenticationProvider`和JDK的`Signature.getInstance("Ed25519")`验签，参考[DmJoinGate](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmJoinGate.kt)。验签及声明校验都通过后生成`AccountPrincipal(uuid, legacyOid)`。[HttpUtils](../server/master/src/main/kotlin/calebxzhou/rdi/master/net/HttpUtils.kt)的`call.uid`继续返回ObjectId，另提供账号UUID。删除旧HS256签发、验签和共享密钥配置。公钥轮换可短期并存多个可信`kid`，私钥仅在dm-master。用Rust签发、Kotlin验证的固定向量覆盖轮换和错误输入。
3. 保留[DM票据原始格式](../server/master/src/main/kotlin/calebxzau/rdi/server/service/dmticket/DmTicketIssuer.kt)及`v/kid/aud/sub/name/room/jti/iat/exp`语义。独立于JWT密钥。先将新票据公钥部署到所有验票端，包括[Core内置公钥](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmJoinGate.kt)，再切签发端。旧票据自然过期并过完时钟容差后移除旧公钥。切换时禁用旧账号JWT，启动器主动重新登录。
4. **日常改密与切库分开处理。** 切库时两个服务都拒绝原HS256账号JWT。此后改密或重置一经提交，旧密码立即无法登录或续登，已发出的新制JWT继续有效到原`exp`，不延长也不主动吊销。退出只清当前设备的会话。持有效JWT仍可按原权限修改资料和换票。DM票据和已有托管连接有独立的生命周期，不能把60分钟当作所有连接的失效上限。移除成员后进房仍检查实时权限。

### 5.3 QQ邮件收取与回执

沿用[启动器协议](../client/launcher/src/account/mail_op.rs)。玩家从QQ邮箱主动发送标题为`rdi-opr-<24位回执ID>`的邮件，启动器轮询`GET /receipt/{receiptId}`查看结果。dm-master只收信，不接SMTP，不发验证码或回复邮件。邮件正文沿用原有固定口令及编码，和数据库的`password_key`、JWT私钥各自独立。换数据库密钥不改变邮件协议。

1. Rust端拟用`async-imap`、`tokio-rustls`和`mail-parser`处理IMAP、TLS和MIME，微软资料校验另用`reqwest`。P2先用脱敏的QQ网页端及App版`.eml`样本验证多段邮件、纯文本、HTML、换行、Base64、Quoted-Printable、GBK和GB18030。不能正确解码时明确失败，禁止猜测密码内容。夹具只用合成账号和测试操作码。
2. 仅一名消费者轮询。读取不提前标记已读，校验操作标题、可信的QQ发件来源、发件QQ与目标QQ一致，并仅接受`register`、`resetPwd`。正文能解密不能代替发件人校验。按[IMAP邮件标识规则](https://www.rfc-editor.org/rfc/rfc9051.html#section-2.3.1.1)记录收件邮箱及文件夹、UIDVALIDITY和UID，不能用邮件序号。回执ID另防同一操作重复投递。
3. 同一PostgreSQL事务内占用回执ID、执行账号写入、记录最终结果，提交后再将邮件标记为已读。沿用“注册完成”“密码重置完成”等[回执文案](../client/launcher/src/account_ui.rs)。确定的业务失败只提交失败回执，不提交部分账号变更。临时故障回滚并重试。标记已读失败后再收到相同邮件，只核对已提交结果并补标已读。检测到两个唯一键指向不同记录时停止该邮件的处理并报告。
4. [旧收件任务](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/EmailService.kt)在处理前先标记已读，[旧回执](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/ReceiptService.kt)不含IMAP防重键。切库时盘点在途邮件和已读未完成操作，导入仍需查询的结果及防重ID。不能确认是否已执行的改密请求先核对，不自动重放。旧收件任务彻底停止后才启用新任务。

## 6. 启动器与游戏

### 6.1 本地账号迁移

**本机密码采用明文。** Windows、macOS和Linux统一将RDI密码写入启动器的SQLite数据库，不使用本机随机密钥、固定密钥或系统密钥环。数据库及其副本可能包含所有已保存账号的原密码。限制数据目录的读取权限，诊断包、导出、自动上传、日志、崩溃报告和MCP均不得包含凭据表、原库或其日志文件。共享电脑上退出后仍保留密码，玩家需使用“移除本机账号”删除对应记录。移除不能清除先前复制的文件。

1. 在[data_db.rs](../client/launcher/src/data_db.rs)的迁移列表末尾追加版本，沿用启动时数据目录锁、事务和表结构验证。新增`local_account`表，保存服务环境、账号UUID、`legacy_oid`、QQ、显示名、`pwd TEXT`、最近登录时间和需重新输入标记。以环境和账号UUID为联合主键，环境和`legacy_oid`唯一。另存当前账号、禁用自动登录标记和导入完成标记。生产与本地测试凭据不能混用。
2. 仅首次升级读取[旧凭据文件](../client/launcher/src/credentials.rs)的`loginInfos`，保留多账号、QQ、昵称、最近登录顺序和`autoLoginDisabled`。只在导入确属切换前的历史账号时，按老ID规则计算候选UUID。选择历史账号登录时按原ObjectId定位，已确认的账号按UUID定位，避免换QQ后误登他人。首次登录必须与服务端返回的双ID一致，核实之前不能把候选UUID当成游戏身份。无需批量登录所有历史账号。旧文件没有环境信息，限定导入到其原配置对应的服务，无法识别时不得向任意地址自动发送密码。
3. 在一个本地事务中写入全部账号和导入标记。提交后重开数据库，核对记录数、双ID、元数据和每个密码的原始内容。比较只在内存进行，失败只报告账号定位信息和字段名。全部通过后才移除`local_credentials.json`。
4. 若在提交后、删除前退出，下次依据导入标记核验并收尾，禁止再次导入覆盖改过的密码、恢复已经移除的账号或重新启用自动登录。升级完成后所有保存、退出、改密、移除都只写`data.db`，不再生成JSON。
5. 空文件、损坏JSON、未知字段、磁盘满、记录冲突和清理失败分别测试。用[现有历史样本](../client/launcher/protocol/fixtures/local_credentials.json)覆盖非标准ID和额外字段，不能把读取失败当作空历史成功导入。无法无损导入时保留源文件，报告具体问题，允许重试，不阻止手工登录。历史损坏文件单独提示处理，不批量删除用户文件。数据库不能写入时明确提示未保存，不回写JSON。
6. 同步替换[登录页](../client/launcher/src/login.rs)、[账号页](../client/launcher/src/account_ui.rs)、[资料修改后重新登录](../client/launcher/src/account/requests.rs)及[UI验证入口](../client/launcher/src/ui_proof.rs)的读写路径。原凭据模块的通用原子写文件函数仍有其他调用者。保留协议夹具和迁移测试，微软正版的[独立刷新流程](../client/launcher/src/msa_play.rs)不变。

### 6.2 60分钟会话

| 事件 | 启动器行为 |
|---|---|
| 登录成功 | 建立与服务地址、账号UUID和本次登录绑定的共享会话。JWT只存内存。保存本次已验证的密码。登录响应与所选历史账号不符时停止，不覆盖其他账号 |
| 剩余约5分钟，或电脑休眠后恢复 | 使用本机保存的密码向同一认证服务重新登录。同一会话只允许一个认证请求，其余调用等待同一结果。按服务端有效期和本机单调时钟判断，唤醒后重新核对过期时间 |
| 收到401 | 先区分账号JWT、DM票据和房间会话。只让被拒绝的那一代凭据失效。账号认证最多补做一次，读请求可重试一次。写请求需有幂等标识或能确认未执行，禁止盲目重放注册、上传、建房、改密 |
| 网络中断、限流、服务不可用 | 有界退避。在有效期内仍可使用现有凭据，过期后停止相应操作并提示重连。保留本机密码和未完成的存档任务，不能切到MongoDB或另一个账号 |
| 密码确定失效或被重置 | 停止后台重试，标记需重新输入密码。当前设备主动改密成功后先淘汰旧缓存，验证新凭据后再持久化。若服务器已提交而本地保存失败，明确提示用新密码登录 |
| 切换、退出、移除账号 | 沿用[游戏及任务退出协调](../client/launcher/src/app.rs)。停止定时器并清空相应内存凭据，丢弃上一会话迟到的结果。退出保留RDI账号和明文密码，关闭自动登录。移除删除本机对应账号和密码，绝不删除服务端账号。两者均按第7节清理对应正版会话 |

[ServerApi](../client/launcher/src/api/server.rs)目前会复制JWT字符串。改成同一登录会话的所有克隆共享更新结果，独立保留各自的网络路由。逐个检查[SSE重连](../client/launcher/src/api/sse.rs)、[整合包发布](../client/launcher/src/upload/publish.rs)、[预设存档上传](../client/launcher/src/base_world/api.rs)、[存档导入](../client/launcher/src/save_import/api.rs)、文件下载与MCP任务。长任务在新请求或分片前取当前凭据，避免一直使用任务开始时的JWT。

### 6.3 游戏进程和旧服务停机

- [游戏启动](../client/launcher/src/play/room.rs)将RDI账号UUID直接传入游戏和启动参数，移除把账号JWT放进Minecraft的`access_token`的路径。按启动模式分别核对RDI、微软正版、离线和存档标记身份。微软正版原本需要的Minecraft凭据保持独立。
- 沿用[本机IPC](rdi-ipc.md)、[DM会话](../client/launcher/src/dm/session.rs)和[游戏端桥接](../client/launcher/src/play/dm_ipc.rs)。协商短期票据能力，按本次启动绑定的连接、实例、账号和服务发放所需用途的票据。请求方不得指定其他主体或任意签发地址。Rust已接管的操作直接由启动器完成。仍由游戏执行的操作通过IPC取票，移除[DmTickets](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmTickets.kt)对账号JWT的依赖。
- [DM身份](../client/launcher/src/dm/identity.rs)与启动时账号绑定。IPC断开、能力不匹配或续签失败时，保留已有最终保存和重试机制，明确通知玩家。不得临时切换存档写入方、串用另一个账号或把密码交给Mod。旧Core缺少能力时先更新，失败则明确阻止依赖新能力的入口。
- 游戏衣肤查询使用独立的dm-master公开地址。修改[RDI.java](../client/mc/common/src/main/java/calebxzhou/rdi/mc/common/RDI.java)、[1.20.1 Forge的mSkinManager](../client/mc/1.20.1-forge/src/main/java/calebxzhou/rdi/mc/client/mixin/mSkinManager.java)及[1.21.1 NeoForge的RMcSessionService](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzhou/rdi/mc/client/RMcSessionService.kt)，检查其他版本共用的地址生成逻辑。不能只迁路由仍让Core访问旧`IHQ_URL`，也不能全局替换地址破坏旧业务或IPC地址校验。公开查询不附带账号JWT。
- 主界面使用新登录响应或dm-master资料接口即可就绪。旧房间列表、旧包广场、旧节点选择、头像和通知各自加载。旧服务故障只影响相应界面，保留上次数据并标明不可用，避免将请求失败显示成没有房间。
- **登录独立和游戏启动独立分开验证。** [enter_dm和prepare_solo](../client/launcher/src/play/room.rs)还取`/modpack/infos`和版本资料，[Core准备](../client/launcher/src/play/core.rs)会读`/update/mc/{slug}/manifest`。旧Master停机演练需覆盖已登录游戏内建房，以及已安装兼容包从启动器重新进房。后者应能从可信、版本匹配的已校验安装记录或独立可用的发布端取得必要资料，保留核心最低版本、文件完整性和房间Mod校验。缺少资料时明确指出依赖并单列阻塞，不得跳过强制更新或把V1新安装算作已脱离旧服务。

### 6.4 旧版升级和公开更新服务

**停签JWT时保留原更新地址。** [旧Master路由](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt)在认证范围外注册[两套更新接口](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/UpdateService.kt)。启动器升级在登录之前就能运行。将来关闭整个旧Master进程前，先让独立发布端接手原域名、端口、路径、响应格式和文件，再验证旧版升级。只部署dm-master账号接口不能替代文件分发。

| 玩家使用的版本 | 迁移路径 |
|---|---|
| Windows Compose 5.17.1～6.7.15 | 旧`start.exe`取不到UI清单时尝试启动本地Compose。Compose无需登录即可读取`GET /update/updater/hash`并从`GET /update/updater`下载新版启动程序。解压Zstd、校验SHA-1、替换成功后提示下次启动生效。玩家关闭再打开`start.exe`，进入Slint并补齐运行库 |
| 更早的Compose、损坏的本地库、关闭自动更新或跳过替换的日志模式 | 不保证自动迁移。恢复正常启动方式再试，或关闭游戏和启动器后下载最新版覆盖安装到原目录，保留玩家数据 |
| 已安装Slint | [更新线程](../client/launcher/src/main.rs)通过[公开清单和文件](../client/launcher/src/update/fetch.rs)获取`/update2/{platform}/latest`、`/update2/blob/*`及`/update2/patch/*`。Linux和macOS保留`/update/script/{platform}`、其哈希和`/update2/{platform}/bootstrap/*`。Core继续使用`/update/mc/*` |

1. 在旧地址（当前生产端口`65331`）保留`POST /player/login`升级提示。按[旧响应格式](../server/master/src/main/kotlin/calebxzhou/rdi/master/net/HttpUtils.kt)返回HTTP 200和`{"code":-1,"msg":"当前启动器版本过旧，请等待更新完成后重启启动器。若无法自动更新，请下载最新版覆盖安装到原目录。","data":null}`。不校验或记录请求密码，不查账号、不发JWT、不重定向。旧`/player/jwt`与`/player/dm-ticket`停止签发，旧写入口关闭。更新请求无需登录，即使携带过期JWT也不能被认证中间件拦截。
2. 继续让`/update/ui/*`返回HTTP 410及升级提示，不返回成功的空清单，避免误清玩家本地库。Windows每次发布按[现有流程](../client/launcher/N3-RUNBOOK.md)带`--updater`，[同步旧接口的EXE和哈希](../client/launcher/crates/rdi-release/src/publish.rs)。验证解压后文件与当次Windows清单中的`start.exe`一致，再开放新认证。
3. 现有[发布清单](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/LauncherReleaseStore.kt)和旧启动器没有约定`minVersion`。本次靠旧登录入口返回升级提示、新登录要求双ID协议、启动游戏前检查Core与IPC能力完成切换。缺少能力时给出更新或覆盖安装指引。不能要求旧客户端理解新增字段，也不能让已兼容的客户端因更新端临时离线而无法登录。

[Compose退役计划](launcher-n4f-compose-retirement.md)记录了版本边界，[J6本地演练](../client/launcher/J6-PLAN.md)验证过6.7.15替换启动程序、首次Slint启动及玩家数据保留。此次仍需在旧Master停签JWT后专项验证，不能直接把历史演练算作通过。

## 7. 消除隐式ID换算

先改`common/`的账号DTO、测试向量与查询合同，再改Rust和Kotlin调用方。为玩家UUID和旧账号ObjectId提供明确命名，区分整合包ID、微软UUID、房间ID和回执ID。统一提供按UUID、按legacy_oid和按集合批量查询映射的能力，无需为同一个列表逐人请求。

| 调用位置 | 需要修改的行为 |
|---|---|
| [RAccount](../common/model/src/main/kotlin/calebxzhou/rdi/common/model/RAccount.kt)、[启动器Client](../client/launcher/src/api/mod.rs) | 拆开持久化记录、登录资料、公开资料。Client同时持有两种ID，现有`uid()`继续表示`legacy_oid`，另提供明确的账号UUID访问方法。UUID直接取自服务端，主表缺失时不得使用默认账号代替认证主体 |
| [房间列表](../client/launcher/src/rooms_ui.rs)、[DM API](../client/launcher/src/api/dm.rs)、[启动器身份](../client/launcher/src/dm/identity.rs) | 用真实UUID比较创建者、当前玩家、成员和接管资格。头像、作者、邀请列表批量解析。旧整合包ID的`uuid_of`及反向转换继续按原规则处理 |
| [MCP建房](../client/launcher/src/mcp/host_creation.rs)、[MCP成员](../client/launcher/src/mcp/host_members.rs)、[好友查询](../client/launcher/src/rooms/requests.rs) | 创建者取会话UUID，`player_get`的`player_id`和`dm_player_id`分别取返回的旧ID和真实UUID。DM移除成员收到旧ID时先查映射，禁止用`uuid_of`推算玩家ID。保留整合包ID转换和旧房间权限判断 |
| [登录与退出](../client/launcher/src/login.rs)、[msa_play.rs](../client/launcher/src/msa_play.rs)、[msa_sessions.rs](../client/launcher/src/msa_sessions.rs) | 两个正版会话文件`msa_game_sessions.json`和`msa_sessions.json`的外层账号键继续使用`legacy_oid`，内层微软资料ID不变。读取、写入、退出和移除用同一个键，测试新旧玩家切换不串号、清理不影响其他账号 |
| [player_info_cache](../client/launcher/src/data_db/player_info.sql)、[头像请求](../client/launcher/src/images.rs) | `player_id`继续存`legacy_oid`，收到DM玩家UUID时先批量查询真实映射再查缓存。无法确认时只显示占位头像，不能污染其他玩家的缓存 |
| [皮肤和游戏档案](../server/master/src/main/kotlin/calebxzhou/rdi/master/ygg/YggdrasilService.kt)、[在线玩家](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/host/HostPresenceService.kt)、[聊天](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/ChatService.kt) | 用真实UUID查账号，返回同一个游戏UUID。未知玩家独立处理，一个未知UUID不能清空整房在线列表。审查[旧Master入口](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt)中的玩家样本生成 |
| [玩家备份](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/host/HostPlayerDataBackupService.kt)、[预设存档](../server/master/src/main/kotlin/calebxzau/rdi/server/service/baseworld/BaseWorldService.kt) | 游戏文件名用真实UUID，历史备份目录和站内信接收者仍用映射出的ObjectId。两种地图模板创建路径都按第4.3节加锁 |
| [BaseWorldRoute](../server/master/src/main/kotlin/calebxzau/rdi/server/service/baseworld/BaseWorldRoute.kt)、[base_world_ui.rs](../client/launcher/src/base_world_ui.rs) | 列表、创建、详情、改名、删除及上传各阶段统一从认证主体取UUID，移除`call.uid.toUUID()`与`account._id.toUUID()`等换算。UI用UUID判断所有者，显示旧资料时查映射，不截断`world.owner_id` |
| [RDI.kt](../server/master/src/main/kotlin/calebxzhou/rdi/master/RDI.kt)、[PostgresServices](../server/master/src/main/kotlin/calebxzau/rdi/server/infra/PostgresServices.kt) | 删除启动时对MongoDB账号集合建QQ和昵称索引的调用、镜像队列建索引、定时扫描及失败重试。保留PostgreSQL就绪检查、预设存档和房间存档导入恢复。崩溃报告只按旧ID查允许的字段 |
| [存档导入流程](../client/launcher/src/save_import/flow.rs)、[导入准备](../client/launcher/src/save_import/service.rs)、[旧房间成员预检](../server/master/src/main/kotlin/calebxzau/rdi/server/service/hostworldimport/ImportHostAccess.kt) | 候选玩家携带双ID。存档映射和角色写入按真实UUID，旧成员名单使用legacy_oid。按QQ、本人、微软匹配三种入口得到同一目标。服务端重新确认目标存在且可加入 |
| [Rust扫描与映射](../common/anvilrw-rs/src/scanner.rs)、[Kotlin扫描](../common/anvilrw/src/main/kotlin/calebxzau/rdi/anvilrw/remap/SavePlayerScanner.kt)和[目标校验](../common/anvilrw/src/main/kotlin/calebxzau/rdi/anvilrw/remap/SaveIdentityMapping.kt) | 两端现有形状判断会让普通UUIDv7落入未知，且拒绝作为映射目标。把本地扫描与账号确认分开，向纯映射逻辑传入明确查证过的UUID集合。支持老玩家和新玩家，保留双角色选择、禁止合并和禁止覆盖已确认身份的规则 |
| 旧包作者、协作者、房间成员、管理员和站内信 | 原ObjectId关系原样保留。查询由旧Master的只读适配层完成，服务端复核权限，禁止相信客户端自报绑定或管理员状态。既有管理员特例单独回归，禁止由废弃字段重新赋权 |

离线扫描可以给出候选类型。在线导入须区分“确有账号”“没有匹配”“查询失败”。未知外部UUIDv7不能自动获得RDI身份。旧式末尾补零但找不到账号的角色保留原始资料，要求明确处理。查询失败时停止会改变存档的步骤。迁移账号本身不触发世界重写。

## 8. 实施顺序

各阶段先在本地独立提交和验证。代码可以分批交付，生产账号写入权只切一次。下表的完成条件均待实测。

| 阶段 | 交付内容 | 完成条件 |
|---|---|---|
| P0　冻结兼容合同 | 梳理所有账号读写、旧JWT使用者、隐式ID换算和凭据落盘点。先在common定义双ID资料、错误和测试向量，记录旧版样本及预期结果 | 同一批老账号向量在Kotlin与Rust往返一致。明确每个调用点需要哪种ID，列出真实版本和受影响的外部脚本 |
| P1　迁移工具和数据库 | 实现主表升级、三张辅助表、服务端密钥校验、权限拆分及第9节三步工具。现有镜像保留到维护窗口 | 本地旧库升级与空库初始化均成功。中断后能识别事务结果。冲突场景不覆盖其他玩家 |
| P2　dm-master账号服务 | 完成登录与90天记录、JWT与DM票据签发、注册、重置、绑定、资料、Yggdrasil、QQ收信与回执。补齐协议样本、独享配置和部署文档 | 无旧Master和MongoDB即可完成账号生命周期。历史DM票据样本及新签票据通过兼容性测试。dm-master验证新JWT并拒绝旧HS256，提供跨语言验签样本 |
| P3　兼容旧业务 | 旧Master只验签、只读账号，替换地图模板行锁，关闭镜像及旧账号写入。保留升级提示、匿名更新和崩溃报告。处理第7节服务端调用点 | Kotlin能验证P2签发的JWT，拒绝旧HS256，旧端不能签发账号JWT或DM票据。新老账号样本通过V1、旧房间、备份、导入、预设存档及站内信接口测试。禁用镜像不影响恢复任务 |
| P4　启动器、IPC和Core | 本机账号明文迁入`data.db`，接入共享会话，完成双ID、缓存和MCP调整。游戏通过IPC取票，直连新皮肤接口，检查启动器与Core兼容性 | 多账号、升级、跨小时运行、进房和退出实测通过。不兼容的版本明确提示更新。关闭旧Master后已兼容的启动器仍能登录 |
| P5　本地整体验收 | 使用与生产相同的权限结构和独立测试数据，走两遍完整迁移。分别演练旧Master停签后旧版升级、旧Master彻底停机时的DM操作，以及断电、网络异常和回滚 | 第10节逐项有记录。给出实测迁移耗时、所需维护窗口、不可用功能和恢复耗时，不能直接预估停机分钟数 |
| P6　获批切换与观察 | 先准备可回退版本、公钥、配置和配套更新，再按第9节执行。观察期结束后复核清理范围 | 生产操作单独获批。账号写入方唯一，无身份错配和未解释差异。旧库只读保留30天，删除另行确认 |

### 8.1 并行分工建议

建议由1个主Agent统筹，P0确定共享接口后，**6个子Agent并行开发P1～P4**。阶段编号表示交付和验收顺序。各模块可以先用同一组协议样本及本地测试替身开发，集成时再用真实依赖复验。

| 子Agent | 负责范围 | 交付与协作边界 |
|---|---|---|
| 1．数据库与迁移 | P1账号表、三张辅助表、角色授权、账号数据访问、服务端密码加解密、离线迁移工具 | 先交付表结构和事务接口给2、3，提供受限角色测试环境给4。负责空库、升级、对账和中断恢复测试 |
| 2．dm-master账号服务 | P2登录、登录记录、JWT与DM票据、限流、资料、微软验证和Yggdrasil | 负责账号HTTP路由和服务配置接入。提供可在指定事务内注册、改密的业务方法给3，向4、5、6提供签名和响应样本 |
| 3．QQ收件与回执 | P2 IMAP、MIME、邮件协议、回执查询、防重和旧回执核对 | 独立编写收件模块及测试，使用1的事务接口、2的业务方法。与1约定旧回执导入格式，由1执行导入。只用本地测试邮箱 |
| 4．旧Master兼容 | P3 Ktor验签、只读账号、旧业务双ID、模板锁、镜像退役、旧登录提示和更新路由 | 负责`server/master/`。先用固定向量验证身份和权限，再与2联调。覆盖旧版匿名更新和受限数据库角色 |
| 5．启动器账号与界面 | P4本机凭据、登录续登、共享API、旧服务故障隔离、正版会话、缓存、UI及MCP | 负责启动器账号和共享API代码，先交付双ID访问及共享会话接口给6。覆盖明文迁移、跨小时续登和账号切换 |
| 6．游戏与DM | P4启动器`dm/`、`play/`、游戏IPC、各版本Core、游戏UUID和皮肤地址 | 负责从启动到进房的取票和身份传递。用2的票据样本及5的会话接口验证，覆盖旧Core、断线、重连和最终存档 |

主Agent在P0先更新`common/`共享DTO与测试向量，统一账号仓储、登录响应、续登、票据及IPC接口。并行期负责存档扫描和导入的跨语言映射（`common/anvilrw*`、启动器`save_import/`），统一合并依赖清单、锁文件与模块注册变更。各组在各自模块内编写测试，共用文件由一个负责人合入，接口变化同步到所有调用方。

集成时先验证1、2、3的账号事务和收件防重，再验证2、4的跨语言签发与验签，最后联调5、6及两端服务。主Agent统筹P5，使用隔离的数据目录、端口和数据库，分别记录停签升级、停机DM和迁移回滚。P6生产切换单独获批，由一个执行者按第9节操作，不能并行启动两个收件任务或迁移写入者。

## 9. 从MongoDB切换到PostgreSQL

### 9.1 工具和报告

新增独立离线工具，拟名`account-migration`。与[现有dm-master migrate](../server/dm-master/src/main.rs)的DM表迁移分开。MongoDB驱动和来源凭据只供离线工具使用，源端只读，目标端复用dm-master的加解密实现。以下为拟定子命令，尚未实现。

**只保留三步。** 预检不写库。维护窗口内冻结全部账号写入，重新读取完整来源，在单个PostgreSQL事务中完成变更及提交前校验。提交后独立复核。无需持久化中间账号副本、增量合并或维护批次状态机。事务只覆盖PostgreSQL，MongoDB与邮箱的一致性依赖冻结写入、停收件和最终核对。

| 操作 | 行为 | 返回结果 |
|---|---|---|
| `audit` | 只读列出两库标识和版本，双向比较账号，检查队列、重复值、异常格式、映射、引用、角色和密钥准备情况 | 汇总计数、按原因分组的受限明细、是否可以继续。单独标明预检时仍有写入 |
| `migrate --apply` | 唯一写入口。核对冻结状态、环境和版本，获取专用事务锁，执行第9.3节的单事务切换。缺少显式参数、并发执行、目标已升级或状态不明均拒绝写入 | 提交结果、变更行数、结构版本、校验结果及耗时。已提交的库不能再次导入旧密码 |
| `verify` | 开放写入前只读对照冻结快照，检查主表、辅助表、授权、双向映射、来源字段、回执和密码可还原性，验证被引用的UUID集合 | 可复核的通过或失败报告。重新执行不写账号、不重签凭据。新写入开放后不能用旧快照覆盖新数据 |

报告至少包含来源总数、目标总数、仅来源、仅目标、内容相同、字段不符、ID不符、唯一冲突、不可解析、待重试、解密失败和引用异常数量。每条错误只留定位所需的ID、字段名、错误类型和处理结论。严禁输出密码、密文、解密值、JWT、QQ邮件正文或可复用的密码摘要。控制台与Agent默认只读汇总。任何未解释差异返回失败状态。

### 9.2 预检与冲突处理

1. 记录源库、目标库、当前Flyway和SQLx版本、服务版本、备份位置及恢复方式。检查迁移前`account`表的字段、实际约束和授权。先在隔离环境验证备份能打开并恢复，验证配置及密钥材料可用于恢复。
2. 以MongoDB账号集合为来源，比对现有镜像。源有目标无、UUID相同且普通资料落后的记录在预检中只列出，确认原有外键和归属后，在切换事务中按冻结来源补齐。源中格式错误、QQ或昵称冲突、同一微软账号对应多人、两端身份不一致时停止自动处理。
3. 目标有来源无的行单独列出，检查是否被DM房间、成员、区块、预设存档等引用。核对旧包、旧房间等实际ObjectId引用。已有孤立引用单独记录，与迁移新增异常区分。禁止按名字合并、删除多余行或重发老UUID来绕过冲突。
4. 在隔离本地库用同量级合成数据完整演练三步，测量读源、加密、建约束、逐条验证、提交和恢复的耗时及峰值内存。密码比较只在内存中进行，解密后与来源逐字节比对。随机nonce使相同密码的密文也可能不同。预检期间的变化以冻结后的完整重读为准。

### 9.3 维护窗口

1. **备齐配套版本。** 核实两个Master、网关、启动器、Core及回退包的版本和公钥兼容矩阵。预先备好第6.4节的公开更新文件和旧登录提示，停签前核对匿名下载和哈希。在维护结束前不开放新认证。安排活跃游戏完成保存和退出，记录未完成的上传、邮件和托管会话。切换前再次备份账号相关数据及配置。
2. **冻结旧写入。** 暂停注册、登录、旧JWT及DM票据签发、改名、换QQ、改密、重置、绑定、衣肤修改、邮件消费及其他账号管理任务，等待在途请求完成。旧登录校验也会入镜像队列，不能只封注册和改密。按第5.3节确认旧消费者已停、在途邮件有记录。保留匿名更新服务。
3. **完成最后同步。** 等待镜像队列重试完成，强制全量扫描，检查冲突和失败明细。停掉全部旧镜像写入者并阻止自动重启。记录最后一次成功写入，保留冻结快照和原权限清单。重跑`audit`，再次完整核对来源、映射、字段、引用和回执。残留任务、在途写入、未解释差异或备份不可恢复均阻止提交。
4. **执行`migrate --apply`。** 确认冻结持续有效，取得专用迁移锁后再次核对目标结构版本。在同一PostgreSQL事务中建立辅助表及密钥校验记录，导入需保留的回执，新增并填充`legacy_oid`，替换明文长度约束，按原UUID更新或插入资料和密文。落实唯一、非空、格式约束、表所有权和授权，写入`account_crypto_meta.schema_version`。提交前逐行核对两个ID、资料、解密结果、回执和既有外键引用，任一失败全部回滚。不得把混有明文与密文的表开放给运行服务。
5. **执行只读`verify`。** 保持账号写入和收信关闭，对照冻结快照确认映射、字段、密码及回执无未解释差异。检查密钥校验、受限角色、旧签发入口关闭和匿名更新可达性。若提交时断线，重连后先核实原事务已经结束，再查结构版本、字段、约束和校验记录。已提交就复核，确认回滚且仍冻结才允许重跑，结果不明则停在维护状态。
6. **开放新服务。** 确认旧Master没有签发密钥、账号写权限或镜像启动入口。检查启动器、Core及旧更新入口版本一致，启用dm-master认证和唯一账号写入口，恢复单一邮件消费者。旧版明确提示更新。记录开放时刻与首次新写入，监控登录错误、票据失败、映射缺失、邮件积压、旧接口调用和DM进房失败。仅观察已授权的实际流量，生产不建测试账号或房间。

### 9.4 回滚与清理

| 故障发生时间 | 处理 |
|---|---|
| 迁移事务提交前 | 回滚事务，检查旧表及密钥配置未变，恢复旧服务及单一邮件消费者。确认旧队列工作正常再开放 |
| 已提交，尚未开放新写入 | 保持维护状态。使用切换前备份和已演练的逆向步骤恢复账号表结构、权限、凭据和版本记录，并核对MongoDB冻结快照。只恢复涉及的账号对象，避免回退其他房间和存档。核对客户端版本可用后恢复旧服务 |
| 已开放新写入，包括登录记录、注册、改密、邮件处理 | 立即冻结相关写入，保留PostgreSQL现状和回执，优先切回能读取双ID及密文的兼容版本或向前修复。**禁止直接重启旧镜像或把过期MongoDB当主库。** 旧代码按ObjectId补零会为新玩家生成错误UUID。若必须逆迁，先独立设计、演练并获批能保留新UUID和全部变更的恢复方案 |
| 启动器已迁移data.db | 回退包须能读取新凭据格式。没有兼容读取能力时允许重新输入密码，不将密码明文写回JSON，不回退整个data.db |

切换日起保留MongoDB的旧账号集合只读30天，关闭队列消费者并核查无新增任务。满30天确认没有账号读取、镜像写入或恢复依赖，完成恢复抽检，列出旧账号集合、旧队列、明文备份及其保留规则，单独请求清理确认。旧包、房间、历史消息和其他共用数据继续保留。

## 10. 验收清单

### 10.1 本地测试矩阵

所有会改变账号、整合包或房间的测试只在本地Master、隔离的MongoDB和PostgreSQL 18进行。使用测试密钥、独立数据目录和合成账号。先验证旧行为，再将同一组数据迁移后复测。

| 场景 | 必须观察到的结果 |
|---|---|
| 老账号无损 | 逐条验证ObjectId、UUID、密码、QQ、昵称、微软绑定、衣肤和旧业务归属。实际进入已有世界，核对背包、末影箱、统计、进度及原位置，未创建第二份玩家数据 |
| 新注册和并发 | 同秒多次注册、毫秒跨秒边界下两个ID符合时间约定。一对一双向查询一致，重试不重复开户。新玩家能用旧房间、V1包和预设存档，备份文件对应其UUIDv7 |
| 存档混合身份 | 覆盖老UUID、新UUIDv7、外部UUIDv7、末尾为零的外部UUID、正版和离线角色。Rust与Kotlin结果一致，匹配失败不破坏原存档。实际导入、进房、重开后检查角色数据 |
| 账号生命周期 | 旧密码登录、自动重新认证、多设备、退出、移除、改名、换QQ、改密、微软注册与绑定、两种找回路径、重复绑定拒绝。资料修改沿用现有身份验证，不额外要求原密码或换QQ邮件确认。无效JWT、非法格式、重复昵称和QQ均不能写入 |
| 唯一签发与改密 | Rust签发的JWT由两端验证，切库后拒绝旧HS256，旧Master无签发能力。两台设备同时登录。改密或重置后，旧密码不能重新登录，已签发JWT到原到期时刻才失效，旧设备续登失败停止重试，新密码可登录。单独退出一台设备不影响另一台续登。DM票据和已有会话按自身规则处理 |
| 登录记录和限流 | 手动、启动自动登录、切换账号及采集超时各建立一次会话，各写一条记录。重试不重复。续登、唤醒、401及资料刷新不采集、不入表。模拟90天清理边界和停机补清。共用IP的多名玩家同时续登成功，反复错误认证触发限流 |
| QQ邮件 | 本地IMAP替身和脱敏样本覆盖编码、错发件人、重复回执、重复UID、UIDVALIDITY变化、提交前中断、提交后标记已读失败、在途旧邮件和回执到期。重复邮件不能重复注册或再次改密。没有外发邮件。微软验证也用本地替身覆盖失败 |
| 跨小时游戏 | 可控时钟覆盖第55、60分钟、休眠唤醒和并发401。另用两个真实游戏客户端连续运行超过两次JWT有效期，跨到期进行邀请、重连、托管接管、撤销成员、最终保存及重新进入，不能靠重启游戏恢复 |
| 凭据隔离 | 服务端错密钥、缺校验记录、篡改密文、调换账号、错用途、错房间、错受众、伪造签发者、过期票据和错误IPC实例均被拒绝。用两个本地端口验证301/302/307/308不会转发密码或JWT。检查启动命令、日志、MCP、诊断包、登录响应及游戏收到的内容，不泄露本机密码或越权凭据 |
| 启动器本地迁移 | 用合成账号验证`data.db`明文密码与原输入逐字节相同，服务端`account.pwd`仍为密文。覆盖多账号JSON、禁用自动登录、重复导入、事务前后中断、密码失效、写盘和清理失败。旧文件只在核验通过后移除，不再写回。退出保留密码且不自动登录，移除只删对应本机账号 |
| 旧版升级 | 本地旧Master停签后，用无JWT和过期JWT验证匿名文件及哈希，旧登录能显示升级提示。覆盖Compose 5.17.1、6.7.15和旧Slint，检查410回退、本机替换`start.exe`、重开、补运行库、导入账号并向dm-master登录。另测覆盖安装、旧Core被阻止和更新端离线。缺少历史发行包时单列未实测版本 |
| ID与缓存 | 新老玩家交叉执行MCP建房、查人、加人及按两类ID移除成员，校验头像、地图模板归属、正版会话读取与退出清理。新玩家与同秒注册的其他账号不能串用缓存 |
| 权限与地图模板 | 用真实运行角色验证旧Master和`rdi_dm`均无法读取密码、写账号或取得表主权限。验证两条模板创建路径混合并发、3个上限、管理员例外、事务回滚和恢复任务 |
| 旧业务回归 | 新旧玩家交叉创建房间、邀请、查询在线玩家、查看皮肤、聊天、读写备份、导入存档、管理成员。已有V1包继续上传新版本、管理协作者和开房。未授权者仍被拒绝 |
| 旧Master离线 | 本地停止旧Master，验证已更新启动器冷启动进入主界面、登录、签票、续登、查看DM、邀请、游戏内建房及进房。清空衣肤缓存后验证新老UUID、按名称查询、两种authlib格式、皮肤和披风。单列已安装包从启动器重新进房的结果，记录旧包资料和Core发布端请求。允许旧业务明确显示不可用 |
| 故障与恢复 | 确认`audit`与`verify`只读，测试并发迁移、重复执行、提交断线和源库冻结失败。PostgreSQL不可用时不接受旧库密码。旧镜像误启动不能写入。分别在提交前、提交后开放前、开放新写入后中断并演练恢复。新注册玩家UUID、最新密码和邮件结果均须保留 |

### 10.2 测试入口和证据

- 在各Rust crate目录执行`cargo test`，覆盖`server/dm-config`、`server/dm-master`、`server/dm-gateway`、`common/anvilrw-rs`及迁移工具。按[dm-master测试说明](../server/dm-master/README.md)将`DATABASE_URL`指向可创建测试库的隔离本地实例，再执行`cargo test -- --include-ignored`。核对实际执行数量及受限角色测试。
- [Master构建脚本](../server/master/build.gradle.kts)禁用了通用`test`。在`server/master`通过Windows PowerShell和本模块wrapper执行适用的`accountMirrorTest`、`dmTicketTest`、`hostRouteAuthTest`、`hostMemberTest`、`baseWorldTest`、`hostWorldImportTest`及`launcherUpdateTest`等专项任务。基于[LauncherMigrationTest](../server/master/src/test/kotlin/calebxzhou/rdi/master/service/LauncherMigrationTest.kt)补停签升级用例，新增账号合同用例必须被任务选中。[镜像恢复测试](../server/master/src/test/kotlin/calebxzau/rdi/master/account/AccountMirrorRecoveryTest.kt)需要本地MongoDB及`RDI_MIRROR_TEST_PORT`、`RDI_MIRROR_TEST_PASSWORD`，跳过须标明。涉及服务端整合包逻辑时按[Master规则](../server/master/AGENTS.md)执行`./gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin`。
- 在`client/launcher`用Windows Cargo运行测试和构建，检查Linux及macOS构建和凭据存储。按[启动器规则](../client/launcher/AGENTS.md)用Slint UI MCP验证多账号、重登和升级提示。各受影响Core模块用本模块的Windows Gradle wrapper验证，覆盖实际支持的版本，另测新旧Core能力不匹配。
- 每次演练记录源码版本、二进制、账号结构版本、数据库版本、账号数量、差异分类、耗时、故障注入结果及脱敏日志。分别列出静态检查、编译、专项测试、数据库集成、桌面与双客户端实测。构建成功不能替代运行验收。未测试、跳过和外部依赖阻塞单列。

**完成标准**　旧账号UUID零变化，账号映射和密码差异为零，所有未解释冲突已清除，只有dm-master能写账号和签发新凭据。旧Master断开时账号与DM实测通过，恢复旧Master后原有业务继续识别同一玩家。迁移演练、恢复证据和剩余依赖经复核后再申请生产切换。

**生产边界**　本文不授权修改rdi6、发布、重启、切库或清理数据。生产变更须获得所有者明确批准。发布、传输、核验和回退只使用受限的`rdi-deploy` SSH账号，依照[DM部署说明](../server/dm-deploy/README.md)与[仓库规则](../AGENTS.md)执行。

# Modpack V2本地集成与验收

设计见[Modpack V2方案](modpack2-postgres-design.md)。本地候选分支`modpack-v2/dev-check`整合了V2的`daf8f77b`和dev的`6ba37358`。此文记录本地联调方法和已知限制。线上环境没有变更。

## 数据归属

- 已有包由原服务管理。V1用ObjectId，V2用UUIDv7。MCP上传默认走V1，包括1.21.1 NeoForge。只有玩家明确要求V2时才选择V2，且仅支持1.21.1 NeoForge。两个服务独立查重。V2允许单人和DM联机，云端房间沿用V1。
- [共享协议](../common/modpack-rs/src/lib.rs)定义目标、平台文件、覆盖文件、测试记录、修订和回执。[归档实现](../common/modpack-archive-rs/src/lib.rs)供启动器和DM服务共用。
- [SQLx 0003](../server/dm-master/migrations/0003_modpack_v2.sql)创建14张整合包相关表。[0004](../server/dm-master/migrations/0004_host_modpack_v2.sql)只给已有的`host`表增加`modpack_version_id UUID`和`modpack_rev_id INT`、两个外键和一个部分索引。两列同时为空表示旧房间。两列都有值时用原有`modpack_id`和这两列定位V2修订。保留`pack_ver`作展示。房间成员、运行时Mod指纹和同步区块沿用原表。
- 平台文件保留各平台提供的身份和摘要。CurseForge用Murmur2，Modrinth用SHA-1，GitHub用SHA-256。dm-master校验平台资料，必要时读取平台原件校验，不提供平台文件加速缓存。原件丢失且本地没有可验证副本时，安装可能失败。
- 覆盖文件按安装字节的SHA-1去重。满足标准化条件的非平台ZIP、JAR以STORE重排后再Zstd压缩，安装时恢复为Deflate。无法稳定恢复时在单人测试前回退原件。服务端可按同一路径的基线保存单层差分。

## 本机服务

1. 在隔离的PostgreSQL 18库中准备[账号表](../server/master/src/main/resources/db/migration/V1__create_account_schema.sql)，再按[部署说明](../server/dm-deploy/README.md)准备共用账号或分角色配置。上传资格读取`modpack_upload_eligibility(id,has_msid)`。账号由账号系统维护。
2. 确认dm-master和dm-gateway都已支持共享配置中的`[modpack]`后再显式添加该段。dm-master启动时应用SQLx迁移。单独迁移可用`dm-master migrate`，此命令只读取`DM_MIGRATION_URL`。启动器和dm-master共用[同一份CurseForge应用密钥](../common/modpack-rs/src/platform.rs)，无需单独配置。轮换时需重新构建并更新两端。
3. 单人测试要求包含[世界探针](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/ModpackTestProbe.kt)的新版Core。默认走创建世界界面，预制地图走指定目录。自定义菜单或确认弹窗可能中断自动开局。探针要求内置服务器持续推进，且客户端能响应10秒。该记录由启动器上报，只说明本地测试结果，无法防止恶意客户端伪造。

```toml
[modpack]
data_dir = './modpack'
min_free_mib = 10240
admins = []
```

相对路径从dm-master的工作目录解析。世界存档仍用`master.data_dir`。整合包目录下的`blobs/`、`trash/`、`staging/`和`quarantine/`放在同一文件系统，单进程独占目录。默认保留10GiB可用空间，不限总容量和每日上传量。

单次修订按每个安装路径计入覆盖文件大小，默认上限1GiB、50,000个文件。超额草稿在游戏启动前生成`v2-preflight.json`。管理员核对上传者、目标、摘要及额度后，用管理员身份向`POST /modpacks/approve`提交`uploaderId`、`bytes`和完整预检对象`request`。同一草稿获批后重试测试。变更发布内容或目标需重新核对额度。当前没有管理员审批界面。

## Agent和玩家操作

- `modpack_query`的`search`默认合并两边的结果。用`source=v2 scope=mine`找自己管理或维护的隐藏包。用`version_list`核对版本ID、可用Rev和权限。
- `modpack_upload_draft_manage action=create`默认使用V1。玩家明确要求V2时传`"args":{"source":"v2"}`，更新已有V2包时同时传`args.update_modpack_id`。只复用所选系统中的草稿。普通编辑无需重复指定系统。切换系统时用`action=edit`指定`args.source`，并传`args.update_modpack_id`或`args.confirmed_new=true`，随后重新测试。
- V2草稿先用`modpack_upload_draft_query action=analyze`查看来源、测试方式和候选地图。单人测试由Core自动开局。失败时用`modpack_upload_draft_query action=diagnose target=client`读取日志。仅选有作者发行依据的原始地图。玩家游玩过的世界、备份及DM同步世界均排除。
- V2用`action=get mods=all`或`mods=missing_jar`核对同一份Mod清单。保留内置服务器需要的结构生成等Mod，无需调整运行端。`mod_sides`、`mod_changes[].side`和分端筛选仅适用于V1。旧草稿恢复后若清单增加了原先被过滤的Mod，需重新执行单人测试。
- `args.v2.start.mode`可选`create`或`bundled`。后者需要指定`directory`和`maps`中对应的候选ID与依据。首发可设`visibility=unlisted`。重传已发布版本时，先确认玩家要新增Rev，再明确传入`args.v2.revision.version_id`、`expected_latest`及可选的`base_rev`。出现冲突时重新读取目标和基线。
- 通过单人测试并得到玩家确认后调用`modpack_upload_draft_submit`。默认只发布，设`install=true`可在成功后安装。通过`task_get`查看发布回执和本机安装结果，用`modpack_query action=version_list`核对修订。重试同一请求保留`publication_id`。修改已发布包的资料使用`modpack_release_manage action=edit_info`。同一操作下的`args.v2`用于切换展示状态、投稿范围、维护者和撤回。包主和维护者都能修订任意版本。维护者无权改整包展示资料或撤回修订。
- 分享用`modpack_archive_manage`的`preview_export`、`export`、`preview_import`及`import`。完整包使用ZIP64按需扩展、逐文件Zstd方法93等级7。启动器限制分享包解压后总载荷为20GiB，单个可选本地文本配置文件最多2MiB。默认导出发布原件，平台JAR和ZIP字节不变。导入仍需在线核对修订和权限，校验通过的平台文件可复用到本地DLC缓存。隐藏包可以转发，文件不授予房间权限。
- 主实例目录为`v2-<version_id>`，独立DM目录为`v2-<version_id>-dm-<rev_id>`。没有引用满7天且能在线复核时清理符合条件的受管文件。若多个本地账号都用过同一Rev且当前账号不能确认其他账号的状态，暂缓清理。玩家修改过的文件和世界保留。

下面是`modpack_upload_draft_manage`选择预制地图的参数示例。按实际分析结果替换目录、ID与依据，修改表单和选择地图分两次调用。普通开局使用`{"start":{"mode":"create"},"maps":[]}`作为`args.v2`。

```json
{
  "action": "edit",
  "draft_id": "<draft_id>",
  "args": {
    "v2": {
      "start": {"mode": "bundled", "directory": "saves/AuthorWorld"},
      "maps": [{"id": "<candidate_id>", "evidence": "<作者发布说明中的地图来源与开局要求>"}]
    }
  }
}
```

## 备份与恢复

在与dm-master相同的工作目录使用同一份配置。执行`dm-master modpack-backup --config config.toml`，等待标准输出的`MODPACK_SNAPSHOT_READY`。此时建立一致的数据库和整合包文件系统快照，完成后向标准输入写入单独一行`DONE`。命令只协调写入，实际快照由备份程序创建。EOF、其他输入或120秒超时会解除写入阻塞并报告失败，丢弃该次不完整快照。

恢复到隔离库和独立目录后，确认`blobs/`和`trash/`均已恢复。先执行`dm-master modpack-verify --config config.toml`。校验可能纠正文件位置或隔离损坏文件。成功输出`MODPACK_RECOVERY_OK`。失败时按摘要和受影响修订排查，保持恢复副本与运行库隔离。

## 与账号迁移的集成

候选分支解决了8个文件的冲突。SQLx迁移编号保持不变。账号切换按[账号迁移计划](account-migration.md)执行。Flyway创建初始账号表，离线迁移工具升级该表，dm-master负责后续账号写入。以下内容更新了原设计中的账号归属说明。

- 账号和房间共用同一个PG登录角色和最多10个连接的池。整合包复用该角色，另用最多8个连接，避免占满存档连接。规划PG容量时需计入这两个池和维护命令的额外连接。
- 共用`rdi`时，账号迁移工具自动补建缺失的上传资格视图。若在账号迁移前启用V2，先用同一账号执行[shared-startup.sql](../server/dm-deploy/shared-startup.sql)。分角色部署继续执行[启动授权脚本](../server/dm-deploy/grant-startup.sql)检查表主和授权。整合包代码只通过视图读取绑定状态。独立连接池不隔离数据库权限。
- dm-master启动时从`config.toml`加载账号服务，签发登录JWT和DM票据。整合包接口使用DM的`api`票据。网关配置可省略数据库。旧Master的测试目录若沿用旧版`[jwt].secret`会在初始化时报`UnknownKeyException`，需按账号方案配置`publicKeys`。仅隔离测试环境可以使用自动生成的默认配置。
- 启动器按账号UUID处理玩家身份，仅对旧整合包转换ObjectId。旧发布端不可达时按房间查找已核验的V1安装记录，仍然读取V2房间锁定的修订。平台文件通过外部下载源获取，不携带RDI登录凭据。

### 合并后复验

首次整合到`3e6f54f2`时完成下表各项验证。随后合入的`6ba37358`只修改了`server/account-store`。账号工具7项测试通过，复跑dm-master的125项测试和下表的账号迁移演练均通过。演练同时覆盖环境变量和`migration.toml`两种迁移方式，另对配置文件查找、目标库确认、表主创建失败回滚和重复迁移拒绝进行了验证。启动器全套测试、跨平台编译和双客户端接管沿用首次整合结果。

| 范围 | 结果 |
| --- | --- |
| Rust服务 | Linux下`dm-config`通过6项、`dm-gateway`通过22项、`dm-master`在隔离PG18上含忽略项通过125项。账号权限测试使用独立的整合包临时目录 |
| [账号迁移演练](../server/account-store/tests/rehearse.py) | 两个合成账号，临时MongoDB 8和PG18，服务副本限制为回环监听。验证迁移前后授权、失败回滚、备份恢复、启动器登录与续期、三类票据及旧房间归属。迁移后仅绑定MSID的账号出现在资格视图的合格结果中。该账号用实际签发的票据查询V2目录并通过新包目标检查，恢复后再次通过 |
| 旧Master与Core | Windows下`modpackServiceTest`通过153项、跳过4项。NeoForge 1.21.1完整测试通过630项 |
| 启动器 | Windows常规测试通过986项、忽略41项。账号演练和双客户端分别单独运行指定的忽略用例。Linux x86_64和macOS arm64的`cargo-zigbuild check`通过，各有5条未使用代码警告，未链接或启动游戏 |
| [双客户端接管](dm/tools/live/README.md#modpack-v2锁定修订与接管) | 两个Windows NeoForge进程，历史账号建房，UUIDv7访客在Rev2发布后安装Rev1、进房75秒并在同一进程接管。PG18显示房间Rev1、最新Rev2、最后托管人为访客，最终存档序号5。三维度、背包和金块检查通过。此用例使用本地测试签票和合成健康记录，独立于上面的账号迁移演练 |

## V2分支合并前的验收记录

以下结果来自合并前的独立工作树。角色权限一行只适用于账号切换前。

| 范围 | 已观察到的结果 |
| --- | --- |
| 共享Rust协议与归档库 | Windows和Linux各通过协议10项、归档常规9项。覆盖65,536个ZIP条目。Windows另通过一个需要实际写入超过4GiB的测试 |
| DM服务 | Windows下`dm-config`通过5项。`dm-master`在隔离PG18运行含忽略项的库测试，通过116项。平台响应使用本地样本。另验证了迁移命令、空存储恢复校验和备份中止后重新获取锁 |
| 角色与旧库升级 | 先以`rdi_dm`应用0001、0002并写入旧房间，再应用0003、0004。授权脚本可重跑。14张新表均由该角色持有。旧房间两列均空，仍可改名。部分绑定和不存在的修订被拒绝。资格视图区分已绑定和未绑定，直接读取`account.msid`、`account.pwd`和修改账号均失败 |
| 旧Master与Core | Windows Gradle的`modpackServiceTest`通过153项、跳过4项。NeoForge的`DmPackContextTest`及`DmNetworkTest`共9项通过 |
| 启动器 | Windows `cargo test --locked --offline --bin start -- --test-threads=2`通过972项，忽略40项，零失败。另行指定双客户端用例的结果见下文。Linux x86_64和macOS arm64通过`cargo-zigbuild check`，仅做编译检查。两端各有相同的5条未使用代码警告，涉及2个Windows注册表常量和3个仅测试调用的辅助函数 |
| 真实单人世界 | Windows NeoForge 21.1.265自动创建新世界，连续响应10.141秒，共43次采样。用该测试世界的副本模拟预制地图，指定目录加载后连续响应10.228秒，共42次采样。未使用玩家存档 |
| [双客户端实测](dm/tools/live/README.md#modpack-v2锁定修订与接管) | 两个真实NeoForge进程、独立PG18、本机签票、dm-master和网关。房主用Rev1建房后发布Rev2，访客安装Rev1并进房，原房主退出后访客接管。双方配置均为Rev1，PG记录房间Rev1、最新Rev2、最后托管人为访客，最终存档序号5。三维度、背包和金块检查通过。此用例使用小配置文件和测试专用健康记录，上传前的真实单人测试另行运行 |

在`common/modpack-archive-rs`中运行`cargo test --locked --offline --test rdipack3 zip64_large_file_and_late_entry -- --ignored --nocapture`可复测大文件。临时目录需要至少5GiB空闲。此次Windows调试构建写出4,295,066,078字节耗时20.56秒，先随机读取末尾条目，再全量解码并校验CRC、长度，耗时7.27秒。运行六项rdipack3测试的进程的峰值工作集约50.2MiB。测试临时归档已删除。该数据未计入启动器联网、安装落盘或DLC登记。

### 验收边界

- Slint的本地登录和基础界面冒烟检查使用模拟服务，在最后一轮改动前完成。尚未用Slint与外部Agent从头执行真实来源的V1、V2同名包上传、发布和安装全流程。
- 还需核验外部平台原件与下架场景、旧启动器通过V1新建1.21.1 NeoForge包、完整备份恢复、并发上传与GC对DM存档的影响，以及实际外部账号绑定与取消绑定后的上传权限。Linux与macOS未启动实际游戏。
- 编译时可将`CARGO_TARGET_DIR`指向空闲的同平台、同工具链构建目录。不同活动工作树分开使用目录，避免Cargo锁等待和本地路径依赖切换。Gradle沿用Windows用户缓存。一次启动器测试构建在源码未变时用时0.91秒，修改MCP后重编用时2分53秒。两次计时均不含运行测试。

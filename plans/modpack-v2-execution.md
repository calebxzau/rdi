# Modpack V2本地集成与验收

设计见[Modpack V2方案](modpack2-postgres-design.md)。实现位于独立分支`modpack-v2/integration`，以`105ed073`为共同基线。此文记录本地联调方法和已知限制。线上环境没有变更。

## 数据归属

- 已有包由原服务管理。V1用ObjectId，V2用UUIDv7。新包按MC和加载器分流，目前仅1.21.1 NeoForge进入V2。两个服务独立查重。V2允许单人和DM联机，云端房间沿用V1。
- [共享协议](../common/modpack-rs/src/lib.rs)定义目标、平台文件、覆盖文件、测试记录、修订和回执。[归档实现](../common/modpack-archive-rs/src/lib.rs)供启动器和DM服务共用。
- [SQLx 0003](../server/dm-master/migrations/0003_modpack_v2.sql)创建14张整合包相关表。[0004](../server/dm-master/migrations/0004_host_modpack_v2.sql)只给已有的`host`表增加`modpack_version_id UUID`和`modpack_rev_id INT`、两个外键和一个部分索引。两列同时为空表示旧房间。两列都有值时用原有`modpack_id`和这两列定位V2修订。保留`pack_ver`作展示。房间成员、运行时Mod指纹和同步区块沿用原表。
- 平台文件保留各平台提供的身份和摘要。CurseForge用Murmur2，Modrinth用SHA-1，GitHub用SHA-256。dm-master校验平台资料，必要时读取平台原件校验，不提供平台文件加速缓存。原件丢失且本地没有可验证副本时，安装可能失败。
- 覆盖文件按安装字节的SHA-1去重。满足标准化条件的非平台ZIP、JAR以STORE重排后再Zstd压缩，安装时恢复为Deflate。无法稳定恢复时在单人测试前回退原件。服务端可按同一路径的基线保存单层差分。

## 本机服务

1. 在隔离的PostgreSQL 18库中准备[账号表](../server/master/src/main/resources/db/migration/V1__create_account_schema.sql)和专用DM角色，再按[部署说明](../server/dm-deploy/README.md)核对[启动权限](../server/dm-deploy/grant-startup.sql)。上传资格读取`modpack_upload_eligibility(id,has_msid)`。账号由账号系统维护。
2. 确认dm-master和dm-gateway都已支持共享配置中的`[modpack]`后再显式添加该段。dm-master启动时应用SQLx迁移。单独迁移可用`dm-master migrate`，此命令只读取`DM_MIGRATION_URL`。校验CurseForge需要给dm-master进程设置`RDI_CURSEFORGE_API_KEY`。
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
- `modpack_upload_draft_manage`的`create`、`edit`和`test`操作共用草稿。先用`modpack_upload_draft_query action=analyze`查看来源、测试方式和候选地图。单人测试由Core自动开局。失败时用`modpack_upload_draft_query action=diagnose target=client`读取日志。仅选有作者发行依据的原始地图。玩家游玩过的世界、备份及DM同步世界均排除。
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

## 与账号迁移的合并边界

以本分支`dfd432a6`和账号分支`account-migration/integration`的`b3df498e`预演，SQLx迁移编号未重叠。Git报告以下6个内容冲突。合并前按当时的HEAD重新核对。

| 文件 | 需同时保留的行为 |
| --- | --- |
| `client/launcher/src/app.rs`、`mcp/hosts.rs`、`rooms_ui.rs` | V2房间按原生版本ID和Rev读取，旧整合包走ObjectId路径，账号走账号分支的身份解析 |
| `client/launcher/src/play/room.rs` | V2主实例单人及房间绑定，以及账号分支对旧实例和登录状态的处理 |
| `server/dm-master/src/main.rs` | 账号分支的密钥配置和本分支的迁移、备份、校验子命令 |
| `server/dm-master/Cargo.lock` | 按合并后的Cargo.toml核对依赖并重跑锁定构建 |

账号迁移后由dm-master签发JWT和DM票据。整合包API继续接受DM的`api`票据。保留独立的账号连接池，整合包模块通过`rdi_dm`和资格视图读取账号投影。自动合并的文件也要复核账号UUID、玩家资料、签票地址、重试逻辑和测试库的建表顺序。用迁移后的新旧账号分别验证建房、加入、投稿和权限撤销。两个分支分别通过的测试只覆盖各自代码。

## 本地验收记录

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
- 还需核验外部平台原件与下架场景、老启动器升级提示、完整备份恢复、并发上传与GC对DM存档的影响，以及合并账号分支后的JWT与票据刷新。Linux与macOS未启动实际游戏。
- 编译时可将`CARGO_TARGET_DIR`指向空闲的同平台、同工具链构建目录。不同活动工作树分开使用目录，避免Cargo锁等待和本地路径依赖切换。Gradle沿用Windows用户缓存。一次启动器测试构建在源码未变时用时0.91秒，修改MCP后重编用时2分53秒。两次计时均不含运行测试。

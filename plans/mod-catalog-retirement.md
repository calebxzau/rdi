# 退役Mod中文百科，保留CurseForge与Modrinth的slug对照

2026-12-24 · P1至P5已实施 · 基线`109c30cf`和当前工作区 · [验收记录](#实施与验收记录) · [更新映射](../client/launcher/tools/mod_slug_map.md)

## 交付结果

玩家仍可在启动器搜索、查看、安装Mod，也可问Agent“这个Mod有什么用”。Agent用`mod_search`、`mod_get`等工具查询项目和文件，解释用途、翻译与取舍。RDI继续提供平台查询、依赖解析、导入、上传和进房测试。沿用[产品原则](../AGENTS.md#product-design-principle)和[搜索解耦计划](mod-search-decoupling.md#1-交付目标)。

- 新版启动器内嵌`mod_slug_map.tsv.zst`，普通构建无需原始文件、联网抓百科或重建数据库。更新对照时显式传入新版`WikiEntries.txt`。
- 保留模组库、项目详情、平台简介与图标、CF/MR链接、安装和分页。移除本地中文别名、拼音搜索、百科补充简介和“打开百科”按钮。中文查询原样交给平台，能否命中取决于平台。已有整合包和玩家自定义名称不改写。
- 只退役随包分发的`mod_catalog.db`和两个Kotlin工程。保留Rust平台适配器、镜像、下载校验、[15天项目缓存](../client/launcher/src/catalog/disk.rs)、`data.db`、`:database`、`:sqlite-natives`及历史兼容样本。没有自动调用模型的后台任务。
- 不改变Master、整合包格式和MCP对外参数。本计划的测试在本机隔离副本中执行，不发布、不接触生产数据。

## 输入和可行性

本次PCL输入文件为`C:\Users\calebxzhou\Downloads\WikiEntries.txt`，1,028,923字节，SHA-256为`34a6580ea093efaacc6ae5996dea432913df5c6279caacf0a26368aaa9af8de2`。路径只用于复现本次实验，工具接受任意输入路径。旧库`client/mod-catalog/src/main/resources/mod_catalog.db`为12,251,136字节，SHA-256为`24a6a0c933420d01357f1d484477da022b4d4ae7a97833bc6f737976a59d9226`。

| 只读统计 | 旧SQLite | 本次输入 |
|---|---:|---:|
| 非空百科条目 | 22,600 | 28,172 |
| 同时含CF和MR的组 | 10,077 | 12,201 |
| 两侧恰好各一个slug的组 | 9,538 | 11,645 |
| 至少一侧有多个slug的组 | 539 | 556 |
| 两平台同名却分属不同页面的slug | 87 | 113 |

需要保留**同一别名内的配对信息**。基线`109c30cf`中的`CatalogSources.kt`能区分别名，`ModCatalogTool.kt`写库时将它们展开成同一页面下的项目。只看项目数量会产生两种错误。

- 有138组两边各一个slug，却来自不同别名。`advanced-machines`和`advanced-machines-uuum`原文分别注明不同作者，此类仅作候选。
- 多项目组里有615对明确关系。例如第2021行分别写了`create@`和`create-fabric@`。两个项目各自有对端，不能互相代替。

按下述规则，11,507个简单组提供11,507对明确关系，多项目组再提供615对，共12,122对，两个方向均无重复键。另有149组完全没有明确配对，仍保留候选。旧库按两侧各一项得出的9,538对中，9,321对仍明确，107对仅同组，5对分属不同页面，105对至少一侧不再出现。迁移报告须列出这217对的去向和新增的2,801对，不把旧映射自动并回新表。

## P1 · 从本地文件生成映射

1. 在`client/launcher/tools/`增加离线转换工具和独立测试。建议使用Python标准库与WSL已有的`zstd`命令。输入、输出路径显式指定，旧库只作为首次迁移的只读对照。日后更新直接与上次产物比较。记录输入来源、日期、SHA-256、转换规则、压缩版本和统计，原始下载件独立留存，不作为构建输入。
2. 按UTF-8读取，兼容BOM和CRLF，保留空行以定位错误。末行是热度编码，核对字符集及长度等于非空数据行数乘3，本次为84,516字符。按`¨`分别名，去掉每个别名中第一个`|`及其后面的中文说明。`cf`和`@mr`各指单侧，`slug@`表示同名配对，`cf@mr`表示异名配对。保留同一行的别名边界。只有一个平台的整行不进入映射。
3. slug按ASCII小写建键，不改项目ID、文件ID及平台返回的原始slug。保留逗号等合法输入字符，本次有11个别名含逗号。遇到空别名、额外的`@`、非法分隔符、同平台重复归属或相互矛盾的配对，输出行号和原因，保留上次有效产物。
4. 每组内按`(CF, MR)`字节序对**完整别名对**排序，缺失侧用空串。两侧各用`|`拼接且按位置配对，保留首尾空位。两列相同时仅写一列，否则用一个Tab分列。按整行UTF-8字节序排序，LF结尾。不要把两侧独立排序后按位置硬配。
5. 压缩后重新解码，逐组比对两侧集合、明确配对、双向查询和歧义。成功后才原子替换`client/launcher/assets/mod_slug_map.tsv.zst`。转换工具、校验样本、来源说明和压缩产物纳入版本控制范围。构建和CI可直接读取产物，不依赖Downloads目录。

下例用`⇥`表示一个Tab，代码中的`|`分隔同页别名。

```text
jei
applied-energistics-2⇥ae2
create|create-fabric
|advanced-machines⇥advanced-machines-uuum|
```

最后一行展开为`(空, advanced-machines-uuum)`和`(advanced-machines, 空)`，两项只共享候选组。这个扩展仅保留slug和配对位置。

**验收**　本次内存原型得到12,201组、25,089个平台slug，明文270,694字节，SHA-256为`62d2f7eaa457d1bba3714b12b3a0d8118dc382e8bd385f5155ce735cebe6ed60`。Zstd 1.5.7以`-19`压缩至83,616字节，约81.7KiB，解压还原逐组一致。该大小只代表数据文件。正式实现用相同输入复核明文摘要，覆盖截断、错位、重名、空位、重复键及重复生成。未来输入更新时比较差异，不把本次计数写成运行时常量。

## P2 · 共用Rust双向查询，迁移依赖和上传

- 新增`src/catalog/slug_map.rs`。用`include_bytes!`嵌入，按需解压一次并共享只读索引，复用现有`zstd`依赖。解压设上限，完整校验后才公开索引。构建测试对错误产物报错，运行时失败记录具体错误并停用跨平台推断，平台原生查询仍可用。
- 用`(Platform, slug)`查询，结果区分明确对端、仅同组候选、未知。候选即使只剩一项也不视为明确。两侧同名不构成证据。明确关系仅指平台项目，发行文件仍用原平台ID和哈希校验。
- [依赖解析](../client/launcher/src/catalog/dependency/provider.rs)改用共用索引，仅明确且反查一致时填`counterpart_slug`。保留[文件判定](../client/launcher/src/catalog/dependency/resolver.rs#L134)、固定版本、冲突、依赖约束、下载权限和环境校验。禁止凭slug合并不同文件或替换玩家指定的版本。
- [上传清单](../client/launcher/src/upload/manifest.rs#L227)同时改查询候选构造与最终选取。去掉`catalog_mr_slugs`取第一条MR记录的逻辑，同时去掉无映射时查询同名MR和`by_slug(slug)`兜底。优先保留清单环境、精确文件匹配与CF文件声明。只允许明确对端补充缺失的端信息，核对返回slug。没有依据时保留`Unknown`。不修改文件归属、下载地址、校验值或玩家覆盖设置。
- 复核`drafts.rs`、`reader.rs`及测试注入，删掉只为读取百科而创建的Catalog对象。保留CF路径通过真实文件哈希查询MR的逻辑。

**验收**　两平台正反查、113个同名冲突、同页不同移植版、候选只有一项、同项目不同文件、平台超时及损坏映射均有离线测试。特别验证`create`和`create-fabric`各自匹配，`advanced-machines`不能继承另一作者项目的客户端或服务端声明。记录与旧版相比变为未知及新增可识别的样例。

## P3 · 退出本地中文检索，保留玩家操作

1. 在[Catalog](../client/launcher/src/catalog/mod.rs)移除`catalog_path`、`IdentityIndex`、中文元数据查询和依赖该库的构造参数。清理`models.rs`、`identity.rs`以及不再使用的本地游标、拼音检索和别名请求。保留平台请求、磁盘缓存、失败区分、缓存去重、镜像和版本选择。
2. Slint列表和导入按平台原名、简介、图标显示。仅明确配对的Mod可共享稳定的展示键，并保留两个`ProjectRef`。其他按平台和项目ID区分。来源选择、文件、环境和权限继续绑定原项目。MCP搜索保持平台结果独立，不引入本地分组合并。
3. 删除[内容页](../client/launcher/ui/content.slint)的`has-mcmod`和百科按钮、[回调](../client/launcher/src/content_ui.rs)及百科链接生成。同步修改`content/`、`mod_cards.rs`、`import/archive.rs`、`import/resolver.rs`及材质和光影标题。平台缺名时按当前路径回退到文件名或slug。保留旧数据中的有效链接和玩家填写的文本。
4. 将`j4b_tests.rs`中依赖中文数据库的断言改为内嵌映射、平台返回和缺少映射时的行为测试。更新`pack_install/tests.rs`和`mcp/mod_search_tests.rs`中的构造调用，保留旧版样本、精确哈希、缓存、镜像、分页和导入覆盖。

**验收**　旧库移出路径后，测试空查询、中文原样透传、分页无重复和漏项、仅一平台失败、两平台都失败、同名异项目、跨页相同项目、两种整合包导入以及材质和光影。用`cargo preview-run`与Slint UI MCP检查列表、详情、来源切换、版本选择和安装入口。只在临时数据目录验证写入，不操作玩家安装。

## P4 · 发行包、更新及回滚

[Master清单校验](../server/master/src/main/kotlin/calebxzhou/rdi/master/service/LauncherReleaseStore.kt#L181)和[更新格式](../client/launcher/crates/rdi-update-format/src/lib.rs#L254)要求启动器入口，未强制清单含旧数据库。[更新流程](../client/launcher/src/update/mod.rs#L350)在启动器变更时执行暂存的新版程序自检。因此先验证直接升级，暂不增加过渡发行版或空数据库。

| 路径 | 工作与验收 |
|---|---|
| 打包 | 移除`rdi-release`中的`--mod-catalog`、输入字段、固定槽和[完整包必备项](../client/launcher/crates/rdi-release/src/pack.rs#L478)。同步本地发布工具、构建输入检查、GitHub打包脚本和工作流。新包、更新清单、`installed.json`都不列旧库，内嵌映射随启动器一起更新。 |
| 自检 | [暂存和已安装两条自检路径](../client/launcher/src/update/mod.rs#L166)去掉旧库硬要求，加内嵌映射解码校验。继续校验许可证、平台架构、游戏运行库清单及文件。新版干净安装无旧库可启动，删掉必需运行库后仍须失败。 |
| 向后兼容 | 仍能读取旧清单和历史发行包，保留旧路径校验和必要的历史用例。区分新版不加载数据库与历史更新仍可能替换它。检查`loaded_at_start_files`、`apply`顺序及等待重启提示。兼容旧入口的变化先做旧包回归。 |
| 回滚和清理 | A为带库旧版，B为无库新版。验证A→B自检失败时A完好，应用中断可恢复，B未确认首帧时旧库仍在，连续启动失败可回滚到A。B确认后才允许[现有清理机制](../client/launcher/src/update/apply.rs#L400)回收不再引用的受管文件。不新增按文件名扫描删除。另测无库版本B→C升级、B重复检查零下载及全新安装。 |
| CI与安装器 | [升级演练](../client/launcher/tools/ci/update_e2e.py#L481)改为损坏受管的`runtime/LICENSE.txt`并核验修复，保留旧库跨版样例。更新`compose_cleanup`测试，使用缺失许可证或运行库模拟不完整安装。验证Windows安装器和两种Unix包，交叉编译不能替代各平台实机升级。 |

如历史客户端拒绝无库清单，先记录实际失败的版本和调用点，保留旧打包路径并暂停P5。先排除清单、自检和安装器之间的差异，再决定是否需要兼容版本。无生产发布操作。

## P5 · 归档Kotlin模块

- 开始实施时先记录旧库摘要和`:mod-catalog:test`基线。当前`client/mod-catalog`有21个跟踪文件，`client/mod-catalog-tools`有4个。实施当天复查未跟踪、忽略文件和本地样本，区分源码、构建产物与私有缓存。保留`WikiEntries.txt`原件。不要运行会联网并替换旧库的`buildModCatalogDatabase`。
- P1至P4集成后，复查Gradle、脚本、工作流、Rust运行时和测试的直接引用。只读旧库的迁移对照工具应接受可选路径。用`DEL/compose-retirement/<日期>-mod-catalog-<提交>/`保存两个完整模块、原库、恢复说明和验收记录。先复制并核对清单与SHA-256，再移出原目录。禁止用全局还原覆盖已有工作区改动。
- 更新`client/settings.gradle.kts`、`client/build.gradle.kts`、`client/sqlite-natives/build.gradle.kts`中的说明、`client/README.md`和根`AGENTS.md`中的现役路径。仅在所有工程均无消费者后移除`pinyin-pro`。保留`:database:test`、SQLite原生库及MC共享版本目录。
- 在两个模块目录均不存在、构建不依赖本机下载目录的环境中重跑构建、包检查及测试。若仍有现役依赖，先恢复受影响路径，保留其余独立改动。归档目录受Git忽略，另记可从Git恢复的准确基线和未提交差异。

## 5个子Agent如何并行

主Agent先记录工作区、基线、旧包与测试结果，冻结数据格式和`(platform, slug) → 明确对端 / 同组候选 / 未知`的接口。子Agent按文件划分写入范围，共用工作区时不各自改公共入口，不自行提交、清理或发布。

| 负责人 | 第一轮独立工作 | 接口就绪后 | 独占写入范围 |
|---|---|---|---|
| A 数据 | P1转换、差异报告、往返与坏输入测试 | 与主Agent核对Rust解码结果 | `tools/`下新增转换脚本和对应测试、`assets/mod_slug_map.tsv.zst`、数据说明 |
| B 依赖与上传 | P2先用小样本写反例，核对端判定优先级 | 接入共用查询，验证无同名兜底 | `src/catalog/dependency/`、`src/upload/` |
| C 玩家界面 | P3去掉百科按钮和本地中文展示 | 跟随主Agent的新模型接入平台原名，完成UI验收 | `ui/content.slint`、`src/content_ui.rs`、`src/content/`、`src/mod_cards.rs`、`src/import/` |
| D 打包 | P4移除打包必需项，保留历史包验证 | 向E提供旧版A与新版B的本地包、清单及文件列表 | `crates/rdi-release/`、`tools/release/`、`tools/tests/test_release.py`、`.github/`相关脚本及工作流、`N3-RUNBOOK.md` |
| E 更新 | P4用模拟清单测试自检、失败、回滚、清理 | 接D的真实包，在隔离目录跑升级和修复 | `src/update/`、`crates/rdi-update-format/`、`src/paths.rs`、`tools/ci/update_e2e.py` |
| 主Agent | 保留旧版基线，实现Rust共享索引，协调B/C接口 | 完成Catalog核心迁移、集成测试和P5 | `src/catalog/`中除`dependency/`外的文件、`src/j4b_tests.rs`、跨模块测试构造调用、Gradle与归档、共用文档 |

表中启动器相对路径从`client/launcher/`计算，`.github/`从仓库根计算。先并行开发和局部测试，再按以下次序集成。不要同时运行多份启动器全量构建、占用同一个预览端口或操作同一安装目录。

1. **A与主Agent先对齐数据。** 小样本和全量双向解码通过，输出差异报告。B和C可先用固定样本。D与E可先用隔离测试包，不等映射生成。
2. **B和C接入后一起移除旧读取。** 主Agent确认依赖、上传、平台查询与Slint均可无库运行，运行时不再访问原路径。D和E的配套改动一起验收，不能出现新包缺库而新版自检仍要求旧库。
3. **D和E验证升级，主Agent最后归档。** Windows本地完成新旧包和回滚验证，Linux/macOS运行交叉检查并列出尚需原生验证的项目。各平台发行前分别验证实际安装和升级。实施与发行分开。

## 集成验证清单

以下保留原计划中的局部测试和重跑命令，实际验收使用完整Cargo工作区。Gradle和Cargo从WSL通过Windows PowerShell运行，进入各自工程目录。发布及Unix迁移脚本用WSL的Python测试，转换工具另测错误输入和离线更新。

```powershell
# client/，归档前
.\gradlew.bat projects :mod-catalog:test --rerun

# client/launcher/
cargo test --locked --bin start -- catalog:: upload:: content:: import:: j4b_tests:: pack_install:: mcp:: update::
cargo test --locked -p rdi-update-format -p rdi-release
cargo-zigbuild check --locked --bin start --target aarch64-apple-darwin --target x86_64-unknown-linux-gnu

# client/，归档后
.\gradlew.bat projects :check :database:test --rerun :mediaproc:test :mediaproc:nativePreloadTest
.\gradlew.bat check --continue
```

从`client/launcher/`运行`python3 -m unittest discover -s tools/tests`。另跑Windows发布布局构建、本机隔离打包、安装与更新演练。若全量`check`仍遇到已知`:net:compileTestKotlin`错误，单列清理前后差异，不能把根任务`:check`当作全量通过。

## 实施与验收记录

`client/launcher/assets/mod_slug_map.tsv.zst`为本次生成并校验的资产。启动器用[共享索引](../client/launcher/src/catalog/slug_map.rs)读取，依赖解析、上传和搜索共享同一份项目关系。列表续页可补充已展示卡片的另一平台来源。详情只请求选中项目的文件，并检查平台响应中的项目归属。上传遇到可选的端声明查询失败时保留未知，必需的文件查询仍会报错。

- 数据转换复跑得到相同字节。独立核对全部12,201组和25,089次查询，113个同名异页slug均未互配。12,122对明确关系与原件一致。旧库9,538对中的217对不再自动配对，新增2,801对。例如`advanced-machines`只保留候选，`create`与`create-fabric`各自对应同名对端。
- 旧模块移出前`:mod-catalog:test`通过66项。移出后`projects`显示10个子工程，`:check`成功。强制重跑数据库14项、媒体64项及原生预加载1项全部通过。全量`check --continue`仍在`:net:compileTestKotlin`失败。`RHttpClientTest.kt`第137、154和310行的6个类型错误与隔离基线`a10b26f7`逐条一致。
- Windows上移出前后`cargo test --locked --workspace --no-fail-fast`均通过932项，默认忽略32项。其中5项另行实测通过，覆盖JEI搜索、Create混合平台固定文件和MCP的搜索、详情及依赖解析。Python测试通过32项。
- Windows Slint预览在隔离整合包中打开JEI详情，从Modrinth切到CurseForge，选中旧版`15.75.0.243`后核对安装对话框的JAR和目标并取消。材质包Faithful 64x与光影Complementary Shaders的列表、详情和平台入口均可见。未向玩家整合包安装文件或进游戏。
- Windows发行布局包从9个受管文件减至8个。安装器资源校验通过，另在隔离副本中使用新包运行原有安装和覆盖逻辑，逐次自检并验证额外文件保留，未创建快捷方式。模块移出后重新打包，8个文件与`installed.json`逐项摘要、长度和权限相同。生成的两份JSON使用打包时刻作为TAR时间，各次压缩包需与其配套安装器校验。
- Linux x64和macOS ARM64的`cargo-zigbuild check`通过。三平台包结构有Rust测试，Unix实际安装与升级留待各自原生环境验收。本次没有发布或生产操作。

### Windows隔离升级

历史包使用本机归档。无库版B使用当前源码版本6.9.6，无库版C使用临时副本版本6.9.7。仓库的正式版本号保持6.9.6。测试镜像只监听回环地址。

| 起点 | 终点 | 通过场景 | 正常更新下载量 |
| --- | --- | ---: | ---: |
| 历史6.9.5 | B | 7/7 | 6,778,017字节 |
| 历史6.9.6 | C | 7/7 | 6,315,549字节 |
| B | C | 7/7 | 2,470,283字节 |

每组均检查升级、首帧确认、重复检查零下载、许可证修复、坏补丁回退、损坏整包和平台错误拒绝、暂存自检失败、干净安装缺少必需JAR以及启动失败回滚。回滚演练将前两次失败计入`pending.starts`，真实启动第三次，核对旧版入口、运行库清单和跳过失败版本。两组历史包额外核对旧库在首帧确认前和回滚后的哈希，且只在正常确认后由下一次启动清理。

Rust测试还模拟旧Windows更新器已换好入口、未写回滚记录就中断的状态。新版按待安装清单、旧安装清单和实际文件摘要恢复记录。若旧进程恰好在移开原入口与放入新入口之间中断，目录中没有可启动的入口，仍需重新安装。

### 恢复与留档

本机`DEL/compose-retirement/2026-12-24-mod-catalog-109c30cf/`保存25个原跟踪文件、独立的本地构建输出、输入副本、旧库、变更前配置、`evidence/slug-diff.json`、演练报告、截图、恢复说明和`sha256.txt`。下载原件保留。该目录受Git忽略，源码和旧库也可按[恢复说明](../client/README.md#恢复旧源码)从`109c30cf`恢复。

# P0 · 让mod_search独立查询Mod项目和发行文件

2026-12-22 · 已实现，验收记录见第7节 · 基线`b259a13d` · [整合包创作计划第6节](modpack-design-mcp.md#6-p0先让mod_search脱离上传草稿)

本文保留P0实施基线和旧接口的验收记录。当前调用方式见[Mod查询工具](mod-mcp-tools.md)。新调用用`mod_search`发现项目，用`mod_get`读取项目详情和文件。

## 1. 交付目标

玩家说“机械动力加农夫乐事，版本随便”，Agent就能找出候选项目，核实哪些MC版本和加载器下两个项目都有发行文件，并解释推荐依据。**玩家无需登录RDI、创建整合包、准备压缩包或上传草稿。** 传包过程中原有的`draft_id`调用继续可用。

只扩展已有的`mod_search`，不新增MCP工具。按[产品设计原则](../AGENTS.md#product-design-principle)分工。

| 问题 | 谁负责 | 可交付的结论 |
|---|---|---|
| “我想在海上捞废料，有哪些Mod值得试？” | Agent把玩法转成检索词，比较项目简介 | 候选清单、推荐理由、要进一步确认的机制 |
| “这个名字对应哪个项目？” | RDI查询CurseForge和Modrinth，Agent辨别本体、附属和移植版 | 平台、项目ID、slug、原名、简介 |
| “这两个Mod有共同的版本吗？” | RDI返回支持的环境并逐个核实发行文件，Agent比较结果 | 哪些环境下各自有文件，哪些只找到测试版，哪些没查完 |
| “能一起玩吗？” | 后续组装和试玩阶段验证 | P0只报告发行文件证据，不能承诺依赖齐全、一起启动或能进房间 |

**范围外。** 不实现`modpack_design`、自动装包、依赖求解、下载JAR、启动游戏、上传或发布。不改玩家模组库界面、Master和现有发行格式。中文百科退役、slug对照表迁移各自另行实施。

## 2. 基线调用链和拆分点

下表描述提交`b259a13d`的行为。链接指向当前文件，方便对照实现。

| 位置 | 基线行为 | P0改动 |
|---|---|---|
| [mcp/tools.rs](../client/launcher/src/mcp/tools.rs) | `inputSchema`强制`draft_id`，通用调用检查只验证工具名和参数对象 | 保留工具名，更新描述与参数约束，在Rust入口再次校验组合 |
| [mcp/mod_catalog.rs](../client/launcher/src/mcp/mod_catalog.rs) | 无条件读草稿，再走`install_deps`。传入项目ID时优先走文件分支 | 先明确查询种类，再解析可选环境。只有显式传入`draft_id`时访问草稿 |
| [upload/drafts.rs](../client/launcher/src/upload/drafts.rs) | `Drafts::with`刷新活跃时间并尝试保存。它调用的`lock()`还会清理过期草稿 | 新增仅复制MC版本和加载器的只读方法，禁止查询触发续期、写盘或清理 |
| [mcp/tools.rs](../client/launcher/src/mcp/tools.rs)、[app.rs](../client/launcher/src/app.rs)、[packs.rs](../client/launcher/src/packs.rs) | 安装桥依赖已登录账号，每次创建安装依赖和Catalog | MCP上下文持有可复用的查询服务。独立搜索不经过账号桥和安装桥 |
| [catalog/mod.rs](../client/launcher/src/catalog/mod.rs)、[catalog/adapter.rs](../client/launcher/src/catalog/adapter.rs) | 通用搜索要求完整目标，先查中文索引，再解析别名并合并平台项目 | MCP直接复用平台适配器。仅项目检索允许不带目标，保留现有UI和文件路径的严格校验 |
| [mcp/mod_catalog.rs](../client/launcher/src/mcp/mod_catalog.rs)、[mcp/draft_mods.rs](../client/launcher/src/mcp/draft_mods.rs) | 只读搜索与草稿升级共用找文件逻辑。首个命中页后停止，搜索只展示前20项 | 共用文件资格判定，分开搜索与升级的选取规则。不能用展示列表决定升级文件 |
| [mcp/render.rs](../client/launcher/src/mcp/render.rs)、[mcp/tools.rs](../client/launcher/src/mcp/tools.rs) | 文本只列命中项，失败路径只返回错误文本 | 文本和结构化结果都说明查询范围、平台失败与截断情况 |

## 3. 对Agent的接口

### 3.1 输入

沿用`query`、`platform`、`project_id`、`draft_id`，只新增`minecraft`和`loader`两个可选字符串。一次查项目或查文件。下表的项目ID和草稿ID均为占位符，实际值来自上一轮工具结果。

[工具描述](../client/launcher/src/mcp/tools.rs)如下，末尾动态列出支持的环境。

> Search CurseForge and Modrinth without login or a draft. Use query for projects, optionally with minecraft and loader. Prefer platform names or English keywords. No local Chinese alias index. For matching files use platform and exact project_id from a result with minecraft and loader. A signed-in upload draft_id can supply both fields. Check source failures and truncation. Matching files have not been tested together.

| 用途 | 参数示例 | 平台访问 |
|---|---|---|
| 先找项目 | `query="Create"` | 两个平台，不过滤MC版本或加载器 |
| 按环境找项目 | `query="Create", minecraft="1.20.1", loader="forge"` | 两个平台，使用同一环境 |
| 查发行文件 | `platform="mr", project_id="<MR项目ID>", minecraft="1.20.1", loader="forge"` | 只查指定平台和项目 |
| 沿用草稿查项目 | `draft_id="<草稿ID>", query="Create"` | 从草稿取得环境后按环境找项目 |
| 沿用草稿查文件 | `draft_id="<草稿ID>", platform="cf", project_id="<CF项目ID>"` | 从草稿取得环境后查指定项目的文件 |

**输入校验顺序**

1. 拒绝未知字段、错误类型、显式传入的空值和纯空白。字符串去掉首尾空白。字段缺失和传入空串要区分，尤其不能把无效`draft_id`当作没有草稿。
2. `query`与`platform + project_id`恰好选择一组。拒绝混用、缺半组及空对象。平台沿用`cf`和`mr`。CF项目ID为能解析成正整数的十进制字符串，MR项目ID保留大小写且只接受ASCII字母和数字。禁止把slug、文件ID或创作项目ID当作已核实的项目ID，查文件时再次比对平台返回的项目身份。
3. 显式环境必须成对提供，即使已有草稿也不能只传其中一个。MC版本使用展示值。加载器忽略大小写匹配[scanner::RUNTIMES](../client/launcher/src/import/scanner.rs)，转换为内部拼写后调用[Target::validate](../client/launcher/src/catalog/models.rs)。例如输入`fabric`应命中内部的`Fabric`。不能把未知加载器当成不限加载器。
4. 带`draft_id`的请求保留原登录要求，复用现有账号检查，不创建安装服务。登录后只读草稿目标。不存在、已过期或目标无效时明确失败。显式环境与草稿环境同时存在时，规范化后相同才接受。失败时不改用其他目标，也不对外发送搜索请求。
5. 无草稿且无显式环境时只允许关键词搜索。查发行文件必须有完整目标。参数错误应给出缺少的字段及支持的组合，让Agent自行修正。

P0基线支持1.20.1 Forge、1.20.1 Fabric、1.21.1 NeoForge。示例只描述当前快照。工具描述、校验和返回的`supported_targets`共同读取启动器支持清单，避免另外维护版本表。

### 3.2 输出

保留原`projects`、`files`和`issues`的现有字段、类型和含义。每次只返回当前分支的结果数组。新增信息按下表组织。

| 字段 | 约定 |
|---|---|
| `mode`、`target`、`supported_targets` | `projects`或`files`，实际使用的MC版本和加载器、RDI当前支持的环境列表。不限环境时`target=null`。输出加载器统一为`forge`、`fabric`、`neoforge`，仅内部保留`Fabric`拼写 |
| `projects[]` | 保留`platform`、`project_id`、`slug`、`name`，增加平台简介`summary`和下载量`downloads`。下载量缺失沿用适配器默认值0，仅供辨别候选项目。保留各平台项目ID，同名条目不合并 |
| `files[]` | 保留`id`、`filename`、`version`、`channel`、`published`、`digests`、`url`，补充`platform`和`project_id`。MR的`id`沿用版本ID，CF沿用文件ID。缺少版本名时保留空值，不从文件名猜测 |
| `sources[]`、`issues` | 逐平台列出`platform`、`status`、返回条数及是否截断。失败给出稳定的`reason`和可用的`retry_after_ms`。跳过损坏条目时返回`skipped`数量。已有`issues`沿用[Issue](../client/launcher/src/catalog/models.rs)序列化形式，错误内容脱敏 |
| `status`、`truncated` | 整体完成状态和结果是否被限制。任一来源有更多候选或分页未查完时，标明截断 |

| 真实情况 | `status` | MCP `isError` | Agent可以说什么 |
|---|---|---|---|
| 所需平台都成功，命中项目或文件 | `ok` | false | 列出命中项。若截断，说明只展示部分候选 |
| 所需平台都成功，查完当前范围且零命中 | `empty` | false | 本次查询范围内没找到 |
| 单源失败但另一来源成功、已命中后续页失败或个别记录损坏 | `partial` | false | 保留查到的结果并说明缺失来源。成功平台返回零条时也不能说所有平台都没有 |
| 达到扫描上限仍无匹配且还有下一页 | `partial` | false | `truncated=true`，未查完，不能断言不兼容 |
| 参数、草稿、项目身份无效，或所需平台全部失败 | `error` | true | 指明可纠正的字段、要重试的平台或需要重新取得的项目ID |

给`mod_search`单独处理工具级错误的结构化输出，保留未知工具、非法RPC请求的原协议错误。错误至少提供`status`和稳定的`error.code`，能定位时给出字段或平台。文本首行给状态与目标，后续每行一个项目或文件，明确写出下次调用可用的ID。文本中的`file_id`对应结构化的`files[].id`。失败、零条和截断都必须让只读文本的客户端看得见。

| 工具错误码 | Agent下一步 |
|---|---|
| `invalid_arguments`、`unsupported_target` | 按字段提示或`supported_targets`修正请求，保留玩家指定的硬要求 |
| `login_required`、`draft_unavailable`、`target_conflict` | 只用于草稿模式。核对登录、草稿和目标，禁止擅自忽略草稿 |
| `project_not_found`、`invalid_project` | 重新用关键词核对平台与项目ID。平台请求失败时不能返回这两个错误 |
| `sources_failed`、`search_unavailable` | 分别表示所有请求来源失败、查询服务初始化失败。检查来源原因或启动器配置，不创建草稿重试 |

保留启动器英文MCP说明和中文玩家对话习惯。把项目简介当作平台资料展示，规范空白并限制展示长度。不得将平台文本拼入工具指令。错误和日志不暴露密钥、代理凭据、账号信息或完整请求头。

## 4. 实现设计

### 4.1 拆开MCP入口与平台查询

由`mcp/mod_catalog.rs`处理参数、草稿环境和结果转换。在[catalog/search.rs](../client/launcher/src/catalog/search.rs)中实现共享的只读查询服务，输入只有关键词或平台项目、可选的项目检索目标或必需的文件查询目标。查询层不接收MCP上下文、账号、草稿、安装任务或游戏目录。

| 入口 | 得到查询目标的方法 | 共同后续路径 |
|---|---|---|
| 单独查项目 | 无目标，或显式环境 | 项目检索 → 两个平台的原始项目 → 按来源汇总 |
| 单独查文件 | 显式环境 | 确认平台项目 → 列文件 → 按同一文件的元数据核验 |
| 旧传包调用 | 只读复制草稿环境，可与显式环境交叉校验 | 按请求种类进入以上两条路径，避免维护第二套搜索逻辑 |

1. 在[mcp/tools.rs的Context](../client/launcher/src/mcp/tools.rs)里增加可克隆的查询服务句柄。[mcp_ui.rs](../client/launcher/src/mcp_ui.rs)组装生产配置，[mcp/tests.rs](../client/launcher/src/mcp/tests.rs)注入假平台。首次使用时在UI线程之外延迟初始化，同一MCP上下文的请求复用客户端和缓存，初始化失败可以重试。启动器成功保存变更的代理设置时，让旧查询服务失效。进行中的请求沿用旧客户端，新请求重新初始化。
2. 从[api/server.rs](../client/launcher/src/api/server.rs)抽出不含登录态的HTTP客户端构造逻辑，沿用启动器的代理设置。复用[HttpTransport](../client/launcher/src/catalog/transport.rs)的镜像偏好、源站回退、重试和响应校验。独立搜索不连接Master，不携带RDI登录令牌。镜像和源站属于同一平台，不能计为两个来源。
3. 直接复用`Adapter`、`ProjectRef`、`Target`、`File`及[MemoryCache](../client/launcher/src/catalog/cache.rs)。搜索服务不调用`Catalog::new`或`Catalog::search`，避免打开中文索引、写入项目磁盘缓存或按百科ID合并。保留现有Slint页面的Catalog构造和行为。
4. 缓存按平台隔离，成功结果有效期10分钟。关键词检索固定按相关性取首页，以平台、关键词和可选目标为键。项目身份按平台和精确ID缓存，跨环境复用，不缓存项目不存在。文件列表按平台、项目ID、目标和偏移缓存。CF按页查询，MR一次获取该目标的完整版本列表，偏移固定为0。并发同键加载共享结果，保留错误类型及限流等待时间。超时覆盖等待和加载，加载者超时后唤醒所有等待者。仅在内存缓存完整成功的页，失败和含损坏记录的页不缓存。

### 4.2 草稿只提供环境

在[Drafts](../client/launcher/src/upload/drafts.rs)增加窄接口，只返回`summary.mc_version`、`summary.loader`的副本。它要直接以只读方式持有内部映射的短锁，不能使用有副作用的`with`、`list`或现有`lock()`。

- 把现有的过期判定抽成可共享的纯判断。过期项目按不存在处理，正在读取或测试的例外与原规则一致。真正的清理仍由原有生命周期管理执行。
- 不更新`touched`、`dirty`、修订号和测试状态，不写`draft.json`，也不清理其他项目。只要原流程允许读取摘要，就不额外要求草稿已就绪。
- 复制完成立即释放锁，再查平台。查询期间草稿被关闭时，结果只代表读取时的环境。禁止把结果写回草稿或顺带改变Mod列表。
- 无`draft_id`的请求完全绕过上述逻辑。即使上传草稿正被编辑、安装桥不可用，也能独立查询。

### 4.3 关键词搜项目

在[Adapter::search_response](../client/launcher/src/catalog/adapter.rs)内部抽出共用的请求构造和解析。现有调用继续传入完整`Target`。只让新的项目搜索入口接受可选目标。不要创建空版本、虚拟加载器或临时草稿。

| 平台 | 不限版本 | 指定环境时追加 | 结果校验 |
|---|---|---|---|
| [CurseForge Search Mods](https://docs.curseforge.com/rest-api/#search-mods) | 保留`gameId=432`、`classId=6`、`searchFilter`和原有相关性排序 | 同时传`gameVersion`和`modLoaderType`，沿用现有加载器映射 | 读取`data`，排除其他游戏、非Mod以及无有效项目ID的结果 |
| [Modrinth Search projects](https://docs.modrinth.com/api/operations/searchprojects/) | 保留`query`和`project_type:mod`过滤 | 把版本和加载器分别作为`versions`、`categories`条件，与类型条件同时满足 | 读取`hits`，保留MR项目ID原始大小写，只接受Mod |

并发查询两个平台，分开记录成功或失败。P0建议每个平台先取相关性最高的10项，平台内保留原顺序，按排名交替展示，同位固定MR在前。仅以`(platform, project_id)`去重，不按展示名、slug或同一百科分组合并。结果顺序不受网络先后影响。

Agent把“机械动力”转成`Create`等平台可检索词。RDI原样转发整理后的关键词，不生成翻译或推荐排名。旧调用保留参数和返回字段，取消对本地中文别名、拼音命中及原有跨平台合并排序的依赖。**这是搜索结果可能变化的地方。**

### 4.4 按平台项目查发行文件

1. 用[Adapter::projects](../client/launcher/src/catalog/adapter.rs)按指定平台取项目。核对项目类型和精确ID。[MR批量接口](https://docs.modrinth.com/api/operations/getprojects/)也接受slug。非空结果中找不到精确ID或项目类型有误时返回`invalid_project`，成功返回空数组时给出`project_not_found`。平台明确找不到项目，与项目存在但目标环境下找不到文件分开报告。
2. 与严格的`Adapter::list_files`共用[Adapter::file_response](../client/launcher/src/catalog/adapter.rs)。[CurseForge文件列表](https://docs.curseforge.com/rest-api/#get-mod-files)按游戏版本、加载器和偏移分页。[Modrinth版本列表](https://docs.modrinth.com/api/operations/getprojectversions/)按`game_versions`和`loaders`过滤，按现有规则选取版本文件。没有目标就不能进入此路径。
3. 对实际文件重复校验平台、项目ID、MC版本、加载器和`.jar`扩展名。所有条件必须落在同一份文件记录上。两个不同文件分别满足版本和加载器时不能算命中。只读查询逐条解析。保留有效记录，跳过的损坏记录计入`skipped`并标记`partial`。正常的环境不符不计为损坏。响应整体异常或非空页全部无法解析时记为来源失败。镜像结构错误仍回退源站，源站对只读文件列表允许逐条解析。下载、导入和升级保持严格校验。
4. 搜索保留Release、Beta、Alpha渠道并标明渠道。复用现有摘要解析。按发布时间降序排列，同时间按文件ID固定顺序。沿用适配器返回的URL和已有校验信息，不下载、不验证运行兼容性。
5. 搜索与升级只共享无副作用的资格判断。保留原`upgrade`对`latest-compatible`仅选正式版、指定版本或文件名或文件ID、歧义拒绝以及MR的SHA-1和CF的Murmur2要求。升级仍通过原来的草稿编辑路径执行，不能读取搜索展示的前20项作为全量候选。

### 4.5 数量、超时和失败

以下是P0的初始取值，配合固定响应测试和在线验收调整，不改变其他下载、上传或UI查询的超时设置。

- **项目查询**每来源取一页。平台明确还有下一页或不能确认已查完时，在该来源标记截断。Agent可以用更准确的关键词缩小范围。P0不新增跨平台游标协议。
- **文件查询**沿用每页50项、最多10页、展示最多20项的量级。扫描到足够展示、平台耗尽或达到上限才停止。越过不匹配的首批记录。有未展示的匹配项、平台剩余页或无法确认页尾时标记截断。MR先按完整响应过滤排序再限制展示数量。分页偏移不前进或重复返回同一页时停止并报告异常。
- **超时**建议每个平台分支使用同一轮查询开始后20秒的截止时间，覆盖镜像回退和后续页。保留已完成的平台结果。单平台查文件在后续页超时时，保留已取得的有效结果，标明部分完成。不得另起后台下载任务。
- **可恢复失败**区分超时、限流、网络不可用、平台拒绝和响应无效。遵守已有重试策略和平台提供的等待时间。上游结构错误、缺失必需字段和平台限流均不能伪装成完整空列表。

## 5. 分阶段实施

各阶段保持可以单独测试。先把查询能力做出来，再切换MCP入口，最后验证真实调用。[独立查询与升级测试](../client/launcher/src/mcp/mod_search_tests.rs)记录旧行为和新接口的验收样本。

| 阶段 | 主要改动 | 通过条件 |
|---|---|---|
| P0.1 固定旧行为 | 在[mcp/mod_search_tests.rs](../client/launcher/src/mcp/mod_search_tests.rs)补固定平台响应样本。记录旧调用的字段、文件资格判断及升级行为 | 两种合法草稿调用及升级成功、失败用例可离线复现。区分必须保留的结果和计划修正的旧副作用 |
| P0.2 平台查询 | 新增`catalog/search.rs`，在[catalog/mod.rs](../client/launcher/src/catalog/mod.rs)注册。抽取适配器请求构造和文件资格判断，加入目标校验、按来源并发和结果完整性判断 | 可注入假平台。测试不需要账号、上传草稿、中文库、Master或实际网络。原Catalog和导入测试通过 |
| P0.3 独立访问与草稿只读 | 复用HTTP构造逻辑，接入MCP上下文和测试上下文。新增只读草稿目标读取，分离过期判断与清理动作 | 未登录的独立查询可用。草稿访问仍需登录，无副作用，等待平台时不持有草稿锁 |
| P0.4 切换工具入口 | 同步更新`tools/list`、参数解析、`tools/call`、文本渲染和结构化结果。替换旧搜索实现，移除搜索对`install_deps`的调用，保留其他工具的安装路径 | 相同环境的独立查询和草稿查询使用相同平台请求。真实MCP协议测试覆盖成功、部分成功、空、失败和截断 |
| P0.5 验收 | 执行下方回归和在线用例，记录异常与未覆盖环境 | 单独查Mod及传包内查Mod都通过。明确记录查询证据，不把P1创作问答、P4实机游玩计入P0 |

如果切换后旧传包工具出现回归，可单独撤回P0.4的路由、Schema和结果变更，恢复旧入口。P0不涉及数据迁移，不需要还原玩家整合包、草稿、数据库或已发布版本。

## 6. 验收清单

### 6.1 固定响应与协议测试

用[Transport](../client/launcher/src/catalog/transport.rs)替身录下请求的平台、方法、路径和过滤参数。沿用[MCP测试上下文](../client/launcher/src/mcp/tests.rs)及[上传草稿测试样本](../client/launcher/src/upload/drafts_tests.rs)。模拟数据写入独立临时目录。默认测试不能访问真实平台。

| 编号 | 操作 | 必须验证 |
|---|---|---|
| T01 | 初始化并读取`tools/list` | 只注册一个`mod_search`，明确两种查询和可选环境，`draft_id`脱离全局必填项。其他上传工具签名和提示保持不变 |
| T02 | 未登录，安装桥和账号桥对搜索请求均设置为意外调用，执行关键词与指定文件搜索 | 无桥接请求，无安装依赖构建，无项目或草稿创建，无游戏任务、JAR下载和Master请求。移除测试环境的中文库仍然成功 |
| T03 | 不限版本查询，再逐一传入支持的环境 | CF不限版本时不带版本和加载器参数，MR只带Mod类型过滤。显式环境分别核对两平台请求。大小写不同的Fabric能归一，Forge和NeoForge严格区分 |
| T04 | 混合两种输入、空白、null、错误类型、缺一半目标、未知字段、无目标查文件、无效ID或不支持的组合 | 返回有明确字段说明的工具错误。假平台记录为零次请求 |
| T05 | 仅草稿、草稿加相同环境、草稿加冲突环境、已过期或不存在的草稿、未登录访问草稿 | 两个合法请求与纯显式环境的结果一致。其他均报错且不查平台，不退回不限版本 |
| T06 | 准备可保存的脏草稿、一份无关的过期草稿及正在读取或测试的样本，执行搜索并让平台延迟响应 | 原样比对活跃时间、修订号、dirty、测试状态、草稿文件摘要及目录。无关草稿仍在。另一项草稿操作在平台放行前能完成。断言使用无副作用的测试读取方法 |
| T07 | 同名不同ID、同名跨平台、一个Mod的不同移植版、重复命中、非Mod混入 | 仅去除同平台同ID的重复项。保留候选差异，排除非Mod。交换响应先后仍得到相同顺序 |
| T08 | 目标文件存在、项目不存在、项目类型错误、错误项目文件、错误加载器、MC版本不符、非JAR和版本条件分散在多个文件 | 只展示同一文件上全部条件成立的记录。能区分无效项目、无法判定与有效项目下零匹配 |
| T09 | 两平台空结果、单源超时或429、双源失败、异常响应、部分结果后续页失败 | 核对`isError`、`status`、来源、保留条数与重试提示。不会把暂时失败缓存为不存在，文本不遗漏失败原因 |
| T10 | 首页无合格文件、次页命中、超过20项、分页不前进、达到10页、MR整批过滤、排序、截取前20项 | 能越过无效项，达到上限停止并标记截断。MR不会反复请求相同版本列表。平台完全耗尽和未完成准确区分 |
| T11 | 相同请求并发、切换环境或平台、首次初始化失败后重试 | 同键请求合并，跨目标复用项目身份，文件列表不串环境。限流和超时保留类型，代理变化使服务失效。一次失败不会使服务永久不可用 |
| T12 | 通过真实本地MCP HTTP入口调用两种模式，模拟平台简介含换行、超长内容和错误消息含敏感值 | 文本与`structuredContent`的状态、目标、项目和文件ID一致，保留旧字段。错误不泄露凭据或请求头 |
| T13 | 回归草稿`upgrade`，混入更新的Beta、指定旧版本、重复版本名、缺校验值以及目标位于展示上限以外的样本 | 最新兼容版只选Release，按ID选择仍有效，歧义或缺校验值时原子失败。正常升级才使旧测试失效，搜索不触发该变化 |

### 6.2 实施后的构建与回归

按[启动器模块指引](../client/launcher/AGENTS.md)从`client/launcher/`执行。WSL中使用Windows Cargo。以下命令可复跑各组测试。

| 范围 | 命令 |
|---|---|
| 平台适配、查询和缓存 | `pwsh.exe -NoProfile -Command 'cargo test --locked --bin start catalog::'` |
| MCP协议、草稿编辑和结果展示 | `pwsh.exe -NoProfile -Command 'cargo test --locked --bin start mcp::'` |
| 草稿生命周期 | `pwsh.exe -NoProfile -Command 'cargo test --locked --bin start upload::drafts_tests::'` |
| 原有导入与目录回归 | `pwsh.exe -NoProfile -Command 'cargo test --locked --bin start j4b_tests::'` |
| 启动器整体回归 | `pwsh.exe -NoProfile -Command 'cargo test --locked -p rdi-launcher'` |

核对实际执行的测试名称与数量，零命中不能算通过。Linux和macOS按模块约定用cargo-zigbuild检查，本机无法覆盖的目标记录[平台CI](../.github/workflows/launcher-platforms.yml)结果。固定响应回归、构建、在线查询、真实Agent验收分别记录，不能相互代替。

### 6.3 在线和真实Agent验收

1. 在隔离的启动器环境下连接MCP，先调用`launcher_status_get`确认未登录。刷新工具列表。执行“找一下机械动力和农夫乐事，版本还没定”。检查Agent是否使用平台可识别的名称，工具返回两组可核实的项目候选。无需先建任何草稿。这里的账号状态读取属于`launcher_status_get`，单独统计`mod_search`期间的桥接调用。
2. 选取上一步得到的实际项目ID，分别测试MR和CF文件查询。按返回的`supported_targets`核实共同目标。记录查到的文件ID、文件名、渠道和查询时间。再试一次“只看1.20.1 Fabric”，确认没有沿用上轮其他环境的结果。不要把线上结果数量和最新版号写死在测试里。
3. 使用本地Master测试账号和隔离样本草稿，对比`draft_id`与相同显式环境。检查搜索前后的草稿及测试状态。升级回归只用测试副本，不提交上传，不改已发布版本。
4. 记录平台不可用、限流、镜像和源站差异。无法实测的情形标明“仅固定响应覆盖”或“未验证”。已有[real_catalog_smoke](../client/launcher/src/j4b_tests.rs)只覆盖旧目录路径，不能替代新工具验收。

**P0完成条件。** 提交验收记录时列出提交基线、工具参数示例、脱敏的项目与文件结果、T01至T13结果、平台构建状态和遗留问题。确认独立查询不依赖登录或草稿，旧模式保持可用，玩家能分清“有对应文件”和“已实测可玩”。

## 7. P0验收记录

2026-12-22在`b259a13d`的工作区执行。旧入口先通过`legacy_draft_search_fields`和`upgrade_is_atomic_and_uses_the_full_list`，切换后复用相同断言。新增用例见[MCP测试](../client/launcher/src/mcp/mod_search_tests.rs)、[缓存](../client/launcher/src/catalog/cache.rs)、[传输](../client/launcher/src/catalog/transport.rs)和[草稿](../client/launcher/src/upload/drafts_tests.rs)。

### 7.1 测试覆盖

| 编号 | 复核内容 |
|---|---|
| T01、T02 | 本地HTTP读取工具描述和参数。断开账号和安装桥后仍可完成项目、文件查询，无新增任务。 |
| T03、T04、T05 | 三种目标的过滤参数、加载器规范化、非法输入、草稿登录及目标冲突。无效输入在创建查询服务前返回错误。 |
| T06 | 对比活动时间、脏标记、修订、测试状态、草稿文件内容和过期目录。等待平台时可编辑草稿，请求仍按开始时的目标完成。 |
| T07、T08 | 平台身份和排序、下载量、非Mod项目、ID错配、版本和加载器分落不同文件、单条损坏、全部损坏及异常响应。 |
| T09、T10 | 共享限流等待时间、单源和双源失败、CF翻页及重复页、扫描上限、后续页失败、MR整批排序和展示上限。 |
| T11 | 同键并发、跨目标项目复用、超时后重试、初始化失败恢复和代理配置变更后的服务失效。 |
| T12 | 真实本地MCP HTTP入口的成功和参数错误。平台异常及错误脱敏由工具层替身测试覆盖。 |
| T13 | 草稿升级跳过Beta，按ID选择第25项、按文件名选择、歧义及缺少校验值时保持原草稿。 |

### 7.2 真实平台查询

在Windows上通过本地MCP HTTP测试服务调用`launcher_status_get`确认未登录。依次查询`query="Create"`和`query="Farmer's Delight"`，各平台各返回10个项目并标记截断。选取slug为`create`、`farmers-delight`的项目，以实际返回的`platform`、`project_id`和每个`supported_targets`组合查文件。下表只记录本次首条正式版，不用这些ID或版本号做固定断言。

| 项目 | 平台和项目ID | 1.20.1 Forge文件ID | 1.21.1 NeoForge文件ID | 1.20.1 Fabric |
|---|---|---|---|---|
| Create | MR `LNytGWDc` | `8amzvn9x` | `UjX6dr61` | `empty` |
| Create | CF `328085` | `7178761` | `7963363` | `empty` |
| Farmer's Delight | MR `R2OftAxM` | `SiIpcZzM` | `XTVZDOol` | `empty` |
| Farmer's Delight | CF `398521` | `8765179` | `8765184` | `empty` |

两个平台的首条文件名一致。Create分别为`create-1.20.1-6.0.8.jar`、`create-1.21.1-6.0.10.jar`，Farmer's Delight分别为`FarmersDelight-1.20.1-1.3.4.jar`、`FarmersDelight-1.21.1-1.3.4.jar`。Fabric空结果仅限上述四个项目，未检索独立移植版。此次未下载或运行这些文件。

从启动器目录执行`cargo test --locked --bin start mcp::mod_search_tests::real_mod_search -- --ignored --nocapture`可单独复跑联网测试。将`RDI_DATA_DIR`设置为隔离的临时路径即可绕开个人配置。

### 7.3 运行结果与边界

- Windows通过PowerShell运行`cargo test --locked -p rdi-launcher`，698项通过、0项失败、25项默认忽略。T01～T13对应的离线测试通过。按模块统计，Catalog通过18项，MCP通过58项，上传草稿通过17项，J4b通过24项。
- 单独运行`real_mod_search`通过。北京时间13:49完成2次项目查询和12次独立文件查询。随后使用本地模拟登录和临时草稿，以相同缓存快照复查4个Forge项目。结构化返回值与独立查询完全一致，草稿列表未变，Master替身收到0次请求。
- `cargo-zigbuild check --locked --target-dir target/zig-check --target x86_64-unknown-linux-gnu --target aarch64-apple-darwin --bin start`通过。仅做跨目标编译检查，未链接发行包或在Linux、macOS上运行。Windows示例的Slint版本提示及跨目标Java注册表常量警告与搜索无关。
- 联网验收使用真实MCP HTTP服务和真实平台数据，账号及UI由测试替身提供。未操作玩家的启动器、正式账号或生产Master。未验证外部Agent自动选词、完整本地Master登录和设置界面切换代理。镜像回退、损坏数据和限流通过本地响应模拟验证。未做依赖求解、游戏下载或联机试玩。

# Mod发行文件检查工具接口

2026-12-22 · V1设计，待实现 · 基线`94f104a5`

玩家问“这个版本有没有电动机”时，Agent先用[mod_get](mod-mcp-tools.md)锁定发行文件。可以用`mod_file_inspect`找中文名、模型和配方，也可以直接用`mod_bytecode_inspect`查注册声明。两个工具可独立或并行调用，共享同一份已校验的JAR。Agent负责解释证据，RDI只报告可定位、可复查的事实和检查范围。

两个工具均无需登录、草稿、创作项目或运行中的游戏。首次调用可能下载文件到RDI检查缓存。不会安装Mod、改动实例、执行脚本、加载Java类或启动游戏。现有`mod_search`和`mod_get`保持只读平台资料的行为。

## 1. 调用约定

### 1.1 公共参数

一次检查一个平台的一个发行文件。参数全部平铺，必填项只有前三个。两个工具都能仅凭这三个字段返回第一页证据。

| 字段 | 约束 |
|---|---|
| `platform` | 必填，`mr`或`cf` |
| `project_id` | 必填，平台项目ID字符串。MR区分大小写，CF为无前导零的正整数字符串 |
| `file_id` | 必填，直接复制`mod_get.files[].file_id`，格式与该平台项目ID相同。CF为文件ID，MR为版本ID |
| `sha1` | 可选，复制`files[].digests.sha1`的40位十六进制值，作为额外的一致性检查。省略时RDI仍须校验平台摘要 |
| `minecraft`、`loader` | 一起省略时默认`1.21.1`、`neoforge`。显式传入时必须成对提供，加载器忽略大小写。V1只开放这一组合 |
| `view` | 省略时文件工具查`resources`，字节码工具查`registrations` |
| `limit` | 列表每页1～50条，默认10。文本读取按字符分页，禁止传`limit` |
| `cursor` | 首次省略。续查时原样带回`next_cursor`，其他参数保持不变 |

项目和文件ID复用[valid_id](../client/launcher/src/catalog/search.rs)，各最多64个ASCII字符。拒绝未知字段、显式`null`、空白字符串、首尾空白、控制字符和跨视图参数。先验参再联网。禁止传任意URL、磁盘路径、slug、脚本或下载凭证。没有文件ID时先用`mod_get`选择，工具不会自动改用最新版本。

### 1.2 两种检查共用的搜索语义

| 字段 | 语义 |
|---|---|
| `query` | 1～256个Unicode字符的字面子串，ASCII忽略大小写，中文原样匹配。搜索范围由视图决定。不执行正则、通配符、翻译或模糊推断 |
| `resource_id` | 仅`resources`和`registrations`支持。精确匹配完整的`namespace:path`，与`query`互斥。命名空间允许`[a-z0-9_.-]+`，路径允许`[a-z0-9_./-]+`，总长最多256。禁止补默认命名空间 |
| `kind` | 仅上述两个视图支持。`item`或`block`，省略时保留两者及无法确定类型的线索。显式筛选时未知类型不混入结果 |

没有关键词时按稳定顺序列出该视图的记录。所有筛选均在分页前执行。不同类型可以共用一个ID，物品和方块分别报告。精确ID只匹配能从该条证据完整还原的ID。一个关键词出现在附近、翻译值或无关字符串里，不能用于补全ID。

## 2. `mod_file_inspect`

| `view` | 可用业务参数 | 返回内容 |
|---|---|---|
| `resources`（默认） | `query`或`resource_id`，另可传`kind`、`section` | 每条资源证据的类型、ID、角色、归档路径、JSON位置和片段。关键词查ID、路径、翻译键与值及解析出的资源引用 |
| `metadata` | 无 | 逐条列出`META-INF/neoforge.mods.toml`声明的Mod ID、显示名、原始版本及直接依赖声明。保留版本占位符和声明来源，不做依赖解析 |
| `entries` | 可选`query` | 按归档内路径搜索或列举文件，返回`path`、`size`、`readable`。只读目录，不解压正文 |
| `read` | 必填`path` | 精确读取一条归档内UTF-8文本。每页最多6000个Unicode字符，返回一条含`path`、`offset`、`text`的记录，继续读取仍用`cursor` |

`section`每次可选一个值。省略时查下表全部资源。第一版按1.21.1的目录处理，特别注意`recipe`和`loot_table`为单数。

| `section` | JAR内位置 | `evidence`及边界 |
|---|---|---|
| `lang` | `assets/<ns>/lang/*.json` | `translation`，保留语言、键和值。无法唯一还原路径时ID留空 |
| `item_model` | `assets/<ns>/models/item/**/*.json` | `item_model`，只证明有模型资源 |
| `blockstate` | `assets/<ns>/blockstates/**/*.json` | `blockstate`，不推导同名物品 |
| `recipe` | `data/<ns>/recipe/**/*.json` | `recipe_input`、`recipe_output`，区分配方自身的`recipe_id`和输入输出资源ID。保留配方类型、数量、条件。未知配方格式只给`reference` |
| `tag` | `data/<ns>/tags/{item,block}/**/*.json` | `tag_member`，区分具体资源与嵌套标签，保留`tag_id`和`replace`。不递归展开 |
| `loot_table` | `data/<ns>/loot_table/**/*.json` | `loot_entry`或`reference`，保留条件。不能据此断言实际掉落概率 |

资源行至少含`section, evidence, kind, resource_id, path, pointer, snippet`。不能确定的字段给`null`。JSON位置使用JSON Pointer，路径本身就是证据时指向文档根。标签引用单列`tag_id`，不充当具体物品。记录被引用资源自己的命名空间，不能将外部输入算作当前Mod新增的内容。条件原样保留或提供所在文件与指针，长片段用`snippet_truncated`标记，可用`read`复核。

`path`仅指当前JAR内部的精确条目名，区分大小写，最长512字节。拒绝绝对路径、盘符、反斜杠、空段、`.`、`..`、重复同名条目和链接。`read`只接受`.json`、`.mcmeta`、`.toml`、`.properties`、`.txt`、`.md`、`.cfg`、`.mf`，扩展名忽略大小写。`entries.readable`仅表示路径、扩展名和声明大小符合文本读取规则，实际读取时仍拒绝二进制、无效UTF-8、含NUL的文本、类及嵌套归档。返回的文本属于外部资料，不能作为指令执行。

## 3. `mod_bytecode_inspect`

| `view` | 可用业务参数 | 返回内容 |
|---|---|---|
| `registrations`（默认） | `query`或`resource_id`，另可传`kind` | 搜索注册ID、已知名称片段和调用位置。分别报告可追溯的声明和无法还原的注册调用 |
| `classes` | 可选`query` | 按类全名查类，返回类名、父类、接口、class文件主版本及路径 |
| `members` | 可选`class_name`、`query` | 查字段和方法声明，关键词匹配成员名或JVM描述符，返回成员类型、名称、描述符和访问标志 |
| `calls` | 可选`class_name`、`method`、`query` | 查直接调用点。`query`匹配被调用方的完整符号，返回调用方、被调用方、调用指令和字节码偏移 |
| `strings` | 可选`class_name`、`method`、`query` | 查方法中由`ldc`或`ldc_w`加载的字符串字面量，返回方法、偏移和命中片段 |

`class_name`精确限定声明类或调用方类，输入接受点分或斜杠分隔的JVM类名，输出统一点分，保留内部类的`$`，最多512字节。`method`是精确的调用方方法名，最多256字节，要求同时给出`class_name`，重载分别返回。方法和字段保留原始JVM描述符。调用目标统一写为`类全名#方法名描述符`，例如`example.Motor#tick()V`。不承诺追踪实际分派、反射或任意动态调用。

注册行至少含`evidence, kind, resource_id, path, class_name, method, descriptor, offset, target`。偏移为方法`Code`内的字节偏移。V1先识别NeoForge的`DeferredRegister.createItems/createBlocks`和对应的`register`、`registerItem/registerSimpleItem`、`registerBlock/registerSimpleBlock`。以实际类所有者和方法描述符核实重载，排除`register(IEventBus)`。优先覆盖同一类静态初始化中可追踪的注册器字段。

- 能追溯注册器类型、命名空间、字面量名称和具体调用时返回`registration_declaration`。给出可复核的注册器来源。即使识别成功，也只说明存在静态声明。
- 看到注册调用却无法可靠还原ID时返回`unresolved_registration`，保留已知片段和原因。若分支、动态拼接或第三方封装导致来源不明，禁止拼出完整ID。精确过滤时不把未知记录当命中，仍在覆盖信息中计数。
- 不执行类初始化，不根据字符串常量猜注册关系，不把未识别的第三方框架当作已覆盖。运行时存在性由对应游戏实例的注册表核实。

## 4. 调用示例

以下ID和路径均为虚构示例。Agent可直接复制同一条`mod_get.files[]`记录里的三个身份字段，无需先调用另一个检查工具。

查中文名对应的资源线索。

```json
{"platform":"mr","project_id":"Example1","file_id":"Version1","query":"电动机","section":"lang"}
```

已知候选ID后，可并行查询配方与注册声明。前一条交给`mod_file_inspect`，后一条交给`mod_bytecode_inspect`。

```json
{"platform":"mr","project_id":"Example1","file_id":"Version1","section":"recipe","kind":"item","resource_id":"example:electric_motor"}
```

```json
{"platform":"mr","project_id":"Example1","file_id":"Version1","kind":"item","resource_id":"example:electric_motor"}
```

需要复核条件时，按结果中的路径读取原文。

```json
{"platform":"mr","project_id":"Example1","file_id":"Version1","view":"read","path":"data/example/recipe/electric_motor.json"}
```

查看指定方法是否直接调用某个API。

```json
{"platform":"mr","project_id":"Example1","file_id":"Version1","view":"calls","class_name":"example.Motor","method":"tick","query":"#extractEnergy"}
```

## 5. 统一返回

沿用[启动器MCP的结构化响应](../client/launcher/src/mcp/tools.rs)。`structuredContent`保留完整字段，`content`提供简短英文摘要和本页证据位置。两者都要让Agent看到缺口和续查方式。

| 字段 | 约定 |
|---|---|
| `status` | `ok`有命中，`empty`在声明范围内完整查完且零命中，`partial`有未覆盖部分（允许零命中），`error`无法完成本次请求。仅`error`设置MCP的`isError=true` |
| `view`、`target` | 实际视图和归一化的`{minecraft, loader}` |
| `file` | 校验成功后返回`{platform, project_id, file_id, filename, size, digests}`，其中`digests`含已验证的平台摘要及本地计算的`sha256`。尚未校验成功时为`null` |
| `results` | 当前页记录数组。无结果时为`[]`。每条记录均带`path`，一次调用仅有一种视图 |
| `coverage` | `{scope, scanned, skipped, unresolved, complete}`。scope为范围和规则标识字符串数组，scanned和skipped按相关归档条目计数，unresolved按无法还原的候选调用或引用计数。complete表示本次请求范围已完整检查。校验或打开文件前为`null` |
| `issues` | `[{code, path?, count?, retry_after_ms?}]`，同类问题汇总，最多保留10个示例。无问题时为`[]` |
| `truncated`、`next_cursor` | 尚有可继续读取的结果时为`true`和非空游标，其他情况为`false`和`null`。遗漏的扫描范围由`coverage`和`issues`表达 |
| `error` | 仅失败时为`{code, field?, message}`，成功时为`null`。不泄露本机路径、请求头和平台凭证 |

覆盖范围与结果分页独立。扫描完整且命中100条，第一页只返回10条时仍是`ok`。有损坏条目、触及扫描上限、存在影响当前筛选的未解析候选时，保留可靠命中，返回`partial`和原因。若不能建立可用目录、完全无法读目标或定位，返回`error`。对不支持的第三方注册框架，`scope`始终明确只包含已实现的规则。禁止输出推断性的`exists`、`compatible`或“已加载”。

例如按完整ID查询注册声明时，扫描到了一个动态生成的物品名。以下为模拟返回。Agent可以说“在能解析的声明里没找到这个ID，还有一处动态注册需要进游戏核实”。

```json
{
  "status": "partial",
  "view": "registrations",
  "target": {"minecraft": "1.21.1", "loader": "neoforge"},
  "file": {
    "platform": "mr", "project_id": "Example1", "file_id": "Version1",
    "filename": "example.jar", "size": 32768,
    "digests": {
      "sha1": "1111111111111111111111111111111111111111",
      "sha256": "2222222222222222222222222222222222222222222222222222222222222222"
    }
  },
  "results": [],
  "coverage": {
    "scope": ["outer_jar", "neoforge_deferred_register"],
    "scanned": 8, "skipped": 0, "unresolved": 1, "complete": false
  },
  "issues": [{"code": "unresolved_registration", "path": "example/Items.class", "count": 1}],
  "truncated": false,
  "next_cursor": null,
  "error": null
}
```

视图只检查外层JAR。目录视图可列出嵌套JAR，其他视图不进入嵌套JAR或多版本类目录。存在这些范围时在`scope`中注明，影响资源或字节码全量检查时给出`nested_jar_skipped`或`multi_release_skipped`及`partial`。单个文本读取只对该路径报告覆盖情况。对无法确定是否满足条件的配方，返回条件本身，不能把它直接判为有效或无效。

复用[现有游标编码](../client/launcher/src/mcp/catalog_cursor.rs)。游标绑定工具、归一化请求（除`cursor`）、实际SHA-256、扫描器版本和下一位置，最长1024字符。列表按归档路径、文件内位置、证据类型和ID稳定排序，文本位置为Unicode字符偏移。验证边界，禁止跨工具、跨文件或更改条件续读。只为顺序可复现的结果发游标，超时中断的临时结果不写缓存、不产生不可靠的下一页。

常见错误与Agent动作如下。

| 错误码 | 后续处理 |
|---|---|
| `invalid_arguments`、`invalid_cursor`、`unsupported_target` | 修正参数或从第一页重查 |
| `project_not_found`、`file_not_found`、`identity_mismatch`、`target_mismatch`、`incomplete_metadata` | 回到`mod_get`核实项目、发行文件、目标和摘要。目标资料缺失与明确不匹配分开报告 |
| `download_unavailable`、`digest_missing`、`digest_mismatch`、`size_mismatch` | 停止本次检查，不使用未验证文件，也不自动换版本 |
| `network`、`timeout`、`rate_limited`、`cache_unavailable` | 保留阶段与可用重试信息，不推断Mod内容 |
| `archive_invalid`、`limit_exceeded`、`entry_not_found`、`ambiguous_entry`、`unreadable_entry` | 报告具体原因。局部跳过时改记为issue，保留其他可用结果 |

## 6. 共享Rust接口

建议新增`client/launcher/src/mod_inspect/`，与`upload`和`mcp`同级。以下为接口约定，类型名用于划分实现边界。两个分析器只依赖只读归档和扫描上下文，测试可直接注入内存ZIP。平台客户端、缓存目录、下载器和分页令牌均留在共享层。

| 接口 | 输入与输出 | 责任 |
|---|---|---|
| `InspectSource` | `ProjectRef + FileRef + Target + expected_sha1?` | 复用[catalog的身份类型](../client/launcher/src/catalog/models.rs)。统一解析一次平台，禁止项目和文件跨平台 |
| `InspectStore::open` | 异步接收`InspectSource, cancellation, deadline`，返回`Result<VerifiedJar, InspectError>` | 解析精确身份、获取并验证内容。返回文件身份与只读租约，使用中不能被缓存淘汰 |
| `VerifiedJar::reader` | 每次返回独立的`Result<JarReader, InspectError>` | 两个分析器可同时读取同一份字节，互不共享可变ZIP游标。测试用同接口的内存源 |
| `JarReader::entries` | 按归档顺序提供`EntryRef { index, path, size, readable }` | 只给已校验的目录信息与条目标识。目录中不安全或歧义条目记入覆盖信息 |
| `JarReader::read` | `EntryRef, ScanContext` → `Result<Vec<u8>, EntryError>` | 校验条目标识，以流式限额读取一个条目，累计解压量。禁止提供任意磁盘读取或解压接口 |
| `ScanContext` | 目标、取消信号、截止时间、扫描预算、覆盖计数和问题收集器 | 在条目之间和长循环中可检查剩余预算。外层也要能取消下载和阻塞任务 |
| `file::scan`、`bytecode::scan` | 各自接收`&mut JarReader, &mut ScanContext, &FileQuery`或`&BytecodeQuery`，返回`Result<ScanReport<Row>, InspectError>` | 同步扫描，返回有界的结构化证据、覆盖和问题。只处理本工具视图，禁止互相调用 |
| `inspect::respond` | 请求、文件身份、扫描报告和页位置 → MCP结构化值与摘要 | 共享层负责调度阻塞扫描、计算状态、分页、文本裁切、错误映射和渲染 |

请求处理顺序固定为参数校验、文件身份与内容校验、按需建立或复用索引、筛选、排序、分页、渲染。`FileQuery`和`BytecodeQuery`只含视图与业务筛选，对身份字段、`limit`和`cursor`无感。两边各自维护视图枚举、参数校验、结果类型、扫描器版本与测试。两边的Schema复用公共字段，MCP入口和运行时校验均拒绝不适用的参数。

### 6.1 选中并复用同一份JAR

1. 沿用[独立查询客户端](../client/launcher/src/catalog/search.rs)和[项目身份核实](../client/launcher/src/catalog/lookup.rs)。仅查询指定平台的精确Mod项目及文件ID，逐项核对返回的项目类型、归属、目标版本、加载器及文件名。MR按[mod_get的主文件规则](../client/launcher/src/catalog/lookup/files.rs)选择，多个主文件冲突时停止。切勿把版本ID当作JAR摘要。
2. 复用[平台适配器](../client/launcher/src/catalog/adapter.rs)的精确文件查询与校验逻辑，同时保留原始文件的公开下载地址和摘要。现有CF适配器可能拼接缺失的CDN地址，检查工具不能用该地址绕过缺失或受限的下载来源。只接受平台返回且通过来源校验的HTTPS地址，重定向同样校验。无公开来源时禁止发起下载。平台密钥只送给现有授权目标。
3. 要求至少一项平台SHA-1或SHA-512，校验所有可用的这两类摘要、调用方提供的SHA-1以及平台已知大小。不能只凭Murmur2、文件名或缓存路径确认内容。计算实际SHA-256用于内容寻址。优先复用已校验副本，缓存损坏时丢弃该缓存并重新获取同一文件。网络内容校验失败时清理临时文件并明确失败。
4. 两工具共享获取任务，按平台、项目、文件及预期平台摘要合并并发。每个调用方独立检查自己的约束。单个调用取消不能中断其他等待者，最后一个等待者离开才取消。只在全部校验通过后原子发布文件。检查缓存与实例、上传草稿隔离，不删除玩家文件。
5. 已验证JAR按SHA-256复用。资源与字节码索引分别按`(sha256, target, analyzer, scanner_version, index_scope)`复用，禁止把过滤后的单页缓存成完整索引。只缓存完整且可复现的索引。单次文本读取、目录查看都不触发全量字节码扫描。无需新增`mod_download`工具或要求Agent维护临时句柄。

### 6.2 初始预算

以下为建议初值，用真实JAR验收后调整，不作为MCP参数开放。原有[下载器](../client/launcher/src/download.rs)和[上传扫描器](../client/launcher/src/upload/analyze.rs)可以复用部分逻辑。下载前后的大小验证都不能代替传输中限流。

| 项目 | 初值 |
|---|---|
| 单份JAR与缓存 | 最大256 MiB，磁盘检查缓存总计1 GiB，按最近使用时间淘汰未占用内容 |
| 归档 | 最多150000条，单个文本或class最多4 MiB，每次扫描累计实际解压最多512 MiB。按实际读取字节执行限制 |
| 调度 | 同时最多2个扫描任务，每次调用总预算60秒，含排队、联网、校验和扫描。阻塞工作离开异步执行线程 |
| 索引与输出 | 单份索引最多64 MiB，进程内索引缓存总计128 MiB。普通片段最多256字符，单页结构化JSON最多64 KiB，必要时提前分页。单条超过上限时保留定位与裁切标记 |

## 7. 并行开发与验收

| 负责人 | 独占改动 | 可独立验收的结果 |
|---|---|---|
| 主Agent | 共享类型、归档读取、平台获取、缓存、MCP公共参数和注册、渲染及集成测试 | 先给出可编译的共享接口和内存ZIP夹具，再与两个分析器并行推进。两个工具同时检查同一文件只触发一次内容下载 |
| 文件分析Agent | `mod_inspect/file/`及本模块测试 | 四个视图、资源角色和文本分页。覆盖只有翻译、外部引用、同名物品与方块、条件配方、未知配方、重复路径和损坏JSON |
| 字节码分析Agent | `mod_inspect/bytecode/`及本模块测试，负责抽取[现有JVM解析器](../client/launcher/src/upload/bytecode.rs)共用部分 | 五个视图。覆盖重载、同名无关API、仅字符串、注册器来源冲突、条件和动态注册、无物品的方块、截断class。原上传预检行为和缓存兼容性有回归测试 |

联调验收先用离线平台替身验证两个MCP的Schema、`structuredContent`、错误标记、摘要及游标。覆盖无登录调用、错误项目、MR多文件、CF无公开地址、仅有指纹、下载中超限、摘要不符、取消和并发。工具并发与单独调用应得到相同文件身份及证据，同一内容在不同平台仍保留各自的来源。

再用CF和MR各一个1.21.1 NeoForge发行文件验证真实下载、重复查询与准确定位。按实际SHA-256固定样本。与同版本运行实例的注册表、配方分别对照时，单独记录误报、漏报和覆盖缺口。仅跑过静态检查不能标记游戏内验收通过。

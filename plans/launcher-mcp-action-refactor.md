# RDI5启动器MCP重构计划（2026-07-28与2025-11-25）

> 日期：2026-12-25 · 适用范围：`client/launcher/`启动器对Agent暴露的MCP接口、帮助文本、结果渲染、连接/上传引导与测试
> **同一端点支持两个协议版本，共用一套工具。** `POST /mcp`以`2026-07-28`为主，保留`2025-11-25`握手。两个版本均使用重构后的31个工具，已合并的旧工具名直接停用。

基线快照`/tmp/rdi5-launcher-mcp-before.json`含51个公开工具的定义和旧版说明，另有1个隐藏工具。下文31个工具的清单预算沿用原草案`rdi5-launcher-mcp-draft-after.json`的估算，实测结果见[启动器MCP验收报告](../client/launcher/evidence/mcp-action-refactor.md)。

---

## 1. 背景、目标与已拍板决策

### 1.1 改造目标

1. **本次完成协议升级和工具精简**。在保留`2025-11-25`的基础上增加`2026-07-28`的无状态发现和调用。两版共享按域分组的工具定义、`annotations`和帮助。以相同口径将工具定义与说明从12,266 tok压到约5,000 tok。
2. **提升AI理解与首调命中率**：去除复杂的JSON Schema条件嵌套（`allOf`/`oneOf`/`if`/`then`）、复制粘贴的长篇SOP和跨工具命名断层，让**80%以上高频调用无需先调`help`即可一次命中**，复杂参数按`action=help`按需加载。
3. **强化权限与安全边界**：按“只读查询 vs 状态修改 vs 破坏性/高风险操作”清晰划分工具边界，确保按工具名授权的MCP客户端不会因合并而扩大写权限。
4. **结果驱动下一步**：将建房规则、上传补丁指引与异常排查剧本下沉到状态机对应的返回值与`next_action`中，而非要求模型在会话开局背诵全部异常分支。

### 1.2 已确认的架构决策

| 决策项 | 确认结论 |
| --- | --- |
| 对外协议 | Streamable HTTP支持`2026-07-28`与`2025-11-25`。前者允许跳过发现，后者保留初始化流程。移除`2025-06-18`、`2025-03-26`与`2024-11-05`。不另开端点，不自动降级或重放。 |
| 分组与工具数（31个） | 同意将上传草稿拆分为只读`modpack_upload_draft_query`与写/测`modpack_upload_draft_manage`；保留`host_play`、`host_modpack_install`、`modpack_install`、`modpack_play`、`game_stop`、`game_restart`独立入口 |
| 跨工具字段统一 | 两版的`modpack_query(action="search")`都使用`query`与`minecraft`。`keyword`和`mc_version`仅供内部调用使用。`task_get`与`task_cancel`保持`id`不变。 |
| 工具命名 | 采用`[namespace_]resource_action`（`snake_case`、动词在末尾）。保留23个名称，将另外28个公开操作收进8个聚合入口。两版都只接受清单内的31个名称，无别名或过渡期。 |

### 1.3 明确非目标（Out of Scope）

- 不改动游戏内RMCP协议、Slint调试MCP、Master服务端、DM服务、PostgreSQL/MongoDB DDL及既有上传/建房业务规则。
- 本次只声明已实现的工具能力。保留RDI的`task_list`、`task_get`和`task_cancel`，不声明MCP Tasks扩展。暂不引入MRTR交互确认或订阅流。
- 不在本次重构中实现尚未上线的Modpack V2新能力，仅确保Schema与通用提示不写死V1专属限制（例如放宽`modpack_id`的24位Mongo正则约束、避免在通用文案中把V1进房测试写成所有整合包的要求）。
- 不涉及生产环境发布或生产数据写入。

---

## 2. 设计原理与“为什么这样改”（Rationale）

### 2.1 为什么不是单纯减少工具数，而是压缩说明与重复Schema

改造前离线测算已经证明：把9个公开`modpack_upload_draft_*`直接合成一个保留原描述与参数的`oneOf`工具，体积仅从3,348 tok降到3,344 tok（几乎零收益）。真正浪费上下文的是三类冗余：

1. **大段复制粘贴的SOP与异常补丁**：
   - `modpack_upload_draft_analyze`与`modpack_upload_draft_edit`一字不差地重复了120+词的`C$$_`与`client-overrides/mods/`内嵌JAR说明；
   - `draft_create`、`draft_edit`、`draft_exec`三处重复“在当前草稿修改/保护原导出包与共享缓存”；
   - `draft_create`与`draft_edit`各列出了一遍20个`categories`中英文对照表；
   - `draft_test`把卡死排查、取消任务、JFR异常重试、两次无效止损整套异常剧本常驻在`tools/list`中；
   - 原`protocol.rs::INSTRUCTIONS`包含DM 1.21.1与传统1.20.1两套完整建房步骤。将详细指引移到对应的建房选项结果。
2. **高度重复的共享参数与巨型JSON Schema条件块**：
   - `mod_file_inspect`（~837 tok）与`bytecode_inspect`（~834 tok）共享12个参数并各带一整套`allOf`/`if`/`then`/`oneOf`；
   - `mod_search`、`mod_get`、`mod_file_inspect`、`bytecode_inspect`四个工具光是JSON Schema条件逻辑就消耗约670 tok。
3. **重复的权限说明**。用`annotations`提示客户端操作性质，保留玩家授权要求和不可逆风险的简短说明。`2026-07-28`客户端可以跳过发现，关键限制须在相关工具描述和执行前的业务校验中体现。

### 2.2 KV-Cache与全链路Token视角：为什么避免滥用`args`和低收益2合1

优化目标不是“把`tools/list`压到极限”，而是**降低完整任务的端到端Token与轮次成本**：

- **分别测量协议缓存和模型输入**。`server/discover`及`tools/list`的缓存提示能减少重复请求。客户端是否读取说明、向模型注入多少工具定义、是否命中模型提示缓存，都要按实际客户端记录。常用参数藏入`args`可能增加`help`和纠错轮次。
- **因此`args`仅用于真正重型、异构的子结构**：只有`modpack_upload_draft_manage`（`create`可选表单与`edit`的5种互斥模式）和`modpack_release_manage`（`edit_info`/`add_mods`/`edit_mods`）使用`args`，并在`topic`枚举中直接暴露子主题（如`edit.mod_changes`、`edit.form`），让Agent无需先查索引就能直达目标帮助。
- **其余查询与高频操作一律扁平顶层参数 + 描述内嵌一行签名速查**：每个聚合工具的`description`用30~50 tok写清各`action`的紧凑签名，实现80%常见调用零`help`直达。
- **不强行合并低成本2-action小工具**：底部10个轻量工具每个仅50~78 tok。把`game_stop`+`game_restart`、`host_play`+`host_modpack_install`、`modpack_play`+`modpack_install`硬揉成`*_session_manage`/`*_local_manage`仅省约200~250 tok，却牺牲了“望文生义”的直观性，并混淆了“下载/回收旧版”与“启动游戏”的权限语义。

### 2.3 为什么必须把上传草稿拆为`query`与`manage`

原交接方案将`list`/`get`/`analyze`/`diagnose`（纯只读）和`create`/`edit`/`test`（改本地状态、启停测试进程）合在同一个`modpack_upload_draft_manage`中。由于多数MCP客户端按工具名授予“始终允许”权限：

- 合并读写会迫使用户在“每次读日志/查草稿都要点确认”和“把写草稿/跑游戏一起放行”之间二选一；
- 拆为`modpack_upload_draft_query`（标`readOnlyHint: true, idempotentHint: true`）与`modpack_upload_draft_manage`后，只读排查和诊断完全免打扰，写和测试操作保持受控，且两者顶层参数互不污染。

预检刷新可能下载JAR、更新Fabric运行端并使测试结果失效。`modpack_upload_draft_query(action="analyze")`只读现有报告。读取中返回任务ID，缺报告时通过`next_action`指向`modpack_upload_draft_manage(action="refresh")`。这次拆分新增一个动作，保留31个工具。

### 2.4 对外Schema降维，校验留在Rust侧

主流LLM函数调用接口和部分MCP客户端对JSON Schema中的`if`/`then`/`else`、`not`、`dependentRequired`、多层`allOf`/`oneOf`支持参差不齐（常见表现为静默丢弃约束、转换失败或模型误读）。因此：

- **对外`inputSchema`仅使用通用子集**：`type`、`properties`、`required`、`enum`、`items`、`minimum`/`maximum`、`minLength`/`minItems`/`maxItems`、`default`、`additionalProperties: false`；
- `loader`采用`enum: ["forge","fabric","neoforge"]`，Rust侧仍兼容大小写。移除`modpack_id`的24位Mongo十六进制正则以适配未来V2 UUID。查询发布文件统一走`mod_catalog_query(action="get", view="files")`，移除`mod_search`旧文件查询入口。
- **复杂互斥、跨字段和范围约束全部由Rust强校验**：非法参数不产生任何业务副作用，返回`isError: true`并指出具体字段路径及对应的`action=help`调用方式。

### 2.5 状态机按需注入（Just-in-Time）

Agent不需要在会话第0轮记住所有边缘场景的补丁，只需在**真正进入对应状态时**从工具返回值拿到精准指令：

| 原常驻内容 | 新承载位置 | 触发时机 |
| --- | --- | --- |
| DM 1.21.1建房完整指引（单人世界、不开LAN、`/rdi host create`、存档分离与区块警告） | `host_query(action="creation_options")`返回值 | 目标版本判定为DM时 |
| 传统1.20.1建房必填项、模板要求、`player_get`核验与提交前确认 | `host_query(action="creation_options")`返回值 | 目标版本判定为传统1.20.1时 |
| 新包20个`categories`枚举表与简介要求 | `create`/`get`缺失表单提示 + `help(topic="edit.form")` | 仅新建整合包需要填表时 |
| `loading_configs`启动动画排查边界 | `modpack_upload_draft_query(action="analyze")`返回值 | 仅检出`loading_configs`候选时 |
| `C$$_`与`client-overrides/mods/`内嵌JAR搬运规则（保留工作区`EMBEDDED_SIDE_HINT`意图） | `analyze`含`embedded: true`行时的返回值 + `edit(mod_sides)`针对内嵌JAR失败时的错误提示 + `help(topic="edit.mod_sides")` | 仅存在内嵌JAR且需调侧时 |
| 卡死→`diagnose(thread_dump=true)`→`task_cancel`等终态→`test(diagnostics="exceptions")`→两次无效止损 | `task_get`在卡顿/失败时返回的`next_action`与诊断提示 + `help(topic="test")` | 仅测试异常或疑似卡顿时 |

---

## 3. 目标工具清单、Token预算与双向映射

### 3.1 总体与分组Token对比

> 统一比较`{"tools":[…]}`的紧凑UTF-8 JSON（键排序、无空白）及`instructions`原文。基线取自改造前的`initialize`与`tools/list`。改造后核对两版工具定义及说明一致，只计一次共享内容，单独记录各版完整协议响应大小。清单目标按原草案字节数估算，说明用`o200k_base`离线计数。

| 业务域 | 工具数变化 | 改造前字节（估算tok） | 改造后字节（估算tok） | 降幅 |
| --- | :---: | ---: | ---: | ---: |
| 上传草稿与诊断 | 10 → 5 | 16,077 B (~3,702) | 3,556 B (~819) | **-77.9%** |
| Mod目录与JAR检查 | 5 → 2 | 12,235 B (~2,817) | 2,806 B (~646) | **-77.1%** |
| 整合包与发布维护 | 13 → 6 | 8,518 B (~1,961) | 3,293 B (~758) | **-61.3%** |
| 玩家与房间 | 11 → 6 | 6,116 B (~1,408) | 3,478 B (~801) | **-43.1%** |
| 游戏会话与代理 | 5 → 5 | 2,481 B (~571) | 1,655 B (~381) | **-33.3%** |
| 系统与任务 | 4 → 4 | 1,467 B (~338) | 1,361 B (~313) | **-7.2%** |
| 像素画创作（保留结构，仅补`annotations`） | 3 → 3 | 4,508 B (~1,038) | 4,646 B (~1,070) | +3.1% |
| **`tools/list`总计** | **51 → 31** | **51,336 B (11,821)** | **20,729 B (~4,773)** | **-59.6%** |
| **说明原文（`instructions`）** | — | **2,088 B (445)** | **862 B (174)** | **-60.9%** |
| **清单与说明的Token预算** | **51 → 31** | **53,424 B (12,266)** | **21,591 B (~4,947)** | **-59.7%** |

### 3.2 51个公开操作迁移到31个工具的对照表

> `RO` = `{"readOnlyHint":true,"idempotentHint":true}`；`WriteSafe` = `{"destructiveHint":false}`；`Destructive` = `{"destructiveHint":true}`。
> 如果入口可覆盖、撤销、取消或代理其他操作，按风险最高的动作标记`Destructive`。这项提示不授予操作权限。
> 表中原工具名用于核对业务覆盖范围。已合并的名称不能作为`tools/call`入口。原隐藏下载入口`modpack_upload_draft_mod_download`也退出MCP调度，保留预检和测试所需的内部下载能力。

| # | 两版共用的工具名 | Annotations | `action`对应的原操作（迁移对照） | 顶层参数（不含`action`/`topic`） | 使用`args` |
| :-: | --- | --- | --- | --- | :-: |
| 1 | `launcher_status_get` | `RO` | `launcher_status_get` | 无 | 否 |
| 2 | `task_list` | `RO` | `task_list` | 无 | 否 |
| 3 | `task_get` | `RO` | `task_get` | `id`, `after_event`, `wait_seconds` | 否 |
| 4 | `task_cancel` | `Destructive` | `task_cancel` | `id` | 否 |
| 5 | `player_get` | `RO` | `player_get` | `qq` | 否 |
| 6 | `host_query` | `RO` | `list`→`host_list`<br>`get`→`host_get`<br>`creation_options`→`host_creation_options_get`<br>`member_list`→`host_member_list` | `host_id`, `modpack_id`, `version`, `rule_query` | 否 |
| 7 | `host_manage` | `Destructive` | `rename`→`host_rename`<br>`member_add`→`host_member_add`<br>`member_remove`→`host_member_remove` | `host_id`, `name`, `qq`, `player_id` | 否 |
| 8 | `host_create` | `WriteSafe` | `host_create` | 保留原11字段（去Mongo正则、精简描述） | 否 |
| 9 | `host_play` | `WriteSafe` | `host_play` | `host_id`, `allow_duplicate` | 否 |
| 10 | `host_modpack_install` | `Destructive` | `host_modpack_install` | `host_id`, `from_version`, `migrate_user_data`, `copy_saves`, `remove_old_version`, `include_extras` | 否 |
| 11 | `game_log_get` | `RO` | `game_log_get` | `session`, `tail` | 否 |
| 12 | `game_stop` | `Destructive` | `game_stop` | `session`, `force` | 否 |
| 13 | `game_restart` | `Destructive` | `game_restart` | `session` | 否 |
| 14 | `game_tool_list` | `RO` | `game_tool_list` | `session` | 否 |
| 15 | `game_tool_call` | `Destructive` | `game_tool_call` | `tool`, `arguments`, `session` | 否 |
| 16 | `modpack_query` | `RO` | `search`→`modpack_search`<br>`version_list`→`modpack_version_list`<br>`installed_list`→`modpack_installed_list`<br>`uploadable_list`→`modpack_uploadable_list`<br>`version_mod_list`→`modpack_version_mod_list` | `modpack_id`, `version`, `query`, `minecraft`, `loader`, `side`, `offset` | 否 |
| 17 | `modpack_install` | `WriteSafe` | `modpack_install` | `modpack_id`, `version`, `include_extras` | 否 |
| 18 | `modpack_play` | `WriteSafe` | `modpack_play` | `modpack_id`, `version`, `allow_duplicate` | 否 |
| 19 | `modpack_release_manage` | `Destructive` | `edit_info`→`modpack_edit`<br>`add_mods`→`modpack_version_mod_add`<br>`edit_mods`→`modpack_version_mod_edit`<br>`rebuild`→`modpack_version_rebuild` | `modpack_id`, `version`, `args`（`topic`枚举：`edit_info`\|`add_mods`\|`edit_mods`\|`rebuild`） | **是** |
| 20 | `modpack_version_mod_delete` | `Destructive` | `modpack_version_mod_delete` | `modpack_id`, `version`, `mods` | 否 |
| 21 | `modpack_version_delete` | `Destructive` | `modpack_version_delete` | `modpack_id`, `version` | 否 |
| 22 | `mod_catalog_query` | `RO` | `search`→`mod_search`<br>`get`→`mod_get`<br>`resolve_dependencies`→`mod_dependency_resolve` | `query`, `platform`, `project_id`, `slug`, `view`, `minecraft`, `loader`, `sort`, `channel`, `version`, `description_offset`, `mods`, `cursor`, `limit` | 否 |
| 23 | `mod_jar_inspect` | `RO` | `file`→`mod_file_inspect`<br>`bytecode`→`bytecode_inspect` | `jar_path`, `platform`, `project_id`, `file_id`, `sha1`, `view`, `query`, `resource_id`, `kind`, `section`, `path`, `class_name`, `method`, `minecraft`, `loader`, `cursor`, `limit` | 否 |
| 24 | `modpack_upload_draft_query` | `RO` | `list`→`modpack_upload_draft_list`<br>`get`→`modpack_upload_draft_get`<br>`analyze`→`modpack_upload_draft_analyze`<br>`diagnose`→`modpack_upload_test_diagnose` | `draft_id`, `mods`, `view`, `check`, `severity`, `detail`, `target`, `thread_dump`, `log_lines`, `query`, `limit`, `offset` | 否 |
| 25 | `modpack_upload_draft_manage` | `Destructive` | `create`→`modpack_upload_draft_create`<br>`edit`→`modpack_upload_draft_edit`<br>`refresh`→重建预检<br>`test`→`modpack_upload_draft_test` | `draft_id`, `path`, `target`, `reviewed_risks`, `reuse_server`, `diagnostics`, `args`（`topic`枚举：`create`\|`edit`\|`edit.form`\|`edit.mod_changes`\|`edit.mod_sides`\|`refresh`\|`test`） | **是** |
| 26 | `modpack_upload_draft_exec` | `Destructive` | `modpack_upload_draft_exec` | `draft_id`, `command`, `read_only` | 否 |
| 27 | `modpack_upload_draft_submit` | `Destructive` | `modpack_upload_draft_submit` | `draft_id` | 否 |
| 28 | `modpack_upload_draft_discard` | `Destructive` | `modpack_upload_draft_discard` | `draft_id` | 否 |
| 29 | `pixel_project_manage` | `Destructive` | `pixel_project_manage` | 保持不变 | 否 |
| 30 | `pixel_canvas_edit` | `Destructive` | `pixel_canvas_edit` | 保持不变 | 否 |
| 31 | `pixel_image_inspect` | `RO` | `pixel_image_inspect` | 保持不变 | 否 |

### 3.3 两版共用的`instructions`（862 B / 174 tok）

`2026-07-28`通过`server/discover`返回说明，`2025-11-25`通过`initialize`返回相同文本。`launcher_status_get`是建议的首个工具。新版客户端可以直接调用其他工具，建房、发布和删除等操作的关键提醒还须放在对应的工具描述中。

```text
Tools of the RDI Minecraft launcher. Talk to the player in Chinese using 房间 (host), 整合包 (modpack) and 游戏 (game). Call launcher_status_get first. mod_catalog_query, mod_jar_inspect and standalone pixel_* tools need no sign-in; other tools use the signed-in account. For host creation, check host_query(action=creation_options) first and follow its returned DM or traditional host guide; never run /rdi host create for the player or fall back to a traditional host. For uploads, keep edits in the active draft and preserve the source export and shared cache. Ask for explicit player approval before large downloads, duplicate game launches, stopping/restarting games, migrating/recycling versions, host/member mutations, publishing or deleting versions. Follow task_get with after_event for async tasks and verify final state before claiming success.
```

---

## 4. Rust架构设计（`client/launcher/src/mcp/`）

将协议差异集中在请求解析和响应封装。两个版本通过同一个调度层生成清单、帮助、参数校验规则与`next_action`，共用业务执行、权限检查和结果渲染。

### 4.1 新增/核心模块职责

| 模块 | 职责 |
| --- | --- |
| `mcp/server.rs` | 保留本机监听、Host、Origin、路径、请求方法、媒体类型和大小限制。将协议头与请求体一起交给协议层，按处理结果返回对应的HTTP状态和JSON-RPC响应。 |
| `mcp/protocol.rs` | 识别本次请求的协议版本，分别处理新版发现、上一版握手、协议校验和响应封装。共用服务器信息、工具能力和说明文本。 |
| `mcp/mod.rs` | 分派各版本专属方法。两版的`tools/list`、`tools/call`通过协议校验后进入相同的工具层。 |
| `mcp/agent.rs` | 新版从逐请求元数据识别Agent，上一版从握手的`clientInfo`识别。缺少信息时使用本次HTTP User-Agent。保留空闲超时，标题栏记录不参与协议分流或授权。 |
| `mcp/dispatch.rs`（新增） | 从同一份定义生成31个工具的清单和调用白名单。按`action → InternalOp`映射，校验字段、类型、值域及互斥规则，产出`ResolvedCall`。由`public_call(op, internal_args)`生成下一步调用、翻页和纠错提示。 |
| `mcp/help.rs`（新增） | 承载8个聚合入口的离线`action=help`文档（无`topic`返回一行一项的紧凑索引；指定`topic`仅返回该动作的必填/可选字段、默认值、互斥规则、风险提示和1个可直接执行的JSON示例）。零登录、零草稿、零网络依赖，绝不触发业务副作用。 |
| `mcp/tools.rs` | 瘦身为入口编排：`list()`直接输出`dispatch::public_tools()`；`call()`先经`dispatch::resolve()`得到`Help(text)`或`ResolvedCall`，分别走`help`直接返回或`run_op()`执行；`response()`与`failed()`均接收`internal_op`与`normalized_args`（彻底解决聚合后`render`、PNG、目录错误、`host_create`判定和`game_tool_call`直通问题）。 |

### 4.2 两版协议共用`POST /mcp`

沿用本机Streamable HTTP和JSON-RPC 2.0。按[版本兼容规则](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)在同一端点并行服务两个版本。每次POST只接收一条消息，按当前请求判定版本，不能用全局开关、上一次握手或标题栏显示的Agent决定。两版都不要求`Mcp-Session-Id`，草稿、任务和游戏会话继续使用各自的业务ID。

#### 分流与校验

1. **先识别新版请求**。`MCP-Protocol-Version: 2026-07-28`、新版专属的`params._meta`版本或能力字段、`server/discover`均指向新版处理。校验版本、协议头和请求体，冲突或缺失时直接报错。禁止捕获校验错误后改走上一版。
2. **上一版保留初始化**。普通`initialize`走[2025-11-25生命周期](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)，允许首次握手不带版本头。握手只协商`2025-11-25`。若客户端提议其他旧版本，服务端返回自己支持的`2025-11-25`供客户端判断，后续请求不接受更早的版本号。
3. **上一版后续请求**按[2025-11-25 HTTP规范](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)携带`MCP-Protocol-Version: 2025-11-25`。不要求新版方法头、工具名头或逐请求能力。一般的`_meta`字段（如`progressToken`）不能单独作为新版标志。
4. **未明确版本的工具请求直接拒绝**。缺少版本头、版本不支持或两版信号冲突时不执行业务操作。请求ID只接受字符串或整数，缺少ID的通知和ID为`null`的无效请求都不得触发工具调用。任何失败均不得自动重发写操作。

#### 新版请求要求

- `params._meta`必须提供`io.modelcontextprotocol/protocolVersion`和`io.modelcontextprotocol/clientCapabilities`。能力可以为空对象。`io.modelcontextprotocol/clientInfo`可选，仅用于展示和诊断。协议字段不进入`params.arguments`。[请求与元数据规范](https://modelcontextprotocol.io/specification/2026-07-28/basic)
- `MCP-Protocol-Version`须与请求体版本一致，`Mcp-Method`须与`method`一致。`tools/call`还要求`Mcp-Name`解码后与`params.name`一致。先完成校验，再查询共用工具白名单。[Streamable HTTP规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)

#### 方法与响应

| 项目 | `2026-07-28` | `2025-11-25` |
| --- | --- | --- |
| 发现或握手 | 服务端实现[`server/discover`](https://modelcontextprotocol.io/specification/2026-07-28/server/discover)，`supportedVersions`按顺序列出`2026-07-28`与`2025-11-25`。客户端可直接列出或调用工具。 | `initialize`返回`protocolVersion: "2025-11-25"`、`serverInfo`、`capabilities`、`instructions`。收到`notifications/initialized`返回HTTP 202空响应，保留`ping`。 |
| 工具能力 | 发现结果声明`capabilities.tools.listChanged = false`，携带第3.3节说明。 | 握手返回相同的工具能力和说明。 |
| 最终结果 | `result`带`resultType: "complete"`和`_meta["io.modelcontextprotocol/serverInfo"]`。 | 使用上一版响应结构，不附加新版结果标签或服务端元数据。 |
| 清单缓存 | 发现和清单按[缓存规范](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching)提供`ttlMs`和`cacheScope`，初值建议300000毫秒及`private`。 | `tools/list`只返回工具清单，不附加新版缓存字段。 |

两版均以启动器版本标识`rdi-launcher`。`tools/list`按固定顺序返回同一组31个工具，不包含账号状态、私有草稿或游戏内动态工具。`tools/call`共用短文本、表格、YAML和PNG渲染，转发游戏工具时保留内容与`isError`。返回`task_id`表示已交接任务，最终业务状态由`task_get`核验。

#### 协议错误与业务错误

| 触发条件（其余字段合法） | HTTP | 处理 |
| --- | --- | --- |
| 新版缺少必需协议头、头格式非法或头与正文冲突 | 400 | `-32020 HeaderMismatch` |
| 新版请求头与正文版本一致，但版本不受支持 | 400 | `-32022 UnsupportedProtocolVersion`，`error.data.requested`回显请求版本，`error.data.supported`与发现结果的两个版本一致 |
| 新版缺少必填元数据 | 400 | `-32602 Invalid params` |
| 新版操作确实需要客户端未声明的能力 | 400 | `-32021 MissingRequiredClientCapability`，`error.data.requiredCapabilities`列出缺少的能力 |
| 新版请求封装合法，但RPC方法未知 | 404 | `-32601 Method not found` |
| 上一版握手后的请求使用更早的版本头 | 400 | 拒绝，不启动任务或调用工具 |
| 任一版工具名未知或已停用、`tools/call`参数结构非法 | 400 | JSON-RPC `-32602 Invalid params`，可提示刷新`tools/list` |
| 任一版已知工具的参数值、业务权限或执行失败 | 200 | 工具结果含`isError: true`和纠错提示，按对应版本封装 |

协议错误返回JSON-RPC `error`，保留可读取的请求ID。工具执行错误保留模型可见的文本和错误标记。[新版工具错误规范](https://modelcontextprotocol.io/specification/2026-07-28/server/tools#error-handling)与[上一版工具错误规范](https://modelcontextprotocol.io/specification/2025-11-25/server/tools#error-handling)均区分这两类错误。

### 4.3 工具参数解析与业务调度

```text
tools/call(name, arguments)
  │
  ├─ arguments 省略时使用空对象，显式传 null 或其他非对象 ──► JSON-RPC Protocol Error (-32602 INVALID_PARAMS)
  ├─ name 不在31个公开工具名中 ──► JSON-RPC Protocol Error (-32602 INVALID_PARAMS)
  │
  ├─ 命中聚合入口且 action == "help"
  │     ├─ 校验仅含 action / topic（拒绝对其他业务字段静默忽略）
  │     ├─ 无效 topic ──► isError: true + 可选 topic 列表
  │     └─ 有效 ──► isError: false + help 文本（不鉴权、不触网、无副作用）
  │
  └─ 命中公开工具的业务操作
        ├─ 1. 严格校验 action 合法性、顶层未知键、跨动作字段（如 list 带 draft_id）、args 类型及重复键
        │     └─ 失败 ──► isError: true + 精确字段路径 + 建议调用的 help 示例（零副作用）
        ├─ 2. 规范化参数为内部业务函数预期格式：
        │     例：modpack_query(action="search", query="abc", minecraft="1.20.1")
        │         ─► InternalOp::ModpackSearch + {"keyword":"abc","mc_version":"1.20.1"}
        │     例：modpack_upload_draft_manage(action="edit", draft_id="d1", args={"version":"1.0.1"})
        │         ─► InternalOp::DraftEdit + {"draft_id":"d1","version":"1.0.1"}
        ├─ 3. 调用既有业务函数（复用原内部详细校验、鉴权、原子性与脱敏逻辑）
        └─ 4. render / response / failed 全部以 internal_op + normalized_args 工作，
              所有输出的 next_action、分页续查和错误引导统一渲染为新公开调用格式
```

### 4.4 工具名称一次性迁移

两版协议的`tools/call`只接受`tools/list`中列出的名称。删除28个已合并名称及原隐藏下载入口的外部路由，不建别名表。`InternalOp`和历史名称仅用于内部实现、迁移对照及测试，禁止通过字符串直接调用内部操作。

例如，两版客户端都应使用`modpack_query(action="search", query="abc", minecraft="1.20.1")`。缓存旧清单的客户端调用`modpack_search`时收到`-32602`，提示刷新`tools/list`，不会执行搜索。调用`modpack_query`时误传`keyword`则按参数错误返回`isError: true`。帮助、分页、`next_action`和玩家复制的引导文本全部使用新名称。

---

## 5. 分阶段实施计划与文件变更清单

### Phase 0：锁定基线与保护工作区改动

1. 检查并保留当前工作区`client/launcher/src/mcp/{preflight.rs, tools.rs, tests.rs}`中的未提交改动意图：
   - 保留`preflight.rs::EMBEDDED_SIDE_HINT`在`preflight::describe`检出`embedded == true`时的按需输出及对应单测；
   - 将`tools.rs::list()`中静态拼接到`analyze`/`edit`描述里的`EMBEDDED_SIDE_HINT`迁移到`help(topic="edit.mod_sides")`及`mod_sides`针对内嵌JAR失败时的报错提示中，同步更新`mcp/tests.rs`断言（从检查长description改为检查按需输出与`help`文本）。
2. 用现有`mcp/tests.rs`的`Live`链路记录`2025-11-25`握手、原51个公开工具的`tools/list`及代表性操作结果，作为协议和业务回归基线。单独记录原隐藏下载入口。

### Phase 1A 在同一端点支持两个协议版本

1. 在`client/launcher/src/mcp/{server,protocol,mod,agent}.rs`落实第4.2节。保留`2025-11-25`握手并增加新版发现，移除更早版本。先用现有工具分别验证两条请求路径，再调整共用工具分组。
2. 为`mcp/tests.rs`的`Live`增加两版请求构造与响应断言。将现有`2025-06-18`、`2025-03-26`正常流程测试迁至受支持的协议，覆盖`mcp/mod_dependency_tests.rs`等直接构造请求的用例。正常请求的`Accept`同时列出`application/json`与`text/event-stream`。
3. 更新`mcp/mod.rs`中的连接提示和`src/plaza/upload_guide.rs`中的接入说明。两版使用同一地址。提示已有配置刷新工具清单，手写调用按第3.2节迁移。
4. 在本地交错发送两版请求，验证上一版握手不影响新版直接调用。覆盖缺少ID的写调用、版本头冲突、较早协议请求及第4.2节错误表。确认失败请求未创建任务、修改草稿或发出业务请求。

### Phase 1B 搭建核心调度、校验与帮助基础设施

- **新增**：`client/launcher/src/mcp/dispatch.rs`、`client/launcher/src/mcp/help.rs`
- **修改**：`client/launcher/src/mcp/mod.rs`（注册模块）、`client/launcher/src/mcp/tools.rs`（接通`list`/`call`/`run_op`/`response`/`failed`，输出`annotations`）
- 调度层只注册第3.2节列出的工具。每组迁移时同步删除原名称路由，更新内部调用与测试，不保留通过旧名称执行的分支。
- **验证**：`dispatch`单元测试覆盖双向映射唯一性、调用白名单与公开清单一致、未知工具/非对象协议错误、跨动作字段/重复键/非法`topic`拒绝且零副作用。

### Phase 2：迁移上传草稿与诊断族（收益最大：-77.9%）

- **公开入口**：`modpack_upload_draft_query`、`modpack_upload_draft_manage`、`modpack_upload_draft_exec`、`modpack_upload_draft_submit`、`modpack_upload_draft_discard`
- **重点变更文件**：
  - `client/launcher/src/mcp/dispatch.rs`、`mcp/help.rs`（实现`create`/`edit`/`edit.form`/`edit.mod_changes`/`edit.mod_sides`/`refresh`/`test`及`query`全主题帮助，内含20项`categories`与内嵌JAR处理规范）
  - `client/launcher/src/mcp/tools.rs`（保留`upload_modpack_edit`等内部详细校验逻辑，清理`DRAFT_EDIT_RULE`静态拼接，移除隐藏下载工具的注册和调用分支，保留底层下载逻辑）
  - `client/launcher/src/mcp/preflight.rs`（续查提示改为`modpack_upload_draft_query action=analyze ...`，仅在检出`loading_configs`或`embedded`时按需输出对应指引）
  - `client/launcher/src/mcp/render.rs`（更新`UPLOAD_FLOW`与所有草稿结果文本中的工具名/参数为新格式，仅在新建包缺表单时提示20分类或`help(topic="edit.form")`）
  - `client/launcher/src/upload/test_feedback.rs`（`next_action`统一生成公开调用格式，例如`tool: "modpack_upload_draft_query", arguments: {"action":"diagnose","draft_id":...,"target":...,"thread_dump":true}`及`tool: "modpack_upload_draft_manage", arguments: {"action":"test","draft_id":...,"diagnostics":"exceptions"}`）
  - `client/launcher/src/upload/{drafts.rs, analyze.rs, submit.rs, tester.rs, mod.rs}`（逐一核查并更新可见提示/错误中的旧工具名）
  - `client/launcher/src/plaza/upload_guide.rs`（更新玩家复制给AI的上传引导文案与单元测试，指向`modpack_upload_draft_query`/`modpack_upload_draft_manage`）
  - `client/launcher/src/mcp/draft_mods.rs`（更新错误信息中对旧编辑工具的引用，并在`mod_sides`无法定位内嵌JAR时附带`EMBEDDED_SIDE_HINT`）
- **验证**：扩展`upload/feedback_tests.rs::poll_and_diagnose_stall_using_only_public_mcp_text`，确保只读可见文本即可完成完整上传、分析、编辑、卡死诊断、JFR重试、授权提交与核验。

### Phase 3：迁移Mod目录与JAR检查族（第二大收益：-77.1%）

- **公开入口**：`mod_catalog_query`、`mod_jar_inspect`
- **重点变更文件**：
  - `client/launcher/src/mcp/dispatch.rs`、`mcp/help.rs`（输出零`allOf`/`oneOf`/`if`/`then`的扁平Schema；`loader`改为`enum`，服务端保持大小写不敏感；移除`mod_search`公开Schema中的legacy分支）
  - `client/launcher/src/mcp/mod_catalog.rs`、`mcp/mod_get.rs`、`mcp/mod_dependency.rs`、`mcp/inspect.rs`（保留内部严格校验与原有游标/截断/来源失败语义；将错误/续查提示中的旧工具名替换为新公开格式）
  - `client/launcher/src/mcp/render/catalog.rs`、`mcp/prose.rs`（更新续查示例和详情指引）
- **验证**：扩展`mcp/mod_dependency_tests.rs::http_discovery_to_dependency_pages_uses_only_visible_text`，覆盖匿名搜索→详情→依赖翻页→离线/缓存JAR资源与字节码检查。验证两版均拒绝`mod_search`等已合并名称。

### Phase 4：迁移整合包查询与已发布版本维护族（-61.3%）

- **公开入口**：`modpack_query`、`modpack_install`、`modpack_play`、`modpack_release_manage`、`modpack_version_mod_delete`、`modpack_version_delete`
- **重点变更文件**：
  - `client/launcher/src/mcp/dispatch.rs`、`mcp/help.rs`（实现`modpack_query`中`query`/`minecraft`→内部`keyword`/`mc_version`的规范化映射；实现`modpack_release_manage`的`args`拆包与4主题帮助；去掉Schema中24位Mongo正则限制，保留服务端目标校验）
  - `client/launcher/src/mcp/modpack_query.rs`、`mcp/modpack_play.rs`、`mcp/versions.rs`、`mcp/render.rs`（更新结果中引用的下一步工具名，如`modpack_query(action="version_mod_list")`）
  - `client/launcher/src/plaza/edit.rs`（核查并同步工具名引用）
- **验证**：更新并扩展`mcp/versions_tests.rs`与`mcp/render_tests.rs`。

### Phase 5：迁移房间与玩家族、瘦身游戏/任务/像素描述与全局引导

- **公开入口**：`host_query`、`host_manage`、`host_create`、`host_play`、`host_modpack_install`、`player_get`、`game_*`、`task_*`、`launcher_status_get`、`pixel_*`
- **重点变更文件**：
  - `client/launcher/src/mcp/host_creation.rs`（**关键状态机下沉**：确认`creation_options`针对DM 1.21.1完整返回单人世界、不开LAN、玩家亲输`/rdi host create`、存档分离/未同步区块警告与`host_query(action="list")`核验指引；针对传统1.20.1完整返回表单选项、必填模板、`player_get`核验与提交前确认要求；保留DM拒绝走`host_create`的`not_created`错误标记）
  - `client/launcher/src/mcp/hosts.rs`、`mcp/host_members.rs`（保留内部字段校验与成员权限检查，更新可见提示中旧工具名）
  - `client/launcher/src/mcp/pixel/schema.rs`、`mcp/dispatch.rs`（为3个`pixel_*`补齐`annotations`，检查无重复输出）
  - `client/launcher/src/mcp/protocol.rs`（让`server/discover`和`initialize`共用第3.3节说明，复核跳过发现时各工具的授权提醒）
  - `client/launcher/src/mcp/mod.rs`、`src/app.rs`、`src/shell.rs`（核查连接提示、标题栏或快捷键文案中是否存在旧工具名引用）

### Phase 6：端到端协议验证、Token实测对比与回归收尾

- 更新所有涉及旧工具清单断言的测试：`mcp/tests.rs`、`mcp/render_tests.rs`、`mcp/mod_search_tests.rs`、`mcp/mod_get_tests.rs`、`mcp/mod_dependency_tests.rs`、`mcp/inspect_tests.rs`、`mcp/versions_tests.rs`、`upload/feedback_tests.rs`、`upload/drafts_tests.rs`、`upload/archive_tests.rs`。
- 协议和工具测试按以下范围执行。
  1. 分别跑`2026-07-28`的`server/discover → tools/list → tools/call`和`2025-11-25`的`initialize → notifications/initialized → tools/list → tools/call`。单测新版跳过发现、上一版`ping`、跨连接凭业务ID续查及两版交错调用。
  2. 对比两版的`tools`数组和`instructions`原文，要求顺序、名称、描述、Schema、`annotations`和帮助相同。断言31个公开工具，无`allOf`、`oneOf`、`anyOf`、`not`、`if`、`then`和`dependentRequired`。逐项解析帮助示例并通过公开Schema和`dispatch`校验。
  3. 用改造前51个公开名称减去新清单，得到28个已合并名称。两版各逐一调用这些名称及原隐藏下载入口，断言`-32602`且业务执行次数为零。新版负例的`Mcp-Name`与正文保持一致，另测不一致时在调度前返回`-32020`。
  4. 在独立且等价的初始状态下，通过两版各执行代表性读写、业务失败和截图调用。核对业务结果、`isError`、PNG和状态变化，确认每个有效写请求只执行一次。完整流程只依赖Agent可见的结果推进。
  5. 使用支持对应版本的客户端连接本地启动器，分别记录客户端名称、版本与实际使用的协议。单独报告HTTP黑盒测试和真实客户端互操作结果。
- 分别导出新版发现、上一版初始化和两版清单响应，按第3.1节用`o200k_base`复算工具清单和说明。至少测1个常见短流程（搜包→查建房选项或进房）与1个复杂流程（草稿→分析→编辑→测试→诊断→提交），注明协议版本、是否调用发现、总轮次、帮助次数、错误重试次数和实际可观察的模型输入量。

---

## 6. 必须保留的产品、安全与V2共存约束

1. **上传草稿保护**：始终在原草稿修改，保护源导出包及共享缓存；保留目标切换互斥、表单/Mod/侧别/服务端包/`undo`单次单操作互斥、内容或侧别变更后使已通过测试失效、Bashkit默认`read_only=true`与非零退出回滚、发布失败后保留草稿且已发布仅重试本地安装、以及发布后分别核验广场版本与本地安装。
2. **Modpack V2并行隔离**：遵循[modpack2-postgres-design.md](modpack2-postgres-design.md)规则——新建仅MC 1.21.1 NeoForge走V2（仅DM、单人世界加载测试），已有包按来源和原生ID走原系统，V1与V2查重/匹配/提交复核/重试严格隔离不跨系统兜底；本次不对外宣称未实现的V2能力，不改DDL。
3. **房间与游戏安全**：大下载、个人数据迁移、回收旧版、多开、停游戏/重启、成员增删改名前均需玩家明确授权；DM房间严禁代输`/rdi host create`或回退传统房间，须核验创建结果后再报告成功；游戏内工具按会话动态获取，PNG截图与`isError`原样保留。
4. **匿名能力与数据边界**：`mod_catalog_query`、`mod_jar_inspect`和独立`pixel_*`保持未登录可用，私有草稿与私有工程严格鉴权；外部平台文本与JAR内容一律按不可信数据处理；保持游标与原过滤条件绑定及像素编辑的`revision`并发校验。

---

## 7. 验证命令与验收回报清单

### 7.1 测试命令（在`client/launcher/`下通过Windows Cargo运行）

```bash
pwsh.exe -NoProfile -Command 'cargo test --locked --bin start -- mcp:: upload:: catalog:: mod_inspect:: upload_guide::'
pwsh.exe -NoProfile -Command 'cargo test --locked --bin start'
```

*(若实施过程中触及任何Slint界面文件，额外按`client/launcher/AGENTS.md`用`cargo preview-run`与`slint-ui` MCP验收。所有写入类测试仅使用本地Master或测试替身，绝不访问生产环境。)*

### 7.2 验收检查项

以下结果基于Windows启动器回环服务及本地测试替身。SDK均已实测，未用真实玩家账号发布或在第三方桌面Agent中执行任务。上传样本覆盖到未就绪草稿的提交拒绝，诊断重试、归档与发布后恢复分项验证。

- [x] 51个原公开操作均有唯一的新调用方式。两版的调用白名单均等于31个公开工具名，28个已合并名称和原隐藏下载入口全部返回`-32602`且无业务副作用。
- [x] 对外31个工具Schema无复杂条件逻辑，全部标清`annotations`，每个`help`示例均可通过公开Schema构造并通过校验。
- [x] 缺失/未知`action`、无效`topic`、错类型、未知键、顶层与`args`重复键、跨动作字段及未授权调用均零副作用并返回可纠错短提示。
- [x] `server/discover`只公布`2026-07-28`和`2025-11-25`。新版发现、跳过发现直接调用、上一版握手、初始化通知及`ping`均通过。两版的工具定义、说明和业务结果一致。
- [x] 新版最终结果含`resultType`，发现和清单含缓存提示。上一版保持原有协议结构。更早的版本头、未知版本、缺失新版必填元数据及协议头冲突均被拒绝，无降级或写操作重放。
- [x] 两版协议黑盒测试通过。业务流程覆盖上传和卡死诊断重试、匿名Mod查询和依赖翻页、JAR检查、房间和成员权限、DM禁代建、安装、启动、日志、截图、像素编辑和审查。
- [x] 分别记录两版真实客户端互操作结果，确认连接提示、Agent识别和跳过发现时的操作提醒。
- [x] 产出改造前后对比报告：公开工具数、清单字节、`instructions`与`tools/list`实测Token、短流程与复杂流程的调用次数/`help`次数/错误重试/总文本Token，明确区分离线估算、协议测试与真实Agent任务结果。

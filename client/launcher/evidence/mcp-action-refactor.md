# 启动器MCP双协议验收

2026-12-25，Windows启动器6.10.1测试构建，HTTP服务使用隔离目录、模拟登录、模拟Master和模拟游戏。协议测试固定返回启动器版本9.9.9。范围见[重构计划](../../../plans/launcher-mcp-action-refactor.md)。

## 兼容范围

两个版本共用`POST /mcp`，清单和说明相同。旧客户端升级后需刷新工具清单。原51个名称中保留23个，另28个操作分配到8个聚合工具。两版各自调用全部28个已合并名称及隐藏下载入口，均得到HTTP 400和JSON-RPC `-32602`。

| 客户端 | 实际协议 | 回环验证 |
| --- | --- | --- |
| TypeScript `@modelcontextprotocol/sdk` 1.32.3 | 2025-11-25 | 初始化、初始化通知、ping、清单、状态、建房查询帮助 |
| TypeScript `@modelcontextprotocol/client` 2.6.0 | 2026-07-28 | 自动协商、发现、清单、状态、建房查询帮助 |

Node 24.9.0。实测第二个SDK默认配置走上一版握手，启用`versionNegotiation.mode = "auto"`后才使用新版。测试记录每次POST的版本头，避免把客户端包版本当成实际协议。两者各拿到相同的31个名称。未连接第三方桌面Agent，也未测模型自动选工具的成功率。

HTTP测试独立覆盖跳过发现、交错请求、错误头、未知版本、无效ID、通知、业务错误、PNG、匿名帮助、草稿鉴权和修改次数。用32个帮助主题的示例核对Schema、动作分派和参数往返。另用临时SDK脚本逐版取回全部32个示例，通过Ajv的JSON Schema 2020-12校验，关闭格式检查。取消任务、修改已发布内容、操作草稿、游戏代理和像素写入按可修改已有状态标记。草稿查询只读取预检报告，显式刷新走`modpack_upload_draft_manage(action="refresh")`。

## 清单与说明

采用tiktoken 0.14.0的`o200k_base`。按UTF-8原文计算说明，清单以`{"tools":[...]}`按键排序、无额外空白、非ASCII字符原样序列化。两项分别计数后求和。改造前从原服务导出的清单与计划基线相符。

| 内容 | 改造前字节 | 改造前Token | 改造后字节 | 改造后Token |
| --- | ---: | ---: | ---: | ---: |
| 工具清单 | 51,336 | 11,821 | 18,655 | 4,450 |
| 说明 | 2,088 | 445 | 862 | 174 |
| 合计 | 53,424 | 12,266 | 19,517 | 4,624 |

清单与说明合计减少7,642个Token，降幅62.3%。

完整JSON-RPC响应另计，包含请求ID和协议元数据，不含HTTP头。

| 响应 | 字节 | Token |
| --- | ---: | ---: |
| 新版发现 | 1,263 | 282 |
| 新版清单 | 18,942 | 4,526 |
| 上一版初始化 | 1,148 | 251 |
| 上一版清单 | 18,691 | 4,464 |

## 工作流采样

在新版协议下直接调用，跳过发现和清单。按顺序累计各轮返回的文本块。另列工具名及参数的紧凑JSON，便于估算调用开销。未计聊天模板、历史重发、模型推理或缓存。草稿ID随运行变化，复测时Token数会略有浮动。

| 本地测试流程 | 工具调用 | 其中帮助 | 错误重试 | 返回文本Token | 调用参数含名称Token |
| --- | ---: | ---: | ---: | ---: | ---: |
| 搜包和建房选项 | 3 | 0 | 0 | 243 | 77 |
| 草稿到提交校验 | 8 | 1 | 0 | 948 | 245 |

短流程经过状态、搜包和DM建房选项。复杂流程经过状态、草稿列表、已有预检、表单帮助、编辑版本、测试、诊断和提交校验。该样本故意保留高风险提示与未完成表单，测试返回`review`，诊断显示未启动，提交被拒绝一次。未启动Minecraft、未实际上传或发布。卡死诊断到取消和重试由独立测试模拟。

## 验证记录与复现

- Windows专项测试314项通过，18项忽略。改造前同一筛选条件下308项通过，17项忽略。
- Windows启动器全量测试846项通过，33项忽略。需提供SDK脚本的互操作测试另行运行并通过。
- macOS arm64和Linux x86_64通过cargo-zigbuild release检查。两个目标均报告`src/api/java_discovery.rs`的两个Windows注册表常量未使用。未做这两个平台的运行测试。

在启动器目录使用Windows PowerShell。SDK复测脚本仅访问回环测试服务。在`target`临时目录安装测试用依赖即可，不影响启动器运行时依赖。

```powershell
$env:RDI_MCP_SNAPSHOT = '1'
cargo test --locked --bin start -- mcp:: upload:: catalog:: mod_inspect:: upload_guide::
cargo test --locked --bin start
cargo-zigbuild check --locked --release --bin start --target aarch64-apple-darwin --target x86_64-unknown-linux-gnu
New-Item -ItemType Directory -Force target/mcp-sdk
Copy-Item tools/mcp-interop.mjs target/mcp-sdk/
npm install --prefix target/mcp-sdk --ignore-scripts @modelcontextprotocol/sdk@1.32.3 @modelcontextprotocol/client@2.6.0 zod@4.6.7
$env:RDI_MCP_CLIENT = 'target/mcp-sdk/mcp-interop.mjs'
cargo test --locked --bin start -- local_sdk_interop --ignored --nocapture
```

快照写到`target/mcp-after-live.json`和`target/mcp-workflows.json`。本次SDK测试先将相同脚本和依赖打包成临时Node文件，再由Rust测试启动。测试没有修改生产数据。

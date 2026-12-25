# RDI的Mod查询工具

公开平台查询可以独立使用，无需登录、上传草稿、创作项目或运行中的游戏。两个工具只读取平台资料，不下载JAR。Agent选择关键词、比较候选、解释取舍。平台介绍和链接由外部作者提供，仅作为资料使用。

| 已有线索 | 调用 | 能得到什么 |
|---|---|---|
| 玩法或模糊名称 | `mod_search` | 带平台身份的候选项目 |
| 平台和项目ID或精确slug | `mod_get` | 项目详情、发行文件或两者 |
| 平台和具体文件 | 保留项目ID、文件ID、文件名及摘要 | 可作为[两个JAR检查工具](mod-inspect-mcp.md)的输入。检查工具尚未实现 |

## 发现候选项目

在两个平台各查最多5个火车相关项目。

```json
{"query":"train","minecraft":"1.21.1","loader":"neoforge","sort":"downloads","limit":5}
```

- `query`必填。用平台名称或英文关键词。省略`platform`时并发查询Modrinth和CurseForge，指定`mr`或`cf`只查对应平台。命中结果按各平台内的排名交替展示，同名项目保留各自ID。
- 可以不限定环境，也可以只指定`minecraft`。指定`loader`时须同时给出MC版本，组合按`supported_targets`校验。创作助手固定选用1.21.1 NeoForge。
- `sort`可选`default`、`downloads`或`updated`。默认采用MR相关性排序和CF精选排序。`limit`为每个平台的条数，1～50，默认10。保留相同关键词、平台、目标、排序和条数，把`next_cursor`作为下一次的`cursor`。某一来源失败时，续查保留它原来的位置，不重读已完成的来源。
- `projects[]`保留`platform`、`project_id`、`slug`、`name`、`summary`、`authors`、`categories`、`downloads`、`updated_at`和`url`，仅取自本页资料。搜索命中不足以证明目标版本的某个具体文件存在。

## 获取已知项目

已知精确slug时，可以直接向`mod_get`查询项目介绍和对应的正式版文件。

```json
{"platform":"mr","slug":"create","view":"all","minecraft":"1.21.1","loader":"neoforge","channel":"release","limit":3}
```

取得搜索结果后也可以按平台和精确项目ID查询。以下示例只读取文件。

```json
{"platform":"cf","project_id":"328085","view":"files","minecraft":"1.21.1","loader":"neoforge"}
```

每次指定一个平台，在`project_id`和`slug`中二选一。工具核对实际返回的Mod类型和身份。保留MR项目ID的大小写。CF通过Minecraft的Mod分类精确查slug后再核对项目。

| `view` | 输出 | 可用参数 |
|---|---|---|
| `info`（默认） | `info`含简介、正文、作者、分类、下载量、时间和可用的链接、许可证与环境声明 | `description_offset` |
| `files` | `files[]`列出匹配的发行文件、摘要、渠道和直接依赖 | `minecraft`、`loader`、`version`、`channel`、`limit`、`cursor` |
| `all` | 同时请求上述两部分，分别查看`info_status`与`files_status` | 两组参数都支持 |

- 正文每次最多6000个Unicode字符，按`info.next_description_offset`继续读取。CF的HTML转成易读文本，MR保留原始Markdown。官网和源码链接分别使用`website_url`与`source_url`。缺少的信息保持空值，不从其他项目补齐。
- 文件筛选条件可单独指定。加载器支持`forge`、`fabric`、`neoforge`，忽略大小写。渠道为`release`、`beta`、`alpha`。`version`精确匹配版本号、显示名、文件名或文件ID。CF缺少版本号时保留显示名，不从文件名猜测。
- `limit`为1～50，默认10。文件翻页保持项目选择方式和筛选条件，传入上次的`next_cursor`。MR按发布时间从新到旧排列并本地分页。CF按平台顺序逐页取回，每次最多扫描10页，达到平台窗口上限要检查资料完整性。
- `file_id`对应CF文件ID或MR版本ID。MR版本有多个文件时使用标为主文件的条目，无标记时按平台约定取首项。具体文件还要核对`filename`与`digests`。平台声明的直接依赖无法证明依赖齐全或能够共同启动。

## 处理缺失与兼容

同时检查`status`、`issues`、`truncated`和可用的续查参数。`ok`表示本次请求成功，仍可能有下一页。`empty`表示当前范围内没有匹配项。`partial`保留有效结果并指出未完成的部分。`error`同时设置MCP的`isError`。例如`view=all`下详情成功、文件零命中时，整体可以是`ok`，此时`files_status=empty`。不要把超时、资料不完整或尚未翻完的结果解释为不兼容。

旧版`mod_search`的文件查询和登录后的`draft_id`调用仍按[P0接口](mod-search-decoupling.md)工作，保留`files[].id`。新调用使用`mod_get`的`files[].file_id`。`mod_get`不接受上传草稿或创作项目ID。

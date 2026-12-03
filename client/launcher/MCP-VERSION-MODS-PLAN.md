# 启动器MCP：管理已发布整合包版本的Mod（2026-11-28）

> 已实现（2026-11-28）：`src/mcp/versions.rs`、测试 `src/mcp/versions_tests.rs`；服务器 `ModpackVersionService.kt`。
> 决定：D1 删除规则同时管删Mod和删版本；D2、D3 都要。tool 名按下面"命名"一节，下文旧名以那里为准。

## 命名（owner 2026-11-28）

`[namespace_]resource_action`，snake_case，动词在最后。全部 tool 按家族排列（`tools/list` 的顺序）：

| 旧名 | 新名 |
|---|---|
| get_status | launcher_status_get |
| list_hosts / get_host / play_host | host_list / host_get / host_play |
| install_host_modpack | host_modpack_install |
| list_tasks / get_task / cancel_task | task_list / task_get / task_cancel |
| get_game_log / stop_game / restart_game | game_log_get / game_stop / game_restart |
| game_tools / game_call | game_tool_list / game_tool_call |
| list_modpacks / list_my_modpacks | modpack_installed_list / modpack_uploadable_list |
| upload_modpack_check / get_upload_draft / upload_modpack_edit | modpack_upload_draft_create / _get / _edit |
| upload_modpack_download_mods / upload_modpack_test | modpack_upload_draft_mod_download / _test |
| upload_modpack / upload_modpack_discard | modpack_upload_draft_submit / _discard |
| （新）list_version_mods 等 | modpack_version_mod_list / _add / _edit / _delete、modpack_version_delete、modpack_version_rebuild |

最长 33 字符；连接提示建议 agent 把服务器命名为 `rdi`，`mcp__rdi__…` 不超过 64 字符。

目标：agent 能像版本页（`src/plaza.rs`、`src/plaza/edit.rs`）一样，查看并修改服务器上已发布版本的Mod。
权限和界面一样由服务器判断：版本上传者、整合包作者、davickk（`requireCanManageVersion`）。

## 现状

| 操作 | 服务器接口 | 现有限制 |
|---|---|---|
| 列出Mod | `GET /modpack/{id}/version/{ver}`（含 mods、status） | 无 |
| 添加 | `POST …/mods/batch` | 版本须是可编辑状态（`ensureVersionModsEditable`）；修改后服务器当场重建产物（`prepareCandidateArtifacts`） |
| 修改 | `PUT …/mods/batch` | 同上 |
| 删除Mod | `DELETE …/mods/batch` | 同上，**不检查房间** |
| 删除版本 | `DELETE /modpack/{id}/version/{ver}` | 有房间（任何状态）使用**这个版本**就拒绝；构建中拒绝 |
| 删除整合包 | `DELETE /modpack/{id}` | 有房间使用**这个整合包**就拒绝 |
| 重新构建 | `POST …/rebuild` | 构建中拒绝 |

## 删除规则（owner 2026-11-28）

> 如果有房间正在使用本整合包，则永远无法删除。

落实为：只要有任何房间（不论开着还是关着）使用这个整合包的任何版本，就不能**删除Mod**，也不能**删除版本**。

- 在**服务器**检查（`removeVersionMods`、`deleteVersion` 都改用 `modpack.hostsUsing()`），这样界面和 agent 都受同一条规则约束，绕不过去。
  错误照现在的写法：`以下房间正在使用此整合包，无法删除：甲房间、乙房间`。
- 界面的删除按钮在这种情况下会得到这个错误（界面不用改，错误已经会显示）。
- 改服务器后按 AGENTS.md 跑 `modpackServiceTest`，并给两条规则各加一个测试。

## 新 tool（返回英文文字，沿用 `render.rs` 的写法）

### `list_version_mods`
参数：`modpack_id`、`version`，可选 `side`（client/server/both/unknown）、`query`（按 slug 或名称过滤）。
```
Version 1.0.1 of 星门归途 (modpack_id=66b0…): status OK, 212 mods; you can manage it.
Mods: both 180, client 20, server 12
212 mods (mod | side | platform project_id file_id):
  actuallyadditions | both | curseforge 228404 5512345
  ...
```
- `mod` 列和上传草稿一样：slug 唯一时用 slug，否则用 `platform:project_id:file_id`。
- 状态不是 OK（如 BUILDING）时写明"正在构建，暂时不能修改"。
- 不能管理时写明"you can view it but not change it"。

### `edit_version_mods`
参数：`modpack_id`、`version`、`changes: [{mod, side?, platform?, project_id?, slug?, file_id?, hash?, urls?}]`。
走 `PUT …/mods/batch`，用 `edit::EditState::replace_item` 的现有校验。主要用途是改运行端。
```
Changed 3 mods of version 1.0.1; the server rebuilt the version files.
```

### `add_version_mods`
参数：`modpack_id`、`version`、`jar_paths: [...]`（本机jar的完整路径）。
走界面的同一套流程：`minecraft_mismatch` 先查MC版本 → `match_jars` 在CurseForge/Modrinth上识别 → `filter_for_adding` 去掉已有的 → `POST …/mods/batch`。
识别要联网、较慢，所以作为启动器任务运行：
```
Adding mods to version 1.0.1, task_id=t60.
Next: follow it with get_task; its steps list the added mods and the jars that were left out, with the reason.
```
没识别出来的jar不会添加（和界面一样），原因写进任务步骤。

### `delete_version_mods`
参数：`modpack_id`、`version`、`mods: [...]`。
```
Deleted 2 mods from version 1.0.1.
```
有房间使用本整合包时是错误：`以下房间正在使用此整合包，无法删除：…`。
description 写明：只在玩家同意后调用。

### `delete_modpack_version`
参数：`modpack_id`、`version`。同样受上面的删除规则约束；description 写明只在玩家同意后调用。

### `rebuild_modpack_version`
参数：`modpack_id`、`version`。
```
Rebuilding version 1.0.1. Changes are locked until it is done.
Next: poll list_version_mods until the status is OK.
```

## 发现版本

`list_my_modpacks` 已列出可上传新版本的整合包和它们的版本。能管理版本的人（上传者、作者、davickk）和能上传的人不完全相同，所以 `list_version_mods` 的第一行会说明能不能管理。

## 代码位置

- `src/plaza/edit.rs` 已有的规则（`filter_for_adding`、`EditState`、`batch_path`）直接复用；`match_jars` 从 `src/plaza.rs` 挪到 `edit.rs` 或一个新文件，界面和 MCP 共用。
- MCP：`src/mcp/tools.rs` 加 handler 和 schema，`src/mcp/render.rs` 加文字。
- 服务器：`ModpackVersionService.kt` 的 `removeVersionMods`、`deleteVersion`。

## 测试

- MCP：用 `FakeServer` 测每个 tool 的请求路径、请求体和返回文字；删除时服务器返回错误的情况。
- 服务器：有房间使用整合包时删除Mod、删除版本都被拒绝；没有房间时照常。
- 不在真实服务器上测修改（见 plaza-version-manage 记录）。

## 决定（2026-11-28）

- D1 删除规则同时管删Mod和删版本；D2 要 `modpack_version_delete`；D3 要 `modpack_version_rebuild`。
- `modpack_version_mod_add` 加了可选 `side`，给所有新加的Mod统一设端。

## 状态（2026-11-28）

- 服务器：`modpackServiceTest` 126个，除3个过时的 Fabric 上传测试外全部通过（那3个断言"拒绝Fabric"，而 6.4.0 已支持Fabric，与本改动无关）。
- 启动器：`cargo test --workspace` 全部通过。
- 未做：真实服务器上的端到端（按惯例不在真实服务器上测修改）；`modpack_version_mod_add` 的识别部分要联网，只测了参数检查。

# 启动器MCP返回内容改版（2026-11-28）

> 已实现：`src/mcp/render.rs`，样例测试在 `src/mcp/render_tests.rs`。决定：D1 叙述用英文，D2 默认不列Mod明细，D3 `game_tools` 改成文字，D4 Mod 用 slug 指代、重复时用完整 id。
> 下面的样例是审稿时的中文版本；实际文字是英文，以 `render_tests.rs` 为准。

目标：agent 读起来像一段说明，不用解析JSON；token更少；层级不超过两层。
范围：`src/mcp/tools.rs` 的全部 tool。`game_call` 不变（游戏内RMCP的结果原样转发）。

## 约定

1. 第一行是一句话结论：做了什么、结果如何。
2. agent 要原样传回的值写成 `key=value`：`draft_id=d9`、`task_id=t42`、`session=s3`、`host_id=…`、`modpack_id=…`。
3. 和参数对应的固定词保持英文原样：端 `client`/`server`/`both`/`unknown`，任务状态
   `queued`/`running`/`done`/`failed`/`cancelled`，测试状态 `not_run`/`running`/`passed`/`failed`/`stopped`，
   房间状态 `playable`/`started`/`stopped`。同一个 tool 每次都用同样的词。
4. 空值、false、空列表不写。
5. 同类列表：先一行说明列，再每项一行，列之间用 ` | `。
6. 缩进两格，最多两层。日志原样输出，不缩进。
7. 需要下一步时，最后一行写 `下一步：…`。
8. 错误不变：一句中文 + `isError: true`。

下面每个样例的上方是现在的返回（节选），下方是新的返回。

---

## get_status

现在：
```json
{"launcher_version": "6.8.0", "signed_in": true, "player": "Steve",
 "games": [{"session": "s3", "title": "周末房间", "state": "running", "game_tools": "available"}],
 "active_tasks": [{"id": "t42", "title": "服务端测试", "status": "running", "message": "正在启动服务器", "progress_percent": 60, "error": null}]}
```
新：
```
已登录：Steve。启动器6.8.0。
游戏：
  session=s3「周末房间」running，游戏内工具available
进行中的任务：
  task_id=t42「服务端测试」running 60%：正在启动服务器
```
没有游戏和任务时：
```
已登录：Steve。启动器6.8.0。没有运行中的游戏，也没有进行中的任务。
```
未登录时：
```
未登录。请玩家先在启动器里登录。启动器6.8.0。
```
游戏内工具的状态词：`available`、`starting`、`unsupported`、`unavailable_recovered`（同现在）。

## list_hosts

```
我的房间2个（host_id | 名称 | 整合包 版本 | 状态 | 在线）：
  66a1b2c3d4e5f6a7b8c9d0e1 | 周末房间 | 甲包 1.0 | playable | 2人
  66a1b2c3d4e5f6a7b8c9d0e2 | 生存服 | 乙包 2.3 | stopped，不能进入 | 0人
```
没有房间时：`还没有房间。`

## get_host

```
房间「周末房间」host_id=66a1b2c3d4e5f6a7b8c9d0e1
整合包：甲包 1.0（modpack_id=66b0…），本机已安装
附加Mod 3个，禁用Mod 1个
```
本机状态的其他写法：`本机未安装`、`本机正在安装 task_id=t7`。
启动器不支持时多一行：`启动器不支持这个整合包的游戏版本，不能进入。`

## play_host

| 情况 | 新返回 |
|---|---|
| started | `游戏正在启动，session=s3，可能需要几分钟。`<br>`下一步：用 get_status 或 get_game_log 跟进；游戏内工具显示 available 后可用 game_tools。` |
| duplicate | `该整合包已在运行。再次启动可能造成存档、配置、日志或Mod缓存冲突。`<br>`下一步：玩家确认后，用 allow_duplicate=true 再调用 play_host。` |
| need_install | `本机还没有整合包甲包 1.0（约1.2GB）。`<br>`下一步：问过玩家后调用 install_host_modpack，任务完成后再调用 play_host。` |
| installing | `整合包正在下载，task_id=t7。下载完成后再调用 play_host。` |
| java_missing | （同现在的中文提示） |

## install_host_modpack

| 情况 | 新返回 |
|---|---|
| installed | `整合包已安装。下一步：调用 play_host。` |
| installing | `整合包正在下载，task_id=t7。` |
| started | `开始安装整合包甲包 1.0，task_id=t8。`<br>`下一步：用 get_task 跟进，完成后调用 play_host。` |

## list_modpacks

```
本机整合包3个（id | 名称 | 版本 | 来源）：
  66b0c1d2e3f4a5b6c7d8e9f0 | 甲包 | 1.0 | rdi
  66b0c1d2e3f4a5b6c7d8e9f1 | 乙包 | 2.3 | rdi
  local-3f9a | 我的本地包 | 1.20.1 | local
```
读取部分失败时最后多一行：`部分整合包读取失败：<原因>`

## list_tasks

```
任务2个：
  task_id=t42「服务端测试」running 60%：正在启动服务器
  task_id=t41「下载Mod」done
```
没有任务时：`没有任务。`

## get_task

```
task_id=t42「服务端测试」running 60%：正在启动服务器
  done 安装测试服
  running 启动服务器：已加载120/200个Mod
  waiting 等待服务器就绪
```
失败时第一行写成：`task_id=t42「服务端测试」failed：<错误>`

## cancel_task

```
正在取消任务t42。
```

## get_game_log

```
游戏session=s3「周末房间」running，共1532行，下面是最后50行：
[12:00:01] [Render thread/INFO]: ...
[12:00:02] [Render thread/INFO]: ...
```

## stop_game / restart_game

```
已结束游戏s3。
```
```
已强制结束游戏s3。
```
```
游戏正在重新启动，新的session=s4（原来是s3），可能需要几分钟。
下一步：之后都用 session=s4。
```

## game_tools

现在是JSON，其中嵌着每个游戏内工具的 inputSchema。新的写法：说明改成文字，schema保持一行compact JSON（agent需要准确的参数结构）：
```
游戏session=s3「周末房间」内可用的工具2个：
- screen_read：Read the screen
  参数：{"type":"object"}
- command：Run a command
  参数：{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}
下一步：用 game_call 调用，tool 填工具名，arguments 按参数填写。
```

## game_call

不变。

---

## list_my_modpacks

```
可以上传新版本的整合包2个：
  modpack_id=66b0c1d2e3f4a5b6c7d8e9f0 甲包，分类tech、magic，版本1.2、1.1、1.0（新到旧）
  modpack_id=66b0c1d2e3f4a5b6c7d8e9f1 乙包，分类adventure，版本2.3
```
没有时：`没有可以上传新版本的整合包；上传会创建新整合包。`

## upload_modpack_check

```
已创建上传草稿draft_id=d9，正在读取整合包（task_id=t50）。还没有上传任何东西。
上传为：新整合包
整合包：CurseForge导出，甲包 1.0，Minecraft 1.21.1 neoforge
  路径 C:\Users\player\Downloads\甲包-1.0.zip
表单：
  名称 甲包
  版本 1.0
  分类 tech、magic
  简介 （未填）
  图标 https://media.forgecdn.net/avatars/1/2/icon.png
表单问题：
  - 简介需要10到100个字
服务器检查：未运行（表单还有问题）
上传流程：读取完成 → upload_modpack_download_mods 下载缺失的jar → 检查jar，用 upload_modpack_edit 设置端 → upload_modpack_test 跑服务端和客户端测试 → 玩家同意后 upload_modpack。
下一步：用 get_task 跟进t50，完成后调用 get_upload_draft。
```
上传新版本时，`上传为：甲包（modpack_id=66b0…）的新版本`。
"上传流程"这一行只在这里出现一次（现在每个上传 tool 都带 `note`）。

## get_upload_draft

新增可选参数 `mods`：`all`、`client`、`server`、`both`、`unknown`、`missing_jar`。不传时只给摘要，不列Mod明细。

不传 `mods`（默认，也是轮询测试时用的写法）：
```
上传草稿draft_id=d9：ready
上传为：新整合包
整合包：CurseForge导出，甲包 1.0，Minecraft 1.21.1 neoforge
表单：名称 甲包；版本 1.0；分类 tech、magic；简介 一个科技与魔法的整合包；图标 https://…/icon.png
表单问题：无
服务器检查：passed
Mod 200个：both 150，client 30，server 12，unknown 8；缺jar 0个；端已锁定5个
资源包和光影包12个；服务端整合包：无
警告：
  - 有3个Mod无法从平台下载，已使用包里的文件
测试：
  服务端测试 passed（42秒）
  客户端测试 not_run，需要玩家：创建单机存档，在聊天框发送开始运行客户端测试
要看Mod明细，加参数 mods=all/client/server/both/unknown/missing_jar。
```

`mods=unknown`：
```
（摘要同上，略）
端为unknown的Mod 8个，jar都在 C:\Users\player\Documents\rdi5ship\dlc\ 下（mod | 端 | mod_id 版本 | jar文件）：
  sodium-extra | unknown | sodium_extra 0.6.1 | 9f2c4b7e0d1a3c5e7f9b2d4f6a8c0e2b4d6f8a1e.sha1
  ftb-quests | unknown | ftbquests 2101.1.4 | 1b3d5f7a9c2e4a6c8e0b2d4f6a8c0e2a4c6e8b0d.sha1
  better-f3 | unknown，锁定 | betterf3 11.0.1 | 未下载
  my-tweaks | unknown，包内文件 my-tweaks-1.2.jar | mytweaks 1.2 | 3c5e…（同上格式）
```
- `mod` 列：slug 唯一时用 slug，否则用完整 id（`curseforge:238222:5512345:…`）；两种都可以传给 `upload_modpack_edit`（现在已支持）。
- 第二列在端后面附加标记：`锁定`、`包内文件 <文件名>`、`客户端覆盖`。
- 只给jar文件名，目录在上面一行给一次。

草稿状态的其他写法：
```
上传草稿draft_id=d9：正在读取整合包（task_id=t50）
上传草稿draft_id=d9：正在读取服务端整合包（task_id=t60）
上传草稿draft_id=d9：读取失败：<原因>
```
测试失败或被停止时，多出最后40行日志：
```
测试：
  服务端测试 passed（42秒）
  客户端测试 failed：游戏崩溃
最后40行（客户端测试）：
[12:03:10] [Render thread/ERROR]: ...
...
```

## upload_modpack_edit

```
已更新草稿draft_id=d9：3个Mod的端已修改，表单已重新检查。
表单问题：无
服务器检查：passed
Mod 200个：both 150，client 31，server 13，unknown 6
注意：改了Mod的端，之前通过的测试不再算数，需要重新跑。
```
- "注意"一行只在确实有测试因此失效时出现。
- 传了 `server_pack_path` 时多一行：`正在读取服务端整合包（task_id=t60），读完后两项测试都要重新跑。`
- 不再返回Mod明细；要看就调用 `get_upload_draft`。

## upload_modpack_download_mods

```
开始下载12个Mod的jar，task_id=t51。
下一步：用 get_task 跟进，完成后用 get_upload_draft 的 mods 参数查看jar文件。
```
```
所有jar都已在本机。下一步：用 get_upload_draft 的 mods 参数查看jar文件。
```

## upload_modpack_test

```
客户端测试已开始，task_id=t52。客户端准备好后会打开游戏窗口。
下一步：请玩家创建单机存档，在聊天框发送「开始运行客户端测试」；然后轮询 get_upload_draft（不带 mods），直到客户端测试变成 passed 或 failed。
```
```
服务端测试已开始，task_id=t53。服务器启动成功即通过。
下一步：用 get_task 或 get_upload_draft 跟进。
```

## upload_modpack

```
开始上传，task_id=t54：打包、上传、发布，然后在本机安装整合包。草稿会被用掉。
下一步：用 get_task 跟进。
```
```
上传已经在进行，task_id=t54。
```

## upload_modpack_discard

```
已丢弃上传草稿d9和它的临时文件。
```

---

## 实现方式（审过样例后再做）

- 每个 tool 先生成结构化结果，再由一个渲染函数转成文字；`protocol::json_result` 换成 `text_result(render(...))`。
- 测试：原有断言改到结构化结果上；每个 tool 加一个渲染文字的 snapshot 测试。
- tool description 同步：去掉"返回JSON某字段"的说法；`get_upload_draft` 写明 `mods` 参数；schema 加 `mods`。
- 改完用一份真实草稿量一次前后 token。

## 决定（2026-11-28）

- D1 英文；D2 不列；D3 改；D4 同意。

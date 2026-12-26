# 启动器游戏操作

外部Agent连接启动器AI助手提供的`http://127.0.0.1:<port>/mcp`。游戏使用已有[RDI IPC](../../plans/rdi-ipc.md)，不启动HTTP服务。启动器与Core须配套升级或回退。

## 调用

1. 用`launcher_status_get`查看游戏，选择`game_tools=ready`的会话。多开时传`session`。切换游戏后重新获取`tools/list`，工具列表是所有就绪会话支持的入口并集。
2. 分组入口支持`{"action":"help","topic":"click"}`这类参数。省略`topic`列出该组动作。帮助说明启动器认识的动作，当前会话是否支持以该会话的`game_tool_list`为准。
3. 先用`game_screen_get`取得当前`version`和控件编号，再用`game_screen_control`传`{"action":"click","version":17,"widget":3}`。控件变化后重新读取。截图入口`game_screenshot_get`可传`scale`，范围0.1至1，默认原尺寸。图片在启动器缩放。
4. 缓存了旧列表的客户端仍可用`game_tool_list`和`game_tool_call`。例如`{"tool":"inventory_slot","arguments":{"slotId":3}}`等价于`game_inventory_query`的`{"action":"slot","slotId":3}`。两条路径使用同一份校验和实现。
5. 执行修改前取得玩家同意。有`test`参数时先预览，挖掘前核对掉落。超时和断开可能发生在执行之后，先读取实际状态，禁止自动重发。DM开房只能由玩家在游戏内发起。

## 协议和版本

- [methods.json](methods.json)列出30个兼容名称、15个入口和29个游戏操作。Rust从[tools.json](tools.json)读取旧版工具参数与读写标记。截图缩放是启动器本地参数。
- Hello协商`game.v1`。游戏就绪后发送`lifecycle.ready`，例如`{"operations":["player.get","screen.get"]}`。每次调用都要同时满足本地映射和目标会话上报的能力。游戏不能指定MCP名称、注入Schema或传入Java类名。
- 1.20.1 Fabric提供11个本地操作。1.20.1 Forge最多提供27个操作，1.21.1 NeoForge最多提供29个操作。配方需要JEI，任务查询需要NeoForge上的FTB Quests。是否已进入世界、JEI是否已就绪及房间服务端是否可用，由执行时的实际状态决定。无Core或未协商`game.v1`的游戏不提供这些工具。
- 请求正文是具体操作的JSON对象，成功响应为JSON数据。`screenshot.capture`另需`screenshot.v1`，返回`JSON_BIN`中的PNG。外层IPC不启用压缩。游戏操作异常经`RpcErr`返回。
- `registry.snapshot`第一次返回`revision`和条目。后续带上`revision`，无变化时省略条目。Rust按会话建立检索索引，断开或结束时释放。`recipe.query`按输出物品批量取配方，列表与配方树共用。树计算在Rust完成，最多4096个节点。跨批次版本变化时终止本次查询。
- 10个房间操作沿用原有游戏网络和服务端返回的文本。响应可能包含部分失败，调用方必须核对内容。游戏负责在线状态、界面版本、主线程执行、超时和取消检查。启动器不根据日志推断成功。

## 验证

- [arguments.json](vectors/arguments.json)覆盖30组工具参数。Rust校验两种调用方式和读写分类。NeoForge测试将其中10组解码为房间请求并核对类型和序列化结果。[render.json](vectors/render.json)覆盖结果文本。
- 在`client/launcher`使用Windows Cargo运行`cargo test --locked --offline --bin start`。在`client/mc/1.21.1-neoforge`用Windows运行`.\gradlew.bat test --tests "*GameOperationsTest" --tests "*McpCommandControlTest"`。另外两种Loader分别运行`.\gradlew.bat compileKotlin`。
- `managed_game_api_probe`是可选的NeoForge实机测试。仅使用可信的隔离开发目录。`RDI_GAME_PROBE`指向该目录，`command.json`是以Java可执行文件开头的命令参数数组，不含IPC参数。测试存档应自动打开，玩家`LocalProbe`在物品栏第3号槽持有37颗钻石，坐标`0 -60 0`有金块。辅助Mod进入世界验证后写入`saved-marker`。运行`cargo test --bin start managed_game_api_probe -- --ignored --nocapture`。
- [代理故障验证脚本](../../server/proxy-rs/scripts/resume_game_e2e.py)使用`--launcher-port`，多开另传`--game-session`。仅针对本地测试房间执行。

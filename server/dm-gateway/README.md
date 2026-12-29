# DM Gateway

DM是Distributed Multiplayer（分布式多人游戏）的缩写。这个独立Rust程序只运行网关服务，通过反向TCP隧道让玩家连接另一台电脑上的Minecraft集成服务器（IGS）。房主端由`client/mc/1.21.1-neoforge`中的Kotlin Mod实现。

一个网关进程承载多个房间。房主隧道和访客共用一个TCP入口，访客通过Minecraft握手的端口字段选择房间。每名访客使用独立的数据连接，Minecraft数据原样转发。

## 自行构建

在`server/dm-gateway`目录使用支持Rust2024 edition的工具链运行：

```sh
cargo build --release
```

输出为`target/release/dm-gateway`，Windows下为`target/release/dm-gateway.exe`。只需为网关服务器构建此程序，房主电脑使用客户端Mod。首次构建会生成依赖锁文件`Cargo.lock`。

## 运行

按[部署说明](../dm-deploy/README.md)准备与同机dm-master共用的`config.toml`，执行`./dm-gateway`。异机部署时省略数据库、密码密钥、签名私钥和收信配置。服务器网络需允许访问网关TCP端口。

房主使用Minecraft1.21.1客户端Mod进入自己的单人世界。客户端通过`-Drdi.dm.server`配置的dm-master上传初始化资料并取得UUIDv7房间ID，然后连接本网关。网关通过`gateway.master_url`确认房间存在和接管资格，访问`/gateway/*`时带上`auth.gateway_token`。注册时携带房间ID、可选的接管资格、玩家票据和实际打开的存档版本。

注册成功后，聊天栏显示可点击复制的房间ID。访客通过多人游戏界面的DM入口输入永久房间ID加入。房主在托管副本中游玩，通过`/rdi host status`查看连接状态。退出世界会停止托管。

完整客户端说明见[DM_GATEWAY.md](../../client/mc/1.21.1-neoforge/DM_GATEWAY.md)。

使用`--help`查看参数。日志默认等级为`info`，可以通过`RUST_LOG`调整：

```powershell
$env:RUST_LOG = "debug"
```

日志同时输出到控制台和运行目录下的`logs/dm-gateway.<日期>.log`，按UTC日期每天一个文件，保留14个。可以用`DM_LOG_DIR`改目录。

## 房间和连接

- 网关为每个在线房间分配一个1–65535的逻辑端口，并向master上报为`gamePort`。访客连接`/info`返回的公网主机和`tunnelPort`，在Minecraft首包中填写`gamePort`。
- 同一host已有活动房主时，新注册返回占用状态；未知host或master不可用时注册失败。
- 注册前通过master的`POST /gateway/hosts/{id}/registration`确认接管资格：master已选出新房主时，只有带着匹配claimId的注册才能成功；资格失效或其他人注册时返回CLAIM_REFUSED。没有选出新房主且未带claimId的注册（例如房主重新打开世界）照常放行。
- 房主离线后，网关清理该房间的等待连接和转发任务，并释放逻辑端口。
- 房主重连时获得新的UUIDv7会话编号和可能不同的逻辑端口。
- 永久房间和初始化资料由dm-master保存，网关只保存内存中的活动会话。
- 网关通过HTTP向master报告host上线、离线和每10秒心跳；master要求同步时发送当前活动会话完整列表。
- 数据连接通过会话编号和会话内递增的连接编号配对。这些编号只用于路由，不是身份凭证。
- 某个房主断线只清理它自己的等待连接和转发任务，不会关闭其他房间。
- 房主重连后，访客需要重新加入；已断开的游戏会话不会恢复。

房主主动连接网关，网关不会尝试直接连接房主的公网IP。控制连接负责登记房间、请求新连接和心跳；每名访客的数据通过另一条房主主动建立的TCP连接传输。

## 超时和退出

TCP连接建立及初始隧道握手的超时为5秒，访客等待配对的超时为10秒。网关每5秒发送隧道控制心跳，20秒无响应则结束房主会话；房主20秒收不到控制消息也会断开重连。网关到master的状态心跳每10秒发送一次，失败不会中断已有游戏转发。

客户端Mod断线后每2秒尝试重连。游戏数据传输不设固定空闲超时，使用TCP背压和半关闭语义。控制连接失效时关闭该会话的数据连接；离开当前世界或退出游戏会停止后台重连。

网关收到SIGTERM或Ctrl+C后停止接入，保留监听端口直到退出，防止新网关提前接管并清除正在上传存档的会话。若仍有房主在线，网关立即通过心跳检查master返回的`leavingCount`。正在保存最终存档的房主保留已有连接，每2秒复查一次，直到保存结束或等待满120秒。旧版master缺少该字段时沿用直接退出流程。维护时仍应先等玩家保存退出，再停止网关和master。

## 协议

隧道TCP连接以ASCII字节`DMG2`和1字节角色开始：

| 角色 | 后续字段 |
| --- | --- |
| `1`，房主控制连接 | hostId的16字节UUID、票据、存档版本 |
| `2`，数据连接 | 会话UUID的16字节，连接编号`u64` |
| `3`，接管后的房主控制连接 | hostId的16字节UUID，接管资格claimId的16字节UUID、票据、存档版本 |
| `4`，加速线路探活 | 8字节随机数 |

探活和其他连接共用5秒握手超时及每IP 32个并发握手额度。网关返回`DMG2`、字节`14`和原8字节随机数后关闭连接。探活不进入房间队列，不消耗访客额度。旧网关关闭连接或前端未返回正确响应时，新客户端使用直连地址。握手拒绝、超时和配对失败日志按原因采样，`suppressed`表示上次记录后略过的同类事件数。

票据由大端u16字节长度和1至2048字节的票据正文组成。存档版本依次包含非零u32序号（最短ULEB128）、16字节cycleId和20字节manifestSha1。网关将完整版本交给dm-master核对。其余定宽整数使用大端字节序，控制操作码占1字节。

| 操作码 | 消息 | 后续字段 |
| --- | --- | --- |
| `1` | READY | 会话UUID的16字节，逻辑端口`u16` |
| `2` | BUSY | 无 |
| `3` | NO_PORT | 无 |
| `8` | HOST_NOT_FOUND | 无 |
| `9` | MASTER_UNAVAILABLE | 无 |
| `10` | CLAIM_REFUSED | 无 |
| `11` | TICKET_REFUSED | 无 |
| `12` | NOT_OWNER | 无 |
| `13` | VERSION_OUTDATED | 无 |
| `4` | OPEN | 连接编号`u64` |
| `5` | FAILED | 连接编号`u64` |
| `6` | PING | 无 |
| `7` | PONG | 无 |

数据连接头之后立即开始传输原始游戏字节，不额外发送确认帧。隧道头和控制消息不会送入Minecraft连接。

## 服务边界

网关负责注册、会话状态和游戏连接转发。房间成员、接管选举、存档版本和下载由dm-master管理。客户端与dm-master直接传输存档，网关只转发游戏流量。旧版控制握手会被拒绝。

网关构建和测试需要在`server/dm-gateway`目录运行`cargo fmt --check`、`cargo check`和`cargo test`。真实双机联机仍需单独验证。

原Rust房主端已移入[DEL归档](../../DEL/dm-gateway-rust-host-moved-to-client-20260916/server/dm-gateway/src/host.rs)，当前程序不再提供`host`子命令。

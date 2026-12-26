# RDI启动器与Minecraft客户端本机IPC协议设计与实施计划

本文定义RDI启动器（Rust+Tokio）与Minecraft客户端（Java25+）之间的通用本机IPC协议、选型论证、进程生命周期绑定机制及分阶段落地计划。本方案采用**固定原语组合的定长二进制帧协议**，用于统一承接双向事件、控制RPC、游戏数据与操作、按需截图、大型对象以及[DM客户端](dm/launcher-embedded-rust.md)交互。

> 本计划取代`2026-12-24`的初版草案（保留于Git提交`fd49bd4e8`），根据已确认的产品与运行约束移除了stdin秘密引导、鉴权凭据、受限会合文件、崩溃重连与代次状态机。

---

## 1. 目标、范围与硬约束

### 1.1 目标
1. **统一收口现有割裂通路**：使用启动器与游戏之间的单连接全双工通信。外部MCP客户端只访问启动器。
2. **兼顾四类本机负载**：双向控制RPC、低延迟状态/诊断事件、按需截图（PNG/AVIF等零Base64二进制）、以及中等/大型对象传输。
3. **高扩展性与低维护成本**：底层帧解析、分片、错误传递、取消与背压一次性封箱；新增业务无需修改帧格式或手写跨语言二进制偏移。
4. **低性能开销**：本地回环直连、定长帧头、二进制免Base64、IPC只传具体操作参数和游戏数据。用大包传输期间的控制延迟和两进程峰值内存验收。

### 1.2 已确认的硬约束
1. **通信范围**：仅面向同机**MC客户端 ↔ RDI启动器**，不复用给MC Host（服务端）↔ Master/Proxy。
2. **运行环境**：IPC面向带RDI Core的**Minecraft 1.20+且Java25+**（`1.20.1-forge`、`1.20.1-fabric`、`1.21.1-neoforge`，后续适配`26.1.2-neoforge`等）。[无Core本地游戏](../client/launcher/src/play/mod.rs)和旧版游戏跳过握手，仍受启动器的进程管理。
3. **版本策略**：RDI启动器与RDI MC Core均**强制同步更新**，不维护跨多代旧Core的历史兼容矩阵。
4. **生命周期铁律**：启动器正常关闭时先结束其管理的游戏。异常崩溃按第4.2节的平台能力回收，不在重启后接管存活的游戏。
5. **安全与媒体边界**：**不需要鉴权机制**（仅绑定`127.0.0.1`环回地址）；**不传输实时视频帧**（多媒体场景上限为几张按需截图和有限大型对象）。

---

## 2. 架构决策与选型理由（为什么这么做）

本章记录每项核心设计决策及其排除的备选方案，便于后续评审和演进时回溯上下文。

### D1：传输层选用`127.0.0.1`回环TCP（Launcher监听、MC反向单次连接）

| 候选方案 | 表现与限制 | 结论 |
| --- | --- | --- |
| **`127.0.0.1`回环TCP（`TCP_NODELAY=true`）** | Rust`tokio::net::TcpListener`与JDK`Socket`均支持Windows/Linux/macOS。延迟与吞吐按平台实测 | **采用** |
| Unix Domain Socket (`AF_UNIX`) | `tokio::net::UnixStream`不支持Windows；Windows下路径上限108字节（中文用户名/深目录易超限），异常退出会残留socket文件 | 放弃 |
| Windows Named Pipe + Unix UDS双后端 | Java标准库无原生异步Named Pipe全双工支持，Windows下需`OVERLAPPED`或外部JNI/FFM封装，破坏零依赖边界 | 放弃 |
| `stdin/stdout`管道 | [mc_launch/mod.rs](../client/launcher/src/mc_launch/mod.rs)将stdout与stderr合并收集日志，且第三方Mod随时向标准流输出杂乱文本，极易污染二进制帧 | 放弃 |
| HTTP/1.1或WebSocket | HTTP单向请求无法由MC主动推事件且有文本头开销；WebSocket需要额外握手升级和依赖，在本机纯自研双端间无必要 | 放弃 |

**为什么反向连接（Launcher做Server，MC主动连）**：
- 启动器只需监听一个系统分配的`127.0.0.1:0`随机端口，天然支持同时管理多个MC多开实例。
- MC客户端不监听任何端口，无需写端口文件或处理端口冲突。
- 必开`TCP_NODELAY = true`，避免Nagle算法叠加Delayed ACK造成40–200ms控制延迟。

### D2：引导方式选用JVM参数（`-Drdi.ipc.port`与`-Drdi.ipc.instance`），而非环境变量或stdin

- **此前考虑环境变量/stdin的唯一原因**是隐藏鉴权Token，避免出现在进程列表与崩溃日志的`JVM Flags`里。取消鉴权后，本机回环端口与实例会话ID不是敏感信息，出现在崩溃日志中反而更利于排错。
- **与RDI现有风格100%统一**：启动器现有传参全部采用`-Drdi.*`属性（见[room.rs](../client/launcher/src/play/room.rs)、[window.rs](../client/launcher/src/play/window.rs)、[mc_launch/mod.rs](../client/launcher/src/mc_launch/mod.rs)），MC侧统一用`System.getProperty(...)`读取，零学习成本。
- **隔离性更好**：环境变量会自动继承给JVM派生的子进程，而`-Drdi.ipc.*`仅作用于当前MC JVM；在IDEA/Gradle里调试时直接配置VM Options即可联调。
- **防覆盖保护**：启动器组装JVM参数时，沿用[room.rs](../client/launcher/src/play/room.rs)过滤`-Drdi.play=`和窗口参数的做法，过滤掉用户`extra_jvm_args`中的`-Drdi.ipc.*`。

### D3：外层帧采用定长5字节大端头（`u32 len + u8 packet_id + payload`），全协议不用VarInt

- **`len`前置**：读端只需`读4字节len → 校验上限 → 读满len字节`，帧切分与业务语义彻底解耦。
- **全定长字段替代VarInt**：
  - 本机回环吞吐远高于业务速率，VarInt每包省下的2–4字节在延迟和带宽上完全不可感知；
  - 定长`u32 len`允许写端预留前4字节、编码完原地回填长度（免二次缓冲拷贝），读端一次`read_exact(4)`即可确定确切大小（零逐字节探测状态机）；
  - 包内`req_id`（`u32`）、`proto_ver`（`u16`）、字符串长度（`u16`）、`nonce`（`u64`）全部定长大端序，双端解析代码最直观、最不易出边界Bug。

### D4：采用“9个固定原语Packet组合”，而非MC式“每业务定做二进制Packet”

| 维度 | MC式“一业务一Packet” | 固定原语组合（本方案） |
| --- | --- | --- |
| **跨语言维护成本** | MC双端同为Java可共用Packet类；RDI一端Rust一端Java，每增一个功能都要双端手写二进制偏移与测试 | 底层9个Packet写完封箱后几乎不再变动；新增业务只需双端对齐`struct`/`record`与`method`/`topic`名 |
| **RPC基础设施复用** | 每个业务需各自处理`req_id`、错误返回、超时、取消、大包分片，易产生大量样板代码 | `RpcReq`/`RpcResp`/`RpcErr`/`Chunk`/`Cancel`统一提供Future匹配、错误、取消与64KiB分片，所有业务自动复用 |
| **开发期联调体验** | 任一字段增删若未同步编译两端立即字节错位 | JSON体新增可选字段平滑兼容，联调成本极低 |
| **极致性能逃生口** | 原生强类型最紧凑 | 预留`0x10..0xFF`给未来若真有极高频消息再破例定义专用二进制Packet |

**把`0x07 Chunk`独立为单独Packet的原因**：避免`0x03 RpcReq`/`0x04 RpcResp`出现“首帧带`method`、续帧不带`method`”的上下文相关格式。每个`packet_id`只有唯一一种固定偏移布局，使双端解码器成为**100%无状态纯函数**`decode(bytes) -> Packet`。

### D5：IPC直接传输`JSON`、`RAW`和`JSON_BIN`正文

- **不引入Protobuf**：需要跨Rust/Java的`.proto`代码生成工具链；`protobuf-java`体积大且在整合包环境中极易与其他Mod发生依赖冲突。MCP工具Schema由启动器本地管理。
- **不引入CBOR**：在取消实时视频流和高频同步后，剩余控制与事件消息均为低频小JSON，Rust已有`serde_json`、MC1.20+自带`Gson`，零新增依赖即可实现微秒级编解码，省去Java侧手写和维护CBOR解析器的成本。
- **用`JSON_BIN`优雅解决“元数据+裸二进制”**：截图（宽高/格式+PNG或AVIF裸字节）和带头部的二进制对象采用`[u32 json_len][json_utf8][raw_bytes...]`，仅需4字节前缀即彻底消除Base64的33%膨胀和编解码CPU开销，同时保留`codec=3`预留位供未来扩展。
- **大文件交接**。按需截图用64KiB分片。超过32MiB或已落盘的对象通过JSON交接受控暂存目录内的相对路径、长度、摘要与完成标记。接收方校验路径、拒绝越界和链接，确认释放后再清理。DM只交接冻结批次，禁止直接读取活动世界文件。
- **本机IPC不做传输层压缩**。不为压缩分配标志位或协商能力。整包压缩会增加临时缓冲区和编解码上下文的内存开销。通过减少JSON副本、限制排队字节数和按需分片控制峰值内存。图片编码与DM公网协议的压缩保持独立。

### D6：单次连接软状态 + 业务RPC无状态 + 双保险进程联动退出

- **单次绑定**。每次启动使用独立的游戏会话ID，连接断开后不重连、不跨进程接管。保留[recovery.rs](../client/launcher/src/play/recovery.rs)的进程身份检查和`running_games.json`，继续保护[整合包事务恢复](../client/launcher/src/pack_install/tx.rs)与[旧运行库清理](../client/launcher/src/update/apply.rs)。只有确认进程退出后才能释放版本占用。
- **会话层轻量有状态、业务RPC无状态**：连接仅维护握手信息、在途请求表（`req_id -> responder`）和可选事件订阅表；具体业务RPC（如`screen.get`、`window.set_title`、`screenshot.capture`）自包含完整参数，支持多路并发乱序执行。
- **退出与通信健康分开处理**。正常关闭走`lifecycle.shutdown`，等待游戏存盘和DM最终同步。通信异常先停止派发新调用，只有独立确认启动器死亡才触发崩溃退出路径。Windows和Linux由平台机制保护握手前及无Core的游戏，macOS的限制见第4.2节。

### D7　MC侧采用Java25和阻塞式`Socket`

- 游戏通过`BufferedInputStream`和`BufferedOutputStream`读写帧。读循环、业务回调及非Windows平台的写循环使用虚拟线程。Windows每条IPC连接使用一个名为`rdi-ipc-writer`的后台平台线程顺序写出，连接关闭后退出。
- 2026-12-26在Windows和JDK25上多次复现并发大包回显超时。采集到Java虚拟写线程停在`NioSocketImpl.implWrite`等待可写，读线程等待下一帧。仅替换写线程、保持分片和10秒超时不变，连续6次[混合负载测试](../common/ipc-vectors/README.md#双端互操作)均通过。现有证据不能确定底层故障原因。
- Java25的`sealed interface Packet` + `record` + 穷尽`switch`模式匹配与Rust的`enum Packet` + `match`严格`1:1`镜像，双端可逐行对照评审。
- 核心协议层放纯JDK25零依赖模块，仅把JSON负载作为`String`/`byte[]`透传给上层业务或薄适配层，避免在公共基础模块里引入第三方序列化库冲突。

---

## 3. 协议规范（Wire Protocol v1）

### 3.1 全局约定与硬上限

- **字节序**：所有整数均为**无符号大端序（Big-Endian）**。
- **字符串编码**：全部UTF-8，除位于帧尾的可变字段外，统一采用`[u16 byte_len][utf8_bytes]`前缀。
- **协议常量**：

| 常量 | 默认值 | 说明 |
| --- | --- | --- |
| `PROTOCOL_VERSION` | `1` (`u16`) | 握手首帧强制比对，不一致立刻断开 |
| `MAX_FRAME_LEN` | `262144` (256 KiB) | 单帧`len`硬上限（含1字节`packet_id`），超限直接断连 |
| `CHUNK_PAYLOAD_SIZE` | `65536` (64 KiB) | 发送大对象/截图时的单片正文上限，避免队头阻塞 |
| `MAX_MESSAGE_BYTES` | `33554432` (32 MiB) | 单个逻辑正文硬上限，每片写入前检查，更大对象走本地路径引用 |
| `MAX_REASSEMBLY_BYTES` | `67108864` (64 MiB) | 每端每连接的接收重组总预算，请求与响应共用，按已收正文字节计费 |
| `MAX_ASSEMBLIES` | `4` | 每端每连接同时重组的大消息数 |
| `CHUNK_IDLE_TIMEOUT` | `15s` | 单个消息连续无有效分片进展时取消并释放预算 |
| `MAX_NAME_LEN` | `256` 字节 | `method`/`topic`/`code`字符串字节上限 |
| `HANDSHAKE_TIMEOUT` | `10s` | TCP连上后未完成`Hello`则断开 |
| `PING_INTERVAL` / `PONG_TIMEOUT` | `15s` / `10s` | 超时进入无响应状态，保留连接继续探测 |
| `MAX_INFLIGHT_PER_DIR` | `256` | 单方向同时在途的未完成`req_id`上限 |

### 3.2 外层帧格式（5字节定长头）

```text
Offset  Size     Type   Field
0       4        u32    len        // = 1 + payload.len()（不含本4字节）
4       1        u8     packet_id  // 固定原语包编号
5       len - 1  [u8]   payload    // 按 packet_id 定长偏移解析
```

- `len == 0`或`len > MAX_FRAME_LEN`属于协议错误，接收方记错误日志并立即关闭连接。

### 3.3 固定原语Packet表（9个基础包）

| `packet_id` | 名称 | 方向 | Payload精确布局（大端序） | 说明 |
| --- | --- | --- | --- | --- |
| `0x00` | `Hello` | 双向首帧 | `u16 proto_ver` + `utf8 json` | MC连上后首帧发`Hello`，启动器校验后回`Hello`确认 |
| `0x01` | `Ping` | 双向 | `u64 nonce` | 固定8字节，整包13字节 |
| `0x02` | `Pong` | 双向 | `u64 nonce` | 原样回传`nonce` |
| `0x03` | `RpcReq` | 双向 | `u32 req_id` + `u8 meta` + `u16 method_len` + `method` + `body` | 双向RPC请求；若`meta.MORE=1`后续跟同`req_id`的`0x07 Chunk` |
| `0x04` | `RpcResp` | 双向 | `u32 req_id` + `u8 meta` + `body` | RPC成功响应；若`meta.MORE=1`后续跟同`req_id`的`0x07 Chunk` |
| `0x05` | `RpcErr` | 双向 | `u32 req_id` + `u16 code_len` + `code` + `utf8 message` | RPC失败响应，固定结构，无需套JSON |
| `0x06` | `Event` | 双向 | `u8 meta` + `u16 topic_len` + `topic` + `body` | 单向事件通知（单帧，`meta.MORE`必须为`0`，不带`req_id`） |
| `0x07` | `Chunk` | 双向 | `u32 req_id` + `u8 flags` + `data` | 大型`RpcReq`/`RpcResp`的64KiB续片 |
| `0x08` | `Cancel` | 双向 | `u32 req_id` | 取消进行中的请求或大包续传 |
| `0x10..0xFF` | *预留* | — | 自定义二进制 | 留给未来确有高频需求时按`proto_ver`同步引入专用包 |

**`req_id`分配约定**：
- `req_id == 0`保留无效（收到视为协议错误）。
- **启动器发起的`RpcReq`使用奇数**（`1, 3, 5, ...`），**MC发起的`RpcReq`使用偶数**（`2, 4, 6, ...`），双端天然不撞号；溢出回绕时跳过`0`、在途ID和仍保留终止记录的ID。

### 3.4 `meta`字节与`Chunk.flags`位定义

**`meta`（1字节，用于`RpcReq`/`RpcResp`/`Event`）**：
```text
bit 7..3 : reserved (必须为0，非0视为协议错误)
bit 2    : MORE     (1 = 后续有同req_id的0x07 Chunk续片；0 = 本帧已完结。Event必须为0)
bit 1..0 : codec    (0 = JSON | 1 = RAW | 2 = JSON_BIN | 3 = 预留)
```

**`Chunk.flags`（1字节，用于`0x07 Chunk`）**：
```text
bit 7..1 : reserved (必须为0)
bit 0    : MORE     (1 = 还有后续Chunk；0 = 最后一片，触发重组与派发)
```

### 3.5 `codec`编码与重组规则

1. **`codec = 0 (JSON)`**：`body`为UTF-8 JSON字节（允许空对象`{}`）。游戏操作只传请求参数和采集结果，JSON-RPC封装由启动器处理。
2. **`codec = 1 (RAW)`**：`body`为原始二进制字节流，无任何包裹。
3. **`codec = 2 (JSON_BIN)`**。重组后先检查正文至少4字节且`json_len`不超过剩余字节数，再切分元数据与二进制。
   ```text
   [u32 json_len][json_utf8 (json_len bytes)][raw_bytes (remaining bytes)]
   ```
   典型用于截图响应（JSON写`{"mimeType":"image/png"}`，紧跟PNG原始字节）或带元数据的二进制对象。
4. **分片与预算**。RPC正文超过64KiB时所有非尾片（含首帧）固定64KiB正文并置`MORE=1`，尾片1～65536字节且`MORE=0`，总计最多512帧。按`req_id`顺序重组，仅在尾片到达后派发。Event限单帧。
   - 首帧和每次追加都先检查单消息长度、并发数及连接预算，再分配或扩容。收齐后按总长度一次性合并。临时合并副本单独评估，串行合并时最多额外32MiB正文。
   - 预算不足时拒绝该请求并回`BUSY`。若正在接收响应，发`Cancel`并在本地报告`BUSY`。无进展超时同样处理，错误码为`TIMEOUT`。终止时释放重组缓冲，已派发的正文转交业务层并限制并发。断连清空全部在途状态。
   - 发送端按需生成分片，限制待发正文总字节，避免把整条消息再复制进队列。64MiB仅约束接收重组，另测发送队列、已派发数据、JSON解析与多开总内存。

### 3.6 `Hello`握手负载

**MC → 启动器（连接后首帧）**：
```json
{
  "instanceId": "01950a2c-...",
  "pid": 18420,
  "mcVersion": "1.21.1",
  "loader": "neoforge",
  "coreVersion": "5-mc-client-1.21.1-neoforge",
  "features": ["lifecycle.v1", "game.v1", "window.v1", "screenshot.v1", "dm.v1", "dm.session.v1"]
}
```
- `instanceId`必须与启动器启动该进程时通过`-Drdi.ipc.instance=...`传入的会话ID一致；若不匹配或重复绑定同一会话，启动器拒绝并断连。

**启动器 → MC（握手应答）**：
```json
{
  "launcherVersion": "6.10.1",
  "maxFrameLen": 262144,
  "chunkPayloadSize": 65536,
  "features": ["lifecycle.v1", "game.v1", "window.v1", "screenshot.v1", "dm.v1", "dm.session.v1"]
}
```
- 双方必须支持`lifecycle.v1`，应答只返回`features`交集。其余功能按协商结果启用（例如未加载游戏操作模块或未开启DM时不调用对应方法）。

### 3.7 标准错误码（`0x05 RpcErr`）

| `code` | 含义 | 处理建议 |
| --- | --- | --- |
| `METHOD_NOT_FOUND` | 未注册该`method` | 检查能力交集，不可重试 |
| `INVALID_PARAMS` | 参数缺失、类型错误或非法路径 | 修正调用方入参 |
| `UNSUPPORTED_CODEC` | 该方法不支持请求携带的`codec` | 修正调用方编码 |
| `CANCELLED` | 请求已被`0x08 Cancel`中止 | 正常终止流程 |
| `TIMEOUT` | 内部等待游戏主线程或子操作超时 | 按业务决定是否重试 |
| `BUSY` | 游戏正处于不可执行该操作的繁忙/模态状态 | 提示玩家或稍后重试 |
| `PAYLOAD_TOO_LARGE` | 响应或请求超过`MAX_MESSAGE_BYTES` | 改用本地文件路径引用 |
| `INTERNAL_ERROR` | 未预期异常（附可读错误摘要，详细堆栈记本地日志） | 排查日志 |

### 3.8 协议违例处理
出现以下任一情况时，直接记录明确错误原因并**立即关闭TCP连接**（不尝试原地恢复）：
- `len == 0`或`len > MAX_FRAME_LEN`；
- 未知`packet_id`、保留位非`0`、`req_id == 0`；
- `Hello`的`proto_ver != PROTOCOL_VERSION`、非首帧出现`Hello`、或握手完成前收到业务帧；
- `Chunk`没有对应的分片首帧且不属于已终止请求的迟到片，分片大小违规，或单个`req_id`累计字节超`MAX_MESSAGE_BYTES`；
- TCP连上后超过`HANDSHAKE_TIMEOUT`仍未完成握手。

上述失败只关闭故障连接。心跳超时按第4.2节处理，单条消息的取消与资源不足按第3.5节和第4.3节处理。

---

## 4. 生命周期、并发线程与关停协调

### 4.1 连接状态机与启动时序

```text
Launcher (Rust)                                     MC Client (Java25)
  │ 1. 绑定 127.0.0.1:0 (首次启动带Core游戏时一次)                     │
  │ 2. 为本次游戏生成 instanceId                            │
  │ 3. 注入 -Drdi.ipc.port=<port>                          │
  │         -Drdi.ipc.instance=<instanceId>                │
  │         -Drdi.ipc.launcherPid=<pid>
  │         -Drdi.ipc.launcherStartedAt=<Unix秒>
  │ 4. 创建JVM并绑定平台退出保护                            │
  │                                                        │ 5. 尽早注册启动器退出监听
  │                                                        │ 6. 虚拟线程连接 127.0.0.1:<port>
  │ ◄─────────────── 0x00 Hello (proto_ver=1, json) ───────┤
  │    校验 instanceId、PID、MC版本、Loader和协议版本                          │
  ├─────────────── 0x00 Hello (ok, features) ─────────────►│
  │                    [READY 全双工]                        │
  │ ◄─────────────── 0x06 Event("lifecycle.ready") ────────┤ (游戏就绪并上报操作列表)
  │ ◄═══════════════ RpcReq / RpcResp / Chunk / Event ════►│
  │                                                        │
  │ [场景A: 启动器正常关闭 / 用户点停止]                       │
  ├─────────────── 0x03 RpcReq("lifecycle.shutdown") ─────►│ 触发存盘 / DM最终保存 / stop()
  │ ◄─────────────── 0x04 RpcResp(accepted) ───────────────┤
  │ ◄────────────── Event("lifecycle.shutdown_progress") ───┤ 保存世界 → DM最终同步 → 返回结果
  │    核对最终状态并等待进程退出                            │ 正常退出
  │                                                        │
  │ [场景B: IPC无响应]                                      │
  │    暂停新业务，继续探测，独立检查进程存活                 │ 保留游戏与未完成保存
  │ [场景C: 启动器崩溃或被强杀]                              │
  │ X                                                      │ 平台退出保护回收游戏进程
```

### 4.2 退出协调与进程保护

**正常退出**

1. 游戏窗口的X与「保存并退出」已在NeoForge提交`5ca6ab9c`共用[leaveWorld](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmClientEvents.kt)，[beginLeaving](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmHostService.kt)支持重复调用。复用这条路径，避免重复提交。退出到标题画面只解绑DM，游戏IPC保持可用。
2. 启动器关闭、更新重启、游戏菜单和MCP的普通停止或重启统一走后台退出协调。启动器退出时停止接收新启动请求，取消准备中的任务，并行向目标游戏发送`lifecycle.shutdown`。MC确认接收后切到主线程请求正常退出，按阶段通知启动器。已在退出时复用当前进度。保持界面、IPC和DM依赖任务运行，待游戏退出后再关闭通用后台任务。单独停止游戏只影响目标会话。
3. 普通游戏以5秒作为首次等待窗口。DM房主先保存本地世界，等`ServerStoppedEvent`进入[runFinal](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/DmWorldCheckpointService.kt)才用单调时钟开始20秒最终同步预算。阶段切换只传剩余时长，重试不重置。允许从单人世界中途开房，按当前托管状态选用预算。状态未知时不得按普通游戏超时自动强杀。
4. 本地保存或状态未知持续15秒时提供「继续等待」和「强制结束」，强制结束前提示可能丢失进度。无IPC时用平台停止路径并在无法确认存档时提示玩家。`accepted`、进程退出、连接关闭均不能证明同步成功。以最终回执及磁盘记录区分成功、失败和结果未知。同步超时按[DM恢复规则](dm/launcher-embedded-rust.md)保留现场。等待期间不能提前释放版本占用、自动重启游戏或替换运行库。

**IPC异常**

- `Pong`超时标记无响应，暂停新业务，保留原连接的探测、关停和必要收尾。收到匹配的`Pong`后在原连接恢复。GC长暂停、调试断点、单次超时均不得触发进程退出。
- `EOF`、套接字异常或协议错误使该连接不可用，让所有在途调用明确返回失败，不重连。独立检查启动器进程身份。启动器仍在时保留游戏并提示通信中断。依赖IPC的DM停止接客和新增写入，保全本地存档，核查未知事务，禁止切换写入者。只有确认启动器死亡才进入崩溃退出路径。
- Core尽早注册[ProcessHandle.onExit](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ProcessHandle.html)作为辅助监听。父进程信息可能缺失，不能仅凭`parent()`为空判定启动器崩溃。

**进程保护**

- Windows沿用`Command::spawn()`，创建游戏后立即调用`AssignProcessToJobObject`，启用`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`。绑定失败时结束并回收子进程，向调用方报错。接受创建到绑定之间的短暂空窗。
- Linux由与启动器同寿命的固定线程创建游戏。在`pre_exec`设置[PR_SET_PDEATHSIG](https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html)为`SIGKILL`并复核父进程，避免创建线程先退出或设置前父进程已消失。
- macOS通过Java按启动器PID和启动时间注册退出监听，IPC断开时独立复核。接受无Core、JVM挂起和监听注册前的保护缺口，不增加常驻进程。


### 4.3 双端并发与防队头阻塞模型

- **写队列两级优先（双端一致）**：
  - 每条连接独立一个写任务（Rust写循环、Java单个写线程），顺序消费两个有界队列：
    1. **高优队列（`high_tx`，容量256）**：`Hello`、`Ping`、`Pong`、`Cancel`、`Event`、以及单帧`RpcReq`/`RpcResp`/`RpcErr`。
    2. **分片队列（`bulk_tx`，容量64）**：大包切出来的`64KiB` `0x07 Chunk`（以及开启`MORE=1`的大包首帧）。
  - 每写完一片先检查控制队列，限制连续高优帧数量，避免大包一直得不到发送机会。保留心跳、关停、取消与最终回执的发送容量。以混合负载下的排队时间和端到端P99实测验收。
- **取消顺序**。写任务串行裁定首帧和取消的先后。首帧尚未开始写时原子撤掉整个请求，本地完成取消，不发送`Cancel`。首帧已开始写时先写完整帧，撤掉未发续片，再送`Cancel`。响应发送方收到取消时同样移除未发分片。收到对端提前拒绝也停止续传。
- **取消与完成竞态**。每个请求只完成一次。保留有界的已终止ID记录，跳过这些ID的复用，丢弃对应的迟到片、迟到响应和重复取消。DM写操作另按操作ID确认是否释放写权限，传输取消不代表磁盘写入已撤销。
- **MC侧线程安全**。
  - Socket读写和分片重组在后台完成，严禁在Render Thread或Client Tick Thread做阻塞I/O。
  - 需要访问世界、实体、GUI、OpenGL截屏的handler通过`Minecraft.getInstance().execute(...)`投递到主线程，完成后把结果填回`CompletableFuture`由虚拟线程异步写回。
  - 高频非关键事件（如进度上报）在进入写队列前支持按`topic`合并最新值，写队列满时丢旧保新，绝不拖卡游戏帧率。

---

## 5. 业务命名空间与首批收口契约

所有业务路由采用`namespace.action`格式，按需扩展，无需改动帧层：

| 命名空间 | 方法 / 事件 | 方向 | 编码 | 职责与替代对象 |
| --- | --- | --- | --- | --- |
| `lifecycle` | `Event lifecycle.ready` | MC→RDI | `JSON` | 携带`operations`数组，按会话列出可用的游戏操作ID。仅协商`game.v1`后读取 |
| `lifecycle` | `Event lifecycle.state` | MC→RDI | `JSON` | 上报游戏状态切换（`loading` / `title` / `singleplayer` / `multiplayer`） |
| `lifecycle` | `RpcReq lifecycle.shutdown` | RDI→MC | `JSON` | 携带`reason`，幂等请求正常退出，回复`accepted`表示已接收 |
| `lifecycle` | `Event lifecycle.shutdown_progress` | MC→RDI | `JSON` | 退出阶段`saving_world`、`final_sync`、`finished`，同步时携带`remainingMs`，结束时报告`confirmed`、`failed`、`unknown`或`not_applicable`。最终结果不可合并丢弃 |
| `lifecycle` | `Event lifecycle.crash` | MC→RDI | `JSON` | 崩前上报摘要与崩溃报告路径 |
| `game.v1` | `player.get`、`screen.click`、`recipe.query`等 | RDI→MC | `JSON` | [操作对照表](../common/game-api/methods.json)定义允许的方法，JVM只做采集、实时检查和执行 |
| `window` | `RpcReq window.set_title` | RDI→MC | `JSON` | 运行期动态更新游戏窗口标题（`-Drdi.window.title`留作首帧兜底） |
| `window` | `RpcReq window.set_icon` | RDI→MC | `JSON_BIN` | 运行期动态更新窗口图标 |
| `screenshot` | `RpcReq screenshot.capture` | RDI→MC | `JSON`→`JSON_BIN` | 采集当前游戏画面，以`JSON_BIN`+`64KiB Chunk`返回元信息与PNG裸字节，零Base64 |
| `dm` | `dm.query` | RDI→MC | `JSON` | 报告托管状态、房间和会话标识、存档布局与写入方。传入过期的`sessionId`时拒绝 |
| `dm` | `dm.inspect` | MC→RDI | `JSON` | 恢复时只读核对已冻结的最终上传包，游戏持有离线锁。启动器从实例和房间ID推导固定位置，校验元数据、版本、大小和摘要，不读活动世界。游戏仍负责原有校验、玩家选择和全部写入 |
| `dm` | `dm.attach`、`dm.detach` | MC→RDI | `JSON` | 绑定本次启动的账号、规范origin、房间、布局和双方支持的操作。解绑等待未完成任务释放资源 |
| `dm` | `dm.operation`、`dm.cancel` | MC→RDI | `JSON` | 按`dmSessionId`和`operationId`读取进度或请求取消。收到`cancelling`时仍须等任务结束 |
| `dm` | `Event dm.status` | MC→RDI | `JSON` | 最多每2秒采样一次`dm.query`，仅发送变化。游戏菜单显示当前会话的阶段、确认版本和失败原因 |
| `dm` | `dm.prefetch` | MC→RDI | `JSON` | 仅显式本地访客试验可请求一次预下载。返回操作状态，完成后提供确认版本、下次轮询间隔和接收字节数 |

`dm.query`和`dm.inspect`保留`dm.v1`兼容路径。其他DM消息还需`dm.session.v1`，仅向已绑定启动身份且提供处理器的实例协商。会话样本见[固定JSON](../common/dm-client-vectors/session.json)，启用范围见[内嵌DM计划](dm/launcher-embedded-rust.md)。

[启动器游戏工具](../client/launcher/src/mcp/game.rs)由Rust注册、校验、执行和格式化。每次调用都会核对目标会话的`operations`，截图另需`screenshot.v1`。游戏返回PNG原始字节，启动器按需缩放，只在对外返回时编码Base64。开发与正式环境统一使用启动器MCP。详见[RMCP迁移与验收](rmcp-rust.md)。

---

## 6. 代码落位与仓库边界

### 6.1 跨端测试向量（Single Source of Truth）
- 新增 `common/ipc-vectors/`（沿用[common/dm-v3-vectors](../common/dm-v3-vectors)做法）：
  - `README.md`：向量清单与生成/校验说明。
  - `vectors/*.bin`和`manifest.json`覆盖9种基础包、三种编码、跨帧序列，以及`len=0`、超长、未知包号、非零保留位（含`meta=0x08`）、`req_id=0`、非法`json_len`、截断等反例。
  - Rust单测和Java25单测共同读取同一目录校验字节级完全一致。

### 6.2 启动器侧（Rust：`client/launcher/`）
新增独立子模块 `client/launcher/src/ipc/`（不引用Slint类型，方便单元测试和MCP调用）：
- `wire.rs`：协议常量、`Packet`枚举、`Meta`位域、纯无状态`encode`/`decode`与分帧校验。
- `chunk.rs`负责64KiB切片、`ChunkAssembler`重组、并发与字节预算、无进展超时和释放。
- `server.rs`：启动器全局单实例`127.0.0.1:0` `TcpListener`、待绑定会话登记表（`instanceId -> ExpectedSession`）、`Hello`校验与连接生命周期管理。
- `session.rs`：单连接双优先写队列（`high_tx` + `bulk_tx`）、在途`req_id` `oneshot`匹配、超时与`Cancel`、心跳保活。
- `play/lifecycle.rs`协调退出，`play/dm_ipc.rs`负责冻结包只读校验，`mcp/game.rs`负责工具调度、结果展示和截图。
- `tests.rs`：加载`common/ipc-vectors/`做交叉测试 + 环回并发/分片/断连测试。

**现有文件接入点**：
- [mc_launch/mod.rs](../client/launcher/src/mc_launch/mod.rs)在创建游戏时绑定进程保护。按调用场景区分游戏、[安装程序](../client/launcher/src/mc_install/loader.rs)与[整合包测试](../client/launcher/src/upload/tester.rs)，避免对共享的`spawn`入口一律启用游戏IPC。
- [client/launcher/src/play/room.rs](../client/launcher/src/play/room.rs)与[client/launcher/src/play/mod.rs](../client/launcher/src/play/mod.rs)：登记IPC期望会话，注入`-Drdi.ipc.port`、`-Drdi.ipc.instance`、`-Drdi.ipc.launcherPid`和`-Drdi.ipc.launcherStartedAt`并过滤`extra_jvm_args`里的`-Drdi.ipc.*`；会话保存`ipc::Session`；`GameAi`从依赖`game_mcp_url`抓日志切换为由`lifecycle.ready`驱动，并逐步移除`GameAi::Recovered`与不再需要的跨崩溃接管假设。
- [closing.rs](../client/launcher/src/closing.rs)、[app.rs](../client/launcher/src/app.rs)、[main.rs](../client/launcher/src/main.rs)共用退出协调，移除常规退出直接`stop_all(true)`的路径。[startup.rs](../client/launcher/src/startup.rs)最多等候90秒，关闭期间每5秒刷新一次标记并保留单实例锁。[restart.rs](../client/launcher/src/play/restart.rs)改用相同阶段状态，取消固定10秒后强杀。
- [游戏操作客户端](../client/launcher/src/game/mod.rs)复用`ipc::Session`。启动器本地计算资源匹配和配方树，按游戏会话隔离索引。

### 6.3 MC客户端侧（Java25+：`client/mc/`）
- 在[client/mc/common](../client/mc/common)下新增新包 `calebxzau.rdi.mc.ipc`（遵循仓库规则：新包使用`calebxzau.*`，零第三方依赖，仅依赖JDK25标准库）：
  - `IpcConstants.java`：协议版本、帧长与上限常量。
  - `IpcMeta.java`处理`codec`与`MORE`，拒绝非零保留位，提供`JSON_BIN`切分拼装工具。
  - `Packet.java`：`sealed interface Packet permits Hello, Ping, Pong, RpcReq, RpcResp, RpcErr, Event, Chunk, Cancel`及对应`record`。
  - `FrameCodec.java`：基于`DataInputStream`/`DataOutputStream`（或`ByteBuffer`）的无状态定长编解码。
  - `ChunkAssembler.java`按`req_id`重组，与Rust端共用限额和释放规则。
  - `IpcClient.java`负责引导、后台收发、`CompletableFuture`匹配、取消、路由和通信健康状态。
  - `ParentProcessGuard.java`独立监听启动器退出，按第4.2节处理身份不明和进程死亡。
- **构建边界**。为[共享模块](../client/mc/common/build.gradle)提供独立IPC源码集和JUnit5测试，避免[1.7.10 Forge](../client/mc/1.7.10-forge/build.gradle.kts)直接纳入`common/src/main/java`时连带编译IPC。核对[1.20.1 Forge](../client/mc/1.20.1-forge/build.gradle)对共享模块和Kotlin目标的Java21覆盖，按Java25运行要求验证编译、打包和实际加载。[Fabric](../client/mc/1.20.1-fabric/build.gradle)和[NeoForge](../client/mc/1.21.1-neoforge/build.gradle)已有Java25工具链。
- **版本适配层接入顺序**：
  1. `client/mc/1.21.1-neoforge`（[RDIMain.kt](../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzhou/rdi/mc/client/RDIMain.kt)）：首个完整接入，绑定`IpcClient`启动、主线程调度器、`GameOperations`具体操作、`window.*`、`screenshot.capture`和`lifecycle.shutdown`。
  2. `client/mc/1.20.1-forge`与`client/mc/1.20.1-fabric`：复用`calebxzau.rdi.mc.ipc`与游戏操作分发器，仅写薄生命周期/主线程/窗口适配。
  3. `client/mc/26.1.2-neoforge`待Core可运行后复用同一协议层接入。

---

## 7. 分阶段实施路线与验收清单

### M0：协议样本与测试向量
- [x] 固定编码、内存预算、取消顺序与退出状态。在`common/ipc-vectors/`落地参考样本和反例，为Java25共享IPC源码集补齐测试入口。

### M1：基础协议与生命周期
- [x] Rust和Java完成编解码、握手、心跳、单帧RPC与事件、取消及进程保护。双端交叉验证基础帧，分片派发在M2启用。
- [x] Windows开发环境使用本机探针连接1.21.1 NeoForge，验证双开、重复关停、返回标题再关停和仅断开IPC。单人世界重开两次，均读回物品和方块，三轮存档分别有1369条区块记录通过扇区和解压检查。
- [x] Linux测试JVM暂停约25秒后原连接恢复。Windows验证Job绑定后隔离回收，Linux验证创建线程存活和父进程退出回收。
- [x] 复用游戏退出回调。单测覆盖本地保存超过15秒后另起20秒最终同步计时，重试不延长。Slint预览通过MCP点击启动器关闭，确认遮罩与正常退出。
- [ ] 实际房主分别从游戏X和启动器X退出，验收真实存档同步、重启及超时后两个按钮的操作。

### M2：分片、RMCP、截图与窗口控制
- [x] 双端测试分片、取消、迟到片、共享预算和无进展超时。[跨进程测试](../common/ipc-vectors/README.md)覆盖16+32MiB和32+32MiB同时回显。
- [x] M2时通过`mcp.call`转发，已在[RMCP迁移](rmcp-rust.md)中移除。接入`screenshot.capture`、`window.set_title`和`window.set_icon`。实机验证工具列表、标题和截图。NeoForge两实例共10张2560×1440截图，耗时中位数279.5ms。渲染帧间隔P95从两端基线18ms变为19ms和18ms。
- [x] 2026-12-26混合负载，30张2～4MiB合成图与1000个控制请求并发。Windows启动器排队P99为0.362ms，往返P99为6.876ms。WSL分别为0.136ms和25.432ms。每20ms采样，Windows的Rust和Java进程RSS峰值分别为18.8MiB和410.0MiB，WSL分别为33.3MiB和220.7MiB。数值包含整个测试进程，不能当作IPC增量。
- [ ] 补测断连后持续内存占用、图标实机切换与全部工具结果等价性。

### M3：DM交接与崩溃恢复
- [x] 对接[DM计划](dm/launcher-embedded-rust.md)的P2只读通道。游戏仍是唯一写入方。验证冻结包校验及元数据变化，启动器拉起三个测试JVM分别模拟同步成功、失败和回执丢失。
- [ ] 本地联机验证最终同步超时、崩溃后重开和真实待上传包恢复。
- [x] 清理跨崩溃接管和`GameAi::Recovered`路径，回归`running_games.json`的版本占用、整合包修复及旧运行库清理保护。

### M4：全1.20+版本铺开与清理
- [x] 接入1.20.1 Forge和Fabric，移除启动器对`stdout`中`AI MCP URL:`的抓取依赖。Forge使用JDK25工具链，生成Java21字节码以通过重混淆。
- [x] Windows离线开发环境通过本机探针完成握手、工具列表、截图和正常退出。Forge返回30项工具，Fabric返回11项。Forge开发日志仍有Mixin配置和字段映射报错，尚未验证发行包。
- [x] Linux x86_64和macOS ARM64交叉检查通过。Linux已链接，macOS缺少Xcode SDK，未完成链接及真机验证。
- [ ] 26.1.2 NeoForge在具备可运行Core后接入。
- [ ] 在Windows、Linux、macOS完成多开隔离、粘包、半包、超限断连、正常退出及强杀后的进程残留检查，按第4.2节记录平台差异。

---

## 8. 与初版草案（2026-12-24）及关联计划的差异备忘

| 主题 | 初版草案（`fd49bd4e8`） | 本版方案 |
| --- | --- | --- |
| 引导与鉴权 | stdin首帧 + 一次性凭据 + 受限会合文件 | `-Drdi.ipc.port`/`-Drdi.ipc.instance` JVM参数，无鉴权 |
| 帧与编码 | `4B len` + 纯JSON | `4B len` + `1B packet_id`，9种基础包，三种正文编码，64KiB分片，IPC层不压缩正文 |
| 生命周期与重连 | 启动器崩溃后通过会合文件重连并维护连接代次 | 正常关闭先存盘，崩溃靠进程保护，通信异常独立处理，不重连 |
| Java与MC范围 | 兼顾老Core及较低JDK | 统一Java25+（虚拟线程、`sealed interface`）、仅支持MC1.20+、双端强更 |

[DM计划](dm/launcher-embedded-rust.md)保留磁盘事务与崩溃后重开恢复。IPC连接结束不改变DM权威版本、写入归属或未确认提交的核查规则。

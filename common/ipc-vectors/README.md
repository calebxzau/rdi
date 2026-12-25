# RDI IPC v1跨端测试样本

Rust和Java25共用[协议第3节](../../plans/rdi-ipc.md)的二进制样本。读取[manifest.json](manifest.json)中的`vectors`，按`file`相对本目录定位文件。每条记录的`name`唯一，`kind`决定校验方式。

| kind | 数量 | 校验方式 |
| --- | ---: | --- |
| `valid` | 28 | 解码一帧，核对字段，重新编码并逐字节比较整个文件 |
| `invalid` | 47 | 将整个文件交给单帧解码器，预期拒绝，包括缺失或多余的字节 |
| `sequence` | 9 | 按帧长切分，逐帧解码，再检查重组或取消结果 |

## 生成与校验

在仓库根目录执行以下命令。生成器只用Python 3标准库，输入固定，文件顺序和内容可复现。第一条命令写入清单和样本，第二条只读并核对所有字节，检查缺失和多余的`.bin`文件。

```sh
python3 common/ipc-vectors/generate.py
python3 common/ipc-vectors/generate.py --check
```

## 双端互操作

在`client/launcher`目录使用Windows Cargo和JDK25。Java不在PATH时，将`RDI_IPC_JDK`设为JDK目录。

```powershell
cargo test --locked --bin start ipc::
cargo test --locked --bin start ipc::interop -- --ignored --nocapture
cargo test --locked --bin start managed_java_shutdown -- --ignored --nocapture
```

[Interop.java](interop/Interop.java)与实际Java客户端一起编译。混合负载测试用30次2～4MiB合成图像响应穿插1000个控制请求，输出启动器写队列等待P99、往返P99和两端进程驻留内存采样峰值。采样结束后再校验两组并发回显（16+32MiB和32+32MiB）。Linux另测JVM暂停后恢复。关停测试使用启动器的游戏启动入口和三个独立JVM，覆盖最终回执成功、失败和丢失。它们不打开真实存档。

在`client/mc/1.21.1-neoforge`目录运行`.\gradlew.bat :c-mc-common:ipcTest`，单独验证Java编解码、队列、重组及会话状态。

## 单帧样本

所有整数均为无符号大端序。前4字节的`len`包含包号和负载，单帧总长为`4 + len`。例如`ping`的完整字节为`00 00 00 09 01 fe dc ba 98 76 54 32 10`，`pong`只将包号改为`02`。

- `hello_mc`和`hello_launcher`给出两端的握手负载，版本为`00 01`。会话负责版本和实例匹配。
- `rpc_req_*`、`rpc_resp_*`和`event_*`覆盖JSON、RAW、JSON_BIN。JSON按UTF-8原样传递。JSON_BIN以4字节元数据长度开头，后接UTF-8元数据和原始二进制。未分片RAW允许空正文。
- `rpc_req_json`和`rpc_err`使用请求ID`0x89abcdef`，`cancel`使用`0xffffffff`。中文方法名、错误消息和元数据用于检查UTF-8字节长度。
- `event_max_frame`的`len`为262144。`*_max_method`、`*_max_topic`和`*_max_code`覆盖256字节名称上限。
- `rpc_req_more`、`rpc_resp_more`和`chunk_more`各携带65536字节正文。`chunk_tail_one`和`chunk_tail_full`覆盖尾片的1字节和65536字节边界。
- 反例覆盖零长度、超长、截断、尾部多余字节、未知包号、零请求ID、空名称、名称超长、非法UTF-8、空JSON、非法`json_len`、短续片和超长正文。特别检查`meta=0x08`、保留编码3、Event的MORE位和Chunk的保留位。

## 跨帧序列

序列从握手完成后开始，每个文件独立。全部帧都能单独解码。单条消息最多512帧，含首帧。非尾片正文固定为65536字节。分片JSON和JSON_BIN在重组完成后检查正文。

| 样本 | 预期结果 |
| --- | --- |
| `request_65537` | 请求1重组为65537字节，尾片为`ff` |
| `response_131072` | 响应1重组为两个连续的65536字节块 |
| `interleaved` | 请求1和响应2交错传输，中间插入Ping。响应2先完成，长度为65538字节。请求1随后完成，长度为131073字节 |
| `json_bin_split_utf8` | 元数据中的“图”跨帧，重组后元数据可正常解码，二进制为`00 ff` |
| `cancel_mid_request` | 取消请求1并释放重组缓冲，丢弃迟到尾片和重复取消 |
| `cancel_after_request` | 请求1完成重组后收到取消，重组结果只交付一次。业务处理仍在进行时可响应取消 |
| `cancel_then_late_response` | 按双向时序回放。调用方发出请求1及取消，随后收到响应1。调用方只完成一次，结果为取消 |
| `orphan_chunk` | Ping后收到无对应首帧的Chunk，连接报协议错误 |
| `json_bin_overrun_after_reassembly` | 元数据声明65536字节，重组后长度前缀之后只有65533字节，拒绝派发 |

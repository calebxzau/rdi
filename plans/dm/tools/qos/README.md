# DM回环弱网实验

在本目录运行 `py -3.13 -B -m unittest -v test_lab test_periodic`。Linux用 `python3` 代替 `py -3.13`。测试只启动本地回环服务，覆盖共享带宽、故障隔离、上传截断及丢回执后的恢复。

```python
from lab import Lab

with Lab("Q2", seed=7) as lab:
    master = lab.listen("host", "direct", "master", 18080)
    gateway = lab.listen("host", "direct", "gateway", 19090)
    backup = lab.listen("host", "accelerated", "gateway", 19090)
    lab.set_fault("host", "direct", "blackhole", service="gateway", duration_s=3)
    lab.set_upload_limit("host", 250_000)
    print(lab.stats())
```

对应本机后端端口为18080和19090。将客户端连接到返回的127.0.0.1端口，可用 `port=` 固定监听端口。退出上下文时关闭监听器、连接和计时器。两条线路独立设障。同一玩家的所有连接按方向共享带宽，其他玩家独立计量。

| 档位 | 下行B/s | 上行B/s | RTT | 单向抖动 | 周期行为 |
| --- | ---: | ---: | ---: | ---: | --- |
| Q0 | 无限制 | 无限制 | 0ms | 0ms | 无 |
| Q1 | 10,000,000 | 2,000,000 | 60ms | ±5ms | 无 |
| Q2 | 2,000,000 | 600,000 | 110ms | ±10ms | 无 |
| Q3 | 800,000 | 250,000 | 180ms | ±20ms | 无 |
| Q4 | 400,000 | 100,000 | 300ms | ±30ms | 无 |
| Q5 | 2,000,000 | 600,000 | 110ms | ±10ms | 每5秒的最后1秒停顿 |
| Q6 | 2,000,000 | 600,000 | 110ms | ±10ms | 每10秒的最后2秒断流 |

按TCP字节流分块注入单向延迟和抖动，保持顺序。周期从Lab启动计时。手动设障默认持续到下次设置，指定 `duration_s` 后自动恢复预设。省略 `service` 时作用于该线路的全部服务。

- `normal` 恢复转发。手动设置时覆盖周期故障。
- `pause` 暂停转发，保留连接。
- `disconnect` 关闭现有连接，立即关闭新接受的连接。
- `blackhole` 暂停现有连接，新连接只接受前端请求并等待超时，恢复时关闭这些新连接。

默认各连接分块轮流获取带宽。指定 `upload_fifo_bytes=1024**2` 可模拟每玩家1MiB共享上行FIFO，队首停顿会阻塞后续游戏流量。容量范围32KiB至16MiB。上行速率可在传输期间调整为1000至100000000B/s。

`lab.stats()` 返回可序列化字典。按监听器记录已接受、活跃连接、错误次数、最近错误和各方向转发字节。按玩家记录速率上限、累计转发字节以及当前和峰值排队字节。转发量以写入目标TCP套接字的完整分块计量，排队量只含模拟器队列，系统套接字缓冲另计。

`events`最多保留最近4096条事件，`events_dropped`记录淘汰数。可按`connection`、`role`、`path`、`service`、`direction`和`phase`筛选，按`monotonic_ns`算间隔，按`time_ns`对照游戏日志。传输失败看`pipe-error`和`error_type`，只记录异常类名，不记录异常消息、请求头或正文。一次失败可能同时产生方向事件和连接结束事件，按连接号核对。

## 真实时间验证HTTP恢复

先按[实机工具说明](../live/README.md)构建NeoForge开发JAR并导出类路径。用该文的`$core`、`$classpath`和JDK 25在仓库根目录执行以下命令。探针调用游戏里的`DmHttpRoute`，两个HTTP监听器都只绑定回环，不需要启动Minecraft。

```powershell
$deps = ((Get-Content $classpath -Last 1).Split(';') |
    Where-Object { $_ -match '/(slf4j-api|kotlin-stdlib)/' }) -join ';'
java.exe -cp "$core;$deps" plans/dm/tools/qos/RealCooldown.java
if ($LASTEXITCODE) { throw 'Real cooldown check failed' }
```

首次加速GET收到504后读请求转直连。实际等待5分钟后先发一次POST，仍须走直连。接下来的GET探测成功后，下一次POST才回加速。两条线路应各收到3个请求，并打印`real cooldown OK`。

## Linux包级验证

在支持非特权用户和网络命名空间的Linux上运行 `timeout 30 sh netem.sh`。依赖 `unshare`、`ip`、`tc`、`python3` 和内核netem。脚本只在临时网络命名空间的回环接口设置20ms±2ms延迟和2%随机丢包，退出时自动回收。检查100次TCP回显与 `tc -s` 输出的 `dropped` 计数。短样本可能出现零次丢包。上面的Python模拟器只处理TCP字节流，包级丢包和重传由此独立实验测量。

要在同一命名空间验证实际隧道，在`common/dm-rs`执行`cargo test --locked --offline --features client --lib --no-run`，在`server/dm-gateway`执行`cargo test --locked --offline --no-run`。将两次输出的测试二进制路径依次传给脚本。

```sh
timeout 90 sh netem.sh "$DM_TEST_BINARY" "$GATEWAY_TEST_BINARY"
```

脚本核对测试名，依次验证加速入口不可达后的回退、多访客双向转发和半关闭、切线后重新确认、探活不占访客名额。内核丢包随机，记录末尾的实际丢包数。

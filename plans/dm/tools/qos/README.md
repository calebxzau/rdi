# DM回环弱网实验

在本目录运行 `py -3.13 -B -m unittest -v test_lab`。Linux用 `python3` 代替 `py -3.13`。测试只启动本地TCP回显服务。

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

## Linux包级验证

在支持非特权用户和网络命名空间的Linux上运行 `timeout 30 sh netem.sh`。依赖 `unshare`、`ip`、`tc`、`python3` 和内核netem。脚本只在临时网络命名空间的回环接口设置20ms±2ms延迟和2%随机丢包，退出时自动回收。检查100次TCP回显与 `tc -s` 输出的 `dropped` 计数。短样本可能出现零次丢包。上面的Python模拟器只处理TCP字节流，包级丢包和重传由此独立实验测量。

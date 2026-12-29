# DM v3协议互操作样本

对应[实施计划第2节](../../plans/dm-world-prefetch-and-delta-sync-v3.md#L42)。Kotlin和Rust各自从相同的合成数据生成一份十六进制样本。每行用等号分隔名称和字节。测试会读取两份样本，同时验证当前编码器的输出。

## 复测

传输时，非空Raw仅在独立Zstd帧更小时使用codec 1。Raw对象入池仍写原始字节。
DMUP仅在当前会话的`GET /world-checkpoint/status`明确返回`data.uploadDictionary=true`时才允许使用codec 3。
字典来自基准清单中同位置、同类型的非Raw对象。字典帧必须有校验和，且发送端只在帧更小时采用。
旧协议互读、重试和历史样本的复测见[传输压缩离线复核](../../plans/dm/codec-validation.md)。

在 `common/dm-rs` 下执行共享协议测试

```sh
cargo test --locked --lib wire
```

在 `client/mc/1.21.1-neoforge` 下通过Windows PowerShell执行

```powershell
.\gradlew.bat :test --tests 'calebxzau.rdi.mc.client.dm.v3.*'
```

重新生成时，将对应平台的环境变量 `DM_V3_EXPORT` 指向一个临时文件，Gradle加上 `--rerun-tasks`。比较新旧内容，再决定是否替换固定样本。两端独立输出，避免彼此覆盖。

## 样本内容

- `numbers` 覆盖无符号ULEB128、ZigZag和整数边界。
- `base`、`target`、`delta` 覆盖127至128的跨字节序号、负区域坐标、槽位0和1023、Mod维度、中文路径公共字节前缀、空文件和目录。样本将NBT当作不透明字节，未验证Minecraft存档语义。
- `manifestSha1`、`changesSha1`、`sync`、`entries` 和上述未压缩数据必须逐字节相同。
- `initial`、`upload`、`patch`、`world`、`batch` 以两端解码、还原和校验成功为准。Zstd库的编码结果可能不同。`uploadSha1` 校验各自的DMUP原始流，重试应复用已保存的上传字节。
- `patch` 的三个载荷依次为同槽位旧内容作字典的差量、改名后复用基准对象、独立完整帧。

## 编解码约定

- 未标明宽度的流内长度均使用最短无符号u32 VarInt。JSON使用UTF-8，每段最多8MiB，保留原始字节。DMIN尾摘要覆盖尾摘要之前的全部字节。
- 空RAW占据条目编号，DMIN、DMUP、DMPT中写RAW和零长度，DMWD中只写编号。对象池和补缺请求跳过空文件。
- RAW使用文件原字节。NBT使用经过DM处理的未压缩完整NBT字节。采集端负责识别已知文件、移除level.dat及备份的Data.Player，物化端按原版文件格式重新封装。未知Mod文件保留为RAW。
- 接收回调只写暂存区。整流校验通过后才能发布。若同键已在暂存区或对象池中存在，调用ObjectRef.verify或Object::verify传入原有解压内容逐字节比较。仅独立完整帧可直接入池，字典补丁必须先还原。

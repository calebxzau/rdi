# DM存档恢复与回退验证

2026-12-26，基线`621f8331`，包含`082ceccb`的接管核验和`cf2e0062`的目录恢复。测试使用本机临时数据库、回环服务与已关闭实例的副本。启动器6.10.1仅在明确选中的debug实例启用写入。本页记录归档Core中Kotlin存档类的离线验证。1.21.1 NeoForge各轮Core摘要、写入方、隧道及[旧Core实机重开和上传](launcher-embedded-validation.md#故障与恢复)见[实机记录](launcher-embedded-validation.md#本轮构建输入)。

本页样本路径以[本机归档](tools/live/README.md#本机归档)为准。用例目录位于`replay/`，历史Core位于`binaries/`。

## 共享库与故障测试

| 范围 | 结果 |
| --- | --- |
| WSL `common/dm-rs`默认配置 | 9项通过 |
| WSL `client`库，带P0样本及Java双向文件锁 | 119项通过，0忽略，含21项本机隧道测试 |
| Windows `client`库，带P0样本及Java双向文件锁 | 117项通过，0忽略，含Windows目录占用测试。两边的平台专用测试不同 |
| [独立回执测试](../../common/dm-rs/tests/checkpoint.rs) | 1项通过。模拟服务端已提交但响应丢失，重新打开对象池后核账，上传POST仅一次 |
| [Kotlin实机批次重放](../../common/dm-rs/tests/live_capture.rs)及[离线缓存还原](../../common/dm-rs/tests/game_cache.rs) | 各1项通过。使用`dm14`原始捕获与服务端独立清单 |
| NeoForge `dm.v3.ProtocolTest` | 本轮JUnit XML记录8项通过，含双向向量校验 |

[提交事务](../../common/dm-rs/src/client/submit/tests.rs)覆盖重注册前核对完整版本、旧会话回执、最终包重封、超时以及清理中断。原基准仍有效时，旧周期包在新会话核账后重新采集。最终包只改会话UUID的16字节。已确认目标直接结算，原退出流程保留同一个20秒截止时间并写入`Clean`。游戏重新开档后，恢复的旧包结算为`Hosting`。同序号的cycle或摘要冲突、身份变更和未确认的上传均保留现场。

[恢复测试](../../common/dm-rs/src/client/session/tests.rs)覆盖选择期间释放锁、二次核验、失效选项、原版世界锁、目录移动中断、救援副本及旧包重开。[候选测试](../../common/dm-rs/src/client/takeover/tests.rs)覆盖租约失效、权限撤销与落选重进。若房主在离线查询和申请之间上线，启动器等待有效游戏端口。首次P34验证发现`HostOnline`的返回值变更破坏已有调用约定。恢复`Decision::Reconnect`后，由启动器核对端口，复测通过。[区块竞态](../../common/dm-rs/src/client/sync_chunks/tests.rs)模拟读回原revision后另一名玩家先提交，重试遇到冲突后重新读取，保留对方所有权。

## 协议向量与P0回放

[固定向量](../../common/dm-v3-vectors/README.md)由两端分别读取。当前WSL的Rust导出与仓库Kotlin样本逐字节相同，SHA-256为`c57a8822278d2768aabf4a2927abca7aed25c4b1385e81d4dafc184751486081`。与仓库原Rust向量的差异限于5个压缩流及对应的`uploadSha1`。未压缩数据、目标清单和对象验证均通过。保留了两份原始向量。

P0使用旧提交`d64ef6c6`的固定合成样本，按实际响应体计量。冷下载8437字节，热缓存4字节，连续补丁449字节，断流后补齐4160字节，单项修复240字节。各路径得到相同的第3版清单。这里的字节数只覆盖样本响应体。

实机样本`dm14`的Kotlin建房、周期及最终包分别为18044、14844、18517字节。Rust重放冻结批次，固定原cycle后3份归档逐字节相同。独立分配新cycle时分别为18044、14845、18518字节。还原时本机缓存与服务端第3版清单一致，manifest SHA-1为`47972ae1f82a6afe63e9f3d7458f914707e0a9ba`。

## 服务与HTTP互通

Windows Cargo在仓库模块目录执行。使用一次性PostgreSQL 18.4容器，仅绑定`127.0.0.1`随机端口。测试结束后停止容器。

| 范围 | 结果 |
| --- | --- |
| `server/dm-master` | 全量94项通过，0忽略，包含PG集成 |
| `server/dm-gateway` | `cargo check`通过，22项测试通过 |
| [旧版编解码器](tools/p1-legacy.rs) | 1项通过，覆盖建房重放、成员权限、下载、补缺、DMUP回执、竞选及换主后旧会话拒绝 |
| [当前Rust客户端](tools/p34-interop.rs) | 1项通过，覆盖冻结批次、DMIN、DMWD、DMPT、缺项补齐、失去回执后的单次上传、接管及最终确认 |

两项HTTP测试在同一份临时源码副本中分别运行，使用真实Axum路由和隔离PG。网关注册与在线状态由测试驱动发送。网关独立回归覆盖连接转发和注册生命周期。

## 旧Core回退与真实挂起包

`old4`所用的旧Core已归档至`binaries/previous.jar`，输入JAR的SHA-256为`558fd99ca8e9fdce04f7442d5c8fa3c458cc5936b4dd0b92297a73ac68fa1148`。通过JDK25直接调用旧版`DmWorldCache`和`DmWorldSession`。每次复制闭服实例的`rdi/dm`到独立目录，核对源目录、复制结果与测试后的源目录。比较时按相对路径排序，逐文件计入路径及文件内容SHA-256。

| 输入 | 读取端 | 结果 |
| --- | --- | --- |
| `old4/host`旧Kotlin缓存 | Rust | 第3版与服务端清单一致，离线还原成功 |
| `dm19/host`Rust缓存 | 旧Kotlin | 第3版`Clean`，完整校验后重开为`Hosting` |
| `dm22/guest`接任房主的Rust缓存 | 旧Kotlin | 第5版`Clean`，完整校验后重开为`Hosting` |
| `dm24/host`最终保存超时的Rust缓存 | Rust及旧Kotlin各一份副本 | 两端都识别`CompleteUpload`并从第2版基准恢复第3版。原包保留，等待新会话核账 |

`dm24`服务端第2版manifest SHA-1为`b8dea7f877f486f552b081aaeb7f6517a37b36ba`。挂起包6808字节，SHA-1为`b11881f4c5517c2bc670bc0a8efc375c49347b95`，两份还原副本和原件一致。第3版目标manifest SHA-1为`2654355c8bfd778dc966bf61cad014aa0daa4810`。两份物化世界排除`session.lock`后各22个文件。对`*.dat`解压后比较，21个文件字节一致。`level.dat_old`的NBT字段顺序有差异，按名称和类型逐项比较相同。`level.dat`和备份均无`Data.Player`。

WSL在Windows挂载盘上执行目录原子改名时返回`EINVAL`，换到WSL本地`/tmp`副本后恢复成功。Kotlin在Windows原生文件系统上执行。此组副本用于离线读取、物化与挂起包保留。另一次dm39实机使用退出已确认的实例做回退。

## Windows原世界目录暂时被占用

cg10在第三次接管时遇到Windows错误5。15:50:20.040已有`install.json`，15:50:20.252游戏报告移动目录失败。原房主的`hosting`中保留第4版，`opening-*`候选是服务端第10版，`rescue`尚无新副本，接管租约已释放。磁盘采样时间为15:50:20.204，可能与移动操作重叠。没有证据确认实际占用进程。

`cf2e0062`将重试限于Windows的访问拒绝、共享冲突及锁冲突。两把DM锁保持到操作完成。每次移动失败立即尝试重新取得世界锁，最多依次等25、75、200毫秒，再校验路径、源目录内容、缓存及权威版本。等待时间不包括重新校验所需时间。无法重新取得世界锁、目录变化、接管失效或重试用尽时中止，保留安装日志。

1. [Windows测试](../../common/dm-rs/src/client/session/tests.rs)持有未共享删除权限的真实目录句柄。第一次失败后分别释放句柄、模拟版本变化以及持续占用。只有首种情况立即安装成功，后两种保留原件及日志。解除占用并恢复原基准后可按日志继续。每种情况都检查原世界只有一个救援副本。
2. [离线实机重放](../../common/dm-rs/tests/game_cache.rs)从cg10复制原世界、缓存和未完成事务，重新安装第10版，复核独立服务端清单，SHA-1为`66bfb5174289a49041af7682b58057c18eaa73b2`。救援副本的第4版元数据和level.dat与原件逐字节相同。第二次恢复没有待办。同时从空目录独立还原到相同的第10版。两次都没有启动游戏。

在Windows的`common/dm-rs`目录使用下面的命令复测。输入必须是已关闭的测试实例，本例路径和origin只对应cg10。

```powershell
$fixture = (Resolve-Path "$HOME/Documents/rdi-archives/dm/replay/cg10").Path
$env:RDI_DM_GAME_CACHE = (Get-Item "$fixture/host/rdi/dm/cache/*/*/01a2b14e-ed23-703c-bd8a-a6ac750f1182").FullName
$env:RDI_DM_SERVER_MANIFEST = (Get-Item "$fixture/data/hosts/*/manifests/10_*.bin").FullName
$env:RDI_DM_TEST_ORIGIN = "http://127.0.0.1:8306/"
$env:RDI_DM_INTERRUPTED_DM = (Resolve-Path "$fixture/host/rdi/dm").Path
try {
    cargo.exe test --locked --offline --features client --test game_cache -- --ignored --nocapture
    if ($LASTEXITCODE) { throw "Journal recovery failed" }
} finally {
    Remove-Item Env:RDI_DM_INTERRUPTED_DM
}
cargo.exe test --locked --offline --features client --test game_cache -- --ignored --nocapture
```

## 复现

在仓库根目录准备独立样本与临时PG测试。两项HTTP脚本各自创建一次性PG18，使用缓存镜像和Windows Cargo。

```bash
bash plans/dm/tools/p0-replay.sh /tmp/dm-recovery-p0
bash plans/dm/tools/p1-legacy.sh
bash plans/dm/tools/p34-interop.sh
```

在WSL中先按[本机归档](tools/live/README.md#本机归档)设置`RDI_DM_ARCHIVE`，再进入`common/dm-rs`执行以下命令。P0样本与Java双向文件锁需有效本机JDK，隧道用例需要回环监听权限。

```bash
cargo test --locked --offline --lib
DM_P0_REPLAY_DIR=/tmp/dm-recovery-p0 RDI_DM_REPLAY_DIR=/tmp/dm-recovery-p0/run-1 \
    DM_V3_EXPORT=/tmp/dm-recovery-rust.txt \
    cargo test --locked --offline --features client --lib -- --include-ignored
cargo test --locked --offline --features client --test checkpoint
RDI_DM_LIVE_CAPTURE_DIR="${RDI_DM_ARCHIVE:?}/replay/dm14/host/captures" RDI_DM_COMPARE_BYTES=1 \
    cargo test --locked --offline --features client --test live_capture -- --ignored --nocapture
```

使用[缓存还原入口](../../common/dm-rs/tests/game_cache.rs)复测`old4`。在`common/dm-rs`执行，测试只向独立临时目录写入。

```bash
RDI_DM_GAME_CACHE=${RDI_DM_ARCHIVE:?}/replay/old4/host/rdi/dm/cache/73519e6c9fbcf00c4b106b663b6dbb8a5e67e28c/6bc17808-4906-630b-1772-175700000000/01a2b0e4-d715-705d-88cf-a3160f5fe3e7 \
RDI_DM_SERVER_MANIFEST=${RDI_DM_ARCHIVE:?}/replay/old4/data/hosts/01a2b0e4-d715-705d-88cf-a3160f5fe3e7/manifests/3_01a2b0e4-eb4e-70b9-93b7-a86d4e26fd68.bin \
RDI_DM_TEST_ORIGIN=http://127.0.0.1:8647/ \
cargo test --locked --offline --features client --test game_cache -- --ignored --nocapture
```

在Windows PowerShell中分别从`server/dm-master`和`server/dm-gateway`执行模块回归。PG初始化参照[HTTP测试脚本](tools/p34-interop.sh)中的回环绑定与清理步骤。

```powershell
# dm-master，DATABASE_URL指向独立临时PG18
cargo.exe test --locked --offline -- --include-ignored

# dm-gateway
cargo.exe check --locked --offline
cargo.exe test --locked --offline
```

[实机工具](tools/live/README.md)可生成新样本。对真实挂起包复测时，在副本上读取`session-meta.json`，核对账号、origin和hostId。旧Core按`DmWorldCache.access`读取`WorldPool.current(true)`，核对服务端版本后执行`DmWorldSession.prepareWithPrompt`，选择`CompleteUpload`。Rust按`session::inspect`、`Recovery::confirm`、`RecoveryPlan::install`顺序操作。两端均使用托管目录，避免在普通单人存档目录中加载ID8区块。

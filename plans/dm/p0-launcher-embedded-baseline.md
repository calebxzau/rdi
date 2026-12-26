# 启动器内嵌DM旧版基线

源码固定在 `d64ef6c686c94745bd3ae1846ace8f60a85c3ef3`。此版本启动器的Cargo版本为6.10.1，DM写入仍由游戏负责。计划中6.10.0指要维持互通的旧发布版。后续本地游戏、PG18与缓存还原结果见[实施与验收记录](launcher-embedded-validation.md)。

### 6.10.0发布包复核

2026-12-26只读核对本机`rdi-release/staging/6.10.0`及`rdi-release/launcher`。三个平台的`source.txt`均指向`ddebdcbba071befbe96b1e5d803d4cd15b06679f`。按各自发布清单解压每个内容文件，长度与SHA-1全部匹配。下列摘要取解压后的启动器。配套旧Core和整套联机仍需核验。

| 平台 | 清单文件数 | 启动器SHA-256 |
| --- | ---: | --- |
| Windows x64 | 8 | `0841ce8c18902109c165a9c374523ffab89ce55bbb1a48733c1f97302eb3cf1c` |
| Linux x64 | 6 | `2b5628a17f5095f91653410642dfbcc6cec41730a142f2aa9fcd2c53518af528` |
| macOS ARM64 | 6 | `8b4018a3838c5d5f6eeabc38f20dc1b69ac0d3d68ccaafc49add167d5390dacd` |

### 同期旧Core与新服务

使用[旧版探针](tools/live/legacy.py)和临时PG18复测了早于游戏IPC的1.21.1 NeoForge Core。历史文件`previous.jar.zst`的SHA-1为`c42718b49888cc27ee1be76c6686c4be6c5c3b7e`，解压后JAR的SHA-1为`69a41a635a88c4a5dc58e6a4a2eb889af47682b7`。启动器清单没有固定该Core的摘要，无法确认两者配套。

| 本机目录，位于`client/launcher/target/` | 操作和结果 |
| --- | --- |
| `old2` | 周期保存后直接调用`mc.stop()`，服务端停在第2版，本机保留托管副本 |
| `old3` | 游戏内先保存返回标题，再关闭游戏，服务端确认第3版 |
| `old4` | 使用`dbd0bac3`的压缩代码重建回环服务，建房、周期及返回标题后退出均通过。周期上传14859字节，最终上传6796字节，PG确认第3版 |

上述用例各启动一个真实游戏JVM，使用临时本机签票。未运行6.10.0启动器或旧版访客。复跑方法见[本机测试说明](tools/live/README.md#旧core)。

### 固定源码基线

| 组件 | 固定源码版本与实测产物 |
| --- | --- |
| 启动器 | 6.10.1。本轮未构建。现存Windows EXE的提交及发布来源未核验 |
| Core | Minecraft 1.21.1、NeoForge 21.1.250、`5-mc-client-1.21.1-neoforge`、开发实例Create 6.0.10+mc1.21.1。本轮未构建。现存JAR的提交及发布来源未核验 |
| dm-master | 0.1.0。隔离源码归档、WSL Rust 1.95.0、`cargo test --locked --offline`、`CARGO_PROFILE_TEST_DEBUG=0`。重放构建的debug二进制SHA-256为 `8d5063784f0ffdebbf99acf0a1cec6ed312e98fcf7cabf1a29d172f27b8a3c9b` |
| dm-gateway | 0.1.0，DMG2。与dm-master同一源码归档和构建参数。测试二进制已构建，已完成本机回环测试 |

## 本次复跑

从仓库根目录执行下列命令。工具只读取Git里的固定源码，写入新建的输出目录，完成后删除临时构建目录。依赖本机Cargo缓存。

```sh
bash plans/dm/tools/p0-replay.sh /tmp/dm-p0-replay-new
cd /tmp/dm-p0-replay-new
sha256sum -c SHA256SUMS
```

[重放用例](tools/p0-replay.rs)调用固定源码中的原版编解码器，用固定测试UUID和合成字节生成DMIN、两个DMUP、两个连续DMPT、DMWD和补缺请求及响应。每次从空目录开始，保留各路径的清单与已校验原始对象。重放从宿主内存中按最多17字节分片读入。断流后保留一个已校验对象，使用同一目标版本的清单补回另外两个对象。热缓存以`Current`响应结束。冷拉、追补丁、单项补缺和断流恢复都核对完整目标清单与每个对象的原始字节。两次复位的目录逐文件一致。样本的NBT字段是合成字节，未打开Minecraft。已运行的结果位于本机 `/tmp/dm-p0-replay-d64ef6c6/`。

| 路径 | 请求体字节 | 响应体字节 |
| --- | ---: | ---: |
| 冷缓存 | 19 | 8437，其中DMWD 8396 |
| 热缓存 | 56 | 4 |
| 两段补丁 | 56 | 449，其中两段分别178和225 |
| 校验目标清单 | 19 | 197 |
| 补1个缺失对象 | 40 | 43 |
| 断流后补2个缺失对象 | 41 | 4156，另有此前收到的4385字节 |

DMIN为12760字节，两次DMUP分别为4322和4369字节。目标清单摘要为 `7a5235ad8b44c759de4a2862f6360e3b54cd6684`，有3个非空对象，原始合计8218字节。统计层为编码后的v3应用负载，与HTTP头、TLS、TCP和游戏转发无关。

在固定源码副本的`server/dm-master/`执行`cargo test --locked --offline --lib`，69通过，31项隔离PG18集成测试未运行。Rust互操作测试读取了仓库的Rust和Kotlin两份公共向量。在`server/dm-gateway/`执行`cargo test --locked --offline`，允许使用回环套接字后22项全部通过。重放用例1项通过。旧实机统计见[P0e](p0e-v3-validation.md)，该轮用的是当时的工作区副本。

### 与新缓存和还原器对照

从`common/dm-rs/`运行以下命令，读取旧版工具的输出。测试使用新的临时缓存，导入旧版DMWD后重新打开，逐字节比对目标清单和三个对象。旧样本的`level.dat`载荷是合成不透明字节，因此也验证还原器能拒绝它并清理候选目录。有效NBT开档前的离线还原由同模块的常规测试覆盖。

```sh
DM_P0_REPLAY_DIR=/tmp/dm-p0-replay-new cargo test --locked --offline --features client p0_baseline_cache_replay -- --ignored
```

## 隔离实机准备

本机仍有 `client/mc/1.21.1-neoforge/build/dm-probe/saves/Probe/`，以及Create的Windows Gradle缓存。只复制Probe模板到一次性实例。在游戏未打开时复位，同一轮的客户端、服务磁盘目录、PG数据库和网络限速状态都使用新实例。原先 `/tmp/dm-v3-evidence/` 的脱敏记录和离线脚本本轮未找到。历史 `build/dm-rollout/` 和 `/tmp/rdi-dm-rollout/` 可用于核对操作顺序。启动参数、旧票据和临时账号需要换成新环境。近期 `/tmp/rdi-ipc-world-test-20261226/world.py` 展示了用单独实例目录及固定classpath启动NeoForge JVM的方式。

使用新建的本地测试账号及签票配置，记录Mod文件的SHA-256和每个客户端实际报告的注册表指纹。运行前保存原始测试模板的摘要、网络限速及延迟参数和每个产物的构建命令。依次安排冷加入、热重连、移除一个候选缓存对象、下载截断、房主关闭换主、挂机恢复及最终保存。每例保留服务与客户端对应的版本、清单、对象摘要和结果。交接时间分开记录旧连接结束到注册，以及注册到访客重进。同步请求、游戏转发和回环IPC分别计数，另记暂存磁盘I/O与峰值空间、游戏帧时间、GC、堆峰值和两个进程的总RSS。

本页的固定源码结果覆盖合成离线重放及旧服务测试。新版PG18回归、真实单房主退出与Rust离线还原已另行记录。正式旧发布版整套互通、网络限速和同条件性能对照仍待安排。之前的双客户端实机完成过3次交接，网关记录分别为15.79、13.95和16.12秒，统计结束于新房主注册。该轮下载与上传数据的应用层统计见[P0e记录](p0e-v3-validation.md#存档传输量与cpu)。

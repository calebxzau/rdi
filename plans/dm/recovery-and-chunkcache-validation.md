# DM恢复与区块缓存验收

2026-12-28，本地隔离环境。游戏端沿用32MiB流式Zstd窗口。网关和Master共用票据校验代码，连接协议保持明文。

## 存档恢复

安装中断后，缓存已验证的版本比安装日志更新，且在线复核一致时，启动器将未完成的候选副本移入救援目录，再恢复原存档。发现目录内容变化、账号不符或租约失效时停止。补传失败后保留恢复选项，直到收到确认。旧上传包缺少意向记录时，仅凭文件名无法证明归属，程序不会自动补传。

缓存回收保护当前、暂存、即将下载和待补传引用的对象。安装事务未完成时暂缓回收。建房安装完成后可删除初始上传包。`Clean`仅表示需要同步的内容已确认，未标记建筑仍可能只存在于本地。程序不按年龄或数量自动删除救援存档。

### 离线查看与导出

退出游戏，在`common/dm-rs`中执行。将`GAME`替换为游戏目录，`ORIGIN`使用原服务地址并保留末尾斜杠，`ACCOUNT`与`HOST`为账号和房间UUID。先列出副本，查看容量、天数、待补传状态和可能重复的副本。

```sh
cargo run --locked --features client --example dm-rescue -- GAME ORIGIN ACCOUNT HOST
```

使用列表中的完整目录名替换`NAME`，选择DM目录外已存在的导出父目录`EXPORT_PARENT`。目标子目录必须不存在。

```sh
cargo run --locked --features client --example dm-rescue -- GAME ORIGIN ACCOUNT HOST NAME EXPORT_PARENT
```

默认保留源副本。只有明确希望本次导出后移除源副本时，才在命令末尾追加`--remove-after-export`。工具会校验两份内容，跳过游戏临时锁文件，拒绝移除待补传副本。无法识别归属的目录会保留并报告。

## 验证记录

|范围|结果|
|---|---|
|共享Rust客户端|Windows 122项单元测试、1项集成测试通过。Linux 123项单元测试、1项集成测试通过。两端各有5项忽略。|
|Windows启动器DM|65项通过，1项忽略|
|Master与隔离PostgreSQL 18|134项通过，包含离线查房与接管并发、区块标记限流和临时文件清理|
|网关及共享配置|网关24项、共享配置和票据14项通过|
|1.20.1 Forge|客户端478项通过、1项跳过，专用服252项通过|
|1.20.1 Fabric|客户端491项、专用服160项通过|
|1.21.1 NeoForge|客户端588项通过|

用[本地实机工具](tools/live/README.md)分别执行三人`rust-rotation`一轮。启用`RDI_DM_LIVE_DEFAULT=1`、`RDI_DM_LIVE_TUNNEL=1`和`RDI_DM_LIVE_ROUNDS=1`。三端均完成换主，数据库最终回执均为`6|t|t`。本轮服务构建早于网关本地验票和Master最后一轮调整。

换主后检查新房主的`Chunk cache logout`日志。Forge发送102次复用请求、确认102次，Fabric发送99次、确认99次，NeoForge发送42次、确认36次。三端记录的`clientFailure`与`reuseTimeout`均为0。计数只反映这次会话，无法据此计算节省的字节数。未进行九人压力测试或公网弱网测试。

最后使用包含网关本地验票、Master并发调整和磁盘空间保护的服务重新构建隔离环境。Fabric双人`rust-takeover`开启`RDI_DM_LIVE_CHUNKS=1`，访客连续在线75秒，原游戏进程接管并完成第6版提交。工具核对重复添加、标记归属、满额拒绝及数据库中的归属和标记版本4，回执为`6|t|t`。离线救援工具另在Windows和Linux验证，导出时保留游戏锁并跳过复制`world/session.lock`。

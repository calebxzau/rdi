# 启动器兼容性与共享模块

Compose桌面入口、界面、渲染模块和打包任务已经归档。最后保留完整源码的提交为 `5293a2c3`。需要旧工程时可在单独的Git工作区检出该提交。归档机器上的副本位于仓库根目录的 `DEL/compose-retirement/`，可在该目录执行 `sha256sum -c sha256.txt` 核对。

- 在 `client/game-runtime` 用 `gameRuntime` 导出游戏运行库。开发和打包步骤见[启动器说明](../launcher/README.md)。
- 此处保留Slint使用的资源、字体、Mod目录及生成工具。MC客户端构建还读取此处的Gradle版本目录。
- `ui-service` 仅保留兼容性测试。可在本目录用 `.\gradlew.bat :ui-service:test :ui-logic:test` 验证旧安装的账号、设置和本地整合包数据。
- `nix/rdi.sh` 和 `nix/RDI.command` 继续支持旧安装迁移和回退。脚本与固定安装包一起通过 `client/launcher/tools/prepare_n4.py` 准备，具体步骤见[迁移手册](../launcher/N4-RUNBOOK.md)。

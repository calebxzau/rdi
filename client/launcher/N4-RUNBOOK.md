# Linux和macOS旧启动器迁移

旧版rdi.sh会检查自身更新。macOS的RDI.command继续调用同一脚本。首次升级使用固定的6.8.5完整包，后续由start按N3协议自行更新。两个完整包与N3补丁分开保存，不能随普通历史补丁清理。

## 本地准备

从client/launcher运行，第二个参数指定一个尚不存在的本地目录。准备过程只读CI暂存包，同时核对提交、平台、版本、SHA-256、脚本固定值和包内路径。

```bash
python3 -B tools/prepare_n4.py /mnt/c/Users/calebxzhou/Documents/rdi-release/staging/6.8.5/4a7ac00b10f3bf8bf885d270b3e11f7ce0b308a0 target/n4-bootstrap
python3 -B -m unittest discover -s tools/tests
python3 -B tools/ci/migrate_e2e.py /path/to/old/rdi-linux-x64.tar.gz target/n4-bootstrap
```

最后一条需要本机图形会话和旧安装包。macOS换成rdi-macos-arm64.tar.gz。测试使用临时目录与本地HTTP服务。CI使用旧版脚本、占位旧JAR、真实新版包及独立进服测试程序。CI下载依赖6.8.5的两次Actions产物，过期后需从归档恢复或更换并验证来源。

## 切换顺序

生产变更须获得owner明确授权。先在本地master演练。

1. 部署包含bootstrap路由的master并重启。备份原有scripts/rdi.sh。
2. 将准备目录的launcher/bootstrap按层级复制到client-libs/launcher/bootstrap。保持原有平台清单、指针和其他文件不变。
3. 从两平台的/update2/{platform}/bootstrap/{sha256}实际下载并按脚本中的SHA-256核对。若任一失败，停止切换。
4. 最后原子替换client-libs/scripts/rdi.sh。回读/update/script/{platform}和对应/hash，核对脚本及SHA-1。此操作会让两平台的旧玩家在正常联网启动时升级。
5. 需要暂停分发时恢复旧脚本。已经完成迁移的安装由N3管理，不会因恢复服务器脚本自动退回。保留bootstrap包供已更新脚本重试。

## 本机恢复

新版入口位于`client/launcher/nix/`。Slint发行版首次打开窗口后，用内嵌脚本覆盖安装目录中已有的`rdi.sh`和`RDI.command`，包括自定义脚本。成功后写入`runtime/.n4f3-scripts`，失败时下次启动重试。恢复服务器脚本不会撤销本地替换。

下载、校验或自检失败时，检查网络和安装目录后重新运行脚本。首次启动失败或超时，检查`logs/launcher.log`，关闭残留进程后运行`sh rdi.sh --retry-migration`。升级不再回退Compose，保留lib、原配置、存档与账号文件。已有同名start或runtime且不属于安装时停止，避免覆盖。

脚本保留`--debug`、`--app-logs`、`--solid-window`和迁移重试参数。旧快捷方式中的`--legacy`、`--no-update`、`--select-java`和`--jvmArg=...`会被忽略。脚本优先继承RDI_JAVA_HOME，其次读取.rdi-java。直接运行start时使用启动器自身的JDK发现逻辑。

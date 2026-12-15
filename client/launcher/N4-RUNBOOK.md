# Linux和macOS旧启动器迁移

旧版rdi.sh会检查自身更新。macOS的RDI.command继续调用同一脚本。首次升级使用固定的6.8.5完整包，后续由start按N3协议自行更新。两个完整包与N3补丁分开保存，不能随普通历史补丁清理。

## 本地准备

从client/launcher运行，第二个参数指定一个尚不存在的本地目录。准备过程只读CI暂存包，同时核对提交、平台、版本、SHA-256、脚本固定值和包内路径。

```bash
python3 -B tools/prepare_n4.py /mnt/c/Users/calebxzhou/Documents/rdi-release/staging/6.8.5/4a7ac00b10f3bf8bf885d270b3e11f7ce0b308a0 target/n4-bootstrap
python3 -B -m unittest discover -s tools/tests
python3 -B tools/ci/migrate_e2e.py ../ui/build/nix-ship/rdi-linux-x64.tar.gz target/n4-bootstrap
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

关闭游戏和启动器后执行。下载或自检失败时继续用旧版。首次运行时若未出现首帧且进程已退出，保留旧版入口。若进程仍在或有兼容渲染重启迹象，超时后先检查logs/launcher.log并关闭残留进程。使用sh rdi.sh --retry-migration重新尝试首次启动，使用sh rdi.sh --legacy临时启动Compose。不要同时运行两个版本。

迁移保留lib、原配置、存档与账号文件。已有同名start或runtime且不属于迁移时停止安装，避免覆盖。旧版的--select-java、--jvmArg及--no-update继续走Compose。新版读取脚本传入的JAVA_HOME，直接执行start时使用新版自身的JDK发现逻辑。

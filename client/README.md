# 客户端工程

Windows、Linux和macOS均使用[Slint启动器](launcher/README.md)。启动器和安装器共用`launcher/assets/`，开发数据默认放在`launcher/run/`。已安装的启动器继续使用安装目录。旧版迁移见[N4手册](launcher/N4-RUNBOOK.md)。

## 共享Kotlin模块

在本目录用PowerShell运行下列任务。游戏运行库使用`game-runtime/`自己的Gradle包装器，各MC模块也保留独立构建入口。

```powershell
.\gradlew.bat :database:test --tests '*LauncherDataParityTest'
.\gradlew.bat :mod-catalog:test
.\gradlew.bat :mediaproc:test :mediaproc:nativePreloadTest
```

`gradle/libs.versions.toml`供共享模块和MC客户端使用。`:assets`从启动器资源中选取安装和整合包处理所需的文件，保留原来的类路径。`:mod-catalog-tools:buildModCatalogDatabase`会联网并替换`mod-catalog/src/main/resources/mod_catalog.db`，只在更新Mod目录时执行。

## 旧安装数据兼容性

`launcher/protocol/fixtures/`保留旧版样本。Rust测试位于`launcher/src/`下的`credentials.rs`、`login.rs`、`msa_sessions.rs`、`api/server.rs`、`pack_options.rs`和`local_packs.rs`。数据库模块的`LauncherDataParityTest`和Rust测试分别读取同一份`data_v5.db`的临时副本。

## 恢复旧源码

完整Compose桌面工程见Git提交`5293a2c3`。最后保留共享模块和旧兼容测试的快照见`7649d9f0`。需要复现旧工程时请使用独立Git工作区。

本机归档位于仓库根目录的`DEL/compose-retirement/`。旧桌面工程和本次归档子目录`client-ui-7649d9f0/`各有独立的`sha256.txt`，在对应目录运行`sha256sum -c sha256.txt`可核对源码。开发数据已单独迁至`launcher/run/`，不在归档中。

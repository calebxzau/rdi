# 客户端工程

Windows、Linux和macOS均使用[Slint启动器](launcher/README.md)。启动器和安装器共用`launcher/assets/`，开发数据默认放在`launcher/run/`。已安装的启动器继续使用安装目录。旧版迁移见[N4手册](launcher/N4-RUNBOOK.md)。

## 共享Kotlin模块

在本目录用PowerShell运行下列任务。游戏运行库使用`game-runtime/`自己的Gradle包装器，各MC模块也保留独立构建入口。

```powershell
.\gradlew.bat :database:test --tests '*LauncherDataParityTest'
.\gradlew.bat :mod-catalog:test
.\gradlew.bat :mediaproc:test :mediaproc:nativePreloadTest
```

`gradle/libs.versions.toml`供共享模块和MC客户端使用。媒体测试通过`:assets`读取`/assets/empty.ogg`。启动器从`launcher/assets/mcmeta/`嵌入Minecraft版本信息和资源索引。`:mod-catalog-tools:buildModCatalogDatabase`会联网并替换`mod-catalog/src/main/resources/mod_catalog.db`，只在更新Mod目录时执行。

## 旧安装数据兼容性

`launcher/protocol/fixtures/`保留旧版样本。Rust测试位于`launcher/src/`下的`credentials.rs`、`login.rs`、`msa_sessions.rs`、`api/server.rs`、`pack_options.rs`和`local_packs.rs`。数据库模块的`LauncherDataParityTest`和Rust测试分别读取同一份`data_v5.db`的临时副本。

## 恢复旧源码

完整Compose桌面工程见Git提交`5293a2c3`，旧版`client/ui`和兼容测试见`7649d9f0`。`a10b26f7`保留了随后归档的6个Kotlin模块，分别为`pack-proc`、`modpack-test`、`player-info`、`local-mc-proxy`、`mc-install`和`mclaunch`。

如需复现上传对照工具或J5启动样本，请在独立工作区运行。以下PowerShell命令从仓库根目录开始。

```powershell
git worktree add --detach ../rdi5-kotlin a10b26f7
Set-Location ../rdi5-kotlin/client
.\gradlew.bat :pack-proc:test --tests '*UploadPackDumpTest' --rerun
$env:RDI_WRITE_FIXTURES = '1'
try {
    .\gradlew.bat :mclaunch:test --tests '*J5*FixtureTest' --rerun
} finally {
    Remove-Item Env:RDI_WRITE_FIXTURES
}
```

`UploadPackDumpTest`仅在设置`RDI_UPLOAD_SAMPLE`（多个路径用`|`分隔）和`RDI_UPLOAD_DUMP`（输出目录）后才会联网查询平台。设置`RDI_UPLOAD_ARCHIVE=1`可同时导出归档清单。

J5生成器会写入独立工作区的`launcher/protocol/fixtures/`。旧Kotlin生成的J5b、J5c启动命令仍使用旧媒体库和通用zstd包名，与现役样本有差异。生成器还会重建`j5b-thin/`中的JAR，写入时间变化会改变缓存文件名。请保留现役样本，用`mc_launch`的Rust测试验证启动命令。

本机归档位于仓库根目录的`DEL/compose-retirement/`。根目录、`client-ui-7649d9f0/`和`2026-12-24-client-kotlin-a10b26f7/`各有独立的`sha256.txt`，在对应目录运行`sha256sum -c sha256.txt`可核对源码。开发数据保留在`launcher/run/`。

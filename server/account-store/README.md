# 账号离线迁移

本目录的库由dm-master和离线工具共用。只有启用`migration`特性才会编译MongoDB客户端。服务启动只读取密钥元数据，不能创建盐、运行导入或恢复旧密码。详细切换顺序见[迁移计划](../../plans/account-migration.md)。

## 使用预编译程序和TOML

参见[随包操作说明](QUICKSTART.md)。将[配置模板](migration.example.toml)保存到可执行文件旁，命名为`migration.toml`。发布包已经放好该文件。填入原始密码，工具直接使用驱动的连接选项，无需拼接或编码URL。

默认按可执行文件位置查找配置，与当前工作目录无关。也可运行`./account-migration --config /path/to/migration.toml audit`。显式路径读取失败或文件内容有误时停止。TOML模式忽略`ACCOUNT_*`变量，正式写入前需要输入目标PG库名确认已停写。只有省略`--config`、程序旁没有配置且设置了`ACCOUNT_DATABASE_URL`时才使用下面的环境变量模式。

## 准备

先备份MongoDB、PostgreSQL和独立保管的密钥配置。在隔离环境验证可恢复。只对预期的目标数据库操作。现有库保留Flyway历史，不能重跑V1。空库先用旧Master的Flyway建立基础表，单独演练也可加载[V1](../master/src/main/resources/db/migration/V1__create_account_schema.sql)。不要让单独加载V1的测试库接入自动执行Flyway的服务。

dm-master的房间和账号业务共用一个LOGIN角色（默认`rdi_dm`）和一个连接池。旧Master保留自己的LOGIN角色，切换后只读账号的非密码列。账号主表及辅助表由独立NOLOGIN角色持有。三者均不得有超级用户、CREATEROLE或BYPASSRLS权限。两个登录角色不能互为成员或取得表主身份。表主需能在public下拥有表。

先按[启动授权](../dm-deploy/grant-startup.sql)准备DM业务表权限。账号读写权限由[离线迁移事务](finalize.sql)授予。迁移工具和dm-master启用账号服务时共用[权限检查](check-dm-role.sql)。迁移连接需具备锁表、DDL、转移所有权、授权及读取所有账号外键引用表的权限。不要把迁移连接交给常驻进程。

## 兼容原环境变量方式

通过受限的运行环境传入以下变量，不把连接串和口令写入命令行、仓库或日志。此模式需预先创建NOLOGIN表主。

|变量|用途|
|---|---|
|`ACCOUNT_DATABASE_URL`、`ACCOUNT_DATABASE_NAME`|目标PostgreSQL连接串和独立核对的库名|
|`ACCOUNT_MONGO_URI`|带库名的只读来源。需要列出集合、查询账号、回执、待同步记录、房间和整合包|
|`ACCOUNT_LEGACY_ROLE`|旧Master实际登录角色，必须显式指定|
|`ACCOUNT_DM_ROLE`、`ACCOUNT_OWNER_ROLE`|默认分别为`rdi_dm`、`rdi_account_owner`，前者须与dm-master的`database.username`一致|
|`ACCOUNT_PASSWORD_KEY`|与dm-master独享配置中`auth.password_key`相同。工具要求显式提供，生产应覆盖公开默认值|
|`ACCOUNT_WRITES_FROZEN`|只在已停账号写入、旧镜像、收件任务和相关业务，并核实来源不再变化后为apply设为`yes`|
|`ACCOUNT_EMPTY_SOURCE`|仅初始化空库时设为`yes`并取消`ACCOUNT_MONGO_URI`。任何目标账号均会阻断初始化。核验空库时保持相同设置|

## 从源码构建及使用环境变量迁移

在本目录运行。以下命令分阶段执行，先检查预检报告，再冻结来源并设置冻结标志。

```sh
cargo build --locked --features migration --bin account-migration
./target/debug/account-migration audit
./target/debug/account-migration migrate --apply
./target/debug/account-migration verify
```

设置了`CARGO_TARGET_DIR`时使用该目录下的二进制。预检与复核使用只读事务。切换前只允许源有目标无和同一UUID的普通字段落后。身份冲突、额外目标行、待重试、孤儿引用和未完成回执需要人工核实。已有回执只保留安全结果文案，以迁移日为起点再展示30天，继续保留防重ID。旧密码不做裁剪或格式修复。

应用会在同一事务内锁表、更新架构、加密、补齐资料、移交所有权、检查权限、解密核对和重读来源。若提交响应丢失，先用audit确认结构状态，已升级则用verify复核，禁止盲重试。复核须在开放新写入之前完成，新账号及变更会使旧快照失效。开放写入后只可修复新库，严禁重新启动旧镜像。不要只更改配置口令，密钥不匹配会阻止服务启动。

# 账号离线迁移

本目录的库由dm-master和离线工具共用。只有启用`migration`特性才会编译MongoDB客户端。服务启动只读取密钥元数据，不能创建盐、运行导入或恢复旧密码。详细切换顺序见[迁移计划](../../plans/account-migration.md)。

**保留MongoDB原数据。** 三步命令都只查询MongoDB。工具把账号和已完成的回执复制到PostgreSQL，按原UUID补齐已有镜像，并检查旧房间和整合包的玩家引用。旧账号、回执和历史登录记录保留原处，不设删除期限。迁移工具使用源数据库的只读账号，可授予该库的`read`角色。切换前另查旧账号和回执的TTL索引及外部清理任务。旧库仍含原密码，应限制访问。

## 使用预编译程序和TOML

参见[随包操作说明](QUICKSTART.md)。将[配置模板](migration.example.toml)保存到可执行文件旁，命名为`migration.toml`。发布包已经放好该文件。填入原始密码，工具直接使用驱动的连接选项，无需拼接或编码URL。

默认按可执行文件位置查找配置，与当前工作目录无关。也可运行`./account-migration --config /path/to/migration.toml audit`。显式路径读取失败或文件内容有误时停止。TOML模式忽略`ACCOUNT_*`变量，正式写入前需要输入目标PG库名确认已停写。只有省略`--config`、程序旁没有配置且设置了`ACCOUNT_DATABASE_URL`时才使用下面的环境变量模式。

## 准备

先备份MongoDB、PostgreSQL和独立保管的密钥配置。在隔离环境验证可恢复。只对预期的目标数据库操作。现有库保留Flyway历史，不能重跑V1。空库先用旧Master的Flyway建立基础表，单独演练也可加载[V1](../master/src/main/resources/db/migration/V1__create_account_schema.sql)。不要让单独加载V1的测试库接入自动执行Flyway的服务。

默认两个Master和迁移工具共用既有PG账号`rdi`。TOML只需在`[postgres]`填写连接信息，在`[account]`填写`password_key`。旧配置的`legacy_role`和`dm_role`都等于`postgres.username`时也按共用账号处理，忽略旧表主及自动建角色设置。共用账号需要能修改`public.account`、在`public`建表和读取引用表。工具保留已有表主和授权，事务内由该账号创建三张辅助表和缺失的[上传资格视图](../dm-deploy/shared-startup.sql)。旧Master在应用层只读账号，务必停止旧镜像并防止自动重启。

**已有分角色部署**可继续使用原配置。在`[account]`同时指定不同的`legacy_role`、`dm_role`，按需指定`owner_role`（默认`rdi_account_owner`）及`create_owner_if_missing`（默认关闭）。两个服务用互不继承的普通LOGIN角色，账号表由独立NOLOGIN角色持有。先运行[分角色启动授权](../dm-deploy/grant-startup.sql)。迁移连接需具备锁表、DDL、转移所有权、授权及读取所有账号外键引用表的权限。开启自动创建表主且表主缺失时，还需能创建角色。

两种部署都执行[相同的数据约束](finalize.sql)、密钥校验和[运行所需的权限检查](check-dm-role.sql)。仅分角色部署执行[表主移交和授权](split-grants.sql)，并检查旧Master只读、服务无额外写权限。

## 兼容原环境变量方式

通过受限的运行环境传入以下变量，不把连接串和口令写入命令行、仓库或日志。共用账号时将`ACCOUNT_LEGACY_ROLE`和`ACCOUNT_DM_ROLE`都设为迁移连接用户名。分角色时需预先创建NOLOGIN表主。

|变量|用途|
|---|---|
|`ACCOUNT_DATABASE_URL`、`ACCOUNT_DATABASE_NAME`|目标PostgreSQL连接串和独立核对的库名|
|`ACCOUNT_MONGO_URI`|带库名的只读来源。需要列出集合、查询账号、回执、待同步记录、房间和整合包|
|`ACCOUNT_LEGACY_ROLE`|旧Master实际登录角色，必须显式指定|
|`ACCOUNT_DM_ROLE`、`ACCOUNT_OWNER_ROLE`|默认分别为`rdi_dm`、`rdi_account_owner`，前者须与dm-master的`database.username`一致|
|`ACCOUNT_PASSWORD_KEY`|与dm-master的`config.toml`中`auth.password_key`相同。工具要求显式提供，生产应覆盖公开默认值|
|`ACCOUNT_WRITES_FROZEN`|只在已停账号写入、旧镜像、收件任务和相关业务，并核实来源不再变化后为apply设为`yes`|
|`ACCOUNT_EMPTY_SOURCE`|仅初始化空库时设为`yes`并取消`ACCOUNT_MONGO_URI`。任何目标账号均会阻断初始化。核验空库时保持相同设置|

## 从源码构建及使用环境变量迁移

在`server/account-store`目录执行。按上表注入连接信息、角色和密钥。构建及预检可以提前完成。用`account-migration`执行账号迁移，`dm-master migrate`只处理DM业务表。

### 1. 构建和只读预检

现有库需要提供含来源库名的`ACCOUNT_MONGO_URI`。确认`ACCOUNT_DATABASE_URL`指向已有账号镜像所在的PG库，并单独核对`ACCOUNT_DATABASE_NAME`。使用同一个Shell分阶段执行。

```sh
unset ACCOUNT_EMPTY_SOURCE ACCOUNT_WRITES_FROZEN
cargo build --locked --features migration --bin account-migration
migrator="${CARGO_TARGET_DIR:-target}/debug/account-migration"
"$migrator" audit
```

检查输出的`mongo`和`postgres`库名。首次切换应为`upgraded=false`。预检允许仅来源有记录或同一UUID的镜像资料落后。身份冲突、额外目标行、待重试、孤儿引用和未完成回执需要先核实，不能通过删除来源记录、清空队列或跳过检查来放行。

### 2. 冻结后再预检

按[维护窗口](../../plans/account-migration.md#93-维护窗口)暂停旧账号写入、登录和收件，等在途请求和镜像队列处理完，停止镜像同步并防止旧进程自动重启。暂停涉及玩家引用的房间和整合包写入，保留匿名更新。保存冻结快照和两库备份，再运行一次`"$migrator" audit`。确认成功、库名正确、差异均已核实才继续。

### 3. 写入PG并立即复核

`ACCOUNT_WRITES_FROZEN=yes`是操作者对冻结已完成的确认。工具不会代为停服或锁住MongoDB。保持冻结，获批后执行以下命令。

```sh
ACCOUNT_WRITES_FROZEN=yes "$migrator" migrate --apply &&
  "$migrator" verify
```

复核成功应显示`upgraded=true`、`read_only=true`，`source`、`target`和`matched`相等，`source_only`、`target_only`、`changed`、`conflicts`、`decryption_errors`、`pending`和`legacy_orphans`均为0。核对回执数和退出状态。任何步骤失败都保持维护状态。只有复核通过后才启用[dm-master账号服务](../dm-deploy/README.md#账号服务)和一个收件进程。旧Master使用新公钥配置，不再运行旧镜像或收件任务。

## 保留与恢复

PG里的旧回执只展示安全结果文案，自迁移日起可查30天，之后保留防重ID。该期限不影响MongoDB原始回执。旧密码不做裁剪或格式修复。新注册、改密和回执只写PG，保留的MongoDB数据只能反映切换时的状态。

应用会在同一事务内锁表、更新架构、加密、补齐资料、检查约束、解密核对和重读来源。若提交响应丢失，先用audit确认结构状态，已升级则用verify复核，禁止盲重试。复核须在开放新写入之前完成，新账号及变更会使旧快照失效。开放写入后只可修复新库，严禁重新启动旧镜像。不要只更改配置口令，密钥不匹配会阻止服务启动。

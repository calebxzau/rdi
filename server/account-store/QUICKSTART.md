# RDI账号迁移工具

Linux x86_64静态程序。适用于旧Master已在PostgreSQL建立账号镜像、dm-master已使用同一PG库的部署。MongoDB全程只读，原账号、回执和历史日志原地保留。默认两个Master和迁移工具共用`rdi`，沿用现有表主和授权。切换时使用支持共用账号的新版dm-master。

## 1. 填写同目录的 migration.toml

先将压缩包解压到独立目录，进入程序所在目录。升级工具时保留已填好的`migration.toml`，避免用包内的空模板覆盖它。填写前执行以下命令，限制配置文件的读取权限。

```sh
chmod 700 account-migration
chmod 600 migration.toml
```

| 配置段 | 填写内容 |
|---|---|
| `[mongodb]` | 核对旧Master实际运行的`config.toml`中`[database]`的地址、端口和库名。建议填写具有源库`read`权限的账号。无需认证时用户名和密码同时留空。启用认证时`auth_source`填该用户创建所在的库 |
| `[postgres]` | 核对现有PG镜像库的地址、端口和库名。用户名填两个Master使用的`rdi`，密码填原文。需要能修改`public.account`、在`public`建表并读取引用账号的表 |
| `[account]` | `password_key`与dm-master的`config.toml`中`[auth]`的同名值一致。生产建议覆盖公开示例并单独备份密钥。不要丢失或单方面改动 |

共用账号时，`[account]`只需填写`password_key`。旧配置的`legacy_role`和`dm_role`都等于`postgres.username`时也会自动使用共用账号，忽略`owner_role`和`create_owner_if_missing`。不需要运行分角色授权脚本。旧配置指定两个不同的服务角色时仍会按分角色方式授权和移交表所有权。

`127.0.0.1`指运行本工具的机器。模板里的地址、库名和角色名都是示例，请逐项核实。配置文件用UTF-8保存。不要将填好密码的文件或备份上传、提交到Git或转发。

## 2. 检查配置和数据

```sh
./account-migration check-config
./account-migration audit
```

第一条只检查配置格式。第二条连接两库并只读对账。核对源库、目标库及数量。首次切换应为`upgraded=false`。仅MongoDB有的账号会补入PG。同一UUID的资料存在差异时，迁移以MongoDB为准更新PG镜像。逐个确认`changed`所列差异。仅PG有的账号会阻止迁移。命令报错、库名不对或有未解释的差异时先停止。

## 3. 维护窗口内执行

备份两库和密钥并确认能恢复。暂停登录、账号操作、QQ收信和影响玩家引用的业务写入。等在途请求和镜像队列处理完，停掉旧镜像同步并防止自动重启。保存冻结快照，重跑`./account-migration audit`，检查通过后再执行下列命令。

```sh
./account-migration migrate --apply
```

核对屏幕上的源库和目标库。确认已停写后，输入目标PG库名并回车。只按回车可取消。工具不会自动备份、停服或冻结MongoDB。共用账号时，工具会在迁移事务内补建缺失的Modpack V2上传资格视图。

## 4. 保持停写并复核

```sh
./account-migration verify
```

确认命令成功，`upgraded=true`，`source`、`target`和`matched`相等，差异和冲突均为0。然后启用配置好密钥的新版dm-master，配套切换旧Master、公钥、启动器和Core，只保留一个收件进程。

如果提交时断线，保持停写，先用`audit`确认状态。已升级时用`verify`核验，不要重复导入。开放新写入后，MongoDB旧账号仅供历史查询，严禁恢复旧账号镜像或用旧快照覆盖PG。

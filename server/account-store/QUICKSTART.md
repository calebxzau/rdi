# RDI账号迁移工具

Linux x86_64静态程序。适用于旧Master已在PostgreSQL建立账号镜像、dm-master已使用同一PG库的部署。MongoDB全程只读，原账号、回执和历史日志原地保留。迁移会改动现有PG账号表、加密密码并调整授权。

## 1. 填写同目录的 migration.toml

先将压缩包解压到独立目录，进入程序所在目录。填写前执行以下命令，限制配置文件的读取权限。

```sh
chmod 700 account-migration
chmod 600 migration.toml
```

| 配置段 | 填写内容 |
|---|---|
| `[mongodb]` | 核对旧Master实际运行的`config.toml`中`[database]`的地址、端口和库名。建议填写具有源库`read`权限的账号。无需认证时用户名和密码同时留空。启用认证时`auth_source`填该用户创建所在的库 |
| `[postgres]` | 核对dm-master的`[database]`地址、端口和库名。这里填写可改表、转移所有权及授权的PG迁移管理员，例如`postgres`，密码填原文 |
| `[account]` | `password_key`与dm-master的`secrets.toml`中`[auth]`的同名值一致。生产建议覆盖公开示例并单独备份密钥。不要丢失或单方面改动 |
| 两个运行角色 | `legacy_role`填旧Master的`[postgres].username`，`dm_role`填dm-master的`[database].username`。两者必须是不同的普通PG登录角色，均须已经存在 |
| `owner_role` | 账号表的NOLOGIN所有者。默认配置下，若缺失，正式迁移在PG事务内创建该角色，要求迁移管理员有建角色权限。无需设置密码 |

`127.0.0.1`指运行本工具的机器。模板里的地址、库名和角色名都是示例，请逐项核实。配置文件用UTF-8保存。不要将填好密码的文件或备份上传、提交到Git或转发。

## 2. 检查配置和数据

```sh
./account-migration check-config
./account-migration audit
```

第一条只检查配置格式。第二条连接两库并只读对账。核对源库、目标库及数量。首次切换应为`upgraded=false`。源有目标无、同一UUID的镜像资料落后可以在迁移时补齐。命令报错、库名不对或有未解释的差异时先停止。

## 3. 维护窗口内执行

备份两库和密钥并确认能恢复。暂停登录、账号操作、QQ收信和影响玩家引用的业务写入。等在途请求和镜像队列处理完，停掉旧镜像同步并防止自动重启。保存冻结快照，重跑`./account-migration audit`，检查通过后再执行下列命令。

```sh
./account-migration migrate --apply
```

核对屏幕上的源库和目标库。确认已停写后，输入目标PG库名并回车。只按回车可取消。工具不会自动停服或冻结MongoDB。

## 4. 保持停写并复核

```sh
./account-migration verify
```

确认命令成功，`upgraded=true`，`source`、`target`和`matched`相等，差异和冲突均为0。然后启用配置好密钥的新版dm-master，配套切换旧Master、公钥、启动器和Core，只保留一个收件进程。

如果提交时断线，保持停写，先用`audit`确认状态。已升级时用`verify`核验，不要重复导入。开放新写入后，MongoDB旧账号仅供历史查询，严禁恢复旧账号镜像或用旧快照覆盖PG。

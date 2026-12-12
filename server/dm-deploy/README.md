# DM服务部署（dm-master + dm-gateway）

用于DM房间（rdi7）的封闭测试，目前只在局域网内测试，服务装在rdi6上。两个程序都是Linux x86_64静态二进制，服务器上不需要装其他依赖。
启动器为所有账号启用DM，沿用当前RServer的主机和HTTP/HTTPS协议，端口为15566。
限流和流式下载还没做，公网正式开放前要补上（见`DM_issues.md`）。

## 发布已有产物

在WSL仓库根目录执行：

```bash
bash server/dm-deploy/release.sh
```

默认读取Windows的 `Documents/rdi-release/dm` 目录，也可以将产物目录作为第一个参数。脚本使用WSL用户目录的 `~/.ssh/rdi-deploy` 连接 `rdi-deploy@rdi6`，校验四个文件后，直接在 `/opt/rdi/dm/` 下逐个替换两个程序和两个启动脚本。运行中的进程继续使用原版本。配置、存档和日志位于 `/opt/rdi/dm/`。

首次使用时，由管理员将本仓库的 `server/deploy/rdi-deploy` 安装为rdi6上的 `/usr/local/bin/rdi-deploy`，并在rdi6执行：

```bash
sudo mkdir -p /opt/rdi/dm
sudo setfacl -m u:rdi-deploy:rwx /opt/rdi/dm
```

## 首次配置与旧版升级

两个服务默认读取工作目录的`config.toml`，也可传`--config PATH`。相对路径基于工作目录。新版不再读取`dm.env`、运行时`DATABASE_URL`和原来的服务参数。先准备配置和权限，再切换程序与启动脚本。发布脚本只发送两个程序和启动脚本，模板和SQL请从本仓库单独取用。

1. 确认主站已在同一PostgreSQL 18库完成Flyway迁移并创建`account`表。老账号继续在MongoDB维护。
2. 管理员在该库用psql执行以下命令，为DM创建独立的运行账号。已有同名角色时先核对权限。不要让运行账号拥有表或继承主站权限。

```sql
CREATE ROLE rdi_dm LOGIN;
\password rdi_dm
```

3. 使用具有建表权限和`account(id)`引用权限的迁移账号。已有DM库使用原DM表所有者。只在迁移进程中传入连接URL，密码特殊字符需要百分号编码。执行成功后用管理员身份运行[授权脚本](grant-runtime.sql)。下面的命令在Bash中执行，`psql`连接参数应指向同一数据库。

```bash
read -rsp 'Migration URL> ' migration_url
DM_MIGRATION_URL="$migration_url" ./dm-master migrate
unset migration_url
psql -v ON_ERROR_STOP=1 -f grant-runtime.sql
```

4. 从[配置模板](config.example.toml)创建`/opt/rdi/dm/config.toml`，设置文件权限600并确保服务账号可读。填入`database`里的主机、端口、库名、运行用户名和原始密码。不要把迁移凭据写入此文件。两个进程都能读到文件内的运行密码。
5. 旧配置的`DM_GATEWAY_TOKEN`移入`auth.gateway_token`，首次安装用`openssl rand -hex 32`生成。将`DM_TICKET_PUBLIC_KEYS`拆为`auth.ticket_public_keys`数组，与主站`[dmTicket]`私钥及游戏客户端公钥匹配。
6. 将`DM_MASTER_PORT`、`DM_PUBLIC_HOST`和`DM_TUNNEL_PORT`分别迁到`master.port`、`gateway.public_host`和`gateway.port`。默认15566用于HTTP，15567供房主和访客共用。原有存档要保持`master.data_dir`指向原目录。
7. 公网HTTPS启用`[tls]`，填写`cert`和`key`的PEM文件路径，同时把`gateway.master_url`设置为网关可访问且证书匹配的HTTPS地址。省略TLS段时默认使用HTTP。
8. 在`/opt/rdi/dm`先启动`./start-dm-master.sh`，再启动`./start-dm-gateway.sh`。MCSManager也可直接运行两个程序。启动时核对迁移版本及校验和，升级涉及数据库时先重复第3步。

## 检查

- 请求`/info`，核对返回的`publicHost`与`tunnelPort`。
- 核对`logs/`中两个进程的日志，确认网关心跳正常。
- 主站在MongoDB的`account_mirror_pending`中保存待同步账号ID、版本和到期时间。正常每2秒处理最多100条，失败的记录延迟60秒，连接失败15秒后重试。启动及每小时从MongoDB全量核对并修复缺失或过期的账号。检查主站日志中`Account mirror full scan`的统计，冲突按账号ID及字段排查。PG中多出的账号不会自动删除。
- 同步有延迟。恢复后在邀请好友前确认队列已消化，尤其注意更换QQ和账号冲突。

## 更新

版本生效时间由管理员安排。协议有变化时，dm-master、网关和游戏Mod要一起更新。

从每房间独立端口的版本升级时，一起更新网关、启动脚本和1.21.1客户端core。访客通过房间ID加入，防火墙只需为网关放行一个TCP端口。

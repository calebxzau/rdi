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
2. 选择能在public建表、引用`account(id)`并读取玩家资料的数据库账号。已有DM库使用DM表和`_sqlx_migrations`的所有者，以便后续修改表结构。旧版`grant-runtime.sql`只授予运行权限，单靠它无法完成自动迁移。
3. 从[配置模板](config.example.toml)创建`/opt/rdi/dm/config.toml`，设置文件权限600并确保服务账号可读。在`database`中填写主机、端口、库名、上述账号和原始密码。两个进程都能读取此凭据，避免使用超级用户。
4. 旧配置的`DM_GATEWAY_TOKEN`移入`auth.gateway_token`，首次安装用`openssl rand -hex 32`生成。将`DM_TICKET_PUBLIC_KEYS`拆为`auth.ticket_public_keys`数组，与主站`[dmTicket]`私钥及游戏客户端公钥匹配。
5. 将`DM_MASTER_PORT`、`DM_PUBLIC_HOST`和`DM_TUNNEL_PORT`分别迁到`master.port`、`gateway.public_host`和`gateway.port`。默认15566用于HTTP，15567供房主和访客共用。原有存档要保持`master.data_dir`指向原目录。
6. 公网HTTPS启用`[tls]`，填写`cert`和`key`的PEM文件路径。同机部署省略`gateway.master_url`，启用TLS后网关默认连接`http://127.0.0.1:15568`。此端口固定绑定回环地址，只接受带令牌的网关接口，请保持端口空闲。异机部署可显式设置证书匹配的HTTPS地址。省略TLS段时仅监听原HTTP端口。
7. 在`/opt/rdi/dm`先启动`./start-dm-master.sh`，再启动`./start-dm-gateway.sh`。MCSManager也可直接运行两个程序。每次dm-master监听端口前都会校验历史并执行未应用的SQLx迁移。失败时停止启动，检查日志和数据库权限。需要提前迁移时仍可单独设置环境变量`DM_MIGRATION_URL`并运行`./dm-master migrate`。

## 检查

- 请求`/info`，核对返回的`publicHost`与`tunnelPort`。
- 核对`logs/`中两个进程的日志，确认网关心跳正常。
- 主站在MongoDB的`account_mirror_pending`中保存待同步账号ID、版本和到期时间。正常每2秒处理最多100条，失败的记录延迟60秒，连接失败15秒后重试。启动及每小时从MongoDB全量核对并修复缺失或过期的账号。检查主站日志中`Account mirror full scan`的统计，冲突按账号ID及字段排查。PG中多出的账号不会自动删除。
- 同步有延迟。恢复后在邀请好友前确认队列已消化，尤其注意更换QQ和账号冲突。

## 更新

版本生效时间由管理员安排。协议有变化时，dm-master、网关和游戏Mod要一起更新。

从每房间独立端口的版本升级时，一起更新网关、启动脚本和1.21.1客户端core。访客通过房间ID加入，防火墙只需为网关放行一个TCP端口。

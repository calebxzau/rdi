# DM服务部署（dm-master + dm-gateway）

用于DM房间（rdi7）的封闭测试，目前只在局域网内测试，服务装在rdi6上。两个程序都是Linux x86_64静态二进制。
启动器默认直连HTTPS端口15566登录和取票。维护时可在dm-master独享配置的`[auth]`下设置`list_enabled = false`，重启dm-master后，玩家重新登录即可暂停DM房间列表自动刷新。默认值为`true`，手动操作仍可用。

## 首次安装接收端

由管理员将本仓库的 `server/deploy/rdi-deploy` 安装为rdi6上的 `/usr/local/bin/rdi-deploy`，并在rdi6执行以下命令。

```bash
sudo mkdir -p /opt/rdi/dm
sudo setfacl -m u:rdi-deploy:rwx /opt/rdi/dm
```

## PostgreSQL 18权限

主站先在同一库完成Flyway迁移并创建`public.account`。dm-master的房间和账号业务共用一个LOGIN角色`rdi_dm`及同一个连接池。确保它能连接目标库，默认搜索路径指向`public`。使用其他角色名时同步修改SQL、配置和迁移工具的`ACCOUNT_DM_ROLE`。旧Master继续使用自己的登录角色，两者不能互为成员。

1. 由管理员核对已有DM表的所有者。对归属其他角色的`host`、`host_member`、`host_mods`、`host_cleanup`、`sync_chunk`和`_sqlx_migrations`逐个执行`ALTER TABLE public.<表名> OWNER TO rdi_dm`。
2. 在目标库执行[grant-startup.sql](grant-startup.sql)，授予`public`的USAGE和CREATE、`account(id)`的REFERENCES及房间所需的资料列读取权限。迁移前该角色不能读取密码或写账号。脚本可在切换后重跑，不会授予账号写权限。
3. 冻结账号写入后按[离线迁移说明](../account-store/README.md)导入MongoDB账号及旧回执。迁移事务将账号主表和辅助表交给独立NOLOGIN表主，给`rdi_dm`授予登录、注册、改资料、处理回执及审计所需权限，旧Master只读账号的非密码列。两者均不得改写两个ID、删除账号或修改密钥元数据。

每次dm-master监听端口前都会校验历史并执行未应用的SQLx迁移。迁移失败时进程退出，先核对日志、目标库及权限。需要提前迁移时可单独设置环境变量`DM_MIGRATION_URL`并运行`./dm-master migrate`，使用同一DM角色。连接URL中的特殊字符需百分号编码。

### 检查旧版测试房间

迁移0002完成后，可在目标库只读查询缺少v3存档的房间。

```sql
SELECT id, name, creator_id, modpack_id, created_at
FROM public.host
WHERE manifest_sha1 IS NULL
ORDER BY created_at;
```

这些记录仍占创建名额和同整合包的唯一位置。升级不会转换旧版世界。先备份数据库和存档，逐个核对房间ID和创建者。需要保留的世界可从旧版完整单人存档重新建房。仅对确认废弃的测试房间，由创建者在房间离线、网关已就绪时通过启动器删除，或使用现有的`DELETE /hosts/{hostId}`。删除会同时登记后台文件清理任务。完成后再次查询并核对仅移除了指定记录。

## 配置核对

两个服务默认读取工作目录的`config.toml`，也可传`--config PATH`。相对路径基于工作目录。旧版升级时将`dm.env`和原来的服务参数迁入配置文件。以本次发布的[配置模板](config.example.toml)核对字段，未知字段会导致启动失败。

1. 在dm-master专用的`config.toml`的`[database]`中填写主机、端口、库名、上述账号和原始密码。为网关准备省略整个`[database]`段的`gateway.toml`，其他设置保持一致。配置权限设为0600，分别归对应服务身份所有。使用独立系统用户或等效隔离，避免网关读到数据库凭据。
2. 旧配置的`DM_GATEWAY_TOKEN`移入`auth.gateway_token`，首次安装用`openssl rand -hex 32`生成。将`DM_TICKET_PUBLIC_KEYS`拆为`auth.ticket_public_keys`数组，与dm-master独享配置的`[ticket]`私钥及游戏客户端公钥匹配。
3. 将`DM_MASTER_PORT`、`DM_PUBLIC_HOST`和`DM_TUNNEL_PORT`分别迁到`master.port`、`gateway.public_host`和`gateway.port`。模板使用15566提供HTTP或HTTPS，15567供房主和访客共用。检查玩家能访问的网关地址和TCP端口，确保两服务端口互异。
4. 确保`master.data_dir`指向原存档目录且服务账号可写。核对上传、世界、日志增量、房间数量和同步区块上限。模板的`max_upload_mib`为256，省略时为512。用`/info`核对实际生效的存档限制。
5. 公网HTTPS启用`[tls]`，填写`cert`和`key`的PEM文件路径。同机部署省略`gateway.master_url`，启用TLS后网关默认连接`http://127.0.0.1:15568`。此端口固定绑定回环地址，只接受带令牌的网关接口，请保持端口空闲。异机部署可显式设置证书匹配的HTTPS地址。省略TLS段时仅监听原HTTP端口。

### 账号服务

1. 按[独享配置示例](secrets.example.toml)在网关不可读的位置创建文件，权限0600。从旧版`secrets.toml`移除整个`[database]`段，保留该段会导致校验失败。填写与离线工具一致的`auth.password_key`，公开示例值不提供保密性。
2. 按[签名密钥说明](../dm-master/README.md#account-service)分别准备JWT与短期票据密钥。旧Master的`[jwt.publicKeys]`只接收JWT公钥及其kid。先发布验证公钥再换签发密钥，保留仍在有效期内的旧公钥。
3. 暂停收信时删除整个`[imap]`段。启用前确认收件端只允许经过验证的QQ发件人进入指定文件夹，核对旧邮件处理进度，再设置`trusted_qq_inbox = true`。服务仅收信。模板里的未验证邮箱配置会导致启动失败。
4. 通过`--secrets`显式启用账号路由。省略该参数仅启动DM业务，`/info`成功无法证明登录可用。生产必须启用直连HTTPS，无TLS时账号接口仅接受回环连接。账号库迁移与DM启动时的SQLx迁移分别执行。

## DM独立选路

启动器向直连DM Master请求`GET /server-entry`。dm-master用TCP对端IPv4和内置的`ip2region_v4.xdb`判断运营商和地区。它只对与`master.public_url`匹配的直连入口做判断，忽略客户端提交的`myIp`和转发头。保持该入口直达dm-master，避免代理改写来源地址。无法识别地区、私网来源、非直连入口默认直连。原`/info`仍提供直连网关和存档协议参数。

以下设置都在[配置模板](config.example.toml)中。测试环境请将公网域名替换为本地地址或省略选路设置。

- 根级`peak_hours`使用北京时间的整数小时列表，必须写在第一个表之前。默认值为`[18, 19, 20, 21, 22, 23]`，可配置跨午夜时段，例如`[22, 23, 0, 1]`。
- `master.public_url`为稳定的直连HTTPS地址，主机名和端口需与客户端请求一致。单个`[master.acceleration]`的`url`指定加速HTTPS入口，`enabled`可停用，`peak_hour_only`默认开启，`excluded_carriers`默认排除电信。未知运营商走直连。
- `[gateway]`的`public_host`和`port`组成默认直连节点（ID 0）。`gateway.master_url`仅供网关向Master上报会话使用。多个`[[gateway.nodes]]`按书写顺序匹配，每个节点必须有唯一正整数ID、名称和公网TCP地址。`enabled`默认开启，`peak_hour_only`默认关闭。
- `carriers`和`provinces`各自列表内为任选，两项同时配置时必须同时满足。省份按包含匹配，运营商可写“联通”或“中国联通”。列表为空表示该项不限。开启`match_outside_china`后，境外及港澳台可直接命中该节点，仍受时段限制。无地区和运营商条件的节点必须开启境外匹配。将更具体的规则写在通用规则之前。
- 模板配置下，晚高峰全国联通和移动走`frp-leg.com:32847`，其他玩家走直连网关。Master另外判断非电信加速条件。所有Gateway地址须透传至**同一个**dm-gateway实例，所有Master入口须指向同一份服务和存档。

例如仅让广西移动全天使用专用线路，可将下面的规则插入全国规则之前，替换示例域名后启用。

```toml
[[gateway.nodes]]
id = 2
name = "广西移动"
addr = "gx.example.com:31000"
enabled = false
carriers = ["移动"]
provinces = ["广西"]
peak_hour_only = false
```

两个程序使用同一配置格式。启用新字段前一起更新dm-master和dm-gateway，旧配置可以继续直连。修改规则后重启dm-master，若改变网关监听或上报设置还需重启网关。回滚到旧二进制前同步恢复旧配置。启动器缓存选路结果60秒，缓存过期后查询失败则走直连。游戏在启动时接收选定线路，已建立的游戏连接不会随配置变更迁移。

## 维护窗口与发布

生产变更须经所有者明确批准。协议有变化时，安排dm-master、网关和游戏Mod一起更新。先通知玩家保存并退出，等待上传完成，停止网关和dm-master，确认进程退出。备份数据库、存档及配置，检查新旧程序与数据格式的兼容性。

在WSL仓库根目录执行以下命令。默认读取Windows的`Documents/rdi-release/dm`目录，也可以将产物目录作为第一个参数。

```bash
bash server/dm-deploy/release.sh
ssh -T -i ~/.ssh/rdi-deploy -o IdentitiesOnly=yes rdi-deploy@rdi6 dm-status
```

发布脚本通过`rdi-deploy@rdi6`暂存并按顺序校验`dm-master`、`dm-gateway`、`start-dm-master.sh`、`start-dm-gateway.sh`的SHA1。接收端保存整组旧文件，逐个替换`/opt/rdi/dm/`中的四个文件，再回读校验。重复发布相同内容保留原备份。`dm-status`的`disk`行显示磁盘SHA1，`dm-previous verified`表示上一组文件校验通过。由管理员在服务管理器中单独核对进程状态。

确认四个磁盘哈希与本地产物一致、没有中断标记后，管理员在`/opt/rdi/dm`启动`./start-dm-master.sh --config config.toml --secrets /path/to/secrets.toml`，将示例路径替换为实际路径。确认迁移成功、公开档案可查且`/info`正常后再启动`./start-dm-gateway.sh --config gateway.toml`。MCSManager也可直接运行两个程序。

## 中断恢复与回滚

账号切换另按[账号回滚步骤](../../plans/account-migration.md#94-回滚与清理)操作。开放账号写入后不能回退至只支持MongoDB账号的旧程序、重启镜像同步或用旧备份覆盖新库。下述文件回退只能用于兼容当前账号结构与签发协议的程序。

- `dm-first interrupted`表示首次安装中断，使用同一组产物重试`release.sh`。首发前没有可供回滚的版本。
- `dm-pending verified`表示更新或回滚中断。执行`dm-rollback`恢复中断前的完整版本，再检查`dm-status`。
- 正常回滚前确认旧程序兼容当前配置、数据库和存档。停服后执行以下命令恢复上一个版本。再次回滚可切回刚才的版本。若备份显示`invalid`，先由管理员核对备份。

```bash
ssh -T -i ~/.ssh/rdi-deploy -o IdentitiesOnly=yes rdi-deploy@rdi6 dm-rollback
ssh -T -i ~/.ssh/rdi-deploy -o IdentitiesOnly=yes rdi-deploy@rdi6 dm-status
```

发布和回滚只替换四个程序文件，数据库、存档及配置由管理员单独维护。确认磁盘哈希后按上述顺序手动启动并验证服务。

## 检查

- 请求`/info`，核对返回的`publicHost`与`tunnelPort`。
- 核对`logs/`中两个进程的日志，确认网关心跳正常。
- 在隔离环境验证旧账号登录、续登、票据访问原房间，以及旧Master公钥验签。确认没有遗留账号镜像和旧收件进程。生产环境按获批的切换流程单独核验。

从每房间独立端口的版本升级时，一起更新网关、启动脚本和1.21.1客户端core。访客通过房间ID加入，防火墙只需为网关放行一个TCP端口。

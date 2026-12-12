# rdi-deploy

rdi6上发布RDI jar的SSH入口，取代原来通过SMB（`\\rdi6\rdi\master\...`）直接覆盖线上文件的做法。

- `rdi-deploy`用户的key只能运行`/usr/local/bin/rdi-deploy`（`authorized_keys`里的强制命令，加`restrict`）。
- 脚本只接受下面几个命令和4个版本，不会把收到的命令交给shell执行。
- 收到的jar先核对sha1、大小（64MB以内）和jar文件头，再在目标目录内原子替换：master和玩家只会读到旧文件或新文件，不会读到写了一半的文件。
- 被替换的版本留在`/var/lib/rdi-deploy/archive/<类型>/<版本>/`，每个jar保留最近10个，可以回滚。
- 每次操作（包括被拒绝的）写进`/var/lib/rdi-deploy/deploy.log`。

## 命令

| 命令 | 作用 |
|---|---|
| `core <版本> <sha1>` | 从stdin读入客户端core，发布到`/opt/rdi/master/client-libs/rdi-5-mc-client-<版本>.jar` |
| `server-mod <版本> <sha1>` | 从stdin读入房间服务端mod，发布到`/opt/rdi/master/game-libs/<版本>/mods/rdi-5-mc-server-<版本>.jar`。已经在运行的房间下次启动才会用上 |
| `dm-release <四个sha1>` | 发布已暂存的DM程序与启动脚本 |
| `dm-stage <文件名> <sha1>` | 暂存DM二进制和启动脚本，部署步骤见[DM部署说明](../dm-deploy/README.md) |
| `list` | 线上所有jar的大小、sha1、时间 |
| `history <core\|server-mod> <版本>` | 保留的旧版本，新的在前 |
| `rollback <core\|server-mod> <版本> [sha1前缀]` | 回到上一个不同的版本，或回到前缀对应的版本。当前版本先保留，所以回滚也能再回滚 |

版本：`1.7.10-forge`、`1.20.1-forge`、`1.20.1-fabric`、`1.21.1-neoforge`。

输出以`OK`、`UNCHANGED`（内容和线上相同，什么都没改）或`ERROR`开头。

## 发布

平时用Gradle，本地复制照旧，然后通过ssh发布：

- 客户端core：在`client/mc/<版本>`运行`出core-release`。
- 房间服务端mod：在`server/mc/<版本>`运行`出core-release`。

key默认是`%USERPROFILE%\.ssh\rdi-deploy`，可用环境变量`RDI_DEPLOY_KEY`换；主机默认`rdi-deploy@rdi6`，可用`RDI_DEPLOY_HOST`换。

查看和回滚（pwsh）：

```powershell
ssh -i $HOME\.ssh\rdi-deploy rdi-deploy@rdi6 list
ssh -i $HOME\.ssh\rdi-deploy rdi-deploy@rdi6 history core 1.21.1-neoforge
ssh -i $HOME\.ssh\rdi-deploy rdi-deploy@rdi6 rollback core 1.21.1-neoforge
```

## 服务器配置（2026-12-09已完成）

在rdi6上用root执行：

```sh
adduser --system --group --shell /bin/sh --home /var/lib/rdi-deploy rdi-deploy
setfacl -m u:rdi-deploy:rwx /opt/rdi/master/client-libs
for v in 1.7.10-forge 1.20.1-forge 1.20.1-fabric 1.21.1-neoforge; do
  d=/opt/rdi/master/game-libs/$v/mods
  install -d -o calebxzau -g calebxzau "$d"
  setfacl -m u:rdi-deploy:rwx "$d"
done
install -d -m 700 -o rdi-deploy -g rdi-deploy /var/lib/rdi-deploy/.ssh
echo 'restrict,command="/usr/local/bin/rdi-deploy" ssh-ed25519 <公钥> rdi-deploy' > /var/lib/rdi-deploy/.ssh/authorized_keys
chown rdi-deploy:rdi-deploy /var/lib/rdi-deploy/.ssh/authorized_keys
chmod 600 /var/lib/rdi-deploy/.ssh/authorized_keys
```

安装或更新脚本（属主root，`rdi-deploy`自己改不了）：

```sh
install -o root -g root -m 755 rdi-deploy /usr/local/bin/rdi-deploy
```

`client-libs`和`game-libs`另外bind mount到`/srv/samba/rdi/master/`下给Samba用（`/etc/fstab`），是同一个目录。

## 测试

在WSL或Linux里运行，只用临时目录，不碰服务器：

```sh
bash server/deploy/rdi-deploy-test.sh
```

## 还走SMB的发布

master本体（`ihq.jar`）、Slint启动器和updater（`client/launcher/tools/release-sync-*.ps1`）、Compose启动器。以后逐个改成`rdi-deploy`的子命令，全部改完再关掉Samba写入。

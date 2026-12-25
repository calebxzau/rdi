# rdi-deploy

rdi6上发布RDI jar的SSH入口，取代原来通过SMB（`\\rdi6\rdi\master\...`）直接覆盖线上文件的做法。

- `rdi-deploy`用户的key只能运行`/usr/local/bin/rdi-deploy`（`authorized_keys`里的强制命令，加`restrict`）。
- 脚本只接受白名单命令。Master、Launcher和Updater的命令见文末。
- 旧版客户端core和房间服务端mod先核对SHA-1、大小（64MiB以内）和JAR文件头，再在目标目录内原子替换。
- 旧版core和房间服务端mod的旧版本留在`/var/lib/rdi-deploy/archive/<类型>/<版本>/`，每个JAR保留最近10个，可以回滚。
- 每次操作（包括被拒绝的）写进`/var/lib/rdi-deploy/deploy.log`。

## 命令

| 命令 | 作用 |
|---|---|
| `core-zst <版本> <压缩sha1> <原始sha1> <原始字节数>` | 从stdin接收Zstd包，校验后切换清单 |
| `core-status <版本>` | 查看当前清单和历史压缩摘要 |
| `core-rollback <版本> <压缩sha1>` | 验证对应历史文件并切回该清单 |
| `core <版本> <sha1>` | 从stdin读入客户端core，发布到`/opt/rdi/master/client-libs/rdi-5-mc-client-<版本>.jar` |
| `server-mod <版本> <sha1>` | 从stdin读入房间服务端mod，发布到`/opt/rdi/master/game-libs/<版本>/mods/rdi-5-mc-server-<版本>.jar`。已经在运行的房间下次启动才会用上 |
| `dm-release <四个sha1>` | 发布已暂存的DM程序与启动脚本 |
| `dm-rollback` | 校验并恢复上一组DM文件，优先恢复中断发布前的版本 |
| `dm-stage <文件名> <sha1>` | 暂存DM二进制和启动脚本，部署步骤见[DM部署说明](../dm-deploy/README.md) |
| `dm-status` | 查看磁盘上四个文件的SHA1、上版及中断备份的校验结果，进程状态由管理员核对 |
| `list` | 线上所有jar的大小、sha1、时间 |
| `history <core\|server-mod> <版本>` | 保留的旧版本，新的在前 |
| `rollback <core\|server-mod> <版本> [sha1前缀]` | 回到上一个不同的版本，或回到前缀对应的版本。当前版本先保留，所以回滚也能再回滚 |

版本：`1.7.10-forge`、`1.20.1-forge`、`1.20.1-fabric`、`1.21.1-neoforge`。

输出以`OK`、`UNCHANGED`（内容和线上相同，什么都没改）或`ERROR`开头。

## 客户端Core

在`client/mc/<版本>`通过Windows PowerShell运行`.\gradlew.bat packCore`。原始JAR留在`build/libs`，`build/core-release`包含Stored JAR、Zstd Lv22压缩包和清单。已签名的内嵌依赖保留原始字节。运行`出core-local`可同步到本地Master。

首次上线先安装新版受限发布工具，更新Master，再分别发布上述四个版本。确认每个`/update/mc/<版本>/manifest`和`/update/mc/blob/<压缩sha1>`都可读后再发布启动器。旧客户端继续读取原来的裸JAR，`core-zst`不会更新旧接口。新启动器需要新清单，安装到各整合包的`mods/rdi-core.jar`。

服务端在`client-libs/mc-core`下保存当前清单`<版本>.json`、历史清单`history/<版本>/<压缩sha1>.json`和压缩文件`blobs/<压缩sha1>.jar.zst`。按摘要复用文件，历史暂不自动删除。回滚使用完整的40位压缩摘要。

本地验证可从仓库根执行`python3 server/deploy/core-zst-test.py <Linux版rdi-release路径> client/mc/*/build/core-release`。测试在临时目录验证包内容、发布、错误拦截和回滚。

## 发布

平时用Gradle，本地复制照旧，然后通过ssh发布：

- 客户端core：在`client/mc/<版本>`运行`出core-release`。
- 房间服务端mod：在`server/mc/<版本>`运行`出core-release`。

key默认是`%USERPROFILE%\.ssh\rdi-deploy`，可用环境变量`RDI_DEPLOY_KEY`换；主机默认`rdi-deploy@rdi6`，可用`RDI_DEPLOY_HOST`换。

查看和回滚（pwsh）：

```powershell
ssh -i $HOME\.ssh\rdi-deploy rdi-deploy@rdi6 list
ssh -i $HOME\.ssh\rdi-deploy rdi-deploy@rdi6 core-status 1.21.1-neoforge
ssh -i $HOME\.ssh\rdi-deploy rdi-deploy@rdi6 core-rollback 1.21.1-neoforge $compressedSha1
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

### RDI停止使用旧共享路径

RDI通过`rdi-deploy`走SSH，Master使用`/opt/rdi/master`，DM使用`/opt/rdi/dm`。保留服务器的SMB服务、其他共享和原有数据。

Master只使用`/opt/rdi/master/ihq.jar`普通文件。如果它仍指向旧共享目录，由管理员在服务器上运行以下命令，把当前版本复制回Master目录。核对内容后只替换链接，原文件留在旧目录。普通文件跳过此步骤。

```bash
cd /opt/rdi/master &&
[ "$(readlink ihq.jar)" = /srv/samba/rdi/master/ihq.jar ] &&
tmp=$(mktemp ./ihq.jar.XXXXXX) &&
cp -pL ihq.jar "$tmp" &&
cmp ihq.jar "$tmp" &&
mv -Tf "$tmp" ihq.jar &&
ls -l ihq.jar
```

旧部署可能将`/opt/rdi/master`下的`client-libs`和`game-libs`绑定挂载到共享侧。SSH发布无需这些挂载。如果要停止通过旧路径访问运行库，仅卸载目标为`/srv/samba/rdi/master/client-libs`和`/srv/samba/rdi/master/game-libs`的绑定挂载，并删除`/etc/fstab`中对应的两条记录。保留源目录。无需停止或卸载Samba，也无需删除共享目录。

## 测试

在WSL或Linux里运行，只用临时目录，不碰服务器：

```sh
bash server/deploy/rdi-deploy-test.sh
```

## 升级已有接收端（Linux x64）

在发布机WSL仓库根目录执行`bash server/deploy/install.sh`。它用本地Cargo构建Linux x64工具，在当前目录生成`rdi-deploy-linux-x64.tar.gz`并打印SHA-256。脚本不连接服务器。旧接收端没有通用文件上传命令，首次升级由管理员自行准备安装包。Agent只能使用受限的`rdi-deploy`账号。

服务器需要Python 3.9以上、ACL工具、runuser和兼容构建产物的glibc。管理员先核对整个安装包的SHA-256，再在服务器安装包所在目录以root执行一次。

```bash
set -e
bundle="$PWD/rdi-deploy-linux-x64.tar.gz"
cd "$(mktemp -d)"
tar -xzf "$bundle"
sha256sum -c SHA256SUMS
bash ./install-linux.sh
```

安装脚本保留原有authorized_keys和Samba配置，不给部署账号sudo权限，不启停应用。它为Launcher和Updater配置专用目录ACL，为Master现有文件执行`setfacl -m u:rdi-deploy:rw- /opt/rdi/master/ihq.jar`。必要时补充父目录的穿越权限，不授予Master目录写权限。如果管理员手动替换了JAR并丢失ACL，需要重新执行这条setfacl命令。部署密钥能更改下次启动的程序，应按生产凭据保护。

### Master

在WSL使用以下命令查看当前SHA-256、暂存及历史。首次安装不会暂存Master。

```bash
ssh -T -i ~/.ssh/rdi-deploy -o IdentitiesOnly=yes rdi-deploy@rdi6 master-status
```

- `master-stage <sha256>` 从标准输入接收最多256MiB的Master JAR，校验后保存到`/var/lib/rdi-deploy/master/ihq.candidate.jar`。再次暂存会替换候选。
- **允许在Master运行中发布或回滚JAR。** `master-release <目标sha256> <当前sha256>`核对候选与现有文件，独立备份旧JAR至`/var/lib/rdi-deploy/master/archive/<当前sha256>.jar`，直接覆盖`/opt/rdi/master/ihq.jar`并回读校验。历史按内容去重，需自行管理磁盘占用。
- 原地覆盖期间，运行中的JVM若仍需读取JAR，可能出现类或资源加载失败。写入期间不要重启。先用`master-status`确认磁盘上的`live`哈希和备份，再由管理员重启Master并验证接口。仅凭磁盘哈希无法判断新代码已生效。
- `master-rollback <历史sha256> <当前sha256>`以同样方式恢复。写入报错会尝试恢复原文件。断电或进程被强制终止可能留下残缺JAR，此时用`master-status`读取最新的live哈希作为当前值，选择已知完好的历史版本回滚。以上操作不重启服务，不迁移数据库。
- `server/master` 的 `出core` 任务会构建、暂存并立即发布。需要分阶段维护时单独使用上述命令。

### Launcher及Updater

从 `client/launcher` 使用 `./release.sh`，详见 `N3-RUNBOOK.md`。接收端提供 `launcher-status`、`launcher-release`、`launcher-rollback` 和 `launcher-cleanup`。发布端及接收端需要一起升级。禁止回退SMB。

本地测试可运行 `python3 -B server/deploy/test_release.py` 和 `bash server/deploy/rdi-deploy-test.sh`。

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

## 首次配置

1. 确认`uname -m`为`x86_64`。
2. 按仓库的`dm.env.example`创建`dm.env`，用`openssl rand -hex 32`生成`DM_GATEWAY_TOKEN`填进去，再`chmod 600 dm.env`。
3. RDI master配置加上`[dmTicket]`，`privateKey`填与`DM_TICKET_PUBLIC_KEYS`配对的私钥（base64 PKCS#8 DER），然后重启master。
   两边不配对时，房主会拒绝所有访客。
4. 局域网内要能访问这些TCP端口（`dm.env`里的值）：
   - `15566`：dm-master HTTP。
   - `15567`：房主隧道和访客游戏连接共用的入口。rdi6的25566已经有一个Minecraft服务器在用。
5. 在`/opt/rdi/dm`中先运行`./start-dm-master.sh`，再运行`./start-dm-gateway.sh`，用nohup、screen或systemd让它们常驻。
   数据在`data/`，日志在`logs/`（按UTC日期每天一个文件，保留14个）。

## 检查

- `curl http://rdi6:15566/info`返回`{"code":0,...,"data":{"publicHost":"rdi6","tunnelPort":15567,...}}`。
- `logs/`里有`dm-master.<日期>.log`和`dm-gateway.<日期>.log`，没有报错。

## 改成公网测试

`dm.env`的`DM_PUBLIC_HOST`改成公网主机名，路由器转发上面的端口。在 dm.env 配置 `DM_TLS_CERT`（PEM完整证书链）、`DM_TLS_KEY`（对应的PEM私钥）和 `DM_MASTER_URL=https://rdi.calebxzhou.cn:15566`。域名需与证书匹配，且网关能访问。MCSManager运行账号需能读取证书和私钥。两项证书路径都留空时使用HTTP。更新证书后重启dm-master以重新读取文件。

## 更新

版本生效时间由管理员安排。协议有变化时，dm-master、网关和游戏Mod要一起更新。

从每房间独立端口的版本升级时，一起更新网关、启动脚本和1.21.1客户端core。访客通过房间ID加入，防火墙只需为网关放行一个TCP端口。

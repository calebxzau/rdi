# DM服务部署（dm-master + dm-gateway）

用于DM房间（rdi7）的封闭测试，目前只在局域网内测试，服务装在rdi6上。两个程序都是Linux x86_64静态二进制，服务器上不需要装其他依赖。
只有启动器名单里的测试账号能在游戏里看到DM入口（`client/launcher/src/play/room.rs`的`DM_TESTERS`），它们的游戏连接`http://rdi6:15566`（同一文件的`DM_TEST_SERVER`）。
TLS、限流和流式下载还没做，公网正式开放前要补上（见`DM_issues.md`）。

## 构建（Windows）

```powershell
pwsh server\dm-deploy\build-linux.ps1
```

输出到`Documents\rdi-release\dm\`：`dm-master`、`dm-gateway`、两个启动脚本、`dm.env.example`和本文件。

## 首次部署

1. 把整个文件夹复制到服务器（例如`\\rdi6\rdi\dm`），在服务器上执行`chmod +x dm-master dm-gateway *.sh`。`uname -m`应为`x86_64`。
2. `cp dm.env.example dm.env`，用`openssl rand -hex 32`生成`DM_GATEWAY_TOKEN`填进去，再`chmod 600 dm.env`。
3. RDI master配置加上`[dmTicket]`，`privateKey`填与`DM_TICKET_PUBLIC_KEYS`配对的私钥（base64 PKCS#8 DER），然后重启master。
   两边不配对时，房主会拒绝所有访客。
4. 局域网内要能访问这些TCP端口（`dm.env`里的值）：
   - `15566`：dm-master HTTP。
   - `15567`：房主的隧道。rdi6的25566已经有一个Minecraft服务器在用。
   - `26000-26004`：访客的游戏端口，每个在线房间占一个。
5. 先运行`./start-dm-master.sh`，再运行`./start-dm-gateway.sh`，用nohup、screen或systemd让它们常驻。
   数据在`data/`，日志在`logs/`（按UTC日期每天一个文件，保留14个）。

## 检查

- `curl http://rdi6:15566/info`返回`{"code":0,...,"data":{"publicHost":"rdi6","tunnelPort":15567,...}}`。
- `logs/`里有`dm-master.<日期>.log`和`dm-gateway.<日期>.log`，没有报错。

## 改成公网测试

`dm.env`的`DM_PUBLIC_HOST`改成公网主机名，路由器转发上面的端口，启动器的`DM_TEST_SERVER`改回公网地址并发版。

## 更新

停掉两个进程，替换二进制，再按先dm-master、后网关的顺序启动。协议有变化时，dm-master、网关和游戏Mod要一起更新。

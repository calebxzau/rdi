# 启动器内嵌DM实施与验收记录

2026-12-26，对应[实施计划](launcher-embedded-rust.md)。各轮使用独立本机服务、临时数据库、测试身份和新建世界。未部署，未推送，未更改生产配置。

文中`client/launcher/target/`为测试时的工作目录。[本机归档](tools/live/README.md#本机归档)保留各轮摘要`evidence/<用例>/`、恢复样本`replay/<用例>/`以及`dm78f`和`dm78g`的最终世界`saves/1.21.1-neoforge-<用例>/`。

## P7和P8默认路径

客户端从`7de7b66b`继续。Core支持正式网络的提交为`fd78a7bf`，启动器默认选择与HTTP实现为`1ef69022`。启动器6.10.1只在启动前决定执行方。新版启动器遇到无标记Core时使用Kotlin。显式回退用`RDI_DM_BACKEND=kotlin`。使用前先退出游戏并处理未知回执，详见[实施计划](launcher-embedded-rust.md)的P7回退操作。

### 构建和网络

- 提交`b3eb0ea2`将客户端及服务端开发环境更新至NeoForge 21.1.265，与启动器实际加载的版本一致。提交`4770bdd9`同步更新启动器CI整合包。Windows JDK25重新运行客户端624项、服务端380项测试，全部通过。共享IPC另跑110项通过。两端均已生成21.1.265开发JAR，客户端重新导出125个运行时JAR，核对`--fml.neoForgeVersion`和启动日志为21.1.265。打包Core的CRC、能力标记、清单及Zstd解压一致。与升级前已修复Mixin的Core逐项对比，仅`META-INF/MANIFEST.MF`变化。
- Windows执行`cargo.exe build --release --features release-layout --bin start --locked --offline -j 2`成功，用时25分35秒。Linux x86_64和macOS arm64的release交叉检查通过，非Windows目标有两条已有的注册表常量未使用警告。桌面实机使用Slint预览构建，独立联调用测试二进制，未用正式布局产物做整包安装或外网实测。
- Windows启动器默认测试944项通过、40项按默认配置跳过。首次编译期间有一项旧的非托管回环测试用模拟票据失败。恢复非托管测试原有的票据路径后两次完整回归通过，托管会话仍核对账号和用途。
- [HTTPS双端测试](tools/live/https.py)用一次性CA及两个回环端口。带标记Core触发选路、按前缀请求隧道与API票据、加速读取房间。加速节点返回504后直连读取网关，缓存origin不变。下一进程显式切回Kotlin，只查询线路。另有自动测试覆盖写入不重放、断流、重定向和错误票据。
- Windows另跑真实Java进程的混合IPC负载与启动器关停两项，均通过。1000个控制请求的往返P99约10.60毫秒。完整关停要求最终回执，等待期间继续占用实例。
- Linux原生JDK25与Rust的IPC互操作两项通过。30张2～4MiB合成截图、1000个控制请求用时3.43秒，往返P99约50.45毫秒。JVM暂停24.92秒后在原连接恢复。macOS缺少原生宿主。
- [桌面验收](launcher-embedded-desktop.md)独立记录Slint入口和窗口关停。初次以正式布局的游戏库运行NeoForge 21.1.265时，握手端口注入没有解析`@Local`，启动失败。JAR保留参数注解，运行日志中缺少MixinExtras初始化。提交`b2cb12e8`在`RMixinPlugin.onLoad`显式初始化后，日志显示加载MixinExtras 0.5.5并通过该处注入。

### 隔离实机

测试程序读取已打包Core的能力标记，再由加入探针的副本运行。移除此前按目录启用的环境变量。每个样本独立使用本机PG18、签票服务、dm-master和dm-gateway。下表使用[复跑工具](tools/live/README.md)，临时目录相对于`client/launcher/target/`。前四个样本使用升级前的NeoForge 21.1.250开发类路径。

| 样本 | 操作 | 结果 |
| --- | --- | --- |
| dm78a | Rust保存后退出，再加载无标记旧Core | 检查第3版无挂起包，自动选择Kotlin，重开同一世界并确认第4版，PG和本地清单一致 |
| dm78b | 区块标记与冻结采集并发，重启网关 | 保留第2版基准、换会话重注册，正常退出并确认第4版 |
| dm78c | 启动器与真实游戏均走HTTPS，签票及DM使用独立本机端口 | 使用临时CA和测试访问令牌，移除开发JWT及公钥。建房、周期保存、退回标题、手动接管重开及最终第4版确认均通过 |
| dm78d | 三端默认启用，原房主退出，两位访客竞选 | 两位访客均在线75.037秒，完成换主和重进，最终第7版确认 |
| dm78e | 21.1.265新版开发类路径及Core，重跑HTTPS建房和手动重开 | 成功，最终第4版，清单`a8d781f3621d90f568e603d74b12cecbdf6d67db` |
| dm78f | 21.1.265三端换主，记录挂机暂停 | 两位访客均在线75.043秒，从发起原房主退出开始计时，13.094秒完成新房主开房和世界核验，15.789秒完成另一位访客重进。种子、三个维度、37颗钻石、玩家物品和地标均通过，最终第7版，清单`231cc90f2f92206851357f1554cd768c19a6b85a` |
| dm78g | 21.1.265启动器崩溃及重开，使用默认选择和真实游戏 | 周期保存确认第2版，最终包超时待核账时终止测试启动器，315毫秒后游戏退出。重启后选择恢复本地存档并上传，重开第3版，正常退出后本地及PG确认第5版，清单`5197d3fbba4d2f209584d2e03f72f70109158635` |

| 产物 | SHA-256 | 使用范围 |
| --- | --- | --- |
| 初版Core | `b76fcd907c84d6cb89d9f71d86c730e73aab8baa94f497023aa6fb1e3c0a8045` | dm78a、dm78b |
| 初始化MixinExtras的Core | `59b785b90ee16a397296a18ed879be9ef0d140106b6ba47026ec162b088d9968` | dm78c、dm78d |
| NeoForge 21.1.265开发环境打包的Core | `e71f97ff2cf957f5493850cee99872edc99b6ba63dc8c91e72987cd35cbbc367` | dm78e起，另行复测HTTPS双端 |
| `dm-managed-19.exe` | `025f0e3edcef1ea7c2f80194b31f17a4bb7ddc5cb8c45f4879ee7b6025112b30` | dm78a、dm78b及HTTPS双端 |
| `dm-managed-20.exe` | `2a9e4b9af1cf92634d645b95b462bea2b26cfd8dd49ad910f0f925a82d0e8b7e` | 新增仅测试进程使用的TLS信任，dm78c起 |
| Windows正式布局`start.exe` | `0db2aada9fb63d73deb65f0ef5d7254fc900146bdb24630cea0e777bbc2da481` | 本地构建，未发布 |

## 历史启用方式

下文第四轮及更早的记录使用P7之前的开关。**当时普通游戏仍由Kotlin管理存档和隧道。** 本机debug实例可设置`RDI_DM_MANAGED_GAME_DIR`为选定实例的绝对路径。再设`RDI_DM_TUNNEL=1`启用Rust隧道。可选的`RDI_DM_TUNNEL_GATEWAY`只接受数字回环地址和端口。缺少匹配的实例、账号、回环服务或双方协商能力时，试验不能接管存档。活动会话禁止切换写入方。

## 第四轮实机联调

本轮从`621f8331`开始。启动器6.10.1，Windows、1.21.1 NeoForge，使用[本地测试工具](tools/live/README.md)创建新目录、临时PG18、独立测试账号、签票服务、dm-master和dm-gateway。下表的目录名均相对`client/launcher/target/`，只标识本次样本。判定以游戏进度、对象池、`session-meta.json`和数据库`final.txt`为准。临时数据库已按各用例的清理流程回收。

| 提交 | 行为 |
| --- | --- |
| `082ceccb` | 重验版本与玩家选择、候选落选后检查端口、区分换会话和已提交的最终包 |
| `e7ff6dfa` | 注册、票据、接客和重试由启动器管理。所有回调复用同一个写入方，退出关闸在上传队列之外执行 |
| `ddc32954` | Core完成本机发布、绑定同步区块与采集，再授权当前会话接客。确认后提示玩家。离开时按原20秒预算核对新会话 |
| `e5ae13db` | 暂存游戏尚未确认时到达的访客连接，每个会话最多8个，每个最多等待2秒。连接等待期间心跳继续，离开、停止或会话改变均取消等待 |
| `fce78b37` | 测试双方必须同时协商`launcherTunnel`，启用后拒绝游戏重复注册和其他会话的请求 |
| `cf2e0062` | Windows原托管目录短暂被占用时有界重试。每次重新检查世界锁、目录证据和权威版本 |
| `bdcc81a2` | 真实网关提前到达的连接、Linux独立IPC及暂停测试 |
| `9abd6e81` | 先上报候选再预下载时，首个测速样本可在空实例落盘，无需先建立世界对象池 |
| `a008145d` | 仅在DM接客会话有效时，将内置服务器原有的8人上限调整为房主加8名访客 |
| `46d2347f` | 实机故障注入、三端换主、九端压力、暂停恢复和性能对照工具 |

#### 本轮构建输入
| dm78g | 21.1.265启动器崩溃及重开，使用默认选择和真实游戏 | 周期保存确认第2版，最终包超时待核账时终止测试启动器，315毫秒后游戏退出。重启后选择恢复本地存档并上传，重开第3版，正常退出后本地及PG确认第5版，清单`5197d3fbba4d2f209584d2e03f72f70109158635` |

| 产物 | SHA-256 | 使用范围 |
| --- | --- | --- |
| 旧版Core | `4756db35ca449a55557c832e6afe47a8328f10919a9e04981461edf92feecbbd` | dm24～26，dm39切回Kotlin阶段，Kotlin换主基线 |
| 首版支持隧道的Core | `103db7e2d01674a0ae8acb5153209a4a99d79b13168362600b2f0a33a11f05ec` | dm27 |
| 换主测试Core | `902ccbc745aa1d0104ccef77d99f7ecf0cca572503da5c1d6d38fb64495e11a0` | dm29～dm52的Rust隧道、cg9与cg12 |
| 九人Core | `87d85e5e82c924705c95052cb0fa8cee13dc42dd4f2ccb61d3b1f7e7845e7287` | 新增DM人数上限修复 |
| `dm-managed-13.exe` | `d5bb4e707e0a6929d37918afbb7892b63a7ef3e8f5850dc0b739faf9f91d1da3` | 含早到连接修复，dm46、dm47 |
| `dm-managed-14.exe` | `7b1042a7fc76a7741cf1ba4f5b87e05b37d4ffbacd74fef7fd63e64e8f3774ea` | 增加能力互斥测试，dm48、cg10和cg11 |
| `dm-managed-15.exe` | `f22d432bccc978a1b9d7893713cd21bc7deb02aa71538b77d9c123f6d48f7c94` | Windows目录占用修复后的自动测试 |
| `dm-managed-16.exe` | `6354484320b08e1bbc210b49e8b69e399c75d241e0108ff8a4fa556d6a91cc23` | 修复首次测速缓存后，cg12、dm41和dm49～dm52 |
| `dm-managed-17.exe` | `4f8e6cfb9ef5db404eed886dbeab4331eb09cc17a5bd37ae6be87c51db01ffc9` | 加入返回标题后复用原IPC连接的手动接管用例 |

### 故障与恢复

各行使用新世界，版本号仅在同一行比较。没有修改玩家的原始存档。

| 样本 | 操作 | 结果 |
| --- | --- | --- |
| dm24 | Kotlin隧道，延迟已落盘最终包至超时 | 服务端第2版，本机保留第3版及`CompleteUpload`选择，禁止自动重启 |
| dm25 | Kotlin隧道，本机保存逾期后继续等 | 仍持有版本，随后正常释放，第3版已确认 |
| dm26、dm29 | 分别使用Kotlin和Rust隧道，终止并重启真实网关 | 原DM会话不变，新网关会话以相同的第2版及摘要注册，最终都确认第4版 |
| dm27、dm36 | Rust隧道直接关闭、先返回标题再关闭 | 都确认第3版。后者退出世界时已确认，标题界面退出不再上传 |
| dm30 | 最终包已落盘，HTTP代理在转发前断开并重启网关 | 第3版cycle与清单均不变，换会话后DMUP摘要从`2676ea68…`变为`5fe89afc…`，PG确认新包 |
| dm31 | 已提交最终包，在HTTP响应返回客户端前断开 | 第3版已确认，原包和PG的SHA-1均为`ed30d59e543f857a99cd31a5b494d8d4407e7a1f` |
| dm32、dm38 | 超时后同账号、同游戏目录重开，在恢复界面分别选恢复本地并上传、使用云端 | 前者首次重连确认挂起的第3版，正常退出至第5版。后者从云端第2版重开，最终确认第3版 |
| dm33、dm34 | 本机保存期间强退，再由恢复界面处理 | 均检测到`FinalSaveFailed`。ESC回标题后本机元数据和level.dat字节不变。选择尝试恢复本地后可托管，退出确认第4版 |
| dm39 | 核对Rust第3版已确认、无挂起包、房主离线后，以同一账号和目录启动P4旧Core，关闭两个启动器试验能力 | 旧Core协商`writer=game`，重开第3版，正常退出至第4版，原房间、对象池与数据库一致 |
| dm42 | 设置不可用的回环加速端点`127.0.0.1:1`，走直连网关。本机保存逾期后继续等 | 已确认第3版，退出后释放版本 |
| dm43、dm44 | 本机保存期间强退，在玩家点击恢复后，代理分别返回已前进的版本和`ClaimLost`续租拒绝 | 两次均进入`Failed`，未开始托管。真实服务保持离线及第2版，原始元数据和level.dat逐字节不变。仅注入客户端收到的响应 |
| dm46 | 访客预下载中断，并由两名玩家修改同步区块。满75秒后原房主退出 | 访客在原游戏进程和DM会话中接管。金块、原房主37颗钻石和访客11个金锭均保留，最终确认第5版 |
| dm47 | 第3版最终包已落盘、尚未发出时，强制结束本次测试的启动器子进程 | Windows在227毫秒内回收游戏进程。用同一账号和游戏目录重启两个进程，经恢复界面选择补传，退出时已确认第4版 |
| dm48 | 强退后将原元数据移出测试目录，再重开 | 恢复界面提示“无法验证本地存档”。选择保全后在`rescue`中找到原世界，level.dat逐字节一致。重开后正常退出，确认第3版 |
| dm50 | 预下载响应正文只传1字节时原房主退出 | 访客取消旧连接，在原进程接管。游戏核对三维度、离线房主37颗钻石、访客11个金锭、金块和箱子槽7的19颗绿宝石，最终确认第5版 |
| dm52 | 首次周期采集中添加同步区块，暂扣成功回复，重启网关 | 新会话重读并移除标记后放行旧回复。游戏仍显示空列表，PG修订号2、0条标记，存档确认第4版 |
| dm53 | 单机和普通局域网对照，另建DM房间、返回标题，从加入界面手动接管同一房间 | 普通世界开放前后人数上限均为8。DM第3版已确认并离线，实际“接管房间”按钮回调在同一JVM产生新DM会话。启动器通过最初的IPC连接核对状态。退出确认第4版，清单为`7f64a0c0c090b53b7e277452f1bc2a2d22f17a6f` |

故障在隔离测试进程、测试JAR和回环代理中注入。恢复和ESC使用Minecraft实际屏幕回调，超时后继续等待和强制结束使用启动器会话方法。详情见[恢复与互通记录](launcher-embedded-recovery.md)。

#### 断流和同步区块

dm46在首次冷下载时中断，已传输上行569、下行4245字节。按`download-interruption.json`和`http.jsonl`的时间戳，60064毫秒后发起`/entries`补缺，上行614、下行15956字节。随后`/sync`返回Current，上行606、下行163字节。原房主退出后，接管同步先取新清单，下行1055字节，再补缺26684字节，最后返回Current。没有重复冷下载。统计包括HTTP头与分帧，恢复间隔包含60秒重试等待，不能据此推算单独的锁等待时间。

房间配额为1。首次添加、重复添加、移除和再次添加的服务端结果依次为`Added`、`AlreadyPresent`、`Removed`、`Added`。非所有者删除、满额时添加由启动器本机拒绝，在访客聊天里核对两条提示。PG最终只剩访客的一条标记，`added_revision`及`sync_chunk_revision`均为4。

dm50的代理把首轮预下载回复的轮询间隔设为60秒。第二次响应停在正文首字节，持续15511毫秒，上行607、下行153字节。`cancelled-read.json`记录连接在1798273960305毫秒关闭，`http.jsonl`中首次接管同步始于1798273964498毫秒。相差4193毫秒，包含等待、选举及重新取得锁，只能作为交接时间上界。接管同步下行1040字节，随后单次`/entries`上行620、下行25716字节，最后Current下行163字节。第5版清单SHA-1为`3016d816ba9a4b0b9e1db03132bf6ec8a6a7498c`。

#### 首次失败及复测

- dm35和dm40的测试把允许重试的临时状态判为终止失败。修订等待条件后，dm42和dm46分别验证线路回退和下载断流。dm37原来预期6次HTTP写请求，按上述本机校验和PG双重核对后改为4次。
- dm45使用进程资源采样判断游戏是否退出，Windows可能仍保留已退出进程的计数器。dm47改用事先取得的Windows进程同步句柄和`WaitForSingleObject`确认。
- dm49的测试Mixin使用了Kotlin自动生成的带连字符方法名，Mixin解析时拒绝普通名称选择器。改用正则匹配并限制为一个注入点。测试Mixin只进入隔离实例。
- dm41的第6名访客在NeoForge的`DisplayWindow.initRender`读取配置时发生空指针异常。新建压力测试实例跳过FML启动闪屏。dm51的九个游戏都已启动，前7名访客成功进房，第8名被游戏以`The server is full!`拒绝。记录断开原因后提前结束等待。原版`IntegratedPlayerList`把房主计入8人上限，`PlayerList.canPlayerLogin`直接读取字段。修复同时作用于人数显示和登录判断，只有DM接客会话有效且原值是8才改为9。
- cg3第10轮网关于15:26:44.705完成注册，访客在15:26:44.880重连，游戏到15:26:45.138才允许接客。此前过早的OPEN被丢弃。只计9轮完整换主。这一现场促成`e5ae13db`，另见[换主和传输对照](launcher-embedded-performance.md)。
- 旧Kotlin基线cg4完成4轮，第5轮新房主于15:40:55.178注册。游戏15:40:55.429以“暂时无法验证房间成员”拒绝连接，15:40:55.439才记录接管。保留该轮现场，不纳入十轮成功样本。
- 旧版独立重跑cg11完成5轮，第6轮16:03:38.793注册，16:03:39.066拒绝访客，16:03:39.121记录接管。两次旧版失败均保留原始记录。
- cg10第3轮Windows拒绝移动原托管目录。用[故障现场副本](launcher-embedded-recovery.md#windows原世界目录暂时被占用)恢复到第10版，保留原第4版。只计前2轮完整换主。
- cg10的两名新访客分别在再次进房时重复发出512KiB上行测速。游戏先执行`dm.candidate`再执行`dm.prefetch`。去掉单测预先打开的`WorldPool`后，复现`rdi/dm/publish-*.tmp`缺少父目录。修复后在全新目录执行两次候选上报、重建候选并复用缓存，脚本只允许一次测速，且不生成房间对象池。

### 多端换主与压力

cg12使用三个独立真实客户端、Create 6.0.10和同一房间，启用Rust写入与Rust隧道。连续10轮接管的开档基准依次为4、7、10、13、16、19、22、25、28、31。每轮都验证旧房主最终回执、新房主开档版本、同一DM会话、落选访客重新加入、三名玩家的物品、三个维度、金块和Create传动轴。远处未标记的绿宝石块未进入同步副本。第一轮先让光标携带物品，验证游戏延迟采集，随后清空临时槽位。20次访客在线记录为75044～75051毫秒。

最后确认第33版，PG和本地清单SHA-1均为`28f4d74f3c0da1b5a928698f5995ece185ab2026`，PG上传摘要为`0a9bf0690029f4749950001805db1a6f8140d291`。旧网关会话结束至新房主注册中位6888毫秒、最长7652毫秒。注册至落选访客重进并确认预下载中位3384.5毫秒、最长3796毫秒。两段按不同事件单独统计。三个账号各测速一次，共3次。

旧版最长连续完成5轮，性能对照仅取两端相同的前5轮。详见[测量方法、开销分解和原始样本索引](launcher-embedded-performance.md)。

dm54使用新Core、启动器写入和Rust隧道。9个真实客户端、0个模拟连接，8个不同访客在同一房间连续同时在线75045毫秒。每个访客都保留自己的DM会话，8条网关转发全部超过90秒。额外玩家的登录判断返回满员，未启动第10个客户端。最后确认第6版，`running_games.json`已无游戏。详见[九人压力记录](launcher-embedded-performance.md#九人连接压力)。

dm55和dm56使用同一组测试账号，按Kotlin、Rust的顺序各完成1次三端换主和挂机恢复。各自确认第6版，6份JFR完整。[单轮性能记录](launcher-embedded-performance.md#挂机与完整单轮对照)单列流量、堆峰值、GC及恢复时间。两次运行后将测试探针的已弃用区块检查换成`getChunkSource().hasChunk`。dm57用最终探针复跑Rust路径，两名访客连续同时在线75043毫秒，退出暂停菜单65毫秒后看到房主放置的钻石块。接管第4版、退出确认第6版，清单为`6bda5b4f0949591b9c5dbe372db5dae878128c73`。

### 构建和入口

- NeoForge全量`:test --rerun`的JUnit XML共617项，0失败、0跳过。共享`:c-mc-common:ipcTest`的XML共110项，0失败、0跳过。打包及游戏加载通过。
- Windows启动器`cargo test --locked --offline --bin start`通过935项，忽略39项。定向DM通过61项，IPC通过16项。另行执行`ipc::interop`和`managed_java_shutdown`各通过1项，后者使用独立测试JVM。
- 启动器与共享库客户端均通过Windows的`cargo-zigbuild check`，目标为`x86_64-unknown-linux-gnu`和`aarch64-apple-darwin`。启动器报告两个既有的Windows注册表常量未使用警告。两平台都没跑游戏或Slint界面，macOS未测本机IPC。
- WSL的Linux构建使用[独立IPC脚本](tools/ipc-interop.sh)，复制本次启动器传输模块和原有互操作测试，配合JDK25运行。30次2～4MiB合成截图与1000个控制请求通过。测试JVM暂停约24.89秒，IPC保留原连接，恢复后再次成功请求。此项不含完整Linux启动器。
- [DMG2互通脚本](tools/dmg2-interop.sh)运行真实网关、模拟Master和模拟游戏端口。访客提前连接后等待500毫秒，游戏确认前未接入，确认后同一连接的登录数据完整到达。8个并发双向连接在离开时继续工作，拒绝新访客，关闭后网关确认离线。还覆盖503、半关闭、重启、旧会话拒绝和新房主已接管时终止。
- Windows `cargo preview-run`与Slint MCP使用独立数据目录和本机模拟Master。右键房间后查看详情，点击开始游玩进入缺包下载方式弹窗，核对同一房间的详情、成员和版本请求。模拟服务未提供安装快照，界面显示无法估算下载量。游戏联调由启动器测试进程启动。
- [能力表](../../client/launcher/src/dm/capabilities.rs)回归无Core、仅加入和不支持的版本，`play::room`验证传统房间的各版本启动参数。[会话测试](../../client/launcher/src/dm/session.rs)核对未知布局、写入方不符和迟到的解绑，[IPC测试](../../client/launcher/src/ipc/tests.rs)覆盖握手、PID和能力协商。运行中游戏的UI摘要来自`Session::describe`，[MCP状态](../../client/launcher/src/mcp/tools.rs)按同一会话验证`dm.query`。这些是源码核对和自动测试，未在正式窗口逐项复演。

## 第三轮实机联调

| 实现提交 | 实施内容 |
| --- | --- |
| `9c2006d4` | [共享库](../../common/dm-rs/src/client/)校验冻结批次，原子安装建房副本，处理周期丢回执、换会话和测速 |
| `e26aef1b` | [启动器会话](../../client/launcher/src/dm/session.rs)按受理顺序执行任务，按注册尝试绑定网关，管理候选、接管、恢复、同步区块、提交、退出和重启判断。Rust隧道适配器限测试配置 |
| `a4efd8c2` | [共享Bridge](../../mc/common/2021/src/client/kotlin/calebxzau/rdi/mc/dm/DmBridge.kt)和[游戏适配层](../../client/mc/1.21.1-neoforge/src/main/kotlin/calebxzau/rdi/mc/client/dm/)负责冻结、完整副本、玩家选择、主线程开档、发布和退出 |
| `34e8b3a0` | [启动器实机用例](../../client/launcher/src/play/tests/dm_live.rs)、[游戏探针](tools/live/WorldProbe.java)与[回环测试工具](tools/live/live.py) |

### 本机游戏

[复跑步骤](tools/live/README.md)使用Windows启动器6.10.1测试程序、JDK25、NeoForge 21.1.250、Create 6.0.10和打包Core。测试入口选择独立路径，实际执行启动器会话、进程守卫、IPC和游戏方法。临时程序提供账号和签票，回环dm-master、dm-gateway及PG18处理真实请求。没有操作Slint窗口或恢复界面。

| `client/launcher/target/`下的目录 | 场景 | 核验结果 |
| --- | --- | --- |
| `dm17` | `rust-force` | 本地保存阶段注入40秒等待，出现超时提示后强制结束测试JVM。启动器提示保留本机世界，禁止自动重启。PG和本地均为第2版，世界保留，记录为`FinalSaveFailed`且无挂起包。释放锁后重新检查返回`DamagedWorld`，须由玩家决定 |
| `dm18` | `rust-takeover` | 访客持续在线75016毫秒，断线至游戏报告接管耗时10.371秒。原房主从第1版到第4版，访客从第1版锚点切换到第4版，接任后提交第5版。双方均为`Clean` |
| `dm19` | `rust-host` | 建房、周期第2版、连续两次请求退出。注入16001毫秒本地延迟后仍收到`finished/confirmed`，本地为`Clean`，PG第3版。延迟来自测试探针 |
| `dm20` | `rust-title` | 保存返回标题后已确认并解绑。关闭空闲游戏收到`finished/not_applicable`，保留先前同步成功的提示。PG第3版 |
| `dm21` | `launcher --inspect` | 默认Kotlin写入，启动器只读核对6796字节的挂起包。26个文件均未改动，PG第3版 |
| `dm22` | `rust-takeover` | 最终构建复测。访客持续在线75010毫秒，断线至游戏报告接管耗时8.912秒。沿用同一JVM及`dmSessionId`，打开第4版后发布并保存第5版，双方均为`Clean`。新房主本地清单摘要与PG一致 |

两次换主均在游戏中核对种子53531、主世界、下界、末地、离线房主的37颗钻石、访客槽4的11枚金锭和原位置金块。耗时取访客日志中`Lost the connection`至`Took over DM host`的时间差，未测新访客重进耗时。

实机证据原始来源包括各目录的`prepared.json`、`receipts.txt`、`final.txt`、游戏日志及`rdi/dm/hosting/<hostId>/session-meta.json`。探针加入私有Core副本，输入Core SHA-256为`4756db35ca449a55557c832e6afe47a8328f10919a9e04981461edf92feecbbd`。回环服务复用本轮`dm13/target/debug`，每例新建数据库、账号和世界。

| Windows测试程序 | SHA-256 | 使用范围 |
| --- | --- | --- |
| `dm-managed-5.exe` | `e36b14d757b7caecaeca545a679ee8e5458a7fff3d22c029733953324f6f6045` | `dm18` |
| `dm-managed-6.exe` | `1a0bfeda51a89ad7563e1325b0017d247d4710235690b3aa009ca3e52728bd03` | 增加强退和返回标题测试入口，运行`dm17`、`dm19`、`dm20`、`dm21` |
| `dm-managed-7.exe` | `7bcaa32982a20108ab24b26f04937b655fcd571122179dbf3b36a1bee805db3e` | 增加长会话回执归档及权限测试，运行全量、跨进程回归和`dm22` |

### 自动测试和编译

- 共享库在WSL运行`cargo test --locked --offline`通过9项，启用`--features client`通过106项单元测试和1项checkpoint集成测试。另有2项单元测试及3项外部样本测试默认忽略。
- Windows启动器`cargo test --locked --offline --bin start`通过932项，默认忽略39项。对应程序按`dm`过滤通过58项，按`ipc::`过滤通过16项。含长会话完成4096个批次后仍可保存、旧请求重发复用回执、访客无法直接注册、过期取消不能中止新采集，以及5项Rust隧道回环测试。
- 另行运行`ipc::interop`和`managed_java_shutdown`各通过1项。前者用30次合成图像响应穿插1000个控制请求，写队列P99为353微秒，往返P99为8657微秒。后者使用独立测试JVM覆盖最终回执成功、失败与丢失。以上均未测游戏帧时间。
- NeoForge定向测试226项，全量616项，共享Java IPC 110项。JUnit XML无失败或跳过。`:jar :packCore`打包并核验CRC、清单及Zstd解压。
- Windows环境下`cargo-zigbuild check --locked --offline --bin start --release`检查Linux x86_64和macOS ARM64通过，仅有`java_discovery.rs`的两个Windows专用常量未使用警告。两个平台均未实机运行。

## 第二轮实机联调（截至7f337856）

[复跑步骤](tools/live/README.md)使用Windows Cargo生成的[启动器测试程序](../../client/launcher/src/play/tests/dm_live.rs)，调用真实的`Sessions`、`spawn_and_watch`、IPC、进程守卫、退出及恢复记录。未打开Slint界面。游戏使用NeoForge 21.1.250、Create 6.0.10和新建平坦世界。账号和签票由临时程序提供，dm-master、dm-gateway与PG18均为本机回环服务。

| 实现提交 | 本次验证 |
| --- | --- |
| `dacecb69`、`a3c15ea1` | 访客预下载绑定本次连接、指定实例、账号和房间。协商`join`及`prefetch`后禁用Kotlin预下载和竞选。接管使用单独的测试身份上下文 |
| `74b0fc00` | 创建3个中断点、上传8个中断点用子进程直接退出。确认后先持久化结算记录，重开时核对身份、目标、摘要，再继续清理。孤立包、被替换的包和唯一救援副本保留 |
| `fb3d3c6f` | 同一份DMIN在Windows暂存路径长100字符时成功，111和180字符时失败。修正文件移动路径、取消重复暂存目录后全部通过，深目录真实建房及退出也通过 |
| `51ef0bef`、`dbd0bac3` | 修正Kotlin冻结文件分类及Rust已知输入长度的Zstd压缩，见下方逐包比对 |
| `bce5f147` | 真实网关、模拟Master和模拟游戏端口。8个并发模拟访客各发送1MiB并接收512KiB，逐字节比对。含短控制数据的网关计数为8388688和4194312字节。停止接客后旧连接完成，换会话后旧端口及旧会话数据均被拒绝 |
| `7f337856` | [本机测试工具](tools/live/README.md)、[真实接管开档](../../client/launcher/src/play/tests/dm_live/takeover.rs)、[独立Rust写入](../../client/launcher/src/play/tests/dm_live/writer.rs)及[注册与换会话](../../client/launcher/src/play/tests/dm_live/registration.rs) |

### 游戏关闭和挂起包

下表工作目录均位于`client/launcher/target/`，长路径复测位于`client/mc/1.21.1-neoforge/build/dm-host-e7arK9/windows-long-retest/`。各目录独立建房，不复用游戏数据。

| 工作目录 | 触发动作 | 结果 |
| --- | --- | --- |
| `dm1`、`dm5` | 连续两次请求关闭启动器 | 游戏报告`finished/confirmed`，PG第3版 |
| `dm6` | 游戏线程调用`mc.stop()` | 游戏报告`finished/confirmed`，PG第3版 |
| `windows-long-retest` | 游戏保存返回标题，再关游戏 | 退回标题时已确认并解绑。空闲进程关闭时收到`finished/not_applicable`，保留先前的同步成功结果。最初测试误将两次事件视为同一次，现分开断言 |
| `dm7` | 只断开IPC，核实服务端继续tick，再关闭游戏 | PG第3版。启动器没有收到确认，提示保留本机世界，禁止自动重启 |
| `dm8` | 周期确认后强制结束本次测试JVM | PG第2版，保留`Hosting`和本地世界，提示同步未确认，禁止自动重启 |
| `dm10` | 打包Core在最终挂起包落盘后、上传前调用`dm.inspect` | 启动器日志明确验证6807字节的挂起包。27个文件的路径、大小、SHA-256和修改时间均未变，随后Kotlin正常提交第3版 |

### 真实访客、接管和冻结数据

`dm9`使用开发JAR，SHA-256为`6d000b8aa8d8316ec3950edbc7ee97df28c75692dd3b9e4ab02f34cba322e002`。房主已到第2版，访客按服务端锚点预下载第1版。退出后重新打开缓存并验证完整对象，访客清单与独立服务端清单的压缩文件SHA-256均为`59dcda4ba9d74cb0bcbfcd917d0dad8d9c58991cb3b4608d5c76f7f53802085d`。游戏转发持续4418毫秒，发往房主6301字节、访客179613字节，未计存档HTTP。

房主给访客背包槽4放入11枚金锭，等访客退出后读取玩家档确认写盘。房主正常退出并提交第3版。同一访客身份在新的空目录手动申请接管，续租3次，下载第3版、复核权威版本并从托管目录开档。游戏内核实种子53531、三个维度、离线房主的37颗钻石、当前玩家的11枚金锭和原位置金块。未发布世界，关闭后释放租约。房主、服务端和接管端第3版清单解压后的SHA-256均为`0663e18e9bb0128374e6ed7dd8720ff54b29f01190d306e7469e094cbdc64028`。

[冻结探针](tools/live/CaptureProbe.java)复制同次采集和对应Kotlin归档。第一次`dm5`对比发现`level.dat_old`被错误标为NBT。改为保留清理过的Raw gzip字节，新增用例核对两份level文件都已移除`Data.Player`且原世界未变。下表来自修正后重新采集的`dm9`。

| 版本 | 文件条目 | 槽位 | 对象 | Kotlin字节 | Rust修正前 | 修正后固定原cycle |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 建房DMIN | 35 | 9 | 22 | 18050 | 18068 | 18050 |
| 2 周期DMUP | 36 | 9 | 22 | 12687 | 12700 | 12687 |
| 3 最终DMUP | 43 | 13 | 33 | 20415 | 20451 | 20415 |

[离线校验](../../common/dm-rs/tests/live_capture.rs)核对基准、操作顺序、完整清单、槽位时间戳、元数据和对象字节。固定原cycle后，修正前Zstd帧头合计少33字节，帧体多100字节。只在已知长度的`wire::pack`声明输入大小后，WSL及Windows的三份完整归档逐字节相同。独立生成新cycle的本次试验中第2版多1字节。未改动未知长度的DMWD。样本量不足以推断整体流量和性能收益。

`dm14`在同一轮中启用`--capture --inspect`，使用下节的打包Core、启动器测试程序和最新回环服务。两端真实进房、预下载、房主最终保存、接管续租2次及开档通过。检查18517字节的挂起包前后26个文件均未改变。建房、周期及最终归档分别为18044、14844、18517字节，WSL固定cycle后逐字节一致。房主、服务端和接管端第3版压缩清单的SHA-256均为`c5fdf6be35edeb5c3d7cca31a3599cbed535c2522c62631617fa72284ee0a35c`。

### Rust独立提交和重注册

`dm13`使用更新后的回环服务和打包Core，Core JAR的SHA-256为`4f80626a0e279eeacdc995a318d1ae2be62823c7742d270bfd42e933d44c8afb`。启动器测试程序SHA-256为`8c134d65406076e361088797bdc9aaae9cd041979205a8af0323c750d00ca3cd`。仅复用`dm9`玩家UUID和已关闭游戏的冻结批次，另建账号库及签票服务。在新的空库中只由Rust提交。

1. 发送建房请求后丢弃成功结果，重新打开持久化请求并重发原始DMIN。两次回执一致，PG只生成一个房间。核对离线资格和最新版本，安装第1版后注册真实网关。登记使用模拟游戏端口并拒绝接客。
2. 添加同步区块、重复添加、拒绝旧revision、删除。最终列表恢复原状，revision为3。周期上传成功后主动丢弃响应，用`/status`核对目标及上传摘要，只发出一次上传POST。
3. 关闭首个隧道，等待房间离线，按最新基准重新签票注册。旧会话查询得到`SessionUnavailable`。新会话发出离开通知并在20秒预算内完成最终上传，只发出一次上传POST。元数据为`Clean`，无待提交包。
4. 新服务第3版的manifest SHA-1为`eb5fc970320414b687f33ef8bcb490c7a3e9dea7`。再次用访客账号申请接管、下载和实机开档，核对玩家物品、维度、金块和未发布状态。PG回执与本地元数据及接管基准一致。

这轮未实现运行中房主通过IPC交给Rust写入。真实访客没有连接Rust隧道，租约来自手动申请，接管期间启动新实例。原实例的断线竞选、玩家恢复选择及重新接客仍待联调。

### 本轮测试数

- 共享库默认配置9项、WSL客户端库105项、提交恢复1项通过。真实冻结样本在Windows和WSL各1项通过。客户端库包含Java文件锁和旧版重放。
- Windows上dm-master配合一次性PG18.4完成94项测试，0忽略。Windows启动器DM定向39项通过，1项默认忽略。完整回归913项通过，39项默认忽略。实机用例通过单独运行被忽略的测试入口执行。
- NeoForge定向214项和完整604项通过。已核验JAR、Zstd及打包清单，并在隔离实例运行加入探针的打包Core副本。旧Core对照见[旧版基线](p0-launcher-embedded-baseline.md)。

## 第一轮交付与边界（截至9db43dad）

| 提交 | 实现 | 验证边界 |
| --- | --- | --- |
| `ed09c688`、`3017e309` | [旧版基线](p0-launcher-embedded-baseline.md)、[共享协议](../../common/dm-rs/src/wire/mod.rs)、dm-master调用方、CI和发布输入 | 固定编解码器、双向向量、PG18回归。已发布Core整套联机待测 |
| `70aa84c6`、`52b14be5`、`a5579b2e` | [会话样本](../../common/dm-client-vectors/session.json)、共享Bridge、入口能力、票据、状态与取消、只读DMUP校验 | 真实房主使用模拟启动器。Rust启动器与真实游戏访客未联调 |
| `8b5fad78`、`1bb57c94`、`9db43dad` | [缓存](../../common/dm-rs/src/client/cache/mod.rs)、传输、选举、世界还原、[目录安装与中断续作](../../common/dm-rs/src/client/session/install.rs) | 真实缓存副本和游戏离线开档已测。无活动接管或接客 |
| `d76f5adc`、`26e893ef`、`b4160680` | [冻结批次](../../mc/common/2021/src/client/kotlin/calebxzau/rdi/mc/dm/DmFrozenBatches.kt)、创建记录、提交事务、同步区块、[最终上传预算](../../common/dm-rs/src/client/submit/final_sync.rs) | 独立批次跨端互读、同会话及重新封装后的回执。游戏采集和提交尚未接成同一条Rust写入流程 |
| `f88590bc`、`99b0a935` | [真实HTTP互通](tools/p34-interop.rs)与[启动器流式HTTP适配器](../../client/launcher/src/dm/remote.rs) | 前者使用内存缓冲适配器和模拟网关注册，后者仅编入启动器测试，使用回环对端 |
| `651a329e`、`bd7097cc` | [DMG2客户端](../../common/dm-rs/src/client/tunnel/mod.rs)和[网关回环](tools/dmg2-interop.rs) | 真实网关、模拟Master和游戏端口。未切换真实房主隧道 |

访客预下载试验默认关闭。仅调试构建读取`RDI_DM_PREFETCH_GAME_DIR`，要求指定已存在的游戏实例绝对路径，账号服务和DM使用数字回环HTTP地址。只允许加入启动时指定的房间，协商`join`及`prefetch`，禁用竞选和Kotlin预下载。协商失败或通信中断时停止试验。退出试验实例并移除环境变量后，新启动的游戏恢复常规路径。

## 第一轮实机与数据一致性

1. Windows GraalVM 25.0.2、NeoForge 21.1.250、Create 6.0.10，新建平坦世界。使用独立签票探针、PG18.4、dm-master和dm-gateway，服务副本限制监听回环。私有探针触发建房并模拟启动器IPC。使用的开发JAR SHA-256为`fcf22a8a3b475880f2c608787a5e5030f3ceb5698b03ba521fbbbb260c9aa928`。
2. 游戏发出`dm.attach`，建房第1版，网关注册，周期保存第2版。两次`dm.query`均得到`Connected`和`writer=game`。收到`lifecycle.shutdown`后依次报告`saving_world`、`final_sync`（剩余20000ms）、`finished/confirmed`，随后解绑，退出码0。PG记录第3版及上传与清单摘要。单次本地观测从保存到确认约1.075秒，最终同步约0.233秒。该轮没有访客，不能据此推断迁移收益。
3. [还原测试](../../common/dm-rs/tests/game_cache.rs)把关闭后的游戏缓存复制到新的临时实例。原生Windows和WSL本地临时目录均通过，核对游戏清单、对象及服务端独立清单。第3版的cycle为`01a2b0be-6618-708c-85f0-e3fb4fe9171e`，manifest SHA-1为`70f9c4f884eacbf884f55c9cde77a56f8c08f60f`。
4. 将WSL还原结果复制到新Windows实例的`rdi/dm/hosting/<hostId>/world`，按游戏接管流程使用`WorldOpenFlows`和`LevelStorageSource.createDefault`开档。探针阻止自动托管，未发布端口。世界种子53531，主世界、下界、末地可识别，原离线玩家文件中有37颗钻石，坐标`(0,-60,0)`的金块存在。正常退出后恢复源的23个文件摘要未变。未用原身份登录验证背包归属。
5. 对照组将同一结果复制到普通`saves`，日志出现18次`invalid chunk stream version 8`，金块消失。新副本显式注册ID8后金块恢复。正式托管路径由[mDmRegionFileStorage](../../client/mc/1.21.1-neoforge/src/main/java/calebxzau/rdi/mc/client/mixin/mDmRegionFileStorage.java)自动注册。**禁止把DM还原目录当普通单机存档直接打开。**

本机证据保存在`client/mc/1.21.1-neoforge/build/dm-host-e7arK9/`的`session.log`、`isolated-2ff0c57d/history.json`、`hosted-session.log`及`offline-2382006c/log.txt`。这些是临时构建目录，不随Git提交。临时数据库与游戏进程已停止。

## 第一轮自动测试与构建

| 范围 | 结果 |
| --- | --- |
| `common/dm-rs` | 默认配置8项。客户端库WSL 96项、Windows 93项，另有回执恢复、Kotlin冻结批次和真实缓存还原各1项在两端通过。显式启用了Java双向文件锁和旧版重放 |
| dm-master、dm-gateway | 临时PG18.4全量92项、网关22项通过。dm-master Linux musl交叉构建成功 |
| HTTP互通 | 旧版编解码器与当前客户端各1项。新客户端测试覆盖DMIN、冷DMWD、热Current、补1个对象、DMPT、竞选、换主、旧会话拒绝和最终保存。故意丢弃周期及最终上传响应，两个版本分别只上传一次。调整临时锚点文件时间以触发调度 |
| DMG2 | 两个访客回环转发、半关闭、503退避、重启重连和失去资格终止。未进行9人压力测试 |
| Windows启动器6.10.1 | DM聚焦33项。完整907项通过、38项默认忽略。另跑IPC大包和模拟JVM关停各1项通过。大包用30张合成图和1000个控制请求，往返P99约6.15ms |
| NeoForge与Java IPC | DM及同步区块定向208项，NeoForge全量598项，独立Java IPC 110项通过。已核对JUnit XML。打包后核对Zstd、JAR及新类，合并后的Core JAR SHA-256为`3b5e4c06b8ef3c2548fc2332c82fb2e105914357d9f5981e82b1a8d9209cdcd6`。该包与实机探针的开发JAR分开验证 |
| Linux x86_64、macOS ARM64 | 共享库交叉编译，启动器`cargo-zigbuild check --locked --offline --bin start --release --target-dir target/zig-check --target aarch64-apple-darwin --target x86_64-unknown-linux-gnu`通过。未验证这两个平台的真实游戏、Slint界面及本机通信 |

### 已遇到的故障

- Windows持有世界锁时改名返回错误5。修复后在改名期间保留DM双锁，短暂关闭世界锁，改名后重新获取并核对目录内容。若版本、身份或现场变化则中止并保留安装记录和救援目录。已模拟多处改名中断，未模拟真实断电。
- WSL在本机`/mnt/c`上执行`renameat2(RENAME_NOREPLACE)`返回错误22。改在WSL本地临时目录和原生Windows各自验证。未降级成允许覆盖已有目录的改名。
- 首次PG18全量测试中`cold_world_is_verified_on_first_read_after_gateway_reconnect`遇到Windows拒绝访问。定向复测5次和全量复跑均通过，首次原因未确认。
- 启动器复测遇到其他快照生成的`rdi-session-resume`类型冲突。定向清理该依赖及`rdi-local-proxy`的dev构建缓存后，DM及完整回归通过。

## 如何复跑

从仓库根目录执行以下脚本。旧版重放脚本会创建输出目录，请使用尚未存在的路径。HTTP测试使用本机已缓存的`postgres:18`镜像、Windows Cargo和Docker，临时数据库只监听回环。

```sh
bash plans/dm/tools/p0-replay.sh /tmp/dm-replay-new
bash plans/dm/tools/p1-legacy.sh
bash plans/dm/tools/p34-interop.sh
bash plans/dm/tools/dmg2-interop.sh
RDI_IPC_JDK=/usr/lib/jvm/java-25-openjdk-amd64 bash plans/dm/tools/ipc-interop.sh
cd common/dm-rs
DM_P0_REPLAY_DIR=/tmp/dm-replay-new RDI_DM_REPLAY_DIR=/tmp/dm-replay-new/run-1 \
    cargo test --offline --locked --features client --lib -- --include-ignored
cargo test --locked --features client --test checkpoint
```

用Windows PowerShell在`client/mc/1.21.1-neoforge`导出冻结批次，再到共享库读入。WSL通过`pwsh.exe -NoProfile`调用。

```powershell
$env:RDI_DM_CAPTURE_TEST_OUT = [IO.Directory]::CreateTempSubdirectory("dm-freeze-").FullName
.\gradlew.bat :test --rerun --tests "*DmFrozenBatchesTest" "-Pkotlin.incremental=false"
Set-Location ../../../common/dm-rs
cargo test --offline --locked --features client --test frozen_batches -- --ignored
```

在`common/dm-rs`运行`cargo test --locked --features client --test game_cache -- --ignored --nocapture`前，设置以下环境变量。测试从游戏缓存副本开始，完全离线。实机开档需另起隔离进程并阻止自动托管。

| 变量 | 值 |
| --- | --- |
| `RDI_DM_GAME_CACHE` | 已关闭的测试实例下`rdi/dm/cache/<origin哈希>/<accountId>/<hostId>`绝对路径 |
| `RDI_DM_SERVER_MANIFEST` | 同一测试房间在dm-master的`manifests/<sequence>_<cycleId>.bin` |
| `RDI_DM_TEST_ORIGIN` | 测试服务规范origin，保留末尾斜杠 |
| `RDI_DM_RESTORE_PARENT` | 可选。指定后在其中新建并保留测试实例，默认自动回收 |

# CurseForge与Modrinth的slug对照

来源为PCL的`WikiEntries.txt`。首次转换于2026-12-24，使用`C:\Users\calebxzhou\Downloads\WikiEntries.txt`中的原件。启动器构建直接使用随源码保存的[压缩映射](../assets/mod_slug_map.tsv.zst)。

| 文件 | 字节数 | SHA-256 |
| --- | ---: | --- |
| PCL原件 | 1,028,923 | `34a6580ea093efaacc6ae5996dea432913df5c6279caacf0a26368aaa9af8de2` |
| 旧SQLite目录库 | 12,251,136 | `24a6a0c933420d01357f1d484477da022b4d4ae7a97833bc6f737976a59d9226` |
| 明文TSV | 270,694 | `62d2f7eaa457d1bba3714b12b3a0d8118dc382e8bd385f5155ce735cebe6ed60` |
| Zstd 1.5.7，`-19 -T1` | 83,616 | `8b5a86276420f364b04503d8fc2b1678a00a160c49c7a2308277926490bbc210` |

原件的28,172个非空条目含84,516个热度编码字符。产物包含12,201组、25,089个平台slug、12,122对明确关系和149个只有候选关系的组。原件中有113个跨平台同名、分属不同页面的slug，其中14个的两侧都进入产物。

旧库9,538个两侧各一项的推断关系中，9,321个仍明确，107个仅共享候选组，5个分属不同页面，105个至少缺少一侧。新表新增2,801对明确关系。首次迁移的JSON逐对列出变更及旧、新页码。

## 更新资源

从`client/launcher/`运行，使用Python 3.11+和`zstd`命令。输入路径可指向任意本地下载件。`--previous`可指向当前输出文件，脚本先读旧内容并生成差异，再用通过校验的产物替换它。

```bash
python3 tools/build_mod_slug_map.py \
  --input /path/to/WikiEntries.txt \
  --output assets/mod_slug_map.tsv.zst \
  --previous assets/mod_slug_map.tsv.zst \
  --report /tmp/mod-slug-diff.json
python3 -m unittest discover -s tools/tests -p test_build_mod_slug_map.py
```

首次迁移使用`--old-db /path/to/mod_catalog.db`作只读对照。旧库的`normalized_slug`保留历史值供报告核对。报告记录原件、明文、压缩产物的摘要及归属变化。对照上一版时，报告列出增删的别名组、明确配对和发生变化的双向查询。压缩器更新后可用明文摘要核对映射。

## 文件格式

- 来源文件按UTF-8读取，支持BOM、LF及CRLF。空行仍计入行号。末行为热度编码，每个非空数据行对应3个Base86字符。
- 每行代表一个百科条目。用`¨`分隔别名，忽略每个别名中首个`|`及之后的说明。用`cf`、`@mr`、`slug@`、`cf@mr`分别标记CF单侧、MR单侧、同名明确配对和异名明确配对。
- Slug使用可打印ASCII字符，排除空格、`@`、`|`、`/`与反斜线，按ASCII小写入表。逗号等合法字符照录。每个平台的slug仅有一处归属，错误报告带原文件行号。
- 源条目必须含两个平台才进入产物。组内完整`(CF, MR)`别名对按字节序排序，缺失侧写空串。每列用`|`连接对应位置，包括首尾空位。两列相同写一列，其余用一个Tab分列。
- 按整行字节序排序，使用UTF-8及LF。压缩后重新解码，核对组内平台集合、明确配对、双向查询和同名歧义，再原子替换输出。

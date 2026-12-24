# RDI像素画与材质创作MCP工具设计计划

2026-12-24 · P0、P1与P2实现及实机验证完成 · 两轮盲评完成 · 基线`a10b26f7`

## 当前可用的V1

先看[试画与实机验收](../client/launcher/evidence/pixel-v1/report.md)。接口以[工具定义和帮助](../client/launcher/src/mcp/pixel/schema.rs)、[请求处理](../client/launcher/src/mcp/pixel.rs)和[HTTP测试](../client/launcher/src/mcp/pixel_tests.rs)为准。

| 工具 | 当前能力 |
| --- | --- |
| `pixel_project_manage` | 管理单帧或动画工程，导入图层、撤销重做、保存和重开`.rdipx`、导出PNG及资源包。用`action=help`查看工作流 |
| `pixel_canvas_edit` | 26种操作。每批指定画布ID和当前修订号，可选目标帧、图层和调色板。整批成功才增加修订号并保留一条历史，失败时返回操作下标 |
| `pixel_image_inspect` | 16种模式。读取活跃画布、工程、参考图片及本地JAR或ZIP中的贴图。坐标从画布左上角开始，局部放大保留原始坐标 |

独立工程无需登录。退出前用`save`保存工程，`close`会丢弃未保存内容。原尺寸PNG可直接导出，参考层、隐藏层、网格和坐标尺均不会写进成品。

### 物品与方块的画质

**没有明确指定时使用高画质。** 例如`pixel_project_manage`收到`{"action":"create","kind":"item"}`后会直接建立64×64画布。方块使用`"kind":"block"`。画质决定单帧绘制尺寸，导出时保留原始像素，打开已有工程时保留原尺寸。

| 画质 | `quality` | 单帧分辨率 |
| --- | --- | --- |
| 低（16x） | `low` | 16×16 |
| 中（32x） | `medium` | 32×32 |
| 高（64x，默认） | `high` | 64×64 |

自定义尺寸可直接传入`width`和`height`。检查64×64全图时可用`native`或`visual`，需要读回字符网格时用`region`分为4个32×32区域，颜色过多时继续缩小范围。

绘制`grid`每边最多64格，读取`grid`最多1024格和32种可见色。读取长条后按绘制上限分块写回。已有单字符色键优先保留，新增符号避开已用键。调色板最多64项，键名由1～16个ASCII字母、数字或下划线组成，保留`transparent`。调色板存储字面颜色，像素独立保存RGBA值，改键值不会重染旧像素。`.`仅在字符画内表示透明，其他位置用`transparent`。

`export_pack`接收目标游戏的资源包格式号和1～32个材质位置，输出一个新的ZIP文件。工具不会安装到玩家实例或上传。

### P0试画结果如何影响V1

本次测试有7份首稿，文本组和视觉组分别精修同一批首稿，共21份成品。使用最终核心库重放后，52份导出快照与试画时逐字节一致。[单人盲评](../client/launcher/evidence/pixel-p0/report.md)中首稿0票、文本精修1票、视觉精修6票、难分高下0题。评审者认为明暗对比让画面更美观易懂。仅有汇总票数，无法按题材或尺寸拆分偏好。

1. **支持看图的Agent默认做视觉精修，包括小图标。** 主要依据是本轮盲评的画质偏好。256×256熔炼机面板两组都精修4轮，文本组检查55次，视觉组检查6次。其余6题中，文本组编辑与检查合计37次，视觉组46次。调用量的变化取决于任务。
2. **UI先验证`repeat_grid`。** 面板首稿刚好达到128条操作上限，其中54个矩形用于27个背包格。实测画好首格后执行一次阵列复制，整张面板降至77条操作。重放后状态和PNG均一致。
3. **读回字符时说明如何写回。** 两组都曾直接引用仅在网格输出中出现的临时键。读图不修改画布，回包以`hint`列出临时键。写入时把需要的映射随`palette`传回，或直接用Hex值。错误位置细化到行号、格子或点下标。

### 第二轮盲评

[同一批首稿的两组视觉精修](../client/launcher/evidence/pixel-v1/report.md)中，P0视觉精修4票、新版视觉精修2票、难分高下1题。评审者更喜欢P0的红宝石、两把剑和工具组，主要看重外形平衡、剑尖斜率和斧头辨识度。新版矿石与怀表因明暗对比获选。熔炼机难分高下。

两轮试画沿用各题原尺寸。三档画质在盲评后加入，票数只反映这位评审者对这些作品的偏好，不能用来比较分辨率。

### Agent默认精修流程

1. 起稿后用`visual`查看无网格全图，用`native`和`silhouette`检查辨识度。先明确需要保持的形状，例如切面宝石的左右平衡、斜剑刃的台阶走向、斧刃与柄的比例。宝石的反光可以不对称。
2. 用`grayscale`检查亮面、暗面和材质层次。用`region`和`show_grid=true`定位，配合`grid`和`sample`核对目标像素，再通过`pixel_canvas_edit`分批修正。Agent按风格判断对比度，RDI不设统一阈值。
3. 每次精修后用`compare`对照前一版，必要时用`diff`定位变化。即使透明轮廓完全相同，也要检查描边、高光是否让剑尖看起来内凹。可辨识度下降时用`undo`恢复再调整。
4. 导出前复看无网格全图。工具组逐件检查，物品用`item_slot`看格内效果，方块用`tile_3x3`检查接缝和重复纹理。

编辑工具仍只返回文本，Agent在审查时主动请求PNG。无法读取图片的Agent可用`meta`、`grid`和`sample`完成文本精修。

加入画质参数后，按`o200k_base`离线计数，3份`inputSchema`组成的紧凑JSON数组占953个Token，包含名称和描述的完整工具数组占1100个Token。实际上下文开销取决于客户端和模型。

## 1. 目标与边界

为RDI整合包创作系统提供一套确定性像素画与Minecraft贴图工具，让已连接到启动器本地MCP（`client/launcher/src/mcp/`）的AI助手能够完成**物品、方块、动画贴图及UI（`blit`/九宫格）图集**的起稿、参考取色、多模态视觉自检、局部精修与规范导出。

遵循仓库的[产品设计原则](../AGENTS.md#product-design-principle)：
- **Agent负责**：审美、构图、配色方案、风格统一、看预览图自检与修改决策。
- **RDI负责**：确定性像素画布、图层混合、UI/blit原语、`.rdipx`工程读写、安全图片读取与像素反编译、MC规范校验与无损PNG导出。

### V1范围与显式非目标
- **V1种类**沿用P0的`item`、`block`、`ui_atlas`和`generic`。动画取决于`frames.len() > 1`，方块动画仍能检查平铺。帧宽高描述单帧，竖条只在导出时拼接。单帧每边最多512px，`宽×高×帧数`上限262,144像素。使用受检乘法，另限图层、帧数、活跃画布和历史占用。
- **独立创作和参考检查无需登录。** 传入`modpack_project_id`时，以启动器当前登录账号和该UUID划分本地工作区。每次调用都要提供相同范围，切换账号不能访问原账号工程或画布。这是本地隔离，尚未对接整合包设计服务的项目索引。
- **V1范围外的功能**包括玩家皮肤、文生图模型调用、自动修改已安装游戏实例和发布整合包。

---

## 2. 上下文控制与现有MCP接入方式

### 2.1 现有MCP架构约束
启动器已内置本地Streamable HTTP MCP服务（[mcp/mod.rs](../client/launcher/src/mcp/mod.rs)、[mcp/server.rs](../client/launcher/src/mcp/server.rs)、[mcp/protocol.rs](../client/launcher/src/mcp/protocol.rs)），运行在`http://127.0.0.1:<port>/mcp`，协议版本`2025-11-25`，请求体上限`4 MiB`，且启动器本身不内置大模型循环。

为避免工具定义和中间预览图撑爆外部Agent上下文，采取两项硬约束：
1. **严格收敛为3个高内聚工具**（工具Schema尽量精简，长说明分主题读取），命名遵循[client/launcher/AGENTS.md](../client/launcher/AGENTS.md)规范（`[namespace_]resource_action`，snake_case，动词置尾）：
   - `pixel_project_manage`
   - `pixel_canvas_edit`
   - `pixel_image_inspect`
2. **长文档与预览图按需加载**：完整原语示例和MC材质规范不写死在Schema里，通过`pixel_project_manage(action="help", topic=...)`按需读取；编辑工具不强制回传图片，审查时再调`pixel_image_inspect`；支持子代理的外部AI客户端可在提示词中建议将单张贴图的多轮画图与看图迭代隔离在子代理中执行。

### 2.2 多模态响应适配
启动器在[tools::response](../client/launcher/src/mcp/tools.rs)统一渲染文本。像素审查产生预览时通过[protocol::png_result](../client/launcher/src/mcp/protocol.rs)返回独立的文本和图像块。

```json
{
  "content": [
    { "type": "text", "text": "..." },
    { "type": "image", "data": "<base64-png>", "mimeType": "image/png" }
  ],
  "isError": false
}
```
其他模式和错误只返回文本，图片数据不进入文本或`structuredContent`。

---

## 3. 核心数据模型与像素规范

### 3.1 颜色语法（防呆且无歧义）
对外所有接受颜色的字段仅接受以下4类输入，其余一律显式报错，**绝不猜测`#AARRGGBB`或小数透明度**：
- 全透明关键字：`"transparent"` → `Rgba8(0, 0, 0, 0)`
- 不透明6位Hex：`#RRGGBB` → 自动补`AA = 0xFF`
- 带Alpha的斜杠语法：`#RRGGBB/AA` → `AA`严格为**2位十六进制`00`~`FF`**（例如`#4FC3F7/80`）
- 调色板键名：引用当前画布`palette`中已定义的键（如`"o"`、`"bg"`）

严格正则：`^#[0-9A-Fa-f]{6}(/[0-9A-Fa-f]{2})?$`。若传入`#4FC3F7/0.5`或`#4FC3F7/50%`，直接返回明确提示：`Alpha must be 2-digit hex 00-FF, e.g. #4FC3F7/80`。

### 3.2 图层、帧与写时复制

[数据模型](../common/pixel-art-rs/src/model.rs)中，`Canvas`保存单层RGBA8像素或合成视图，`Document`管理修订号和历史，`State`保存图层列表、帧时长、调色板、命名区域和稀疏像素数据。

- `cels[(layer_id, frame)]`指向共享像素缓冲。缺失的Cel视为全透明。复制帧和历史快照共享未修改的缓冲。
- 画布按名称定位图层，底层索引为0。图层有稳定的数值ID。改名和重排保留已有像素。合并前逐帧验证导出图及含参考层的合成图，结果将变化时拒绝合并。
- 启动器最多同时打开32张画布，合计按像素和历史表估算256 MiB。单工程最多32层、256帧、256个命名区域，最多50步历史，当前和历史共享的像素缓冲按64 MiB截断旧快照。
- 撤销和重做均递增修订号。撤销后提交新批次会清空重做记录。

### 3.3 图层合成公式（Straight Alpha防黑边）
从底层到顶层合成`layers[0..n]`时，必须使用W3C Straight Alpha合成公式（预乘计算后除回非预乘）：
- `sa = (fg.a / 255.0) * (layer.opacity / 255.0)`，`da = bg.a / 255.0`
- `oa = sa + da * (1.0 - sa)`
- 若`oa == 0.0`输出`Rgba8(0, 0, 0, 0)`；否则：
  - `bc = blend(bg.rgb, fg.rgb)`（`Normal`: `fg`；`Multiply`: `bg * fg`；`Screen`: `1 - (1 - bg)(1 - fg)`；`Add`: `min(1, bg + fg)`）
  - `out_rgb = (((1 - da) * fg.rgb + da * bc) * sa + bg.rgb * da * (1 - sa)) / oa`
- 保证半透明层及`Multiply`/`Screen`层盖在透明背景上时不会产生黑边。

### 3.4 PNG编码规范
全系统（`.rdipx`内部Cel、合成预览图、最终MC导出贴图）统一采用无损 **`RGBA8 PNG`**：
- `ColorType::Rgba`（Color Type 6，不降位深、不转Indexed PNG-8，保持透明度和通道精度）
- `BitDepth::Eight`
- `Interlace::None`（禁用Adam7隔行扫描）
- `FilterType::Adaptive`
- `CompressionType::Level(9)`（DEFLATE/zlib Lv9）

---

## 4. 工作区目录与`.rdipx`工程格式

### 4.1 工程目录约定

工作区位于启动器[数据目录](../client/launcher/src/paths.rs)下。路径参数使用相对名称，目录不能经过符号链接或Windows目录联接。

```text
<data_dir>/pixel-art/
├── projects/
│   ├── pixelart/                         独立工程
│   └── modpacks/<account_id>/<project_id>/
│       ├── sources/pixelart/             账号关联工程
│       └── exports/                      对应的PNG和资源包
├── library/                              共用参考图、本地JAR和ZIP
└── exports/                              独立工程导出
```

导出路径绑定只保存相对PNG名称。指定名称、动画或附带图集索引时，在唯一目录内成组发布，避免覆盖已有成果。工程与资源包分开保存。

### 4.2 工程格式

`.rdipx`使用ZIP，PNG条目直接存储。当前版本为1，容器上限64 MiB。

```text
fire_sword.rdipx
├── manifest.json
├── preview.png       # 可选，默认导出视图
└── cels/
    ├── 0.png
    └── 1.png
```

- Manifest保存版本、工程ID、修订号、种类、单帧尺寸、调色板、图层和帧、区域、下一图层ID及每个Cel的图层ID、帧索引和PNG条目名。绑定导出位置时只保存受控的相对资源名，打开后重新校验。
- 只读白名单内条目，拒绝未知版本、路径越界、重复条目、重复Cel、缺失引用和尺寸不符。限制目录项、实际解压字节、总解码像素和历史内存。ZIP损坏、断写和超限要有失败测试。
- 完成ZIP后写入同目录唯一临时文件并同步。首次保存用硬链接创建目标文件以避免覆盖，要求文件系统支持硬链接。更新已绑定工程时通过重命名替换。撤销和重做栈仅保留在内存中。
- 列举工程时只返回相对名称。首次保存拒绝覆盖同名工程，后续保存按打开或上次保存时的文件摘要检查磁盘冲突。以其他名称另存时分配新工程ID。

## 5. 图片读取与审查系统（`inspect`子系统）

### 5.1 统一输入源

| 示例 | 读取位置 |
| --- | --- |
| `canvas:<id>` | 当前范围内的活跃画布 |
| `file:weapons/sword.rdipx` | 当前工程目录下的已保存文件 |
| `file:study.png` | `pixel-art/library`内的PNG、JPEG或WebP |
| `archive:mod.jar!assets/example/textures/item/example.png` | 参考库下的JAR或资源包ZIP |
| `archive:versions/1.20.1/1.20.1.jar!assets/minecraft/textures/block/stone.png` | 启动器本地游戏版本目录下的归档 |

### 5.2 读取限制

[参考图解码](../common/pixel-art-rs/src/reference.rs)先检查文件魔数、头部尺寸和归档目录，再解码指定条目。单图最多16 MiB且每边不超过4096像素。归档最多256 MiB，单条目按解压后大小限制。拒绝路径越界、重复条目和损坏文件。远端Mod平台下载不在本轮范围内。

### 5.3 审查模式

| 模式 | 用途 |
| --- | --- |
| `meta`、`palette` | 边界、可见比例、工程元数据和可复制色板。颜色超限使用Median-Cut量化并标注`quantized`。方块另报对边通道平均差值 |
| `sample`、`grid` | 精确取色和可编辑字符矩阵，读取不会写入临时色键 |
| `native`、`visual` | 原始RGBA像素，或棋盘格上的整数倍最近邻预览。原图模式每边最多1024像素，过大的参考图用`visual`缩小或指定裁切 |
| `grayscale`、`silhouette` | 灰度明暗与剪影辨识度 |
| `compare`、`diff` | 默认对照前一次编辑，也可用`other`指定基准。并排图左旧右新，差异图绿色新增、红色删除、琥珀色修改 |
| `tile_3x3`、`block_iso`、`item_slot` | 方块重复平铺、三面等轴测和物品格预览 |
| `atlas_preview` | 区域编号与名称对照。可选`layout`指定输出宽高及按顺序叠放的`parts: [[name,x,y],...]` |
| `anim_strip`、`onion_skin` | 横排帧序列和时长，或叠加前后帧的洋葱皮 |

---

## 6. 三个MCP工具接口定义

遵循现有启动器MCP规范：英文工具描述与紧凑英文文本返回、严格拒绝未知字段（`additionalProperties: false`）、错误返回`isError=true`并给明确修正指引。

### 6.1 `pixel_project_manage`
工程管理、参考导入、撤销重做和规范导出。修改和导出需要最新修订号，冲突时返回当前修订号并保留原状态。

| 参数 | 约束与说明 |
| --- | --- |
| `action` | 必填：`create` \| `close` \| `open` \| `save` \| `list` \| `import_layer` \| `undo` \| `redo` \| `export` \| `export_pack` \| `help` |
| `canvas_id` | `close` / `save` / `import_layer` / `undo` / `redo` / `export`必填 |
| `path` | `open`和首次`save`需要相对工程名。`list`传`saved=true`查看已保存工程 |
| `kind` | `create`必填：`item` \| `block` \| `generic` \| `ui_atlas` |
| `quality` | 仅`create`物品或方块可用。低`low`为16×16，中`medium`为32×32，高`high`为64×64。画质与尺寸均省略时默认高 |
| `width`, `height` | 成对提供，每边`1..=512`。物品与方块可省略，其他种类必填。同时指定画质时宽高须与档位一致。动画按第1节累计帧像素 |
| `export_path` | `create`可选（绑定默认PNG导出路径），`export`可选覆盖 |
| `source` | `create`可选同尺寸初始底图，`import_layer`必填。读取其他工程时使用其首帧导出视图 |
| `layer_name`, `role`, `frame`, `x`, `y` | `import_layer`需要新图层名。默认导入为锁定的`reference`层，也可指定`normal`。目标帧和左上角坐标均默认为0，允许导入较小的图片，整张图必须落在画布内 |
| `steps` | `undo`/`redo`可选，默认`1`，范围`1..=50` |
| `export_atlas` | `export`可选布尔，为`true`时输出`<stem>.atlas.json`记录`regions`的`[x, y, w, h]` |
| `mcmeta` | `export`可选对象：`{ frametime?, interpolate?, gui_scaling? }`，自动写出`<name>.png.mcmeta` |
| `assets`、`pack_format`、`description` | `export_pack`要求目标格式号与1～32项素材。每项传`canvas_id`、`revision`、`resource`，可附`mcmeta`和`export_atlas`。资源位置例如`example:item/sword`，无需扩展名。描述可选 |
| `topic` | `help`可选，省略时返回快速入门。可选`ops`、`ui_blit`、`mc_specs`、`inspect`或`projects` |

`.atlas.json`是RDI给Agent和开发者的坐标索引。区分直接按图集尺寸和UV调用`blit`与使用`blitSprite`读取GUI Sprite的`gui.scaling`元数据。非方形动画写明帧宽高和各帧时长。

**导出确定性校验**：检查是否全透明空图、`item`/`block`是否符合16的倍数提示、方块边缘无缝度告警、动画帧尺寸一致性；自动忽略所有`LayerRole::Reference`与`visible == false`的图层。

### 6.2 `pixel_canvas_edit`
声明式批量绘制、UI拼装与图层/帧管理。**单次调用原子执行并产生1条Undo快照**；任何一条op校验失败则整批回滚并报告`ops[i]`错误。

| 参数 | 约束与说明 |
| --- | --- |
| `canvas_id`, `revision` | 必填。成功返回新修订号、`changed_pixels`和`changed_bbox` |
| `layer` | 可选默认目标图层名（未传时取首个可写`Normal`层；若显式传入不存在的名称直接报错，防止拼错名产生幽灵层） |
| `frame` | 可选，默认`0` |
| `palette_source` | 可从其他画布或工程复制命名色板，显式传入的键优先 |
| `palette` | 可选对象，增量合并颜色映射（值须满足3.1颜色语法） |
| `ops` | 必填非空数组（单次最多128条），顺序执行以下op： |

- **像素绘制op**：
  - `grid`：`{ x, y, rows: string[], mirror_x?, mirror_y?, skip_transparent? }`（单次网格面积`<= 64×64`；`skip_transparent: true`时`.`保留原像素不擦除）
  - `set`：`{ points: [[x, y, color], ...] }`
  - `line`：`{ x0, y0, x1, y1, color }`（Bresenham像素直线）
  - `rect`：`{ x, y, w, h, fill?, stroke? }`
  - `ellipse`：`{ x, y, w, h, fill?, stroke? }`
  - `fill`：`{ x, y, color, contiguous? }`（漫水填充）
  - `replace_color`：`{ from, to, region?, all_layers? }`
  - `outline`：`{ color, mode?: "4way"|"8way", inside?: bool }`
  - `move_region`：`{ region, dst_x, dst_y }`
  - `rotate`：`{ degrees: 90|180|270, region? }`，以区域左上角为锚点顺时针旋转
  - `wrap_shift`：`{ dx, dy }`（方块无缝循环位移）
  - `flip`：`{ axis: "x"|"y", region?: [x,y,w,h] }`
  - `clear`：`{ region?: [x,y,w,h] }`
- **MC UI / `blit` op**：
  - `bevel_rect`：`{ x, y, w, h, fill, light, dark, corner?, inset?: bool }`（一键画MC标准斜角面板与凹陷物品槽）
  - `repeat_grid`：`{ src_region: [x,y,w,h], dst_x, dst_y, cols, rows, gap_x?, gap_y? }`（一键阵列铺排如`9×3`背包格子）
  - `blit`：`{ src_source?, src_region?: [x,y,w,h], dst_x, dst_y, blend?: bool }`，默认替换，`true`时按Alpha叠加
  - `nine_slice`：`{ src_source?, src_region?: [x,y,w,h], border: [l,t,r,b], dst: [x,y,w,h] }`
  - `define_region`：`{ name, rect: [x,y,w,h] }`
- **图层与帧op**：
  - `layer_create`：`{ name, role?, opacity?, blend_mode?, index? }`
  - `layer_update`：`{ name, visible?, locked?, opacity?, blend_mode?, rename?, move_to? }`
  - `layer_merge_down`：`{ name }`
  - `layer_delete`：`{ name }`
  - `frame_add`：`{ duration_ticks?, duplicate_from? }`
  - `frame_update`：`{ frame, duration_ticks }`
  - `frame_reorder`：`{ frame, move_to }`
  - `frame_delete`：`{ frame }`

### 6.3 `pixel_image_inspect`
统一读取当前画布、`.rdipx`、本地图片或MC JAR内材质。

| 参数 | 约束与说明 |
| --- | --- |
| `source` | 必填，见5.1节`ImageSource`语法 |
| `mode` | 可选，默认`meta`：完整列表见5.3节 |
| `layer` | 可选，指定`.rdipx`或`canvas`单层名（省略时默认按导出规则合成） |
| `frame` | 可选，默认`0` |
| `region` | 可选，`[x, y, w, h]`局部裁剪，用于大图局部放大或局部反编译`grid` |
| `points` | `sample`模式必填，`[[x, y], ...]`（1~64点） |
| `include_reference` | 默认关闭。显式开启后可合成可见的参考层，导出始终排除参考层 |
| `show_grid` | 默认关闭，需要定位时显示网格及原始坐标 |
| `other`、`layout` | 对比基准和图集组装参数，分别用于对比模式与`atlas_preview` |
| `max_palette` | `meta`和`palette`可选，`1..=64`，默认`16`。仅限制从可见像素提取的颜色数，`meta`另以`saved_palette`保留工程全部命名颜色 |

---

## 7. 代码落点与验证

- [rdi-pixel-art](../common/pixel-art-rs/src/lib.rs)负责颜色、画布、编辑、像素统计、预览与PNG编码。工程编解码、图层和动画也在此库，依赖见[Cargo.toml](../common/pixel-art-rs/Cargo.toml)。
- [pixel.rs](../client/launcher/src/mcp/pixel.rs)负责会话、参数、工作线程和导出目录。[tools.rs](../client/launcher/src/mcp/tools.rs)注册工具。[pixel_tests.rs](../client/launcher/src/mcp/pixel_tests.rs)走本地HTTP核对文本、图片、错误、路径和并发行为。
- 通过Windows PowerShell在`common/pixel-art-rs`运行`cargo test --locked`和`cargo clippy --locked --all-targets -- -D warnings`，在`client/launcher`运行`cargo test --locked --bin start mcp::`。使用本地临时目录，测试无需登录或访问生产服务。

## 8. 实施与验证顺序

| 阶段 | 交付和验证 |
| --- | --- |
| P0a | 单层画布、8种绘图操作、事务、边界、颜色和RGBA8 PNG |
| P0b | 3个工具、5种审查模式。无登录HTTP测试覆盖原尺寸导出、网格及3×3预览 |
| P0c | 7道题。A一次起稿，B读文本，C可看图并读文本。B、C分别从同一首稿开始，各最多5次成功精修。每轮导出并记录调用、失败与耗时 |
| P0d | [盲评已完成](../client/launcher/evidence/pixel-p0/report.md)。7题中6题选中视觉精修，V1将其作为多模态Agent的默认流程 |
| P1 | 已完成图层与历史、参考素材、视觉审查、工程持久化和绘图原语。14份新工程在保存后重开，所有导出保持一致 |
| P2 | 已完成GUI、动画、方块与物品预览、成套资源包导出。Minecraft 1.20.1验证通过。[第二轮盲评](../client/launcher/evidence/pixel-v1/report.md)中P0获4票，新版获2票，1题难分高下 |
| P3 | 评估皮肤、Slint查看器和手动精修，按性能实测决定是否扩展工程格式 |

## 9. 后续演进

- **玩家皮肤支持**：在`LayerRole`增量加入`SkinBase`/`SkinOverlay`，增加Steve(4px)/Alex(3px)语义部位到`(x, y)`的静态查表翻译器与CPU软件光栅化四视图渲染（`mode="skin_3d"`），复用现有`64×64`画布、`.rdipx`容器和3个工具接口。
- **启动器UI可视化集成**：`client/launcher`（Slint）可直接依赖`rdi-pixel-art`，读取`.rdipx`中的`preview.png`展示整合包素材缩略图，并在未来接入轻量图层查看/玩家手动微调面板。

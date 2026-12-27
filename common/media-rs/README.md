# rdi-media

Slint启动器和Minecraft共用一份原生库。启动器通过[ABI 2的C接口](include/rdi_media.h)解码图标、编码AVIF和转码音频，游戏通过JNI解码AVIF贴图和流式Opus。游戏内的Vorbis继续使用原有解码器。

## 本机编译

在本目录运行。需要Rust 2024、CMake、Perl、curl、Python 3.12+、Meson、Ninja、NASM（仅x64）、JDK17+和本机C/C++编译器。Windows从PowerShell运行，使用x64 MSVC及Visual Studio C++构建工具。Linux和macOS可用python3代替python。

Windows可用`python -m pip install --target build/win-tools meson==1.7.2 ninja==1.11.1.4`代替下面的全局安装。构建脚本优先使用该目录下的两项工具，缺少任一可执行文件时沿用系统环境。路径只对本次构建及其子进程生效。

```sh
python -m pip install meson==1.7.2 ninja==1.11.1.4
python native/build.py
cargo build --locked --release
python native/package.py
cargo test --locked --release
cargo clippy --locked --all-targets -- -D warnings
javac --release 17 -d build/classes java/calebxzau/rdi/media/MediaLibrary.java java/calebxzau/rdi/media/OpusStream.java java/calebxzau/rdi/media/Avif.java tests/OpusStreamTest.java tests/AvifTest.java
java --enable-native-access=ALL-UNNAMED -Xcheck:jni -cp build/classes OpusStreamTest target/release/rdi_media.dll
java --enable-native-access=ALL-UNNAMED -Xcheck:jni -cp build/classes AvifTest target/release/rdi_media.dll
```

Linux把最后一个参数换成`target/release/librdi_media.so`，macOS换成`target/release/librdi_media.dylib`。自定义`CARGO_TARGET_DIR`时相应调整路径。Rust测试直接加载Cargo生成的动态库，Java测试在独立JVM中运行，均使用仓库原有的冻结样本。

首次构建从Xiph、VideoLAN和AOMediaCodec下载源码并按`native/dependencies.toml`校验SHA-256。缓存位于`build/downloads`，静态库和上游COPYING位于`build/<rust-host>/{lib,licenses}`。修改原生依赖或构建规则后重新执行第一步。升级opusfile时需检查时间戳兼容逻辑，并在Linux x64上用bindgen 0.71.1和libclang执行`bash native/bindings.sh`更新`src/sys.rs`和`src/avif_sys.rs`。

## 调用约定

- 每个解码器顺序读取不可寻址的数据源，输出48kHz PCM16LE。单声道保留，其他声道按Vorbis顺序归一化混为双声道。跨链声道数变化时返回错误。
- C调用方负责输入资源和回调上下文，串行使用句柄。Java端通过系统属性`rdi.media.path`加载共享库，构造OpusStream即转移输入所有权。用try-with-resources或Kotlin的use关闭。readAll默认限制32MiB。
- 旧样本silence-11s.ogg首个音频页有51个20ms包，时间戳为48480，比48960少480。原版opusfile 0.12返回OP_EBADTIMESTAMP。构建脚本仅在构建副本里对匹配旧Lavf62、24kHz双声道、预跳过312及指定时长差的首个非末页允许从0起算。测试覆盖旧样本长度及相差481的反例。

## AVIF静态图

libavif 1.3.0使用dav1d 1.5.1解码。每次独立创建单线程解码器，允许调用方并行解码不同贴图。输入最多64MiB，边长不超过调用方设定值及16384，最多67108864像素。输出为连续的非预乘RGBA8。C调用方用`rdi_image_free`释放结果，Java端拿到的是JVM管理的byte数组。

- 普通图标用`Avif.Source.STANDARD`或C参数0。使用图片的色彩信息，沿用启动器的最近邻色度采样。
- 整合包贴图用`Avif.Source.RDI_TEXTURE`或C参数1。仅对旧FFmpeg容器布局、10位4:2:0或4:4:4、匹配旧色彩标签的文件启用兼容转换。旧文件无唯一标识，外部工具生成的同布局文件也可能匹配，因此普通图片要明确走标准路径。
- 新格式写入顶层16字节`free`盒，内容为8字节ASCII字符串`RDIAVIF1`。解码器识别该标记后使用标准转换。编码器在有明确长度的mdat后追加该盒。
- `tests/odd-*.avif`和对应的`.rgba`均为本地合成的冻结样本。输入坐标从0开始，RGBA依次为4x、(4y+32(x mod 3)) mod 256、4(x XOR y)、2(x+y)。用Windows 8.0.1-rdi2的rdi_rgba_to_avif以LOW、1线程编码，再由原MediaProc解码。禁止用新库覆盖参考值。

## 上传编码

- Slint在内存中解PNG，超过720像素高时等比缩小。库接收非预乘RGBA8并用libavif和libaom编码10位静态AVIF。普通上传用4:2:0，高质量用4:4:4。两者使用BT.709原色与矩阵、sRGB传递函数、全范围、量化值30和无损Alpha。输出带有标准颜色标记。
- Ogg支持Opus、Vorbis和FLAC。按实际解码帧数限制10秒，Vorbis和FLAC接受8～192kHz、1～8声道。转为24kHz双声道后由libopusenc编码，目标48kbps。游戏播放时由libopusfile以48kHz输出。
- 每次转码将原始输入的SHA-256前4字节按小端序设为Ogg流序号，由libopusenc生成各页校验和。同一构建下重复和并发转码要逐字节一致，避免未修改的音频导致整个Jar重新下载。跨平台或升级编解码器后需重新验证。
- 音频返回1表示超长，2表示输入不可读。启动器用空音频替换这两类输入。编码器故障会使上传失败。编码结果由调用方交还`rdi_buffer_free`。
- 仓库冻结的双声道Vorbis样本使用Lavc62原生编码器。零幅度的立体声解耦分支在原x86 SIMD解码路径与libvorbis之间有差异。仅在双声道、Lavf62供应商及Lavc62原生Vorbis编码器标签同时匹配时，构建副本对零值走正分支。升级libvorbis时保留冻结样本回归检查。

## 分发和联调

1. 在本目录执行上述构建及`python native/package.py`。输出`build/rdi-media-<平台>.jar`，包含平台库、依赖锁定清单和许可证。支持`windows-x64`、`linux-x64`、`macos-arm64`。Windows使用静态CRT。
2. 在`client/launcher`执行`cargo run --locked -p rdi-release -- runtime`，默认导出当前平台到`target/game-runtime`。其他平台或自定义媒体目录见[运行库导出说明](../../client/launcher/README.md#开发环境的游戏运行库)。
3. Slint的运行库清单使用schema 3和媒体ABI 2。启动器从媒体包中提取指定平台的唯一库，缓存到`tools/rdi-media/<包SHA-256>/`。同一包使用文件锁，复用前校验库内容，损坏或缺失时重建。新版本使用独立目录，可与运行中的游戏共存。
4. Forge和Fabric 1.20.1以及NeoForge 1.21.1的核心包包含Java与Kotlin适配层。Slint传入`-Drdi.media.path=<绝对路径>`，媒体包不进入游戏类路径。1.7.10不注入。开发运行默认加载本模块的`target/release`产物，可传`-Prdi.media.path=<文件路径>`覆盖。
5. 在三个MC客户端目录分别执行`./gradlew.bat jar`，Fabric执行`./gradlew.bat remapJar`。回到本目录执行`python tests/packaged.py`，从导出的媒体包提取共享库，逐个用实际核心JAR运行JNI测试。需要与MC核心兼容的JDK。
6. 在`client/launcher`执行`cargo test --locked --bin start`。另将环境变量`RDI_MEDIA_NATIVES`设为共享库文件绝对路径后执行`cargo test --locked --bin start upload::media::tests:: -- --ignored --nocapture`。两项测试分别验证实际编码和运行库解包加载。

Slint与三个MC核心必须同步升级。

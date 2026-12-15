//! Dynamic ABI 2, see common/media-rs/include/rdi_media.h.
use anyhow::{Context, Result, ensure};
use libloading::Library;
use std::path::Path;
use std::sync::OnceLock;

#[repr(C)]
#[derive(Default)]
struct Buffer {
    data: *mut u8,
    len: usize,
}

#[repr(C)]
#[derive(Default)]
struct Image {
    width: u32,
    height: u32,
    pixels: *mut u8,
}

type Encode = unsafe extern "C" fn(*const u8, usize, u32, u32, u32, u32, *mut Buffer) -> i32;
type Transcode = unsafe extern "C" fn(*const u8, usize, *mut Buffer) -> i32;
type Decode = unsafe extern "C" fn(*const u8, usize, u32, u32, *mut Image) -> i32;

pub struct MediaLibrary {
    _lib: Library,
    encode: Encode,
    transcode: Transcode,
    decode: Decode,
    free: unsafe extern "C" fn(*mut Buffer),
    free_image: unsafe extern "C" fn(*mut Image),
}

impl MediaLibrary {
    pub fn load(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "媒体库路径无效");
        // SAFETY: the launcher extracts this one file from the platform runtime.
        // Resolve typed entry points only after checking ABI. Keep the handle alive.
        unsafe {
            let lib = Library::new(path).with_context(|| format!("无法加载{}", path.display()))?;
            let abi = lib.get::<extern "C" fn() -> i32>(b"rdi_media_abi")?;
            ensure!(abi() == 2, "媒体库版本不匹配");
            Ok(Self {
                encode: *lib.get(b"rdi_avif_encode")?,
                transcode: *lib.get(b"rdi_ogg_transcode")?,
                decode: *lib.get(b"rdi_avif_decode")?,
                free: *lib.get(b"rdi_buffer_free")?,
                free_image: *lib.get(b"rdi_image_free")?,
                _lib: lib,
            })
        }
    }

    fn output(&self, mut out: Buffer) -> Result<Vec<u8>> {
        ensure!(!out.data.is_null() && out.len > 0, "媒体编码结果为空");
        // SAFETY: a successful call owns len bytes until the matching free.
        unsafe {
            let result = std::slice::from_raw_parts(out.data, out.len).to_vec();
            (self.free)(&mut out);
            Ok(result)
        }
    }

    pub fn avif(&self, bytes: &[u8], w: u32, h: u32, threads: u32) -> Result<Vec<u8>> {
        let mut out = Buffer::default();
        // SAFETY: the library checks the supplied byte length against the dimensions.
        let code =
            unsafe { (self.encode)(bytes.as_ptr(), bytes.len(), w, h, 0, threads, &mut out) };
        ensure!(code == 0, "AVIF编码失败({code})");
        self.output(out)
    }

    pub fn ogg(&self, bytes: &[u8], name: &str) -> Result<Option<Vec<u8>>> {
        let mut out = Buffer::default();
        // SAFETY: input and output are disjoint and live for this synchronous call.
        match unsafe { (self.transcode)(bytes.as_ptr(), bytes.len(), &mut out) } {
            0 => self.output(out).map(Some),
            1 => {
                tracing::warn!(name, "OGG超过10秒，已替换为空音频");
                Ok(None)
            }
            2 => {
                tracing::warn!(name, "OGG无法读取，已替换为空音频");
                Ok(None)
            }
            code => anyhow::bail!("Opus编码失败({code})"),
        }
    }

    fn image(&self, bytes: &[u8], limit: u32) -> Result<crate::avif::Rgba> {
        let mut out = Image::default();
        // SAFETY: a successful decode supplies bounded contiguous RGBA8 until free_image.
        unsafe {
            let code = (self.decode)(bytes.as_ptr(), bytes.len(), limit, 0, &mut out);
            ensure!(code != -2, "图片尺寸过大");
            ensure!(code == 0 && !out.pixels.is_null(), "AVIF解码失败({code})");
            let pixels = std::slice::from_raw_parts(
                out.pixels,
                out.width as usize * out.height as usize * 4,
            )
            .to_vec();
            let image = crate::avif::Rgba {
                width: out.width,
                height: out.height,
                pixels,
            };
            (self.free_image)(&mut out);
            Ok(image)
        }
    }
}

fn icons() -> Result<MediaLibrary> {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("RDI_MEDIA_NATIVES") {
        return MediaLibrary::load(Path::new(&path));
    }
    use crate::play::runtime;
    let dir = runtime::default_dir();
    #[cfg(not(feature = "release-layout"))]
    if !dir.join("manifest.json").exists() && std::env::var_os("RDI_GAME_RUNTIME_DIR").is_none() {
        let local =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../common/media-rs/target/release");
        return MediaLibrary::load(&local.join(libloading::library_filename("rdi_media")));
    }
    let rt = runtime::GameRuntime::load(&dir)?;
    MediaLibrary::load(&rt.prepare_media_natives(&crate::paths::data_dir().join("tools"))?)
}

pub fn decode(bytes: &[u8], limit: u32) -> Result<crate::avif::Rgba> {
    // A first install can download its runtime after startup. Only cache success.
    static LIB: OnceLock<MediaLibrary> = OnceLock::new();
    if LIB.get().is_none() {
        let _ = LIB.set(icons()?);
    }
    LIB.get().unwrap().image(bytes, limit)
}

//! Upload policy. Both codecs use the same in-memory library that Minecraft loads.
use super::archive::{EMPTY_OGG, Media, PNG_THRESHOLD};
use crate::media_library::MediaLibrary;
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;

const MAX_HEIGHT: u32 = 720;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;
pub const BROKEN: &str = "音频处理模块损坏，请更新客户端";

pub struct Encoders {
    library: MediaLibrary,
    threads: u32,
}

impl Encoders {
    pub fn load(path: &Path) -> Result<Self> {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).clamp(1, 4) as u32;
        Ok(Self { library: MediaLibrary::load(path)?, threads })
    }

    fn png_to_avif(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
        let (width, height) = reader.into_dimensions().context("图片无法解码")?;
        ensure!(u64::from(width) * u64::from(height) <= MAX_PIXELS, "图片尺寸超过AVIF处理上限");
        let decoded = image::load_from_memory(bytes).context("图片无法解码")?.to_rgba8();
        let resized = if decoded.height() > MAX_HEIGHT {
            let width = ((f64::from(decoded.width()) * f64::from(MAX_HEIGHT) / f64::from(decoded.height())) as u32).max(1);
            image::imageops::resize(&decoded, width, MAX_HEIGHT, image::imageops::FilterType::CatmullRom)
        } else {
            decoded
        };
        ensure!(u64::from(resized.width()) * u64::from(resized.height()) <= MAX_PIXELS, "图片尺寸超过AVIF处理上限");
        self.library.avif(resized.as_raw(), resized.width(), resized.height(), self.threads)
    }

    /// `ensureAudioReady`: the bundled empty sound must come out as Opus before an upload starts.
    pub fn ready(&self) -> Result<()> {
        let encoded = match self.library.ogg(EMPTY_OGG, "assets/empty.ogg") {
            Ok(Some(encoded)) => encoded,
            Ok(None) => bail!("音频处理模块初始化失败，请重试"),
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "音频处理模块不可用");
                bail!(BROKEN);
            }
        };
        ensure!(is_opus(&encoded), "音频处理模块初始化失败，请重试");
        Ok(())
    }
}

/// `OggCodecDetector.detect`: the first page of an Ogg file starts an Opus stream.
pub fn is_opus(bytes: &[u8]) -> bool {
    if bytes.len() < 27 || &bytes[..4] != b"OggS" {
        return false;
    }
    let segments = usize::from(bytes[26]);
    bytes.get(27 + segments..27 + segments + 8) == Some(b"OpusHead".as_slice())
}

impl Media for Encoders {
    fn png(&self, bytes: Vec<u8>, name: &str) -> Vec<u8> {
        if bytes.len() <= PNG_THRESHOLD {
            return bytes;
        }
        match self.png_to_avif(&bytes) {
            Ok(avif) => avif,
            Err(error) => {
                tracing::error!(name, error = %format!("{error:#}"), "PNG转AVIF失败，保留原PNG");
                bytes
            }
        }
    }

    fn ogg(&self, bytes: Vec<u8>, name: &str) -> Result<Vec<u8>> {
        match self.library.ogg(&bytes, name) {
            Ok(Some(encoded)) => Ok(encoded),
            Ok(None) => Ok(EMPTY_OGG.to_vec()),
            Err(error) => {
                tracing::error!(name, error = %format!("{error:#}"), "音频处理模块不可用");
                bail!(BROKEN)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn opus_is_recognised_by_its_first_page() {
        let mut page = b"OggS".to_vec();
        page.extend([0u8; 22]);
        page.push(1);
        page.push(19);
        page.extend(b"OpusHead");
        assert!(is_opus(&page));
        assert!(!is_opus(EMPTY_OGG));
        assert!(!is_opus(b"OggS"));
        assert!(!is_opus(b"not a sound at all, but long enough to hold a page header"));
    }

    #[test]
    fn missing_library_is_refused() {
        let dir = TestDir::new("rdi-upload-media");
        assert!(Encoders::load(&dir.join("missing.dll")).is_err());
    }

    #[test]
    #[ignore = "loads the exported game runtime"]
    fn exported_runtime() {
        let dir = TestDir::new("rdi-media-导出");
        let rt = crate::play::runtime::GameRuntime::load(&crate::play::runtime::default_dir()).unwrap();
        let path = rt.prepare_media_natives(&dir).unwrap();
        assert!(path.is_absolute());
        assert_eq!(path, rt.prepare_media_natives(&dir).unwrap());
        Encoders::load(&path).unwrap().ready().unwrap();
    }

    #[test]
    #[ignore = "loads the shared media library named by RDI_MEDIA_NATIVES"]
    fn real_encoders() {
        let natives = std::path::PathBuf::from(std::env::var("RDI_MEDIA_NATIVES").expect("RDI_MEDIA_NATIVES"));
        let encoders = Encoders::load(&natives).unwrap();
        encoders.ready().unwrap();
        let opus = encoders.ogg(EMPTY_OGG.to_vec(), "empty.ogg").unwrap();
        assert!(is_opus(&opus));
        assert_eq!(encoders.ogg(b"this is not a sound".repeat(64), "garbage.ogg").unwrap(), EMPTY_OGG);

        // A noisy picture over the threshold, with some transparency.
        let (width, height) = (400u32, 300u32);
        let mut state = 42u32;
        let mut noise = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        };
        let picture = image::RgbaImage::from_fn(width, height, |x, _| image::Rgba([noise(), noise(), noise(), if x < 200 { 255 } else { 128 }]));
        let mut png = Vec::new();
        picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert!(png.len() > PNG_THRESHOLD);
        let avif = encoders.png(png.clone(), "noise.png");
        assert_eq!(&avif[4..8], b"ftyp");
        // The launcher's own decoder reads it back with the same size.
        let decoded = crate::avif::decode(&avif, 8192).unwrap();
        assert_eq!((decoded.width, decoded.height), (width, height));
        println!("PNG {} bytes -> AVIF {} bytes; empty sound {} -> Opus {} bytes", png.len(), avif.len(), EMPTY_OGG.len(), opus.len());

        // Small pictures and files that are no pictures stay as they are.
        assert_eq!(encoders.png(b"png".to_vec(), "small.png"), b"png");
        let junk = vec![7u8; PNG_THRESHOLD + 1];
        assert_eq!(encoders.png(junk.clone(), "junk.png"), junk);
        // Taller than 720 pixels: shrunk to 720, keeping the shape.
        let tall = image::RgbaImage::from_fn(300, 1440, |_, _| image::Rgba([noise(), noise(), noise(), 255]));
        let mut png = Vec::new();
        tall.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let decoded = crate::avif::decode(&encoders.png(png, "tall.png"), 8192).unwrap();
        assert_eq!((decoded.width, decoded.height), (150, 720));
    }
}

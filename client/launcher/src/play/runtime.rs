//! Game libraries exported by `rdi-release runtime`.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const SCHEMA: u32 = 3;
/// J6c: the launcher downloads missing runtime files itself (a player who came from the Compose
/// launcher starts with none), so the player waits instead of reinstalling.
const MISSING: &str = "缺少游戏运行库，启动器正在联网下载，请稍后再试";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema: u32,
    zstd: Vec<String>,
    media: Vec<String>,
    media_native: String,
    media_abi: u32,
    media_platform: String,
}

#[derive(Clone, Debug)]
pub struct GameRuntime {
    zstd: PathBuf,
    zstd_prefix: Option<String>,
    pub media_native: PathBuf,
    pub media_platform: String,
}

pub fn uses_media(mc_version: &str) -> bool {
    matches!(mc_version, "1.20.1" | "1.21.1")
}

/// `RDI_GAME_RUNTIME_DIR`, else `<install>/runtime/game-runtime` in the release layout, else the
/// development export.
pub fn default_dir() -> PathBuf {
    crate::paths::choose(
        std::env::var_os("RDI_GAME_RUNTIME_DIR").map(PathBuf::from),
        crate::paths::runtime_dir().map(|dir| dir.join("game-runtime")),
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("target/game-runtime"),
    )
}

impl GameRuntime {
    pub fn load(dir: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(dir.join("manifest.json")) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::error!(dir = %dir.display(), "缺少游戏运行库；开发环境请在client/launcher运行 cargo run --locked -p rdi-release -- runtime");
                bail!("{MISSING}");
            }
            Err(error) => return Err(error).context("读取游戏运行库清单失败"),
        };
        let manifest: Manifest = serde_json::from_str(&text).context("游戏运行库清单格式无效")?;
        ensure!(manifest.schema == SCHEMA, "游戏运行库版本不匹配，启动器会自动更新，请稍后再试");
        ensure!(manifest.media.len() == 1 && manifest.media[0] == manifest.media_native && manifest.media_abi == 2, "游戏运行库媒体文件或版本不匹配");
        let file = |name: &String| -> Result<PathBuf> {
            ensure!(is_jar_name(name), "游戏运行库清单无效: {name}");
            let path = dir.join(name);
            ensure!(path.is_file(), "游戏运行库缺少文件: {name}");
            Ok(path)
        };
        let [zstd] = manifest.zstd.as_slice() else {
            bail!("游戏运行库清单必须指定一个zstd-jni文件");
        };
        Ok(Self {
            zstd: std::path::absolute(file(zstd)?)?,
            zstd_prefix: zstd.split_once('/').map(|(folder, _)| folder.to_owned()),
            media_native: file(&manifest.media_native)?,
            media_platform: manifest.media_platform,
        })
    }

    /// Core opens this JAR in its own class loader. Release directories carry a SHA-1 prefix.
    pub fn zstd_for_core(&self) -> Result<&Path> {
        let platform = rdi_update_format::Platform::current().context("不支持的游戏运行库平台")?;
        let name = self.zstd.file_name().and_then(|s| s.to_str()).context("zstd-jni文件名无效")?;
        ensure!(name.ends_with(&format!("-{}.jar", platform.zstd_classifier())), "zstd-jni平台不匹配: {name}");
        ensure!(self.zstd.metadata()?.len() > 0, "zstd-jni文件为空: {name}");
        if let Some(prefix) = self.zstd_prefix.as_deref() {
            ensure!(crate::mc_install::sha1_file(&self.zstd)?.starts_with(prefix), "zstd-jni文件校验失败: {name}");
        }
        Ok(&self.zstd)
    }

    /// The DLL is loaded by absolute path in both processes, never on the class path.
    pub fn prepare_media_natives(&self, tools: &Path) -> Result<PathBuf> {
        ensure!(rdi_update_format::Platform::current().is_some_and(|p| p.id() == self.media_platform), "媒体库平台不匹配");
        prepare_natives(&self.media_native, &tools.join("rdi-media"), &self.media_platform)
    }
}

/// `<name>.jar` from the Gradle output, or `<sha1 folder>/<name>.jar` in the release layout,
/// where a changed jar gets a new folder (J6-PLAN.md section 6).
fn is_jar_name(name: &str) -> bool {
    let (folder, file) = match name.split_once('/') {
        Some((folder, file)) => (Some(folder), file),
        None => (None, name),
    };
    folder.is_none_or(is_hash_folder) && !file.contains(['/', '\\']) && file.len() > ".jar".len() && file.ends_with(".jar")
}

fn is_hash_folder(folder: &str) -> bool {
    folder.len() == rdi_update_format::JAR_DIR_HEX && folder.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::Digest as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn prepare_natives(native_jar: &Path, root: &Path, platform: &str) -> Result<PathBuf> {
    use sha2::Digest as _;
    let name = rdi_update_format::Platform::parse(platform)?.media_library();
    let sha = sha256_file(native_jar)?;
    let bundle = std::path::absolute(root)?.join(&sha);
    std::fs::create_dir_all(&bundle)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(bundle.join(".lock"))?;
    lock.lock().context("锁定媒体库目录失败")?;
    let path = bundle.join(name);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(native_jar)?)?;
    let mut entry = zip.by_name(&format!("media/{platform}/{name}")).context("媒体库缺失或平台错误")?;
    const MAX: u64 = 64 * 1024 * 1024;
    ensure!((1..=MAX).contains(&entry.size()), "媒体库大小无效");
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.by_ref().take(MAX + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == entry.size(), "媒体库不完整");
    let expected = format!("{:x}", sha2::Sha256::digest(&bytes));
    if !path.is_file() || sha256_file(&path)? != expected {
        let temp = bundle.join(format!(".{}.tmp", uuid::Uuid::now_v7()));
        let mut file = std::fs::File::create_new(&temp)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        drop(file);
        std::fs::rename(temp, &path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn jar(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn folder(entries: &[&str]) -> tempfile_dir::Dir {
        let dir = tempfile_dir::Dir::new();
        let names: Vec<String> = entries.iter().map(|s| s.to_string()).collect();
        for name in &names {
            std::fs::write(dir.path().join(name), b"jar").unwrap();
        }
        let manifest = serde_json::json!({
            "schema": 3, "mediaAbi": 2, "zstd": &names[0..1], "media": &names[1..2],
            "mediaNative": names[1], "mediaPlatform": "windows-x64",
        });
        std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        dir
    }

    const NAMES: [&str; 2] = ["zstd.jar", "rdi-media-windows-x64.jar"];

    #[test]
    fn media_follows_mc_version() {
        assert!(uses_media("1.20.1"));
        assert!(uses_media("1.21.1"));
        assert!(!uses_media("1.7.10"));
    }

    #[test]
    fn core_requires_one_absolute_zstd_path_for_this_platform() {
        let platform = rdi_update_format::Platform::current().unwrap();
        let name = format!("zstd-jni-1.5.7-23-{}.jar", platform.zstd_classifier());
        let dir = folder(&[&name, NAMES[1]]);
        let runtime = GameRuntime::load(dir.path()).unwrap();
        let path = runtime.zstd_for_core().unwrap();
        assert!(path.is_absolute());
        assert_eq!(path, dir.path().join(&name));
        std::fs::write(path, b"").unwrap();
        assert!(runtime.zstd_for_core().is_err());
        let wrong = folder(&NAMES);
        assert!(GameRuntime::load(wrong.path()).unwrap().zstd_for_core().is_err());
        let manifest = dir.path().join("manifest.json");
        let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        for entries in [serde_json::json!([]), serde_json::json!([name, name])] {
            data["zstd"] = entries;
            std::fs::write(&manifest, data.to_string()).unwrap();
            assert!(GameRuntime::load(dir.path()).is_err());
        }
    }

    #[test]
    fn core_rejects_a_modified_release_jar() {
        let platform = rdi_update_format::Platform::current().unwrap();
        let name = format!("zstd-jni-1.5.7-23-{}.jar", platform.zstd_classifier());
        let dir = folder(&[&name, NAMES[1]]);
        let original = dir.path().join(&name);
        let digest = crate::mc_install::sha1_file(&original).unwrap();
        let release = rdi_update_format::game_runtime_jar_path(&digest, &name).unwrap();
        let path = dir.path().join(&release);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::rename(original, &path).unwrap();
        let manifest = dir.path().join("manifest.json");
        let text = std::fs::read_to_string(&manifest).unwrap().replace(&name, &release);
        std::fs::write(manifest, text).unwrap();
        let runtime = GameRuntime::load(dir.path()).unwrap();
        assert_eq!(runtime.zstd_for_core().unwrap(), path);
        std::fs::write(path, b"tampered").unwrap();
        assert!(runtime.zstd_for_core().is_err());
    }

    #[test]
    fn ignores_retired_agent_in_legacy_manifest() {
        let dir = folder(&NAMES);
        let path = dir.path().join("manifest.json");
        let mut manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["forgeguard"] = "forgeguard.jar".into();
        std::fs::write(path, manifest.to_string()).unwrap();
        assert_eq!(GameRuntime::load(dir.path()).unwrap().zstd, dir.path().join(NAMES[0]));
    }

    #[test]
    fn release_layout_jars_sit_in_sha1_folders() {
        let dir = tempfile_dir::Dir::new();
        let names: Vec<String> = NAMES.iter().enumerate().map(|(i, name)| format!("{i:0>10}/{name}")).collect();
        for name in &names {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"jar").unwrap();
        }
        let manifest = serde_json::json!({
            "schema": 3, "mediaAbi": 2, "zstd": &names[0..1], "media": &names[1..2],
            "mediaNative": names[1], "mediaPlatform": "windows-x64",
        });
        std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        let runtime = GameRuntime::load(dir.path()).unwrap();
        assert_eq!(runtime.zstd, dir.path().join("0000000000/zstd.jar"));
        assert_eq!(runtime.media_native, dir.path().join("0000000001/rdi-media-windows-x64.jar"));
    }

    #[test]
    fn jar_names_allow_one_sha1_folder() {
        for ok in ["k.jar", "0a1b2c3d4e/kotlin-stdlib-2.4.21.jar"] {
            assert!(is_jar_name(ok), "{ok}");
        }
        for bad in ["k.zip", ".jar", "../k.jar", "0a1b2c3d4e/../k.jar", "0A1B2C3D4E/k.jar", "0a1b/k.jar", "0a1b2c3d4e/x/k.jar", "0a1b2c3d4e\\k.jar", "/k.jar"] {
            assert!(!is_jar_name(bad), "{bad}");
        }
    }

    #[test]
    fn missing_folder_file_or_schema_is_refused() {
        let empty = tempfile_dir::Dir::new();
        assert_eq!(GameRuntime::load(empty.path()).unwrap_err().to_string(), MISSING);
        let dir = folder(&NAMES);
        std::fs::remove_file(dir.path().join(NAMES[1])).unwrap();
        assert_eq!(GameRuntime::load(dir.path()).unwrap_err().to_string(), "游戏运行库缺少文件: rdi-media-windows-x64.jar");
        let dir = folder(&NAMES);
        let text = std::fs::read_to_string(dir.path().join("manifest.json")).unwrap().replace("\"schema\":3", "\"schema\":1");
        std::fs::write(dir.path().join("manifest.json"), text).unwrap();
        assert!(GameRuntime::load(dir.path()).unwrap_err().to_string().contains("版本不匹配"));
    }

    #[test]
    fn rejects_incompatible_abi() {
        let dir = folder(&NAMES);
        let path = dir.path().join("manifest.json");
        let text = std::fs::read_to_string(&path).unwrap().replace(r#""mediaAbi":2"#, r#""mediaAbi":1"#);
        std::fs::write(path, text).unwrap();
        assert!(GameRuntime::load(dir.path()).is_err());
    }

    #[test]
    fn natives_are_unpacked_once_under_the_jar_hash() {
        let dir = tempfile_dir::Dir::new();
        let native = dir.path().join(NAMES[1]);
        let root = dir.path().join("tools/rdi-media");
        let entry = "media/windows-x64/rdi_media.dll";
        jar(&native, &[(entry, b"dll"), ("../other.dll", b"ignore")]);
        let prepare = || prepare_natives(&native, &root, "windows-x64").unwrap();
        let path = prepare();
        assert_eq!(path, root.join(sha256_file(&native).unwrap()).join("rdi_media.dll"));
        assert!(!root.join("other.dll").exists());
        std::fs::write(&path, b"bad").unwrap();
        assert_eq!(std::fs::read(prepare()).unwrap(), b"dll");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(std::fs::read(prepare()).unwrap(), b"dll");
        assert!(prepare_natives(&native, &root, "macos-arm64").is_err());
        jar(&native, &[(entry, b"new")]);
        assert_ne!(prepare(), path);
        assert_eq!(std::fs::read(path).unwrap(), b"dll");
    }

    /// A temporary folder removed on drop; the crate has no tempfile dependency.
    mod tempfile_dir {
        pub struct Dir(std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let path = std::env::temp_dir().join(format!("rdi-runtime-test-{}", uuid::Uuid::now_v7()));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}

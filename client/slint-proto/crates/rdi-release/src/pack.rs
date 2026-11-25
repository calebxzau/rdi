//! J6a: the install package `client.tar.zst` that `client/installer` embeds.
//!
//! Layout (`J6-PLAN.md` section 3): `start.exe`, `dxcompiler.dll` and `LICENSE-LLVM.txt` in the
//! install folder; the game runtime jars, `mod_catalog.db`, the project licence and
//! `installed.json` under `runtime/`. `installed.json` records each file's slot and sha1, so the
//! J6c updater knows which local file is the base for a patch.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const PLATFORM: &str = "windows-x64";
pub const INSTALLED_SCHEMA: u32 = 1;
pub const INSTALLED_PATH: &str = "runtime/installed.json";
const GAME_RUNTIME_DIR: &str = "runtime/game-runtime";
const ZSTD_LEVEL: i32 = 19;
/// 2^27: the decoder default limit of the zstd crate (installer) and of zstd-jni.
const ZSTD_WINDOW_LOG: u32 = 27;

/// `runtime/installed.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Installed {
    pub schema: u32,
    pub version: String,
    pub platform: String,
    pub files: Vec<InstalledFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstalledFile {
    /// Relative to the install folder, with `/`.
    pub path: String,
    /// A stable name across versions, independent of versioned file names.
    pub slot: String,
    pub sha1: String,
    pub size: u64,
}

pub struct Inputs {
    pub version: String,
    pub launcher: PathBuf,
    pub dxcompiler: PathBuf,
    pub dxc_license: PathBuf,
    pub license: PathBuf,
    pub game_runtime: PathBuf,
    pub mod_catalog: PathBuf,
}

/// One file of the package.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub path: String,
    pub slot: String,
    pub source: PathBuf,
}

/// The jar lists of `game-runtime/manifest.json`, as `play/runtime.rs` reads them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeManifest {
    schema: u32,
    kotlin: Vec<String>,
    zstd: Vec<String>,
    media: Vec<String>,
    media_native: String,
    forgeguard: Option<String>,
}

/// The schema `play/runtime.rs` accepts.
const RUNTIME_SCHEMA: u32 = 1;

/// Every file of the package with its slot, sorted by path. Only jars the runtime manifest names
/// are taken, so stale jars in the Gradle output stay out.
pub fn plan(inputs: &Inputs) -> Result<Vec<Item>> {
    let mut items = vec![
        item("start.exe", "launcher", &inputs.launcher),
        item("dxcompiler.dll", "dxcompiler", &inputs.dxcompiler),
        item("LICENSE-LLVM.txt", "dxcompiler-license", &inputs.dxc_license),
        item("runtime/LICENSE.txt", "license", &inputs.license),
        item("runtime/mod_catalog.db", "mod-catalog", &inputs.mod_catalog),
    ];
    let manifest_path = inputs.game_runtime.join("manifest.json");
    let manifest: RuntimeManifest = serde_json::from_str(
        &std::fs::read_to_string(&manifest_path)
            .with_context(|| format!("读取游戏运行库清单失败: {}", manifest_path.display()))?,
    )
    .with_context(|| format!("游戏运行库清单格式无效: {}", manifest_path.display()))?;
    ensure!(manifest.schema == RUNTIME_SCHEMA, "游戏运行库清单版本{}，启动器只认{RUNTIME_SCHEMA}", manifest.schema);
    items.push(item(&format!("{GAME_RUNTIME_DIR}/manifest.json"), "game-runtime-manifest", &manifest_path));
    let mut jars: Vec<&String> = manifest.kotlin.iter().chain(&manifest.zstd).chain(&manifest.media).collect();
    jars.extend(manifest.forgeguard.as_ref());
    ensure!(manifest.media.contains(&manifest.media_native), "游戏运行库清单的mediaNative不在media里");
    jars.sort();
    jars.dedup();
    for name in jars {
        ensure!(
            !name.contains(['/', '\\']) && name.ends_with(".jar"),
            "游戏运行库清单含非法文件名: {name}"
        );
        let slot = if *name == manifest.media_native {
            "ffmpeg-natives".to_owned()
        } else if Some(name) == manifest.forgeguard.as_ref() {
            "forgeguard".to_owned()
        } else {
            jar_slot(name)
        };
        items.push(item(&format!("{GAME_RUNTIME_DIR}/{name}"), &slot, &inputs.game_runtime.join(name)));
    }
    for item in &items {
        ensure!(item.source.is_file(), "缺少文件{}: {}", item.path, item.source.display());
    }
    ensure_static_crt(&inputs.launcher)?;
    let mut slots = BTreeMap::new();
    for item in &items {
        if let Some(other) = slots.insert(item.slot.as_str(), item.path.as_str()) {
            bail!("两个文件用了同一个slot {}: {other}, {}", item.slot, item.path);
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

/// A launcher linked against `VCRUNTIME140.dll` does not start on a machine without the VC++
/// runtime; `tools/release-pack.ps1` builds it with `+crt-static`. Import names are plain ASCII
/// in the exe, so a byte search finds them.
fn ensure_static_crt(launcher: &Path) -> Result<()> {
    let bytes = std::fs::read(launcher).with_context(|| format!("读取{}失败", launcher.display()))?;
    let needle = b"vcruntime140";
    let found = bytes.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
    ensure!(!found, "启动器依赖VCRUNTIME140.dll，请用+crt-static构建: {}", launcher.display());
    Ok(())
}

fn item(path: &str, slot: &str, source: &Path) -> Item {
    Item { path: path.to_owned(), slot: slot.to_owned(), source: source.to_path_buf() }
}

/// The jar name up to its version: `kotlin-stdlib-2.4.21.jar` → `kotlin-stdlib`,
/// `zstd-jni-1.5.7-23-win_amd64.jar` → `zstd-jni`, `rdi-mediaproc.jar` → `rdi-mediaproc`.
pub fn jar_slot(name: &str) -> String {
    let stem = name.strip_suffix(".jar").unwrap_or(name);
    let bytes = stem.as_bytes();
    let cut = (1..bytes.len())
        .find(|&i| bytes[i - 1] == b'-' && bytes[i].is_ascii_digit())
        .map_or(stem.len(), |i| i - 1);
    stem[..cut].to_owned()
}

/// Writes `out` (through a temporary file next to it) and returns the `installed.json` it holds.
pub fn write_package(items: &[Item], version: &str, out: &Path) -> Result<Installed> {
    let temp = out.with_extension("zst.partial");
    let result = write_package_to(items, version, &temp);
    match result {
        Ok(installed) => {
            std::fs::rename(&temp, out).with_context(|| format!("写入安装包失败: {}", out.display()))?;
            Ok(installed)
        }
        Err(error) => {
            if let Err(cleanup) = std::fs::remove_file(&temp)
                && cleanup.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("清理未完成的安装包失败 {}: {cleanup}", temp.display());
            }
            Err(error)
        }
    }
}

fn write_package_to(items: &[Item], version: &str, path: &Path) -> Result<Installed> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(path).with_context(|| format!("创建安装包失败: {}", path.display()))?;
    let mut encoder = zstd::stream::write::Encoder::new(BufWriter::new(file), ZSTD_LEVEL)?;
    encoder.include_checksum(true)?;
    encoder.long_distance_matching(true)?;
    encoder.window_log(ZSTD_WINDOW_LOG)?;
    let mut tar = tar::Builder::new(encoder);
    let mut files = Vec::with_capacity(items.len());
    for item in items {
        let source = File::open(&item.source).with_context(|| format!("打开{}失败", item.source.display()))?;
        let metadata = source.metadata()?;
        let mtime = metadata.modified()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(metadata.len());
        header.set_mode(if item.path.ends_with(".exe") { 0o755 } else { 0o644 });
        header.set_mtime(mtime);
        let mut hashing = Hashing { inner: source, hasher: Sha1::new(), read: 0 };
        tar.append_data(&mut header, &item.path, &mut hashing)
            .with_context(|| format!("写入{}失败", item.path))?;
        ensure!(hashing.read == metadata.len(), "{}在打包时被改动", item.source.display());
        files.push(InstalledFile {
            path: item.path.clone(),
            slot: item.slot.clone(),
            sha1: hex(&hashing.hasher.finalize()),
            size: hashing.read,
        });
    }
    let installed = Installed {
        schema: INSTALLED_SCHEMA,
        version: version.to_owned(),
        platform: PLATFORM.to_owned(),
        files,
    };
    let json = serde_json::to_vec_pretty(&installed)?;
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(json.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    tar.append_data(&mut header, INSTALLED_PATH, json.as_slice())?;
    let encoder = tar.into_inner()?;
    let mut writer = encoder.finish()?;
    writer.flush()?;
    writer.into_inner().map_err(|error| error.into_error())?.sync_all()?;
    Ok(installed)
}

/// Package entry path → (sha1, size).
pub type Entries = BTreeMap<String, (String, u64)>;

/// Reads a package back: its `installed.json` and the sha1 and size of every other entry.
pub fn read_package(path: &Path) -> Result<(Installed, Entries)> {
    let file = File::open(path).with_context(|| format!("打开安装包失败: {}", path.display()))?;
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::new(file)?);
    let mut installed = None;
    let mut entries = BTreeMap::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        ensure!(entry.header().entry_type().is_file(), "安装包含非文件条目");
        let name = entry.path()?.to_string_lossy().replace('\\', "/");
        if name == INSTALLED_PATH {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            installed = Some(serde_json::from_str::<Installed>(&text)?);
            continue;
        }
        let mut hasher = Sha1::new();
        let size = std::io::copy(&mut entry, &mut HashWriter(&mut hasher))?;
        ensure!(entries.insert(name.clone(), (hex(&hasher.finalize()), size)).is_none(), "安装包条目重复: {name}");
    }
    Ok((installed.context("安装包缺少installed.json")?, entries))
}

/// Every entry matches `installed.json`, and `installed.json` lists every entry.
pub fn verify(path: &Path) -> Result<Installed> {
    let (installed, entries) = read_package(path)?;
    ensure!(installed.files.len() == entries.len(), "installed.json有{}个文件，安装包有{}个", installed.files.len(), entries.len());
    for file in &installed.files {
        let (sha1, size) = entries.get(&file.path).with_context(|| format!("安装包缺少{}", file.path))?;
        ensure!(*sha1 == file.sha1 && *size == file.size, "{}与installed.json不符", file.path);
    }
    ensure!(entries.contains_key("start.exe"), "安装包缺少start.exe");
    Ok(installed)
}

struct Hashing<R> {
    inner: R,
    hasher: Sha1,
    read: u64,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.read += n as u64;
        Ok(n)
    }
}

struct HashWriter<'a>(&'a mut Sha1);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `[versions] app` of `client/ui/gradle/libs.versions.toml`, which the launcher's `build.rs`
/// also reads.
pub fn app_version(versions_toml: &Path) -> Result<String> {
    let text = std::fs::read_to_string(versions_toml)
        .with_context(|| format!("读取{}失败", versions_toml.display()))?;
    let value: toml::Table = text.parse().with_context(|| format!("{}格式无效", versions_toml.display()))?;
    let version = value
        .get("versions")
        .and_then(|v| v.get("app"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
        .with_context(|| format!("{}缺少[versions] app", versions_toml.display()))?;
    Ok(version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("rdi-release-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("测试临时目录清理失败 {}: {error}", self.0.display());
            }
        }
    }

    const RUNTIME_MANIFEST: &str = r#"{"schema":1,"kotlin":["kotlin-stdlib-2.4.21.jar","kotlin-reflect-1.8.10.jar"],"zstd":["zstd-jni-1.5.7-23-win_amd64.jar"],"media":["rdi-mediaproc.jar","ffmpeg-8.0.1-1.5.13.jar","ffmpeg-8.0.1-rdi2-windows-x86_64-gpl.jar"],"mediaNative":"ffmpeg-8.0.1-rdi2-windows-x86_64-gpl.jar","mediaPlatform":"windows-x86_64-gpl","forgeguard":"forgeguard.jar"}"#;

    fn fixture(dir: &Path) -> Inputs {
        let write = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            path
        };
        write("game-runtime/manifest.json", RUNTIME_MANIFEST);
        let manifest: RuntimeManifest = serde_json::from_str(RUNTIME_MANIFEST).unwrap();
        for jar in manifest.kotlin.iter().chain(&manifest.zstd).chain(&manifest.media).chain(manifest.forgeguard.as_ref()) {
            write(&format!("game-runtime/{jar}"), jar);
        }
        write("game-runtime/stale-0.1.jar", "not in the manifest");
        Inputs {
            version: "6.7.15".into(),
            launcher: write("rdi-slint-proto.exe", "exe"),
            dxcompiler: write("dxcompiler.dll", "dll"),
            dxc_license: write("LICENSE-LLVM.txt", "llvm"),
            license: write("LICENSE", "gpl"),
            game_runtime: dir.join("game-runtime"),
            mod_catalog: write("mod_catalog.db", "db"),
        }
    }

    #[test]
    fn jar_slots_drop_the_version() {
        assert_eq!(jar_slot("kotlin-stdlib-2.4.21.jar"), "kotlin-stdlib");
        assert_eq!(jar_slot("kotlinx-coroutines-core-jvm-1.11.0.jar"), "kotlinx-coroutines-core-jvm");
        assert_eq!(jar_slot("zstd-jni-1.5.7-23-win_amd64.jar"), "zstd-jni");
        assert_eq!(jar_slot("ffmpeg-8.0.1-1.5.13.jar"), "ffmpeg");
        assert_eq!(jar_slot("rdi-mediaproc.jar"), "rdi-mediaproc");
        assert_eq!(jar_slot("forgeguard.jar"), "forgeguard");
    }

    #[test]
    fn plan_takes_manifest_jars_only_with_unique_slots() {
        let dir = TempDir::new("plan");
        let items = plan(&fixture(&dir.0)).unwrap();
        let paths: Vec<&str> = items.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.windows(2).all(|w| w[0] < w[1]), "{paths:?}");
        assert!(!paths.iter().any(|p| p.contains("stale")));
        assert_eq!(items.len(), 6 + 7);
        let slot = |path: &str| items.iter().find(|i| i.path == path).unwrap().slot.as_str();
        assert_eq!(slot("start.exe"), "launcher");
        assert_eq!(slot("runtime/game-runtime/ffmpeg-8.0.1-rdi2-windows-x86_64-gpl.jar"), "ffmpeg-natives");
        assert_eq!(slot("runtime/game-runtime/ffmpeg-8.0.1-1.5.13.jar"), "ffmpeg");
        assert_eq!(slot("runtime/game-runtime/forgeguard.jar"), "forgeguard");
    }

    #[test]
    fn plan_refuses_a_missing_jar() {
        let dir = TempDir::new("missing");
        let inputs = fixture(&dir.0);
        std::fs::remove_file(inputs.game_runtime.join("forgeguard.jar")).unwrap();
        let error = plan(&inputs).unwrap_err();
        assert!(format!("{error:#}").contains("forgeguard.jar"), "{error:#}");
    }

    #[test]
    fn plan_refuses_two_files_in_one_slot() {
        let dir = TempDir::new("slots");
        let inputs = fixture(&dir.0);
        let manifest = RUNTIME_MANIFEST.replace(r#""rdi-mediaproc.jar","#, r#""rdi-mediaproc.jar","javacpp-1.5.13.jar","javacpp-1.5.12.jar","#);
        std::fs::write(inputs.game_runtime.join("manifest.json"), manifest).unwrap();
        std::fs::write(inputs.game_runtime.join("javacpp-1.5.13.jar"), "a").unwrap();
        std::fs::write(inputs.game_runtime.join("javacpp-1.5.12.jar"), "b").unwrap();
        let error = plan(&inputs).unwrap_err();
        assert!(format!("{error:#}").contains("javacpp"), "{error:#}");
    }

    #[test]
    fn plan_refuses_a_launcher_needing_the_vc_runtime() {
        let dir = TempDir::new("crt");
        let inputs = fixture(&dir.0);
        std::fs::write(&inputs.launcher, b"MZ...KERNEL32.dll\0VCRUNTIME140.dll\0").unwrap();
        let error = plan(&inputs).unwrap_err();
        assert!(format!("{error:#}").contains("VCRUNTIME140"), "{error:#}");
    }

    #[test]
    fn package_round_trip_matches_installed_json() {
        let dir = TempDir::new("package");
        let inputs = fixture(&dir.0);
        let items = plan(&inputs).unwrap();
        let out = dir.0.join("out/client.tar.zst");
        let written = write_package(&items, &inputs.version, &out).unwrap();
        assert!(!out.with_extension("zst.partial").exists());
        let read = verify(&out).unwrap();
        assert_eq!(read, written);
        assert_eq!(read.version, "6.7.15");
        let launcher = read.files.iter().find(|f| f.path == "start.exe").unwrap();
        assert_eq!(launcher.sha1, "d659d96d15c7a1206f44eb36ed72495563140859"); // sha1("exe")
        assert_eq!(launcher.size, 3);
        assert_eq!(launcher.slot, "launcher");
    }

    #[test]
    fn version_comes_from_the_gradle_catalog() {
        let dir = TempDir::new("version");
        let path = dir.0.join("libs.versions.toml");
        std::fs::write(&path, "[versions]\nkotlin = \"2.4.21\"\napp = \"6.7.15\"\n").unwrap();
        assert_eq!(app_version(&path).unwrap(), "6.7.15");
        std::fs::write(&path, "[versions]\nkotlin = \"2.4.21\"\n").unwrap();
        assert!(app_version(&path).is_err());
    }
}

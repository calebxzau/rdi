//! J6a/N3b: the standard install package `client.tar.zst` for Windows, Linux and macOS.
//!
//! Layout (`plans/launcher-n3-cross-platform-update.md` section 3):
//! - Windows x64: `start.exe`, `dxcompiler.dll`, `LICENSE-LLVM.txt` in the install folder;
//! - Linux x64 / macOS ARM64: `start` in the install folder;
//! - All platforms: game runtime jars (in `<sha1前10位>/<jar>` folders), rewritten
//!   `game-runtime/manifest.json`, project `LICENSE.txt`, and `installed.json`
//!   under `runtime/`.
use anyhow::{Context, Result, bail, ensure};
use rdi_update_format::{
    INSTALLED_PATH, INSTALLED_SCHEMA, Installed, InstalledFile, LAUNCHER_SLOT, Platform, ZSTD_LEVEL, ZSTD_WINDOW_LOG,
    game_runtime_jar_path, hex,
};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const GAME_RUNTIME_DIR: &str = "runtime/game-runtime";
const GAME_RUNTIME_MANIFEST_PATH: &str = "runtime/game-runtime/manifest.json";
const LICENSE_PATH: &str = "runtime/LICENSE.txt";

pub struct Inputs {
    pub platform: Platform,
    pub version: String,
    pub launcher: PathBuf,
    pub dxcompiler: Option<PathBuf>,
    pub dxc_license: Option<PathBuf>,
    pub license: PathBuf,
    pub game_runtime: PathBuf,
}

/// One file of the package.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub path: String,
    pub slot: String,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    File(PathBuf),
    /// Written by the pack step itself, such as the rewritten game runtime manifest.
    Bytes(Vec<u8>),
}

impl Source {
    #[cfg(test)]
    pub fn read(&self) -> Result<Vec<u8>> {
        match self {
            Source::File(path) => std::fs::read(path).with_context(|| format!("读取{}失败", path.display())),
            Source::Bytes(bytes) => Ok(bytes.clone()),
        }
    }
}

/// The jar lists of `game-runtime/manifest.json`, as `play/runtime.rs` reads them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeManifest {
    schema: u32,
    zstd: Vec<String>,
    media: Vec<String>,
    media_native: String,
    media_abi: u32,
    media_platform: String,
    forgeguard: Option<String>,
}

/// The schema `play/runtime.rs` accepts.
pub(crate) const RUNTIME_SCHEMA: u32 = 3;

/// Every file of the package with its slot, sorted by path. Only jars the runtime manifest names
/// are taken, so stale jars in the export stay out.
pub fn plan(inputs: &Inputs) -> Result<Vec<Item>> {
    let platform = inputs.platform;
    let mut items = vec![
        item(platform.launcher_entry(), LAUNCHER_SLOT, &inputs.launcher),
        item(LICENSE_PATH, "license", &inputs.license),
    ];
    if platform.is_windows() {
        let dxcompiler = inputs.dxcompiler.as_deref().context("Windows安装包缺少--dxcompiler")?;
        let dxc_license = inputs.dxc_license.as_deref().context("Windows安装包缺少--dxc-license")?;
        items.push(item("dxcompiler.dll", "dxcompiler", dxcompiler));
        items.push(item("LICENSE-LLVM.txt", "dxcompiler-license", dxc_license));
    } else {
        ensure!(
            inputs.dxcompiler.is_none() && inputs.dxc_license.is_none(),
            "{platform}平台不能包含DXC文件"
        );
    }

    let manifest_path = inputs.game_runtime.join("manifest.json");
    let manifest_text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("读取游戏运行库清单失败: {}", manifest_path.display()))?;
    let manifest: RuntimeManifest = serde_json::from_str(&manifest_text)
        .with_context(|| format!("游戏运行库清单格式无效: {}", manifest_path.display()))?;
    validate_runtime_manifest(platform, &manifest, false)?;

    let mut jars: Vec<&String> = manifest.zstd.iter().chain(&manifest.media).collect();
    jars.sort();
    jars.dedup();
    let mut renamed = BTreeMap::new();
    for name in jars {
        ensure!(
            !name.contains(['/', '\\']) && name.ends_with(".jar"),
            "游戏运行库清单含非法文件名: {name}"
        );
        let source = inputs.game_runtime.join(name);
        ensure!(source.is_file(), "缺少文件{GAME_RUNTIME_DIR}/{name}: {}", source.display());
        let relative = game_runtime_jar_path(&sha1_file(&source)?, name)?;
        let slot = if *name == manifest.media_native {
            "rdi-media".to_owned()
        } else {
            jar_slot(name)
        };
        items.push(item(&format!("{GAME_RUNTIME_DIR}/{relative}"), &slot, &source));
        renamed.insert(name.clone(), relative);
    }
    items.push(Item {
        path: GAME_RUNTIME_MANIFEST_PATH.to_owned(),
        slot: "game-runtime-manifest".to_owned(),
        source: Source::Bytes(rename_runtime_jars(&manifest_text, &renamed)?),
    });
    for item in &items {
        ensure!(platform.is_allowed_path(&item.path), "{platform}不允许的路径: {}", item.path);
        match &item.source {
            Source::File(path) => {
                let meta = std::fs::metadata(path).with_context(|| format!("缺少文件{}: {}", item.path, path.display()))?;
                ensure!(meta.is_file() && meta.len() > 0, "文件缺失或为空{}: {}", item.path, path.display());
            }
            Source::Bytes(bytes) => ensure!(!bytes.is_empty(), "生成文件为空: {}", item.path),
        }
    }
    ensure_launcher_binary(platform, &inputs.launcher)?;
    let mut slots = BTreeMap::new();
    for item in &items {
        if let Some(other) = slots.insert(item.slot.as_str(), item.path.as_str()) {
            bail!("两个文件用了同一个slot {}: {other}, {}", item.slot, item.path);
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

fn validate_runtime_manifest(platform: Platform, manifest: &RuntimeManifest, rewritten: bool) -> Result<()> {
    ensure!(manifest.schema == RUNTIME_SCHEMA, "游戏运行库清单版本{}，启动器只认{RUNTIME_SCHEMA}", manifest.schema);
    ensure!(
        manifest.media_platform == platform.media_platform(),
        "游戏运行库mediaPlatform是{}，不是{platform}要求的{}",
        manifest.media_platform,
        platform.media_platform()
    );
    ensure!(manifest.media.len() == 1 && manifest.media[0] == manifest.media_native && manifest.media_abi == 2, "游戏运行库媒体文件或版本不匹配");
    ensure!(
        manifest.media_native.contains(platform.media_platform()),
        "游戏运行库mediaNative({})不匹配{platform}({})",
        manifest.media_native,
        platform.media_platform()
    );
    let zstd_suffix = format!("-{}.jar", platform.zstd_classifier());
    ensure!(!manifest.zstd.is_empty(), "游戏运行库清单缺少zstd运行库");
    for jar in &manifest.zstd {
        ensure!(jar.ends_with(&zstd_suffix), "zstd运行库({jar})不匹配{platform}({zstd_suffix})");
    }
    if rewritten {
        for jar in manifest.zstd.iter().chain(&manifest.media).chain(std::iter::once(&manifest.media_native)).chain(manifest.forgeguard.iter()) {
            let mut parts = jar.split('/');
            let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
                bail!("改写后的运行库清单路径格式错误: {jar}");
            };
            ensure!(
                dir.len() == rdi_update_format::JAR_DIR_HEX && dir.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && file.ends_with(".jar"),
                "改写后的运行库清单路径无效: {jar}"
            );
        }
    }
    Ok(())
}

/// Checks that the launcher binary matches the target platform architecture (and static CRT on Windows).
pub fn ensure_launcher_binary(platform: Platform, launcher: &Path) -> Result<()> {
    let bytes = std::fs::read(launcher).with_context(|| format!("读取{}失败", launcher.display()))?;
    ensure_launcher_bytes(platform, &bytes).with_context(|| format!("校验启动器可执行文件失败: {}", launcher.display()))
}

pub fn ensure_launcher_bytes(platform: Platform, bytes: &[u8]) -> Result<()> {
    match platform {
        Platform::WindowsX64 => {
            ensure!(is_pe_x86_64(bytes), "不是有效的Windows x64 PE可执行文件");
            ensure_static_crt_bytes(bytes)?;
        }
        Platform::LinuxX64 => {
            ensure!(is_elf_x86_64(bytes), "不是有效的Linux x64 ELF可执行文件");
        }
        Platform::MacosArm64 => {
            ensure!(is_macho_arm64(bytes), "不是有效的macOS ARM64 Mach-O可执行文件");
        }
    }
    Ok(())
}

fn is_pe_x86_64(bytes: &[u8]) -> bool {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
    if bytes.len() < pe_offset.saturating_add(6) || &bytes[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes([bytes[pe_offset + 4], bytes[pe_offset + 5]]);
    machine == 0x8664
}

fn is_elf_x86_64(bytes: &[u8]) -> bool {
    bytes.len() >= 20
        && &bytes[0..4] == b"\x7fELF"
        && bytes[4] == 2 // ELFCLASS64
        && bytes[5] == 1 // ELFDATA2LSB
        && u16::from_le_bytes([bytes[18], bytes[19]]) == 62 // EM_X86_64
}

fn is_macho_arm64(bytes: &[u8]) -> bool {
    const CPU_TYPE_ARM64: u32 = 0x0100_000c;
    if bytes.len() < 8 {
        return false;
    }
    // Thin 64-bit little-endian Mach-O (MH_MAGIC_64 = 0xfeedfacf -> LE bytes cf fa ed fe).
    if bytes[0..4] == [0xcf, 0xfa, 0xed, 0xfe] {
        let cputype = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        return cputype == CPU_TYPE_ARM64;
    }
    // Universal/Fat Mach-O (FAT_MAGIC = 0xcafebabe BE).
    if bytes[0..4] == [0xca, 0xfe, 0xba, 0xbe] {
        let count = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        let Some(end) = 8usize.checked_add(count.saturating_mul(20)) else { return false };
        if count == 0 || bytes.len() < end {
            return false;
        }
        return (0..count).any(|i| {
            let off = 8 + i * 20;
            u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) == CPU_TYPE_ARM64
        });
    }
    false
}

/// A launcher linked against `VCRUNTIME140.dll` does not start on a machine without the VC++
/// runtime; `tools/release-pack.ps1` builds it with `+crt-static`. Import names are plain ASCII
/// in the exe, so a byte search finds them.
fn ensure_static_crt_bytes(bytes: &[u8]) -> Result<()> {
    let needle = b"vcruntime140";
    let found = bytes.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
    ensure!(!found, "启动器依赖VCRUNTIME140.dll，请用+crt-static构建");
    Ok(())
}

fn item(path: &str, slot: &str, source: &Path) -> Item {
    Item { path: path.to_owned(), slot: slot.to_owned(), source: Source::File(source.to_path_buf()) }
}

/// The runtime manifest with every jar name replaced by its `<sha1 folder>/<name>` path. Other
/// fields, such as `mediaPlatform`, stay as they are.
fn rename_runtime_jars(manifest: &str, renamed: &BTreeMap<String, String>) -> Result<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_str(manifest)?;
    let rename = |name: &mut serde_json::Value| -> Result<()> {
        let old = name.as_str().context("游戏运行库清单的jar名不是字符串")?;
        *name = serde_json::Value::String(renamed.get(old).with_context(|| format!("没有打包{old}"))?.clone());
        Ok(())
    };
    for list in ["zstd", "media"] {
        for name in value[list].as_array_mut().with_context(|| format!("游戏运行库清单缺少{list}"))? {
            rename(name)?;
        }
    }
    rename(&mut value["mediaNative"])?;
    // Older development exports may still name the retired agent.
    value.as_object_mut().context("游戏运行库清单格式无效")?.remove("forgeguard");
    Ok(serde_json::to_vec(&value)?)
}

fn sha1_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("打开{}失败", path.display()))?;
    let mut hasher = Sha1::new();
    std::io::copy(&mut file, &mut HashWriter(&mut hasher))?;
    Ok(hex(&hasher.finalize()))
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
pub fn write_package(items: &[Item], platform: Platform, version: &str, out: &Path) -> Result<Installed> {
    let temp = out.with_extension("zst.partial");
    let result = write_package_to(items, platform, version, &temp);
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

fn write_package_to(items: &[Item], platform: Platform, version: &str, path: &Path) -> Result<Installed> {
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
    let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let launcher_entry = platform.launcher_entry();
    for item in items {
        let (source, len, mtime): (Box<dyn Read>, u64, u64) = match &item.source {
            Source::File(path) => {
                let file = File::open(path).with_context(|| format!("打开{}失败", path.display()))?;
                let metadata = file.metadata()?;
                let mtime = metadata.modified()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                (Box::new(file), metadata.len(), mtime)
            }
            Source::Bytes(bytes) => (Box::new(bytes.as_slice()), bytes.len() as u64, now),
        };
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(len);
        header.set_mode(if item.path == launcher_entry { 0o755 } else { 0o644 });
        header.set_mtime(mtime);
        let mut hashing = Hashing { inner: source, hasher: Sha1::new(), read: 0 };
        tar.append_data(&mut header, &item.path, &mut hashing)
            .with_context(|| format!("写入{}失败", item.path))?;
        ensure!(hashing.read == len, "{}在打包时被改动", item.path);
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
        platform: platform.id().to_owned(),
        files,
    };
    installed.validate_for(platform)?;
    let json = serde_json::to_vec_pretty(&installed)?;
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(json.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(now);
    tar.append_data(&mut header, INSTALLED_PATH, json.as_slice())?;
    let encoder = tar.into_inner()?;
    let mut writer = encoder.finish()?;
    writer.flush()?;
    writer.into_inner().map_err(|error| error.into_error())?.sync_all()?;
    Ok(installed)
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntryInfo {
    pub sha1: String,
    pub size: u64,
    pub mode: u32,
}

/// Package entry path → sha1, size and mode.
pub type Entries = BTreeMap<String, EntryInfo>;

struct PackageRead {
    installed: Installed,
    installed_mode: u32,
    entries: Entries,
    runtime_manifest: Option<Vec<u8>>,
    launcher_bytes: Option<Vec<u8>>,
}

/// Reads a package back: its `installed.json` and the sha1, size and mode of every other entry.
#[cfg(test)]
pub fn read_package(path: &Path) -> Result<(Installed, Entries)> {
    let read = read_package_full(path)?;
    Ok((read.installed, read.entries))
}

fn read_package_full(path: &Path) -> Result<PackageRead> {
    let file = File::open(path).with_context(|| format!("打开安装包失败: {}", path.display()))?;
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::new(file)?);
    let mut installed = None;
    let mut installed_mode = 0;
    let mut entries = BTreeMap::new();
    let mut runtime_manifest = None;
    let mut launcher_bytes = None;
    for entry in archive.entries()? {
        let mut entry = entry?;
        ensure!(entry.header().entry_type().is_file(), "安装包含非文件条目");
        let mode = entry.header().mode()? & 0o777;
        let name = entry.path()?.to_string_lossy().replace('\\', "/");
        if name == INSTALLED_PATH {
            ensure!(installed.is_none(), "安装包包含重复的installed.json");
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            installed = Some(serde_json::from_str::<Installed>(&text)?);
            installed_mode = mode;
            continue;
        }
        let capture_manifest = name == GAME_RUNTIME_MANIFEST_PATH;
        let capture_launcher = name == "start" || name == "start.exe";
        let (sha1, size) = if capture_manifest || capture_launcher {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            let sha1 = rdi_update_format::sha1_hex(&bytes);
            let size = bytes.len() as u64;
            if capture_manifest {
                runtime_manifest = Some(bytes);
            } else {
                launcher_bytes = Some(bytes);
            }
            (sha1, size)
        } else {
            let mut hasher = Sha1::new();
            let size = std::io::copy(&mut entry, &mut HashWriter(&mut hasher))?;
            (hex(&hasher.finalize()), size)
        };
        ensure!(
            entries.insert(name.clone(), EntryInfo { sha1, size, mode }).is_none(),
            "安装包条目重复: {name}"
        );
    }
    Ok(PackageRead {
        installed: installed.context("安装包缺少installed.json")?,
        installed_mode,
        entries,
        runtime_manifest,
        launcher_bytes,
    })
}

/// Every entry matches `installed.json`, permissions are 0755/0644, and `installed.json` passes
/// platform rules. If `game-runtime/manifest.json` is present, its platform natives and jar paths
/// are verified as well.
#[cfg(test)]
pub fn verify(path: &Path) -> Result<Installed> {
    verify_inner(path, false)
}

/// Full release package verification also checks launcher architecture and required runtime files.
/// Historical packages may include a Mod catalog, which is verified like any other installed file.
pub fn verify_complete(path: &Path) -> Result<Installed> {
    verify_inner(path, true)
}

fn verify_inner(path: &Path, complete: bool) -> Result<Installed> {
    let read = read_package_full(path)?;
    let platform = read.installed.validate().context("installed.json无效")?;
    ensure!(read.installed_mode == 0o644, "{INSTALLED_PATH}权限应为0644，实际是{:04o}", read.installed_mode);
    ensure!(
        read.installed.files.len() == read.entries.len(),
        "installed.json有{}个文件，安装包有{}个",
        read.installed.files.len(),
        read.entries.len()
    );
    let launcher_entry = platform.launcher_entry();
    for file in &read.installed.files {
        let info = read.entries.get(&file.path).with_context(|| format!("安装包缺少{}", file.path))?;
        ensure!(info.sha1 == file.sha1 && info.size == file.size, "{}与installed.json不符", file.path);
        ensure!(info.size > 0, "{}为空文件", file.path);
        let expected_mode = if file.path == launcher_entry { 0o755 } else { 0o644 };
        ensure!(
            info.mode == expected_mode,
            "{}权限应为{:04o}，实际是{:04o}",
            file.path,
            expected_mode,
            info.mode
        );
    }
    ensure!(read.entries.contains_key(launcher_entry), "安装包缺少{launcher_entry}");
    if let Some(manifest_bytes) = &read.runtime_manifest {
        let manifest: RuntimeManifest = serde_json::from_slice(manifest_bytes).context("包内游戏运行库清单格式无效")?;
        validate_runtime_manifest(platform, &manifest, true)?;
        for jar in manifest.zstd.iter()
            .chain(&manifest.media)
            .chain(std::iter::once(&manifest.media_native))
            .chain(manifest.forgeguard.iter())
        {
            let full = format!("{GAME_RUNTIME_DIR}/{jar}");
            ensure!(read.entries.contains_key(&full), "安装包缺少运行库清单引用的jar: {full}");
        }
    } else if complete {
        bail!("安装包缺少{GAME_RUNTIME_MANIFEST_PATH}");
    }
    if complete {
        ensure!(read.entries.contains_key(LICENSE_PATH), "安装包缺少{LICENSE_PATH}");
        if platform.is_windows() {
            ensure!(read.entries.contains_key("dxcompiler.dll"), "Windows安装包缺少dxcompiler.dll");
            ensure!(read.entries.contains_key("LICENSE-LLVM.txt"), "Windows安装包缺少LICENSE-LLVM.txt");
        }
        let launcher_bytes = read.launcher_bytes.as_deref().context("缺少启动器二进制内容")?;
        ensure_launcher_bytes(platform, launcher_bytes)?;
    }
    Ok(read.installed)
}

/// Verifies `package` completely and extracts every file into `out_dir` with 0755/0644 modes.
pub fn extract(package: &Path, out_dir: &Path) -> Result<Installed> {
    let installed = verify_complete(package)?;
    let platform = Platform::parse(&installed.platform)?;
    let launcher_entry = platform.launcher_entry();
    std::fs::create_dir_all(out_dir).with_context(|| format!("创建解包目录失败: {}", out_dir.display()))?;
    let file = File::open(package).with_context(|| format!("打开安装包失败: {}", package.display()))?;
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::new(file)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        ensure!(entry.header().entry_type().is_file(), "安装包含非文件条目");
        let name = entry.path()?.to_string_lossy().replace('\\', "/");
        ensure!(
            name == INSTALLED_PATH || platform.is_allowed_path(&name),
            "解包拒绝不允许的路径: {name}"
        );
        let dest = out_dir.join(&name);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&dest).with_context(|| format!("写入{}失败", dest.display()))?;
        std::io::copy(&mut entry, &mut out)?;
        out.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if name == launcher_entry { 0o755 } else { 0o644 };
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = launcher_entry;
    }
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

/// `[package] version` of the launcher's `Cargo.toml` (decision D8: the Slint launcher has its
/// own version, from 6.8.0). The launcher's `build.rs` reads the same through Cargo.
pub fn launcher_version(cargo_toml: &Path) -> Result<String> {
    let text = std::fs::read_to_string(cargo_toml).with_context(|| format!("读取{}失败", cargo_toml.display()))?;
    let value: toml::Table = text.parse().with_context(|| format!("{}格式无效", cargo_toml.display()))?;
    let version = value
        .get("package")
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .with_context(|| format!("{}缺少[package] version", cargo_toml.display()))?;
    rdi_update_format::compare_versions(version, version)?;
    Ok(version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_MOD_CATALOG_PATH: &str = "runtime/mod_catalog.db";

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

    fn runtime_manifest(platform: Platform) -> String {
        let media = platform.media_platform();
        let zstd = platform.zstd_classifier();
        format!(
            r#"{{"schema":3,"mediaAbi":2,"zstd":["zstd-jni-1.5.7-23-{zstd}.jar"],"media":["rdi-media-{media}.jar"],"mediaNative":"rdi-media-{media}.jar","mediaPlatform":"{media}"}}"#
        )
    }

    fn fake_binary(platform: Platform) -> Vec<u8> {
        match platform {
            Platform::WindowsX64 => {
                let mut buf = vec![0u8; 80];
                buf[0..2].copy_from_slice(b"MZ");
                buf[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
                buf[64..68].copy_from_slice(b"PE\0\0");
                buf[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
                buf
            }
            Platform::LinuxX64 => {
                let mut buf = vec![0u8; 32];
                buf[0..4].copy_from_slice(b"\x7fELF");
                buf[4] = 2; // 64-bit
                buf[5] = 1; // little-endian
                buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
                buf
            }
            Platform::MacosArm64 => {
                let mut buf = vec![0u8; 32];
                buf[0..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]); // MH_MAGIC_64
                buf[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes()); // CPU_TYPE_ARM64
                buf
            }
        }
    }

    fn fixture_for(dir: &Path, platform: Platform) -> Inputs {
        let write = |name: &str, body: &[u8]| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            path
        };
        let manifest_json = runtime_manifest(platform);
        write("game-runtime/manifest.json", manifest_json.as_bytes());
        let manifest: RuntimeManifest = serde_json::from_str(&manifest_json).unwrap();
        for jar in manifest.zstd.iter().chain(&manifest.media) {
            write(&format!("game-runtime/{jar}"), jar.as_bytes());
        }
        write("game-runtime/stale-0.1.jar", b"not in the manifest");
        Inputs {
            platform,
            version: "6.8.5".into(),
            launcher: write(platform.launcher_entry(), &fake_binary(platform)),
            dxcompiler: platform.is_windows().then(|| write("dxcompiler.dll", b"dll")),
            dxc_license: platform.is_windows().then(|| write("LICENSE-LLVM.txt", b"llvm")),
            license: write("LICENSE", b"gpl"),
            game_runtime: dir.join("game-runtime"),
        }
    }

    fn fixture(dir: &Path) -> Inputs {
        fixture_for(dir, Platform::WindowsX64)
    }

    #[test]
    fn jar_slots_drop_the_version() {
        assert_eq!(jar_slot("kotlin-stdlib-2.4.21.jar"), "kotlin-stdlib");
        assert_eq!(jar_slot("kotlinx-coroutines-core-jvm-1.11.0.jar"), "kotlinx-coroutines-core-jvm");
        assert_eq!(jar_slot("zstd-jni-1.5.7-23-win_amd64.jar"), "zstd-jni");
    }

    #[test]
    fn plan_takes_manifest_jars_only_with_unique_slots() {
        let dir = TempDir::new("plan");
        let items = plan(&fixture(&dir.0)).unwrap();
        let paths: Vec<&str> = items.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.windows(2).all(|w| w[0] < w[1]), "{paths:?}");
        assert!(!paths.iter().any(|p| p.contains("stale")));
        assert_eq!(items.len(), 5 + 2);
        let slot = |path: &str| items.iter().find(|i| i.path.ends_with(path)).unwrap().slot.as_str();
        assert_eq!(slot("start.exe"), "launcher");
        assert_eq!(slot("/rdi-media-windows-x64.jar"), "rdi-media");
        assert_eq!(slot("/zstd-jni-1.5.7-23-win_amd64.jar"), "zstd-jni");
    }

    #[test]
    fn jars_sit_in_sha1_folders_named_by_the_rewritten_manifest() {
        let dir = TempDir::new("jar-folders");
        let items = plan(&fixture(&dir.0)).unwrap();
        // The fixture jar's content is its own name.
        let binding = items.iter().find(|i| i.path.ends_with("/rdi-media-windows-x64.jar")).unwrap();
        let folder = &rdi_update_format::sha1_hex(b"rdi-media-windows-x64.jar")[..10];
        assert_eq!(binding.path, format!("runtime/game-runtime/{folder}/rdi-media-windows-x64.jar"));
        let manifest = items.iter().find(|i| i.path == "runtime/game-runtime/manifest.json").unwrap();
        let value: serde_json::Value = serde_json::from_slice(&manifest.source.read().unwrap()).unwrap();
        assert_eq!(value["media"][0], format!("{folder}/rdi-media-windows-x64.jar"));
        assert_eq!(value["mediaPlatform"], "windows-x64");
        let native = value["mediaNative"].as_str().unwrap();
        assert!(native.ends_with("/rdi-media-windows-x64.jar"), "{native}");
        assert!(value["media"].as_array().unwrap().iter().any(|m| m == native));
        for list in ["zstd", "media"] {
            for name in value[list].as_array().unwrap() {
                let path = format!("runtime/game-runtime/{}", name.as_str().unwrap());
                assert!(items.iter().any(|i| i.path == path), "{path}");
            }
        }
    }

    #[test]
    fn repacking_a_legacy_export_omits_the_agent_and_its_manifest_entry() {
        let dir = TempDir::new("retired-agent");
        let inputs = fixture(&dir.0);
        let path = inputs.game_runtime.join("manifest.json");
        let mut old: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        old["forgeguard"] = "forgeguard.jar".into();
        std::fs::write(path, old.to_string()).unwrap();
        std::fs::write(inputs.game_runtime.join("forgeguard.jar"), b"legacy").unwrap();
        let items = plan(&inputs).unwrap();
        assert!(!items.iter().any(|i| i.path.ends_with("forgeguard.jar")));
        let manifest = items.iter().find(|i| i.path == GAME_RUNTIME_MANIFEST_PATH).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&manifest.source.read().unwrap()).unwrap();
        assert!(value.get("forgeguard").is_none());
    }

    #[test]
    fn plan_refuses_a_missing_jar() {
        let dir = TempDir::new("missing");
        let inputs = fixture(&dir.0);
        std::fs::remove_file(inputs.game_runtime.join("rdi-media-windows-x64.jar")).unwrap();
        let error = plan(&inputs).unwrap_err();
        assert!(format!("{error:#}").contains("rdi-media-windows-x64.jar"), "{error:#}");
    }

    #[test]
    fn plan_refuses_two_files_in_one_slot() {
        let dir = TempDir::new("slots");
        let inputs = fixture(&dir.0);
        let manifest = runtime_manifest(Platform::WindowsX64)
            .replace(r#""zstd":["#, r#""zstd":["zstd-jni-1.5.6-win_amd64.jar","#);
        std::fs::write(inputs.game_runtime.join("manifest.json"), manifest).unwrap();
        std::fs::write(inputs.game_runtime.join("zstd-jni-1.5.6-win_amd64.jar"), "a").unwrap();
        let error = plan(&inputs).unwrap_err();
        assert!(format!("{error:#}").contains("zstd-jni"), "{error:#}");
    }

    #[test]
    fn plan_refuses_a_launcher_needing_the_vc_runtime() {
        let dir = TempDir::new("crt");
        let inputs = fixture(&dir.0);
        let mut pe = fake_binary(Platform::WindowsX64);
        pe.extend_from_slice(b"KERNEL32.dll\0VCRUNTIME140.dll\0");
        std::fs::write(&inputs.launcher, pe).unwrap();
        let error = plan(&inputs).unwrap_err();
        assert!(format!("{error:#}").contains("VCRUNTIME140"), "{error:#}");
    }

    #[test]
    fn plan_validates_binary_architecture_dxc_and_platform_natives() {
        for platform in Platform::ALL {
            let dir = TempDir::new(&format!("arch-{platform}"));
            let inputs = fixture_for(&dir.0, platform);
            // Wrong binary architecture is rejected.
            let other = match platform {
                Platform::WindowsX64 => Platform::LinuxX64,
                Platform::LinuxX64 => Platform::MacosArm64,
                Platform::MacosArm64 => Platform::WindowsX64,
            };
            std::fs::write(&inputs.launcher, fake_binary(other)).unwrap();
            assert!(plan(&inputs).is_err(), "{platform} should reject {other} binary");

            // Restore binary, verify mismatched runtime manifest is rejected.
            std::fs::write(&inputs.launcher, fake_binary(platform)).unwrap();
            let wrong_dir = TempDir::new(&format!("wrong-rt-{platform}"));
            let wrong_rt = fixture_for(&wrong_dir.0, other);
            let mut bad_rt = fixture_for(&dir.0, platform);
            bad_rt.game_runtime = wrong_rt.game_runtime;
            assert!(plan(&bad_rt).is_err(), "{platform} should reject {other} game runtime");
        }

        // Unix refuses DXC arguments; Windows requires them.
        let dir = TempDir::new("unix-dxc");
        let mut linux = fixture_for(&dir.0, Platform::LinuxX64);
        let dll = dir.0.join("dxcompiler.dll");
        std::fs::write(&dll, b"dll").unwrap();
        linux.dxcompiler = Some(dll);
        assert!(plan(&linux).is_err());

        let dir_w = TempDir::new("win-no-dxc");
        let mut win = fixture(&dir_w.0);
        win.dxcompiler = None;
        assert!(plan(&win).is_err());
    }

    #[test]
    fn prepare_batch_matches_separate_candidates_and_isolates_failures() -> Result<()> {
        let dir = TempDir::new("batch");
        let mirror = dir.0.join("mirror");
        std::fs::create_dir(&mirror)?;
        let version = "6.8.6";
        for platform in Platform::ALL {
            let root = dir.0.join(platform.id());
            let inputs = fixture_for(&root, platform);
            let package = root.join("client.tar.zst");
            let items = plan(&inputs)?;
            let installed = write_package(&items, platform, &inputs.version, &package)?;
            crate::publish::publish_package(&package, &installed, &mirror, crate::publish::KEEP_VERSIONS)?;
            let mut launcher = fake_binary(platform);
            launcher.push(1);
            std::fs::write(&inputs.launcher, launcher)?;
            write_package(&items, platform, version, &package)?;
        }
        let run = |version: &str, platforms: &[Platform]| {
            let args = ["--mirror", mirror.to_str().unwrap(), "--version", version, "--root", dir.0.to_str().unwrap()];
            crate::run_prepare_batch(args.into_iter().chain(platforms.iter().map(|p| p.id())).map(str::to_owned))
        };
        assert!(run(version, &[]).is_err());
        assert!(run(version, &[Platform::LinuxX64, Platform::LinuxX64]).is_err());
        assert!(run("6.8.7", &Platform::ALL).is_err());
        for platform in Platform::ALL {
            assert!(!dir.0.join(platform.id()).join("prepared").exists());
        }
        let windows = dir.0.join(Platform::WindowsX64.id());
        let macos = dir.0.join(Platform::MacosArm64.id());
        let linux = dir.0.join(Platform::LinuxX64.id());
        let backup = dir.0.join("backup");
        std::fs::rename(&windows, &backup)?;
        std::fs::rename(macos.join("client.tar.zst"), macos.join("saved.tar.zst"))?;
        std::fs::write(macos.join("client.tar.zst"), b"broken")?;
        let error = run(version, &Platform::ALL).unwrap_err().to_string();
        assert!(error.find("windows-x64").unwrap() < error.find("macos-arm64").unwrap());
        assert!(linux.join("prepared/manifest.json").is_file());
        assert!(!windows.exists() && !macos.join("prepared").exists());
        std::fs::rename(&backup, &windows)?;
        std::fs::remove_file(macos.join("client.tar.zst"))?;
        std::fs::rename(macos.join("saved.tar.zst"), macos.join("client.tar.zst"))?;
        run(version, &Platform::ALL)?;
        run(version, &Platform::ALL)?;
        for platform in Platform::ALL {
            let root = dir.0.join(platform.id());
            let package = root.join("client.tar.zst");
            let separate = root.join("separate");
            crate::publish::prepare(&package, &verify_complete(&package)?, &mirror, &separate, platform, version)?;
            for name in ["baseline.txt", "manifest.json"] {
                assert_eq!(std::fs::read(root.join("prepared").join(name))?, std::fs::read(separate.join(name))?);
            }
        }
        Ok(())
    }

    #[test]
    fn package_round_trip_and_extract_for_all_platforms() {
        for platform in Platform::ALL {
            let dir = TempDir::new(&format!("package-{platform}"));
            let inputs = fixture_for(&dir.0, platform);
            let items = plan(&inputs).unwrap();
            let out = dir.0.join("out/client.tar.zst");
            let written = write_package(&items, platform, &inputs.version, &out).unwrap();
            assert!(!out.with_extension("zst.partial").exists());
            let read = verify_complete(&out).unwrap();
            assert_eq!(read, written);
            assert_eq!(read.version, "6.8.5");
            assert_eq!(read.platform, platform.id());
            let entry_name = platform.launcher_entry();
            let launcher = read.files.iter().find(|f| f.path == entry_name).unwrap();
            let expected_bin = fake_binary(platform);
            assert_eq!(launcher.sha1, rdi_update_format::sha1_hex(&expected_bin));
            assert_eq!(launcher.size, expected_bin.len() as u64);
            assert_eq!(launcher.slot, LAUNCHER_SLOT);
            let (_, entries) = read_package(&out).unwrap();
            assert!(!entries.contains_key(LEGACY_MOD_CATALOG_PATH));
            assert!(read.files.iter().all(|file| file.path != LEGACY_MOD_CATALOG_PATH));
            assert_eq!(entries[entry_name].mode, 0o755);
            for (path, info) in &entries {
                if path != entry_name {
                    assert_eq!(info.mode, 0o644, "{platform} {path}");
                }
            }
            if platform.is_unix() {
                assert!(!entries.contains_key("dxcompiler.dll"));
                assert!(!entries.contains_key("LICENSE-LLVM.txt"));
                assert!(!entries.contains_key("start.exe"));
            }

            let extracted_dir = dir.0.join("extracted");
            let extracted = extract(&out, &extracted_dir).unwrap();
            assert_eq!(extracted, written);
            assert!(extracted_dir.join(entry_name).is_file());
            assert!(extracted_dir.join(INSTALLED_PATH).is_file());
            assert!(extracted_dir.join(GAME_RUNTIME_MANIFEST_PATH).is_file());
        }
    }

    #[test]
    fn legacy_catalog_is_preserved_in_old_packages_and_omitted_from_new_manifests() {
        use crate::publish::{KEEP_VERSIONS, publish_package};

        let dir = TempDir::new("legacy-catalog");
        let inputs = fixture(&dir.0);
        let items = plan(&inputs).unwrap();
        let mut legacy_items = items.clone();
        let catalog = b"historical catalog";
        legacy_items.push(Item {
            path: LEGACY_MOD_CATALOG_PATH.into(),
            slot: "mod-catalog".into(),
            source: Source::Bytes(catalog.to_vec()),
        });
        let old = dir.0.join("old/client.tar.zst");
        let installed = write_package(&legacy_items, inputs.platform, &inputs.version, &old).unwrap();
        assert_eq!(verify_complete(&old).unwrap(), installed);

        let extracted = dir.0.join("extracted");
        assert_eq!(extract(&old, &extracted).unwrap(), installed);
        assert_eq!(std::fs::read(extracted.join(LEGACY_MOD_CATALOG_PATH)).unwrap(), catalog);
        let new = dir.0.join("new/client.tar.zst");
        write_package(&items, inputs.platform, "6.8.6", &new).unwrap();

        let mirror = dir.0.join("mirror");
        let old_report = publish_package(&old, &installed, &mirror, KEEP_VERSIONS).unwrap();
        let new_installed = verify_complete(&new).unwrap();
        let new_report = publish_package(&new, &new_installed, &mirror, KEEP_VERSIONS).unwrap();
        assert!(old_report.manifest.files.iter().any(|file| file.path == LEGACY_MOD_CATALOG_PATH));
        assert!(new_report.manifest.files.iter().all(|file| file.path != LEGACY_MOD_CATALOG_PATH));
    }

    #[test]
    fn complete_verification_still_requires_license_and_runtime() {
        let dir = TempDir::new("required-files");
        let inputs = fixture(&dir.0);
        let items = plan(&inputs).unwrap();
        let zstd = items.iter().find(|item| item.slot == "zstd-jni").unwrap();
        for missing in [LICENSE_PATH, GAME_RUNTIME_MANIFEST_PATH, &zstd.path] {
            let incomplete: Vec<_> = items.iter().filter(|item| item.path != missing).cloned().collect();
            let out = dir.0.join("client.tar.zst");
            write_package(&incomplete, inputs.platform, &inputs.version, &out).unwrap();
            let error = verify_complete(&out).unwrap_err();
            assert!(format!("{error:#}").contains(missing), "{error:#}");
        }
    }

    #[test]
    fn version_comes_from_the_launcher_cargo_toml() {
        let dir = TempDir::new("version");
        let path = dir.0.join("Cargo.toml");
        std::fs::write(&path, "[workspace]\nmembers = []\n\n[package]\nname = \"x\"\nversion = \"6.8.0\"\n").unwrap();
        assert_eq!(launcher_version(&path).unwrap(), "6.8.0");
        std::fs::write(&path, "[package]\nversion = \"6.8.0-beta\"\n").unwrap();
        assert!(launcher_version(&path).is_err());
        std::fs::write(&path, "[package]\nname = \"x\"\n").unwrap();
        assert!(launcher_version(&path).is_err());
        // The real launcher.
        let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        assert!(rdi_update_format::compare_versions(&launcher_version(&real).unwrap(), "6.8.0").unwrap().is_ge());
    }
}

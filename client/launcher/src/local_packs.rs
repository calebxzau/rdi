//! J2: the installed pack list, read from `mc/versions` like Kotlin `ModpackService.getLocalPackDirs`.
use crate::api::Client;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// Shown when `POST /modpack/infos` fails (J2 D3); local-only packs still show.
pub const INFO_ERROR: &str = "读取整合包信息失败";
const LOCAL_PREFIX: &str = "local_";
const INSTALLING_SUFFIX: &str = ".installing";
const LOCAL_INFO_FILE: &str = "rdi-local-pack.json";

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledPack {
    /// The version directory name, which Kotlin calls `versionId`.
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Remote packs: the directory suffix. Local packs: the Minecraft version, as Kotlin shows it.
    pub version: String,
    pub local: bool,
    pub latest: Option<String>,
    pub directory: PathBuf,
    /// The game version as `McVersion.mcVer` (`1.20.1`) and the loader as `ModLoader.name`
    /// (`forge`, `neoforge`, `Fabric`), as Kotlin `ModpackLocalDir.mcVersion`/`modLoader`.
    pub minecraft: String,
    pub loader: String,
    created_at: i64,
}

impl InstalledPack {
    pub(crate) fn install_time(&self) -> Option<chrono::DateTime<chrono::Local>> {
        chrono::DateTime::from_timestamp_millis(self.created_at)
            .filter(|_| self.created_at > 0)
            .map(|time| time.with_timezone(&chrono::Local))
    }
}

#[derive(Debug, Default)]
pub struct PackList {
    pub packs: Vec<InstalledPack>,
    pub error: String,
}

/// `rdi-local-pack.json`, written by Kotlin `LocalModpackStore`; unknown fields are ignored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalInfo {
    name: String,
    icon_url: Option<String>,
    mc_version: String,
    #[serde(default = "default_loader")]
    mod_loader: String,
    created_at: i64,
}
/// Kotlin `Modpack.BriefVo` defaults: `McVersion.V211` and `ModLoader.neoforge`.
fn default_mc_version() -> String {
    "V211".into()
}
fn default_loader() -> String {
    "neoforge".into()
}
/// The fields of Kotlin `Modpack.BriefVo` this list needs.
#[derive(Deserialize)]
struct Brief {
    #[serde(default, rename = "latestVersion")]
    latest: Option<String>,
    id: String,
    name: String,
    icon: Option<String>,
    #[serde(default = "default_mc_version", rename = "mcVer")]
    mc_ver: String,
    #[serde(default = "default_loader")]
    modloader: String,
}
#[derive(Debug, PartialEq)]
struct RemoteRef {
    version_id: String,
    modpack_id: String,
    ver_name: String,
    directory: PathBuf,
    created_at: i64,
}
#[derive(Debug, Default)]
struct Scan {
    remote: Vec<RemoteRef>,
    local: Vec<InstalledPack>,
}

pub fn versions_dir() -> PathBuf {
    let dir = crate::paths::data_dir().join("mc").join("versions");
    std::path::absolute(&dir).unwrap_or(dir)
}

/// Moves a scanned version directory to the system recycle bin, then removes its launch options.
pub fn trash_pack(directory: &Path, version_id: &str) -> Result<()> {
    ensure!(
        directory.parent() == Some(versions_dir().as_path())
            && directory.file_name().and_then(|name| name.to_str()) == Some(version_id),
        "整合包目录无效"
    );
    let metadata = directory.symlink_metadata().context("读取整合包目录失败")?;
    ensure!(metadata.is_dir() && !metadata.file_type().is_symlink(), "整合包目录无效");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        ensure!(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0, "整合包目录无效");
    }

    trash::delete(directory).context("移入回收站失败")?;
    match directory.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => anyhow::bail!("无法确认整合包目录已移入回收站"),
    }
    crate::pack_options::forget(&crate::data_db::current_path(), version_id)
        .context("整合包已移入回收站，清除启动设置失败")
}

pub async fn load(api: &Client) -> PackList {
    let root = versions_dir();
    let scan = match tokio::task::spawn_blocking(move || scan(&root)).await {
        Ok(Ok(scan)) => scan,
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "读取已安装整合包失败");
            return PackList { packs: vec![], error: format!("{error}") };
        }
        Err(error) => {
            tracing::error!(%error, "读取已安装整合包的任务失败");
            return PackList { packs: vec![], error: "读取整合包失败".into() };
        }
    };
    let mut ids: Vec<&str> = scan.remote.iter().map(|r| r.modpack_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    let briefs = if ids.is_empty() {
        Ok(vec![])
    } else {
        api.post::<Vec<Brief>>("/modpack/infos", &json!(ids)).await
    };
    if let Err(error) = &briefs
        && crate::pack_install::dm_cache::unavailable(error)
        && let Ok(source) = crate::pack_install::dm_cache::source(api.server())
    {
        let local = tokio::task::spawn_blocking(move || {
            let mut list = merge(Scan { local: scan.local, remote: vec![] }, Ok(vec![]));
            let versions = versions_dir();
            for entry in scan.remote {
                match crate::pack_install::dm_cache::lookup(&versions, &source, &entry.modpack_id, &entry.ver_name) {
                    Ok((pack, _)) => list.packs.push(InstalledPack {
                        id:entry.version_id, name:pack.name, icon:pack.icon, version:entry.ver_name,
                        local:false, latest:None, directory:entry.directory,
                        minecraft:mc_version_name(&pack.mc_ver).unwrap_or(&pack.mc_ver).to_owned(),
                        loader:pack.modloader, created_at:entry.created_at,
                    }),
                    Err(error) => {
                        tracing::warn!(%error, "本机缺少已核验的DM启动记录");
                        list.error = INFO_ERROR.into();
                    }
                }
            }
            list.packs.sort_by_key(|p| std::cmp::Reverse(p.created_at));
            list
        }).await;
        return local.unwrap_or_else(|error| PackList {packs:vec![],error:format!("读取本机安装记录失败 {error}")});
    }
    merge(scan, briefs)
}

fn merge(scan: Scan, briefs: Result<Vec<Brief>>) -> PackList {
    let mut error = String::new();
    let briefs: HashMap<String, Brief> = match briefs {
        Ok(briefs) => briefs.into_iter().map(|b| (b.id.to_ascii_lowercase(), b)).collect(),
        Err(cause) => {
            tracing::warn!(error = %format!("{cause:#}"), "读取已安装的RDI整合包信息失败");
            error = INFO_ERROR.into();
            HashMap::new()
        }
    };
    let installed: std::collections::HashSet<_> = scan
        .remote
        .iter()
        .map(|r| r.version_id.to_lowercase())
        .collect();
    let mut packs: Vec<InstalledPack> = scan
        .remote
        .into_iter()
        .filter_map(|r| {
            let Some(brief) = briefs.get(&r.modpack_id) else {
                if error.is_empty() {
                    tracing::warn!(dir = %r.version_id, "本地整合包在服务器不存在，将跳过该目录");
                }
                return None;
            };
            Some(InstalledPack {
                id: r.version_id,
                name: brief.name.clone(),
                icon: brief.icon.clone(),
                version: r.ver_name,
                local: false,
                latest: brief.latest.clone().filter(|v| {
                    crate::pack_install::check_ids(&r.modpack_id, v).is_ok()
                        && !installed.contains(&crate::pack_install::version_id(&r.modpack_id, v).to_lowercase())
                }),
                directory: r.directory,
                minecraft: mc_version_name(&brief.mc_ver).unwrap_or(&brief.mc_ver).to_owned(),
                loader: brief.modloader.clone(),
                created_at: r.created_at,
            })
        })
        .chain(scan.local)
        .collect();
    // Stable, newest first, as Kotlin `sortedByDescending(ModpackLocalDir::createTime)`.
    packs.sort_by_key(|p| std::cmp::Reverse(p.created_at));
    PackList { packs, error }
}

pub(crate) fn installed_version(path: &Path) -> bool {
    path.join("mods").is_dir() && !path.join(".rdi/retired.json").exists()
}

fn scan(root: &Path) -> Result<Scan> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Scan::default()),
        Err(e) => return Err(e).context("读取整合包目录失败"),
    };
    let mut scan = Scan::default();
    let mut local_dirs = vec![];
    for entry in entries {
        let entry = entry.context("读取整合包目录失败")?;
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        if path.join(".rdi/retired.json").try_exists()? {
            continue;
        }
        if let Some((modpack_id, ver_name)) = remote_name(&name) {
            if !installed_version(&path) {
                tracing::warn!(dir = %name, "整合包目录不完整，已保留原文件");
                continue;
            }
            scan.remote.push(RemoteRef {
                created_at: created_at(&path),
                modpack_id,
                ver_name,
                version_id: name,
                directory: path,
            });
        } else if v2_main(&name) {
            match crate::modpack_v2::install::installed(&path) {
                Ok(Some(m)) => scan.local.push(InstalledPack {
                    id: name, name: m.name, icon: None, local: false, latest: None,
                    version: format!("{} · Rev{}", m.version_name, m.revision.rev_id),
                    created_at: created_at(&path), directory: path,
                    minecraft: m.content.mc_version, loader: m.content.loader,
                }),
                Ok(None) => (),
                Err(error) => tracing::warn!(dir = %name, %error, "读取整合包修订失败"),
            }
        } else if name.starts_with(LOCAL_PREFIX) && !name.ends_with(INSTALLING_SUFFIX) {
            local_dirs.push((name, path));
        }
    }
    // Kotlin `LocalModpackStore.scan` sorts by name before reading.
    local_dirs.sort();
    for (name, path) in local_dirs {
        match read_local(&path) {
            Ok(info) => match mc_version_name(&info.mc_version) {
                Some(version) => scan.local.push(InstalledPack {
                    id: name,
                    name: info.name,
                    icon: info.icon_url,
                    version: version.into(),
                    local: true,
                    latest: None,
                    directory: path,
                    minecraft: version.into(),
                    loader: info.mod_loader,
                    created_at: info.created_at,
                }),
                None => tracing::warn!(dir = %name, version = %info.mc_version, "本地整合包的游戏版本未知，将跳过该目录"),
            },
            Err(error) => tracing::warn!(dir = %name, error = %format!("{error:#}"), "读取本地整合包失败，将跳过该目录"),
        }
    }
    Ok(scan)
}

pub(crate) fn v2_main(name: &str) -> bool {
    name.strip_prefix("v2-")
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .is_some_and(|id| id.get_version_num() == 7 && name == format!("v2-{id}"))
}

/// `^([0-9a-fA-F]{24})_(.+)$`, with the id lowercased as Kotlin `ObjectId.toHexString` does.
pub(crate) fn remote_name(name: &str) -> Option<(String, String)> {
    let (id, rest) = (name.get(..24)?, name.get(24..)?);
    let ver = rest.strip_prefix('_').filter(|v| !v.is_empty())?;
    id.bytes()
        .all(|b| b.is_ascii_hexdigit())
        .then(|| (id.to_ascii_lowercase(), ver.to_owned()))
}

fn read_local(dir: &Path) -> Result<LocalInfo> {
    let file = dir.join(LOCAL_INFO_FILE);
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("缺少本地整合包信息: {}", file.display()))?;
    serde_json::from_str(&text).context("本地整合包信息格式无效")
}

/// Kotlin `McVersion` entry names and their `mcVer`.
pub(crate) fn mc_version_name(entry: &str) -> Option<&'static str> {
    match entry {
        "V211" => Some("1.21.1"),
        "V201" => Some("1.20.1"),
        "V071" => Some("1.7.10"),
        _ => None,
    }
}

/// Kotlin `localPackCreateTime`: creation time, else last modified, in milliseconds.
fn created_at(path: &Path) -> i64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    meta.created()
        .or_else(|_| meta.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "68b314bbadaf52ddab96b5ed";

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rdi-j2-packs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn remote_names_follow_the_kotlin_pattern() {
        assert_eq!(remote_name(&format!("{ID}_1.0")), Some((ID.into(), "1.0".into())));
        assert_eq!(
            remote_name("68B314BBADAF52DDAB96B5ED_v 2_beta"),
            Some((ID.into(), "v 2_beta".into()))
        );
        assert_eq!(remote_name(&format!("{ID}_")), None);
        assert_eq!(remote_name(&format!("{ID}-1.0")), None);
        assert_eq!(remote_name("68b314bbadaf52ddab96b5eg_1.0"), None);
        assert_eq!(remote_name("1.21.1"), None);
        assert_eq!(remote_name("local_019a55b0"), None);
    }

    #[test]
    fn kotlin_written_local_pack_info_is_read() {
        let info: LocalInfo =
            serde_json::from_str(include_str!("../protocol/fixtures/rdi-local-pack.json")).unwrap();
        assert_eq!(info.name, "测试本地整合包");
        assert_eq!(info.icon_url.as_deref(), Some("https://example.com/icon.png"));
        assert_eq!(mc_version_name(&info.mc_version), Some("1.21.1"));
        assert_eq!(info.mod_loader, "neoforge");
        assert_eq!(info.created_at, 1762732800000);
    }

    #[test]
    fn scan_keeps_rdi_and_local_packs_and_skips_the_rest() {
        let root = temp();
        let fixture = include_str!("../protocol/fixtures/rdi-local-pack.json");
        for dir in [
            format!("{ID}_1.0/mods"),
            "local_good".into(),
            "local_good.installing".into(),
            "local_broken".into(),
            "local_unknown_version".into(),
            "1.21.1".into(),
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("local_good").join(LOCAL_INFO_FILE), fixture).unwrap();
        std::fs::write(root.join("local_good.installing").join(LOCAL_INFO_FILE), fixture).unwrap();
        std::fs::write(root.join("local_broken").join(LOCAL_INFO_FILE), "{").unwrap();
        std::fs::write(
            root.join("local_unknown_version").join(LOCAL_INFO_FILE),
            fixture.replace("V211", "V999"),
        )
        .unwrap();
        std::fs::write(root.join(format!("{ID}_file")), "").unwrap();

        let scan = scan(&root).unwrap();
        assert_eq!(scan.remote.len(), 1);
        assert_eq!(scan.remote[0].modpack_id, ID);
        assert_eq!(scan.remote[0].ver_name, "1.0");
        assert_eq!(scan.local.len(), 1);
        assert_eq!(scan.local[0].id, "local_good");
        assert_eq!(scan.local[0].version, "1.21.1");
        assert_eq!(scan.local[0].minecraft, "1.21.1");
        assert!(!scan.local[0].loader.is_empty());
        assert!(scan.local[0].local);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_versions_directory_is_an_empty_list() {
        let scan = scan(&temp().join("absent")).unwrap();
        assert!(scan.remote.is_empty() && scan.local.is_empty());
    }

    fn sample() -> Scan {
        let remote = |id: &str, ver: &str, created_at| RemoteRef {
            version_id: format!("{id}_{ver}"),
            modpack_id: id.into(),
            ver_name: ver.into(),
            directory: PathBuf::from(format!("{id}_{ver}")),
            created_at,
        };
        Scan {
            remote: vec![remote(ID, "1.0", 10), remote("aaaaaaaaaaaaaaaaaaaaaaaa", "2.0", 30)],
            local: vec![InstalledPack {
                id: "local_a".into(),
                name: "本地".into(),
                icon: None,
                version: "1.20.1".into(),
                local: true,
                latest: None,
                directory: PathBuf::from("local_a"),
                minecraft: "1.20.1".into(),
                loader: "forge".into(),
                created_at: 20,
            }],
        }
    }

    #[test]
    fn empty_version_directory_does_not_hide_update() {
        let root = crate::test_dir::TestDir::new("latest-pack");
        let v = root.join(format!("{ID}_2.0"));
        std::fs::create_dir_all(v.join("saves")).unwrap();
        std::fs::create_dir_all(root.join(format!("{ID}_1.0/mods"))).unwrap();
        assert_eq!(scan(&root).unwrap().remote.len(), 1);
        let latest = || {
            merge(
                scan(&root).unwrap(),
                Ok(vec![
                    serde_json::from_value(json!({"id":ID,"name":"包","latestVersion":"2.0"})).unwrap(),
                ]),
            )
            .packs
            .into_iter()
            .find(|p| p.version == "1.0")
            .unwrap()
            .latest
        };
        assert_eq!(latest().as_deref(), Some("2.0"));
        std::fs::create_dir_all(v.join("mods")).unwrap();
        assert_eq!(latest(), None);
        std::fs::create_dir_all(v.join(".rdi")).unwrap();
        std::fs::write(v.join(".rdi/retired.json"), "retired").unwrap();
        assert_eq!(latest().as_deref(), Some("2.0"));
    }

    #[test]
    fn merge_sorts_newest_first_and_skips_packs_the_server_does_not_know() {
        let list = merge(
            sample(),
            Ok(vec![serde_json::from_value(json!({"id": ID.to_uppercase(), "name": "测试包", "icon": "i", "mcVer": "V201", "modloader": "forge"})).unwrap()]),
        );
        assert_eq!(list.error, "");
        let ids: Vec<&str> = list.packs.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["local_a", "68b314bbadaf52ddab96b5ed_1.0"]);
        assert_eq!(list.packs[1].name, "测试包");
        assert_eq!(list.packs[1].version, "1.0");
        assert_eq!((list.packs[1].minecraft.as_str(), list.packs[1].loader.as_str()), ("1.20.1", "forge"));
        assert!(!list.packs[1].local);
    }

    #[test]
    fn a_failed_info_request_keeps_local_packs_and_reports_it() {
        let list = merge(sample(), Err(anyhow::anyhow!("无法连接服务器")));
        assert_eq!(list.error, INFO_ERROR);
        assert_eq!(list.packs.len(), 1);
        assert!(list.packs[0].local);
    }
}

//! Wire revisions are shared with ModpackInstallSnapshot.kt. Keep the two test vectors in sync.
use super::{
    archive::{MODPACK_LIMITS, normalize_safe_path},
    extras::Content,
    mods::{self, Mod},
};
use crate::digests::{Algorithm, Digest};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha1: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientManifest {
    pub modpack_id: String,
    pub version: String,
    pub files: Vec<FileEntry>,
    pub revision: String,
    #[serde(default)]
    pub empty_client_pack: bool,
    pub client_archive_size: u64,
    pub client_archive_sha1: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallSnapshot {
    #[serde(default)]
    pub publication_id: Option<String>,
    pub modpack_id: String,
    pub version: String,
    pub status: String,
    pub mc_ver: String,
    pub modloader: String,
    pub install_revision: String,
    pub manifest: ClientManifest,
    pub mods: Vec<Mod>,
    pub client_extras: Vec<Content>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformFile {
    pub relative_path: String,
    pub algorithm: Algorithm,
    pub digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledManifest {
    pub schema_version: u32,
    pub modpack_id: String,
    pub version: String,
    pub manifest_revision: String,
    pub install_revision: String,
    pub empty_client_pack: bool,
    pub include_extras: bool,
    pub official_client_files: Vec<FileEntry>,
    pub launcher_generated_files: Vec<FileEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_mods: Vec<Mod>,
    pub official_mods: Vec<PlatformFile>,
    pub official_extras: Vec<PlatformFile>,
    pub skipped_extra_paths: Vec<String>,
}

fn sha1(value: &str) -> Result<()> {
    ensure!(
        Digest::new(Algorithm::Sha1, value)?.value == value,
        "SHA-1格式无效"
    );
    Ok(())
}

pub(super) fn check_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut keys = HashSet::new();
    for path in paths {
        ensure!(
            !path.is_empty() && normalize_safe_path(path)? == path,
            "清单路径无效: {path}"
        );
        let key = path.to_lowercase();
        ensure!(key.split('/').next() != Some(".rdi"), "清单使用保留目录");
        for part in key.split('/') {
            let base = part.split('.').next().unwrap();
            ensure!(
                !part.ends_with([' ', '.'])
                    && !part.contains(['<', '>', '"', '|', '?', '*'])
                    && !part.chars().any(char::is_control)
                    && !matches!(base, "con" | "prn" | "aux" | "nul")
                    && !matches!(
                        base.as_bytes(),
                        [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
                    ),
                "清单文件名无效: {path}"
            );
        }
        ensure!(
            keys.insert(key) && keys.len() <= MODPACK_LIMITS.entries,
            "清单路径重复或过多: {path}"
        );
    }
    for key in &keys {
        for (i, _) in key.match_indices('/') {
            ensure!(!keys.contains(&key[..i]), "清单文件与目录冲突: {key}");
        }
    }
    Ok(())
}

pub(super) fn check_files(files: &[FileEntry]) -> Result<()> {
    check_paths(files.iter().map(|f| f.path.as_str()))?;
    let mut total = 0;
    for file in files {
        ensure!(
            file.side.is_none()
                && file.size <= MODPACK_LIMITS.entry
                && file.size <= MODPACK_LIMITS.total - total,
            "客户端清单条目无效"
        );
        total += file.size;
        sha1(&file.sha1)?;
    }
    Ok(())
}

impl ClientManifest {
    pub(super) fn content_revision(&self) -> String {
        let mut hash = Sha1::new();
        hash.update(format!(
            "RDI-PACK-MANIFEST-V2\0{}{}{}{}{}",
            self.modpack_id,
            self.version,
            self.empty_client_pack,
            self.client_archive_size,
            self.client_archive_sha1.as_deref().unwrap_or_default()
        ));
        let mut files: Vec<_> = self.files.iter().collect();
        files.sort_by(|a, b| a.path.encode_utf16().cmp(b.path.encode_utf16()));
        for f in files {
            hash.update(format!("{}\0{}\0{}\0\n", f.path, f.size, f.sha1));
        }
        format!("{:x}", hash.finalize())
    }

    pub fn validate(&self) -> Result<()> {
        check_files(&self.files)?;
        match (&self.client_archive_sha1, self.empty_client_pack) {
            (None, true) if self.files.is_empty() && self.client_archive_size == 0 => (),
            (Some(hash), false) if !self.files.is_empty() && self.client_archive_size > 0 => {
                sha1(hash)?
            }
            _ => anyhow::bail!("客户端压缩包信息不完整"),
        }
        ensure!(
            self.revision == self.content_revision(),
            "客户端清单校验失败"
        );
        Ok(())
    }
}

fn row(fields: &[&str]) -> String {
    fields.iter().map(|s| format!("{}:{s}", s.len())).collect()
}

impl InstallSnapshot {
    pub(super) fn revision(&self) -> String {
        let mut hash = Sha1::new();
        hash.update(format!("RDI-PACK-INSTALL-V1\0{}", self.manifest.revision));
        let mods =
            mods::client_installable(&self.mods, self.modloader.eq_ignore_ascii_case("fabric"));
        let mod_rows = mods
            .iter()
            .map(|m| {
                row(&[
                    "mod",
                    &m.platform,
                    &m.project_id,
                    &m.file_id,
                    &m.hash,
                    &m.slug,
                    &format!("{:?}", m.side).to_ascii_uppercase(),
                ])
            })
            .collect::<Vec<_>>();
        let extra_rows = self
            .client_extras
            .iter()
            .map(|e| {
                row(&[
                    "extra",
                    e.path.as_deref().unwrap_or_default(),
                    &format!("{:?}", e.platform),
                    &format!("{:?}", e.kind),
                    &e.project_id,
                    &e.file_id,
                    &e.hash,
                    &e.slug,
                    &format!("{:?}", e.side),
                    &e.required.to_string(),
                ])
            })
            .collect();
        for mut rows in [mod_rows, extra_rows] {
            rows.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            for item in rows {
                hash.update(item);
            }
        }
        format!("{:x}", hash.finalize())
    }

    pub fn validate(&self, id: &str, version: &str) -> Result<()> {
        ensure!(
            self.modpack_id == id
                && self.version == version
                && self.status == "OK"
                && self.manifest.modpack_id == id
                && self.manifest.version == version,
            "安装快照版本不匹配"
        );
        self.manifest.validate()?;
        ensure!(
            self.install_revision == self.revision(),
            "整合包版本校验失败"
        );
        Ok(())
    }
}

impl InstalledManifest {
    pub fn validate(&self, id: &str, version: &str) -> Result<()> {
        ensure!(
            self.schema_version == 1
                && self.modpack_id == id
                && self.version == version
                && self.empty_client_pack == self.official_client_files.is_empty(),
            "本地整合包记录无效"
        );
        sha1(&self.manifest_revision)?;
        sha1(&self.install_revision)?;
        check_files(&self.official_client_files)?;
        check_files(&self.launcher_generated_files)?;
        let official: HashSet<_> = self
            .official_client_files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        let generated: HashSet<_> = self
            .launcher_generated_files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        ensure!(
            generated == HashSet::from(["options.txt", "config/fancymenu/options.txt"]),
            "启动器配置记录无效"
        );
        check_paths(self.skipped_extra_paths.iter().map(String::as_str))?;
        ensure!(
            self.skipped_extra_paths
                .iter()
                .all(|p| official.contains(p.as_str())),
            "额外内容跳过记录无效"
        );
        ensure!(
            self.official_mods.iter().all(|f| f
                .relative_path
                .strip_prefix("mods/")
                .is_some_and(|p| !p.contains('/') && p.ends_with(".jar")))
                && self
                    .official_extras
                    .iter()
                    .all(|f| super::extras::normalize_path(&f.relative_path).is_ok())
                && (self.include_extras
                    || self.official_extras.is_empty() && self.skipped_extra_paths.is_empty()),
            "平台内容路径无效"
        );
        let platform = self.official_mods.iter().chain(&self.official_extras);
        for f in platform.clone() {
            ensure!(
                f.algorithm != Algorithm::Sha512
                    && Digest::new(f.algorithm, &f.digest)?.value == f.digest,
                "平台文件摘要无效"
            );
        }
        check_paths(
            official
                .union(&generated)
                .copied()
                .chain(platform.map(|f| f.relative_path.as_str())),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn revision_vector() {
        let mut snap: InstallSnapshot = serde_json::from_value(json!({
            "modpackId":"pack","version":"v","status":"OK","mcVer":"V201","modloader":"forge",
            "installRevision":"6e18f0a73693bdd48f0591e54dab980a6f933b1d",
            "manifest":{"modpackId":"pack","version":"v","clientArchiveSize":42,"clientArchiveSha1":"a".repeat(40),
                "revision":"fed2fa62adc68ec111c570cce8adef209b8b39a9","files":[
                {"path":"中文","size":2,"sha1":"c".repeat(40)},{"path":"a","size":1,"sha1":"b".repeat(40)}]},
            "mods":[{"platform":"mr","projectId":"p","fileId":"f","slug":"示例","hash":"abc"},
                {"platform":"cf","projectId":"2","fileId":"3","slug":"two","hash":"42","side":"CLIENT"}],
            "clientExtras":[{"platform":"Modrinth","type":"ResPack","projectId":"a","fileId":"b","slug":"tex","hash":"def","side":"Client","required":false}]
        })).unwrap();
        snap.validate("pack", "v").unwrap();
        snap.mods.reverse();
        snap.validate("pack", "v").unwrap();
        snap.mods[0].hash.push('1');
        assert!(snap.validate("pack", "v").is_err());
        let m = &mut snap.manifest;
        m.files.clear();
        m.client_archive_size = 0;
        m.client_archive_sha1 = None;
        m.revision = m.content_revision();
        assert!(m.validate().is_err());
        m.empty_client_pack = true;
        m.revision = m.content_revision();
        m.validate().unwrap();
    }

    #[test]
    fn installed_files_keep_raw_and_generated_digests_separate() {
        let file = |path: &str, hash: &str| json!({"path":path,"size":12,"sha1":hash.repeat(40)});
        let mut baseline: InstalledManifest = serde_json::from_value(json!({
            "schemaVersion":1, "modpackId":"pack","version":"v","includeExtras":true,"emptyClientPack":false,
            "manifestRevision":"a".repeat(40),"installRevision":"b".repeat(40),
            "officialClientFiles":[file("options.txt","a"), file("shaderpacks/kept.zip","b")],
            "launcherGeneratedFiles":[file("options.txt","c"), file("config/fancymenu/options.txt","d")],
            "officialMods":[{"relativePath":"mods/a.jar","algorithm":"Murmur2","digest":"123"}],
            "officialExtras":[{"relativePath":"resourcepacks/a.zip","algorithm":"Sha256","digest":"f".repeat(64)}],
            "skippedExtraPaths":["shaderpacks/kept.zip"]
        })).unwrap();
        baseline.validate("pack", "v").unwrap();
        assert!(baseline.validate("pack", "other").is_err());
        baseline.official_mods[0].digest = "abc".into();
        assert!(baseline.validate("pack", "v").is_err());
        baseline.official_mods[0].digest = "123".into();
        baseline.official_extras[0].relative_path = "MODS/a.jar".into();
        assert!(baseline.validate("pack", "v").is_err());
    }

    #[test]
    fn reject_unsafe_paths() {
        for paths in [
            vec![".RDI/a"],
            vec!["a/../x"],
            vec!["mods/A", "MODS/a"],
            vec!["x/y", "X"],
            vec!["a/CON.txt"],
            vec!["test."],
        ] {
            assert!(check_paths(paths.into_iter()).is_err());
        }
    }
}

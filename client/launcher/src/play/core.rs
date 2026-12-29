//! The installed name is stable. Only release metadata depends on the loader.
use crate::api::server::ServerApi;
use crate::content_store::{Request, Store};
use crate::digests::{Algorithm, Digest};
use crate::download::{Progress, Source};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use rdi_update_format::core::{FILE, Manifest, SLUGS, managed};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub fn slug(mc_version: &str, loader: &str) -> String {
    format!("{mc_version}-{}", loader.to_lowercase())
}

fn slug_lock(slug: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(slug.to_owned())
        .or_default()
        .clone()
}

fn candidates(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    let mut files = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if managed(&entry.file_name().to_string_lossy()) {
            ensure!(
                entry.file_type()?.is_file(),
                "RDI核心路径不是普通文件：{}",
                entry.path().display()
            );
            files.push(entry.path());
        }
    }
    Ok(files)
}

pub fn check_offline(dir: &Path) -> Result<()> {
    ensure!(
        candidates(dir)?.len() <= 1,
        "检测到多个RDI核心，请先联网启动一次以完成迁移"
    );
    Ok(())
}

struct Installed {
    current: Option<PathBuf>,
    obsolete: Vec<PathBuf>,
}

fn inspect(dir: &Path, manifest: &Manifest) -> Result<Installed> {
    let target = dir.join(FILE);
    let mut current = None;
    let mut obsolete = Vec::new();
    for path in candidates(dir)? {
        let matches = fs::metadata(&path)?.len() == manifest.size
            && crate::mc_install::sha1_file(&path)? == manifest.sha1;
        if !matches {
            let id = crate::upload::jar_meta::read(&path).and_then(|meta| meta.mod_id);
            ensure!(
                id.as_deref() == Some("rdi"),
                "无法确认文件属于RDI核心，请先移出：{}",
                path.display()
            );
        }
        if matches && (current.is_none() || path == target) {
            if let Some(old) = current.replace(path) {
                obsolete.push(old);
            }
        } else if path != target {
            obsolete.push(path);
        }
    }
    Ok(Installed { current, obsolete })
}

fn install(
    dir: &Path,
    installed: Installed,
    blob: Option<&Path>,
    manifest: &Manifest,
    cancel: &Cancellation,
) -> Result<()> {
    let target = dir.join(FILE);
    cancel.check()?;
    if let Some(source) = installed.current {
        if source != target {
            fs::rename(source, &target)?;
        }
    } else {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".rdi-core-{}.tmp", uuid::Uuid::now_v7()));
        let mut file = fs::File::create_new(&tmp)?;
        let result = (|| -> Result<()> {
            let input = fs::File::open(blob.context("缺少RDI核心压缩包")?)?;
            manifest.decode(std::io::BufReader::new(input), &mut file, || cancel.check())?;
            file.sync_all()?;
            drop(file);
            cancel.check()?;
            fs::rename(&tmp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
    }
    // A restart after rename observes a valid target and repeats only this cleanup.
    // On case-insensitive volumes a case-only variant can already be gone after rename.
    let remaining = candidates(dir)?;
    ensure!(remaining.contains(&target), "RDI核心安装失败");
    for old in remaining.into_iter().filter(|path| path != &target) {
        ensure!(
            installed.obsolete.contains(&old),
            "RDI核心文件已变化，请重新启动"
        );
        fs::remove_file(&old)
            .with_context(|| format!("无法清理旧核心，请关闭游戏后重试：{}", old.display()))?;
    }
    Ok(())
}

fn verify_cached(dir: &Path, receipt: &Path, url: &str) -> Result<()> {
    let (source, manifest): (String, Manifest) = serde_json::from_slice(
        &fs::read(receipt).context("核心发布端不可用，需要联网更新一次RDI核心")?,
    )?;
    ensure!(source == url, "核心发布端已变更，请联网更新");
    manifest.validate("1.21.1-neoforge")?;
    let installed = inspect(dir, &manifest)?;
    ensure!(
        installed.current.as_ref() == Some(&dir.join(FILE)) && installed.obsolete.is_empty(),
        "本机核心与最新发布记录不一致，请联网更新"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn prepare(
    server: &ServerApi,
    store: &Store,
    mods_dir: &Path,
    slug: &str,
    cancel: &Cancellation,
    running: &(dyn Fn() -> bool + Sync),
    status: &(dyn Fn(String) + Sync),
    progress: &(dyn Fn(Progress) + Sync),
) -> Result<bool> {
    ensure!(SLUGS.contains(&slug), "不支持的RDI核心版本：{slug}");
    let lock = slug_lock(slug);
    let _guard = lock.lock().await;
    cancel.check()?;
    status("检查RDI核心版本...".into());
    let url = server.file_url(&format!("/update/mc/{slug}/manifest"));
    let response = server
        .clients.public()
        .get(&url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await;
    ensure!(SLUGS.contains(&slug), "未知的游戏核心版本");
    let receipt = store
        .root
        // A pre-isolation receipt cannot authorize offline play with the new launch arguments.
        .join("core-receipts-v2")
        .join(format!("{slug}.json"));
    let manifest: Manifest = match response {
        Ok(response) => {
            ensure!(
                response.status() == reqwest::StatusCode::OK,
                "核心发布端返回HTTP{}",
                response.status()
            );
            response.json().await?
        }
        Err(error) if slug == "1.21.1-neoforge" && (error.is_connect() || error.is_timeout()) => {
            let dir = mods_dir.to_owned();
            tokio::task::spawn_blocking(move || verify_cached(&dir, &receipt, &url)).await??;
            cancel.check()?;
            status("核心发布端暂不可用，已核验本机核心版本及文件摘要".into());
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    manifest.validate(slug)?;
    // Record a newer requirement before attempting a download. If the download
    // fails, an older installed file must no longer pass the offline check.
    if slug == "1.21.1-neoforge" {
        crate::pack_install::tx::atomic(&receipt, &(&url, &manifest))
            .context("无法保存最新核心版本要求")?;
    }
    let dir = mods_dir.to_owned();
    let m = manifest.clone();
    let installed = tokio::task::spawn_blocking(move || inspect(&dir, &m)).await??;
    if installed.current.as_ref() == Some(&mods_dir.join(FILE)) && installed.obsolete.is_empty() {
        return Ok(false);
    }
    ensure!(!running(), "请关闭正在运行的同一整合包，再更新RDI核心");
    let fetched = if installed.current.is_none() {
        status("下载RDI核心...".into());
        let url = server.file_url(&format!("/update/mc/blob/{}", manifest.compressed_sha1));
        let request = Request {
            id: format!("rdi-mc-core:{slug}"),
            relative_path: format!("{FILE}.zst"),
            size: Some(manifest.compressed_size),
            digests: vec![Digest::new(Algorithm::Sha1, &manifest.compressed_sha1)?],
            sources: vec![Source {
                headers: Default::default(),
                server: None,
                url,
            }],
        };
        Some(store.fetch(&request, cancel, progress).await?)
    } else {
        None
    };
    ensure!(!running(), "请关闭正在运行的同一整合包，再更新RDI核心");
    let dir = mods_dir.to_owned();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        install(
            &dir,
            installed,
            fetched.as_ref().map(|f| f.path.as_path()),
            &manifest,
            &cancel,
        )
    })
    .await??;
    status("RDI核心已同步".into());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use rdi_update_format::sha1_hex;
    use std::io::Write;

    fn fixture() -> (Manifest, Vec<u8>) {
        let bytes = zstd::encode_all(&b"current"[..], 1).unwrap();
        (
            Manifest {
                schema: 1,
                file: FILE.into(),
                slug: SLUGS[0].into(),
                encoding: "zstd".into(),
                size: 7,
                sha1: sha1_hex(b"current"),
                compressed_size: bytes.len() as u64,
                compressed_sha1: sha1_hex(&bytes),
            },
            bytes,
        )
    }

    #[test]
    fn offline_core_requires_exact_origin_slug_and_installed_bytes() -> Result<()> {
        let dir = TestDir::new("core-receipt");
        let receipt = dir.join("receipt.json");
        let (mut m, _) = fixture();
        fs::write(dir.join(FILE), b"current")?;
        assert!(verify_cached(&dir, &receipt, "primary").is_err());
        crate::pack_install::tx::atomic(&receipt, &("primary", &m))?;
        assert!(verify_cached(&dir, &receipt, "primary").is_err());
        m.slug = "1.21.1-neoforge".into();
        crate::pack_install::tx::atomic(&receipt, &("primary", &m))?;
        verify_cached(&dir, &receipt, "primary")?;
        assert!(verify_cached(&dir, &receipt, "other").is_err());
        fs::write(dir.join(FILE), b"changed")?;
        assert!(verify_cached(&dir, &receipt, "primary").is_err());
        Ok(())
    }

    fn legacy(path: &Path) -> Result<()> {
        let mut zip = zip::ZipWriter::new(fs::File::create(path)?);
        zip.start_file("mcmod.info", zip::write::SimpleFileOptions::default())?;
        zip.write_all(br#"{"modList":[{"modid":"rdi"}]}"#)?;
        zip.finish()?;
        Ok(())
    }

    #[test]
    fn migrate_without_download_and_resume_cleanup() -> Result<()> {
        let dir = TestDir::new("core-migration");
        let (m, _) = fixture();
        let old = dir.join("RDI-5-MC-CLIENT-1.7.10-FORGE.jar");
        fs::write(&old, b"current")?;
        check_offline(&dir)?;
        install(&dir, inspect(&dir, &m)?, None, &m, &Cancellation::default())?;
        assert!(!old.exists());
        legacy(&old)?;
        assert!(check_offline(&dir).is_err());
        install(&dir, inspect(&dir, &m)?, None, &m, &Cancellation::default())?;
        assert_eq!(fs::read(dir.join(FILE))?, b"current");
        assert!(!old.exists());
        fs::write(&old, b"unrelated")?;
        assert!(inspect(&dir, &m).is_err());
        assert_eq!(fs::read(old)?, b"unrelated");
        Ok(())
    }

    #[test]
    #[ignore = "requires packCore output from all four Minecraft builds"]
    fn migrate_packaged_jars() -> Result<()> {
        for slug in SLUGS {
            let build = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../mc")
                .join(slug)
                .join("build");
            let release = build.join("core-release");
            let dir = TestDir::new("core-real");
            let name = format!("rdi-5-mc-client-{slug}.jar");
            fs::copy(build.join("libs").join(&name), dir.join(&name))?;
            let m: Manifest =
                serde_json::from_slice(&fs::read(release.join(format!("{slug}.json")))?)?;
            m.validate(slug)?;
            let blob = release.join(format!("rdi-core-{slug}.jar.zst"));
            let state = inspect(&dir, &m)?;
            assert!(state.current.is_none());
            install(&dir, state, Some(&blob), &m, &Cancellation::default())?;
            assert_eq!(candidates(&dir)?, vec![dir.join(FILE)]);
            assert_eq!(inspect(&dir, &m)?.current, Some(dir.join(FILE)));
            assert_eq!(
                fs::read(dir.join(FILE))?,
                fs::read(release.join(format!("rdi-core-{slug}.jar")))?
            );
        }
        Ok(())
    }

    #[test]
    fn preserve_installed_core_on_bad_download() -> Result<()> {
        let dir = TestDir::new("core-install");
        let target = dir.join(FILE);
        legacy(&target)?;
        let before = fs::read(&target)?;
        let (m, bytes) = fixture();
        let blob = dir.join("cache");
        fs::write(&blob, &bytes[..bytes.len() - 1])?;
        assert!(
            install(
                &dir,
                inspect(&dir, &m)?,
                Some(&blob),
                &m,
                &Cancellation::default()
            )
            .is_err()
        );
        assert_eq!(fs::read(&target)?, before);
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        fs::write(&blob, bytes)?;
        install(
            &dir,
            inspect(&dir, &m)?,
            Some(&blob),
            &m,
            &Cancellation::default(),
        )?;
        assert_eq!(fs::read(target)?, b"current");
        Ok(())
    }
}

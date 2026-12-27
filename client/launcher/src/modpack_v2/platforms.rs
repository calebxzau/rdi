use crate::{
    api::Client,
    catalog::transport::HttpTransport,
    content_store::{Request, Store},
    digests::{Algorithm, Digest},
    download::{Downloader, Source},
    tasks::Cancellation,
    upload::platform::Platforms,
};
use anyhow::{Context, Result, ensure};
use rdi_modpack::{Item, Platform};
use std::{collections::HashMap, path::Path, sync::Arc};

pub(super) fn digest(item: &Item) -> Result<Digest> {
    let algo = match item.platform {
        Platform::CurseForge => Algorithm::Murmur2,
        Platform::Modrinth => Algorithm::Sha1,
        Platform::GitHub => Algorithm::Sha256,
    };
    Digest::new(algo, &item.hash)
}

fn source(item: &Item, url: String) -> Result<Source> {
    let parsed = reqwest::Url::parse(&url)?;
    let host = parsed.host_str().unwrap_or_default();
    let allowed = match item.platform {
        Platform::GitHub => host == "github.com",
        Platform::CurseForge => host == "forgecdn.net" || host.ends_with(".forgecdn.net"),
        Platform::Modrinth => host == "cdn.modrinth.com",
    };
    ensure!(
        allowed
            && parsed.scheme() == "https"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.port().is_none(),
        "平台返回了无效的下载地址"
    );
    Ok(Source {
        url,
        server: None,
        headers: Default::default(),
    })
}

pub(super) async fn materialize(
    api: &Client,
    store: Store,
    items: &[Item],
    dest: &Path,
    cancel: &Cancellation,
) -> Result<()> {
    let platforms = Platforms::new(Arc::new(HttpTransport::new(api.http.clone(), false)));
    for group in items.chunks(100) {
        cancel.check()?;
        let cache = store.clone();
        let data = group.to_vec();
        let c = cancel.clone();
        let cached = tokio::task::spawn_blocking(move || {
            data.iter()
                .map(|item| {
                    item.validate()?;
                    Ok(cache
                        .verified_cache(&digest(item)?, item.file_size, &c)?
                        .is_some())
                })
                .collect::<Result<Vec<_>>>()
        })
        .await??;
        let mut cf = vec![];
        let mut mr = vec![];
        for (_, item) in group.iter().enumerate().filter(|(i, _)| !cached[*i]) {
            match item.platform {
                Platform::CurseForge => cf.push(item.file_id.parse::<i64>()?),
                Platform::Modrinth => mr.push(item.hash.clone()),
                Platform::GitHub => {}
            }
            cancel.check()?;
        }
        let curse = platforms
            .cf_files(&cf)
            .await?
            .into_iter()
            .map(|f| (f.id.to_string(), f))
            .collect::<HashMap<_, _>>();
        let modrinth = platforms.mr_versions(&mr).await?;
        let mut requests = vec![];
        for (index, item) in group.iter().enumerate() {
            let missing = || {
                format!(
                    "找不到平台原件 {} {:?} {}/{}",
                    item.target_path, item.platform, item.project_id, item.file_id
                )
            };
            let mut sources = vec![];
            if !cached[index] {
                let url = match item.platform {
                    Platform::CurseForge => {
                        let file = curse
                            .get(&item.file_id)
                            .filter(|f| {
                                f.mod_id.to_string() == item.project_id
                                    && f.file_fingerprint.to_string() == item.hash
                            })
                            .with_context(missing)?;
                        file.real_download_url()?
                    }
                    Platform::Modrinth => {
                        let version = modrinth
                            .get(&item.hash)
                            .filter(|v| v.project_id == item.project_id && v.id == item.file_id)
                            .with_context(missing)?;
                        version
                            .files
                            .iter()
                            .find(|f| f.hashes.get("sha1") == Some(&item.hash))
                            .with_context(missing)?
                            .url
                            .clone()
                    }
                    Platform::GitHub => format!(
                        "https://github.com/{}/releases/download/{}",
                        item.project_id, item.file_id
                    ),
                };
                sources.push(source(item, url)?);
            }
            requests.push(Request {
                id: item.target_path.clone(),
                relative_path: item.target_path.clone(),
                size: Some(item.file_size),
                digests: vec![digest(item)?],
                sources,
            });
        }
        store.materialize(&requests, dest, cancel, &|_| {}).await?;
    }
    Ok(())
}

pub(crate) async fn platform_files(
    api: &Client,
    items: &[Item],
    dest: &Path,
    cancel: &Cancellation,
) -> Result<()> {
    let store = Store {
        root: crate::paths::data_dir().join("dlc"),
        downloader: Downloader {
            http: api.http.clone(),
        },
    };
    materialize(api, store, items, dest, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{content_store::adopt, digests::hash, mcp::tests::FakeServer, test_dir::TestDir};
    use rdi_modpack::Kind;
    use std::fs;

    #[tokio::test]
    async fn reuse_verified_platform_files_under_new_names_without_network() -> Result<()> {
        let local = TestDir::new("mpv2-cache-reuse");
        let file = local.join("old.jar");
        fs::write(&file, b"platform original")?;
        let fake = FakeServer::new(vec![]);
        let api = fake.client();
        let store = Store {
            root: local.join("dlc"),
            downloader: Downloader {
                http: api.http.clone(),
            },
        };
        let cancel = Cancellation::default();
        let mut items = vec![];
        for (i, (platform, algorithm, project, id)) in [
            (Platform::CurseForge, Algorithm::Murmur2, "1", "2"),
            (Platform::Modrinth, Algorithm::Sha1, "abc", "def"),
            (
                Platform::GitHub,
                Algorithm::Sha256,
                "org/repo",
                "v1/file.jar",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let item = Item {
                platform,
                kind: Kind::Mod,
                project_id: project.into(),
                file_id: id.into(),
                slug: "test".into(),
                hash: hash(&file, algorithm, &cancel)?,
                file_size: fs::metadata(&file)?.len(),
                required: true,
                target_path: format!("mods/reused-{i}.jar"),
            };
            let root = store.root.clone();
            let original = file.clone();
            let d = digest(&item)?;
            tokio::task::spawn_blocking(move || adopt(&root, &original, &[d])).await??;
            items.push(item);
        }
        let dest = local.join("installed");
        fs::create_dir(&dest)?;
        materialize(&api, store, &items, &dest, &cancel).await?;
        for item in items {
            assert_eq!(
                fs::read(dest.join(&item.target_path))?,
                b"platform original"
            );
            assert!(source(&item, "https://rdi.invalid/mod/download/file".into()).is_err());
        }
        assert!(fake.hits.lock().unwrap().is_empty());
        Ok(())
    }
}

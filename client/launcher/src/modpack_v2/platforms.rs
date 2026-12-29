use crate::{
    api::Client,
    catalog::transport::HttpTransport,
    content_store::{Reporter, Request, Store},
    digests::{Algorithm, Digest},
    download::{Downloader, Source},
    tasks::{Cancellation, mods::Batch},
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

fn source(platform: Platform, url: String) -> Result<Source> {
    let parsed = reqwest::Url::parse(&url)?;
    ensure!(
        parsed
            .host_str()
            .is_some_and(|host| platform.allows_download_host(host))
            && parsed.scheme() == "https"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.port_or_known_default() == Some(443)
            && parsed.fragment().is_none(),
        "平台返回了无效的下载地址"
    );
    Ok(Source {
        url,
        server: None,
        headers: Default::default(),
    })
}

async fn platform_requests(
    platforms: &Platforms,
    store: &Store,
    items: &[Item],
    cancel: &Cancellation,
    batch: &Batch,
) -> Result<Vec<Request>> {
    cancel.check()?;
    batch.phase("校验平台文件");
    let cache = store.clone();
    let data = items.to_vec();
    let c = cancel.clone();
    let cached = tokio::task::spawn_blocking(move || {
        data.iter()
            .map(|item| {
                c.check()?;
                item.validate()?;
                Ok(cache
                    .verified_cache(&digest(item)?, item.file_size, &c)?
                    .is_some())
            })
            .collect::<Result<Vec<_>>>()
    })
    .await??;

    // Both lookups use POST bodies. Resolve the whole list before scheduling downloads.
    let mut cf = vec![];
    let mut mr = vec![];
    for (item, hit) in items.iter().zip(&cached) {
        if *hit {
            continue;
        }
        match item.platform {
            Platform::CurseForge => cf.push(item.file_id.parse::<i64>()?),
            Platform::Modrinth => mr.push(item.hash.clone()),
            Platform::GitHub => {}
        }
    }
    match (cf.is_empty(), mr.is_empty()) {
        (false, false) => batch.phase("查询CurseForge和Modrinth文件"),
        (false, true) => batch.phase("查询CurseForge文件"),
        (true, false) => batch.phase("查询Modrinth文件"),
        (true, true) => {}
    }
    let (curse, modrinth) = crate::download::cancellable(cancel, async {
        tokio::try_join!(platforms.cf_files(&cf), platforms.mr_versions(&mr))
    })
    .await?;
    let curse = curse
        .into_iter()
        .map(|f| (f.id.to_string(), f))
        .collect::<HashMap<_, _>>();
    let mut requests = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        cancel.check()?;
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
                            f.is_available != Some(false)
                                && f.mod_id.to_string() == item.project_id
                                && f.file_fingerprint.to_string() == item.hash
                        })
                        .with_context(missing)?;
                    rdi_modpack::curseforge_download_url(
                        file.id.try_into()?,
                        file.file_name.as_deref(),
                        file.download_url.as_deref(),
                    )?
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
            sources.push(source(item.platform, url)?);
        }
        requests.push(Request {
            id: item.target_path.clone(),
            relative_path: item.target_path.clone(),
            size: Some(item.file_size),
            digests: vec![digest(item)?],
            sources,
        });
    }
    Ok(requests)
}

async fn materialize(
    api: &Client,
    store: Store,
    items: &[Item],
    dest: &Path,
    cancel: &Cancellation,
    batch: &Batch,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let platforms = Platforms::new(Arc::new(HttpTransport::new(api.public_http(), false)));
    let requests = platform_requests(&platforms, &store, items, cancel, batch).await?;
    batch.phase("下载并校验平台文件");
    store
        .materialize_batch(&requests, dest, cancel, Reporter::Batch(batch))
        .await
}

pub(crate) async fn platform_files(
    api: &Client,
    items: &[Item],
    dest: &Path,
    cancel: &Cancellation,
    batch: &Batch,
) -> Result<()> {
    let store = Store {
        root: crate::paths::data_dir().join("dlc"),
        downloader: Downloader {
            http: api.public_http(),
        },
    };
    materialize(api, store, items, dest, cancel, batch).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{content_store::adopt, digests::hash, mcp::tests::FakeServer, test_dir::TestDir};
    use rdi_modpack::Kind;
    use std::fs;

    #[test]
    fn only_direct_platform_downloads_are_accepted() -> Result<()> {
        for host in ["cdn.modrinth.com", "cdn-raw.modrinth.com"] {
            let file = source(Platform::Modrinth, format!("https://{host}/a.jar"))?;
            assert!(file.server.is_none() && file.headers.is_empty());
        }
        for bad in [
            "https://cdn-raw.modrinth.com.invalid/a.jar",
            "http://cdn-raw.modrinth.com/a.jar",
            "https://user@cdn-raw.modrinth.com/a.jar",
            "https://cdn-raw.modrinth.com:8443/a.jar",
            "https://cdn.modrinth.com/a.jar#fragment",
        ] {
            assert!(source(Platform::Modrinth, bad.into()).is_err());
        }
        let fallback = rdi_modpack::curseforge_download_url(1234005, Some("a.jar"), None)?;
        source(Platform::CurseForge, fallback)?;
        assert!(
            source(
                Platform::CurseForge,
                "https://other.forgecdn.net/a.jar".into()
            )
            .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn full_manifest_uses_one_parallel_lookup_per_platform() -> Result<()> {
        use crate::catalog::{
            Platform as CatalogPlatform,
            transport::{Transport, TransportFuture},
        };
        use serde_json::{Value, json};
        use std::sync::atomic::{AtomicUsize, Ordering};

        const COUNT: usize = 130;
        struct Catalog {
            calls: AtomicUsize,
            both_started: tokio::sync::Barrier,
        }
        impl Transport for Catalog {
            fn request<'a>(
                &'a self,
                platform: CatalogPlatform,
                method: reqwest::Method,
                path: &'a str,
                _: Vec<(String, String)>,
                body: Option<Value>,
            ) -> TransportFuture<'a> {
                Box::pin(async move {
                    assert_eq!(method, reqwest::Method::POST);
                    assert!(self.calls.fetch_add(1, Ordering::Relaxed) < 2);
                    let body = body.unwrap();
                    self.both_started.wait().await;
                    match (platform, path) {
                        (CatalogPlatform::CurseForge, "mods/files") => {
                            let ids = body["fileIds"].as_array().unwrap();
                            assert_eq!(ids.len(), COUNT);
                            let files: Vec<_> = ids.iter().map(|id| json!({
                                "id": id, "modId": 1, "fileFingerprint": id, "fileName": "x.jar"
                            })).collect();
                            Ok(json!({"data": files}))
                        }
                        (CatalogPlatform::Modrinth, "version_files") => {
                            assert_eq!(body["algorithm"], "sha1");
                            let hashes = body["hashes"].as_array().unwrap();
                            assert_eq!(hashes.len(), COUNT);
                            let mut versions = json!({});
                            for hash in hashes {
                                versions[hash.as_str().unwrap()] = json!({
                                    "id": hash, "project_id": "1",
                                    "files": [{"url":"https://cdn.modrinth.com/x.jar","hashes":{"sha1":hash}}]
                                });
                            }
                            Ok(versions)
                        }
                        _ => panic!("unexpected lookup {platform:?} {path}"),
                    }
                })
            }
        }

        let transport = Arc::new(Catalog {
            calls: AtomicUsize::new(0),
            both_started: tokio::sync::Barrier::new(2),
        });
        let platforms = Platforms::new(transport.clone());
        let local = TestDir::new("mpv2-full-catalog");
        let store = Store {
            root: local.join("dlc"),
            downloader: Downloader {
                http: reqwest::Client::builder().no_proxy().build()?,
            },
        };
        let mut items = vec![];
        for i in 0..COUNT {
            for (platform, id) in [
                (Platform::CurseForge, (1_000_001 + i).to_string()),
                (Platform::Modrinth, format!("{i:040x}")),
            ] {
                items.push(Item {
                    platform,
                    kind: Kind::Mod,
                    project_id: "1".into(),
                    file_id: id.clone(),
                    slug: "test".into(),
                    target_path: format!("mods/{id}.jar"),
                    hash: id,
                    file_size: 1,
                    required: true,
                });
            }
        }
        let requests = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            platform_requests(
                &platforms,
                &store,
                &items,
                &Cancellation::default(),
                &Batch::new(items.len()),
            ),
        )
        .await??;
        assert_eq!(transport.calls.load(Ordering::Relaxed), 2);
        assert_eq!(requests.len(), items.len());
        for (request, item) in requests.iter().zip(&items) {
            assert_eq!(request.id, item.target_path);
            assert_eq!(request.sources.len(), 1);
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "Set RDI_TEST_V2_ITEMS to a JSON array of public V2 items to query both platforms without downloading files"]
    async fn live_manifest_lookups() -> Result<()> {
        let items: Vec<Item> =
            serde_json::from_slice(&fs::read(std::env::var("RDI_TEST_V2_ITEMS")?)?)?;
        ensure!(!items.is_empty(), "缺少平台文件");
        let local = TestDir::new("mpv2-live-catalog");
        let http = crate::http::Clients::from_dir(&local)?.public();
        let platforms = Platforms::new(Arc::new(HttpTransport::new(http.clone(), false)));
        let store = Store {
            root: local.join("dlc"),
            downloader: Downloader { http },
        };
        let requests = platform_requests(
            &platforms,
            &store,
            &items,
            &Cancellation::default(),
            &Batch::new(items.len()),
        )
        .await?;
        assert_eq!(requests.len(), items.len());
        assert!(requests.iter().all(|r| r.sources.len() == 1));
        for platform in [Platform::CurseForge, Platform::Modrinth] {
            let count = items
                .iter()
                .filter(|item| item.platform == platform)
                .count();
            eprintln!("{platform:?} resolved {count} files");
        }
        Ok(())
    }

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
                http: api.public_http(),
            },
        };
        let tasks = crate::tasks::Manager::default();
        let ctx = tasks.begin("下载".into(), "cache".into()).unwrap();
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
                hash: hash(&file, algorithm, &ctx.cancel)?,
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
        // Reuse the same digest across several turns of the download queue.
        for i in items.len()..101 {
            let mut item = items[0].clone();
            item.target_path = format!("mods/reused-{i}.jar");
            items.push(item);
        }
        let batch = Batch::new(items.len());
        batch.phase("校验平台文件");
        let work = materialize(&api, store, &items, &dest, &ctx.cancel, &batch);
        batch.watch_files(&ctx, work).await?;
        let snapshot = tasks.snapshot(ctx.id()).unwrap();
        assert_eq!(snapshot["fraction"], 1.);
        let message = snapshot["message"].as_str().unwrap();
        assert!(
            message.contains("101/101") && !message.contains("已接收"),
            "{message}"
        );
        for item in items {
            assert_eq!(
                fs::read(dest.join(&item.target_path))?,
                b"platform original"
            );
            assert!(
                source(
                    item.platform,
                    "https://rdi.invalid/mod/download/file".into()
                )
                .is_err()
            );
        }
        assert!(fake.hits.lock().unwrap().is_empty());
        Ok(())
    }
}

use super::*;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn item(platform: &str) -> PlatformItem {
    let (project_id, file_id, hash) = match platform {
        "curseforge" => ("123", "456", "4294967295".into()),
        "modrinth" => ("project", "version", "a".repeat(40)),
        "github" => (
            "author/repo",
            "v1/mod.jar",
            hex::encode(Sha256::digest(b"abc")),
        ),
        _ => unreachable!(),
    };
    PlatformItem {
        platform: platform.into(),
        r#type: "mod".into(),
        project_id: project_id.into(),
        file_id: file_id.into(),
        slug: "mod".into(),
        hash,
        file_size: 3,
        required: true,
        target_path: "mods/mod.jar".into(),
    }
}

#[test]
fn rejects_ambiguous_identifiers_and_non_official_urls() {
    for platform in ["curseforge", "modrinth", "github"] {
        let mut file = item(platform);
        validate(&file).unwrap();
        for id in ["", "a?b", "../file", "x%2fy", "a/b/c", "x#y", "x\\y"] {
            file.file_id = id.into();
            assert!(validate(&file).is_err());
        }
    }
    for url in [
        "http://cdn.modrinth.com/x",
        "https://cdn.modrinth.com.example.org/x",
        "https://user@cdn.modrinth.com/x",
        "https://cdn.modrinth.com:8443/x",
        "https://cdn.modrinth.com@127.0.0.1/x",
        "https://mod.mcimirror.top/x",
    ] {
        assert!(official_url(url, Platform::Modrinth).is_err());
    }
}

#[test]
fn curseforge_binds_file_to_project_and_checks_unsigned_fingerprint() {
    let file = item("curseforge");
    let mut response: CurseForgeResponse = serde_json::from_value(json!({"data":{
        "modId":123,"id":456,"fileLength":3,"fileFingerprint":4294967295u32,
        "isAvailable":true,"downloadUrl":"https://edge.forgecdn.net/files/mod.jar"
    }}))
    .unwrap();
    response.check(&file).unwrap();
    response.data.mod_id += 1;
    assert!(response.check(&file).is_err());
    response.data.mod_id -= 1;
    response.data.file_fingerprint -= 1;
    assert!(response.check(&file).is_err());
    response.data.file_fingerprint += 1;
    response.data.download_url = None;
    assert!(response.check(&file).is_err());
    let mut file = file;
    file.file_id = "1234005".into();
    response.data.id = 1234005;
    response.data.file_name = Some("原件 + test.jar".into());
    response.check(&file).unwrap();
    response.data.download_url = Some("".into());
    response.check(&file).unwrap();
    response.data.is_available = false;
    assert!(response.check(&file).is_err());
    response.data.is_available = true;
    response.data.download_url = Some("https://malicious.invalid/mod.jar".into());
    assert!(response.check(&file).is_err());
}

#[test]
fn modrinth_matches_the_same_file_for_both_size_and_sha1() {
    let file = item("modrinth");
    let mut response: ModrinthVersion = serde_json::from_value(json!({
        "id":"version","project_id":"project","files":[
        {"hashes":{"sha1":"b".repeat(40)},"size":3,"url":"https://cdn.modrinth.com/primary.jar"},
        {"hashes":{"sha1":file.hash},"size":4,"url":"https://cdn.modrinth.com/other.jar"}]
    }))
    .unwrap();
    assert!(response.check(&file).is_err());
    response.files[1].size = 3;
    response.check(&file).unwrap();
    response.files[1].url = "https://cdn-raw.modrinth.com/other.jar".into();
    response.check(&file).unwrap();
    response.project_id = "other".into();
    assert!(response.check(&file).is_err());
}

#[test]
fn github_digest_mismatch_cannot_fallback_to_download() {
    let file = item("github");
    let mut release: GitHubRelease = serde_json::from_value(json!({
        "tag_name":"v1","draft":false,"assets":[{
        "name":"mod.jar","size":3,"state":"uploaded","digest":format!("sha256:{}",file.hash),
        "browser_download_url":"https://github.com/author/repo/releases/download/v1/mod.jar"}]
    }))
    .unwrap();
    assert!(
        release
            .checked_download(&file, "v1", "mod.jar")
            .unwrap()
            .is_none()
    );
    release.assets[0].digest = Some("sha256:wrong".into());
    assert!(release.checked_download(&file, "v1", "mod.jar").is_err());
    release.assets[0].digest = None;
    assert!(
        release
            .checked_download(&file, "v1", "mod.jar")
            .unwrap()
            .is_some()
    );
    release.assets[0].browser_download_url =
        "https://github.com/other/repo/releases/download/v1/mod.jar".into();
    assert!(release.checked_download(&file, "v1", "mod.jar").is_err());
}

#[tokio::test]
async fn fallback_stream_checks_size_hash_and_redirects() {
    use axum::{Router, response::Redirect, routing::get};
    let app = Router::new()
        .route("/asset", get(|| async { "abc" }))
        .route(
            "/redirect",
            get(|| async { Redirect::temporary("https://example.org/asset") }),
        );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let client = Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .build()
        .unwrap();
    let mut file = item("github");
    let url = Url::parse(&format!("{base}/asset")).unwrap();
    check_asset(&client, url.clone(), &file).await.unwrap();
    file.file_size = 2;
    assert!(check_asset(&client, url.clone(), &file).await.is_err());
    file.file_size = 3;
    file.hash = "a".repeat(64);
    assert!(check_asset(&client, url, &file).await.is_err());
    let url = Url::parse(&format!("{base}/redirect")).unwrap();
    assert!(check_asset(&client, url, &file).await.is_err());
    server.abort();
}

#[test]
fn retry_after_supports_seconds_and_http_dates() {
    assert_eq!(
        retry_after(&"12".parse().unwrap()),
        Some(Duration::from_secs(12))
    );
    let future = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(30));
    let delay = retry_after(&future.parse().unwrap()).unwrap();
    assert!((28..=30).contains(&delay.as_secs()));
    assert!(retry_after(&"invalid".parse().unwrap()).is_none());
}

#[tokio::test]
async fn metadata_retries_transient_statuses_only_and_stops_after_three_attempts() {
    use axum::{Router, http::StatusCode, routing::get};
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let app = Router::new().route(
        "/file",
        get(move || {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            async move {
                let (status, after, body) = match n {
                    0 => (StatusCode::TOO_MANY_REQUESTS, "2", ""),
                    1 => (StatusCode::BAD_GATEWAY, "0", ""),
                    2 => (StatusCode::OK, "0", r#"{"id":123}"#),
                    3 => (StatusCode::NOT_FOUND, "0", ""),
                    4 => (StatusCode::OK, "0", "invalid json"),
                    5 => (StatusCode::SERVICE_UNAVAILABLE, "120", ""),
                    _ => (StatusCode::SERVICE_UNAVAILABLE, "0", ""),
                };
                (status, [(header::RETRY_AFTER, after)], body)
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/file", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let client = Client::builder().no_proxy().build().unwrap();
    let fetch = || metadata::<serde_json::Value>(client.get(&url));
    let start = tokio::time::Instant::now();
    assert_eq!(fetch().await.unwrap(), json!({"id":123}));
    assert!(start.elapsed() >= Duration::from_secs(4));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    for expected in [4, 5, 6, 9] {
        assert!(fetch().await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), expected);
    }
    server.abort();
}

#[tokio::test]
async fn interrupted_asset_restarts_from_zero_but_hash_mismatch_does_not_retry() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/asset", socket.local_addr().unwrap())).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = socket.accept().await.unwrap();
            let mut buffer = [0; 1024];
            stream.read(&mut buffer).await.unwrap();
            let n = seen.fetch_add(1, Ordering::SeqCst);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            stream
                .write_all(if n == 0 { b"a" } else { b"abc" })
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    let client = Client::builder().no_proxy().build().unwrap();
    let mut file = item("github");
    check_asset(&client, url.clone(), &file).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    file.hash = "0".repeat(64);
    assert!(check_asset(&client, url, &file).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    server.abort();
}

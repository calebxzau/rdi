use super::*;
use serde_json::json;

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
        assert!(official_url(url, "modrinth").is_err());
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

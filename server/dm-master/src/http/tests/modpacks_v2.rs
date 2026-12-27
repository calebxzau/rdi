use super::*;
use rdi_modpack as wire;
use serde_json::{Value, json};

async fn send(app: &Router, method: &str, path: &str, body: impl Into<Body>) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(
            header::CONTENT_TYPE,
            if path == "/hosts" || method == "PUT" {
                "application/octet-stream"
            } else {
                "application/json"
            },
        )
        .body(body.into())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| panic!("{method} {path} {status} {bytes:?}"))
}
async fn post(app: &Router, path: &str, data: &impl serde::Serialize) -> Value {
    send(app, "POST", path, serde_json::to_vec(data).unwrap()).await
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn publish_install_and_pin_on_the_player_router(pool: sqlx::PgPool) {
    let dir = tempdir().unwrap();
    let mut state = pg_state(test_config(dir.path()), pool.clone()).await;
    sqlx::raw_sql("CREATE VIEW modpack_upload_eligibility AS SELECT id, msid IS NOT NULL AS has_msid FROM account;
                  UPDATE account SET msid=uuidv7()").execute(&pool).await.unwrap();
    let settings = dm_config::Modpack {
        data_dir: dir.path().join("pack-test"),
        min_free_mib: 0,
        ..Default::default()
    };
    let service =
        modpacks::Service::open(pool.clone(), &settings, state.config.host_admins.clone()).unwrap();
    state.modpacks = Some(service.clone());
    let unauth = router(state.clone())
        .oneshot(Request::get("/modpacks").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let app = authed_router(state);
    let mut draft = wire::Draft {
        target: wire::Target::NewPack {
            name: "本地端到端".into(),
            visibility: wire::Visibility::Unlisted,
        },
        version_name: "1.0".into(),
        start: wire::Start::Create,
        worlds: vec![],
        content: serde_json::from_str::<wire::InstallManifest>(include_str!(
            "../../../../../common/modpack-rs/tests/fixtures/installed.json"
        ))
        .unwrap()
        .content,
    };
    draft.content.items.clear();
    let hash = draft.content.files[0].sha1.clone();
    let mut p = wire::Publish {
        metadata: Some(wire::PackInfo {
            summary: Some("支持本地联机".into()),
            icon_url: Some("https://cdn.modrinth.com/test.png".into()),
            source_url: Some("https://modrinth.com/modpack/test".into()),
            categories: Some(vec!["TECH".into()]),
            ..Default::default()
        }),
        publication_id: Uuid::now_v7(),
        test: wire::TestResult {
            test_key: draft.test_key().unwrap(),
            healthy_millis: 10_000,
        },
        draft,
        changelog: String::new(),
        note: String::new(),
    };
    let pre = p.preflight().unwrap();
    let r = post(&app, "/modpacks/preflight", &pre).await;
    assert_eq!(r["data"]["missing"], json!([hash]), "{r}");
    let blob = format!("/modpacks/publications/{}/blobs/{hash}", p.publication_id);
    for (offset, bytes) in [(0, "a"), (1, "bc")] {
        let r = send(
            &app,
            "PUT",
            &format!("{blob}?offset={offset}&wireSize=3"),
            bytes,
        )
        .await;
        assert_eq!(r["data"], offset + bytes.len(), "{r}");
    }
    let r = post(&app, &blob, &json!({"path":"config/a.txt"})).await;
    assert_eq!(r["code"], 0, "{r}");
    p.test.healthy_millis = 9999;
    assert_eq!(post(&app, "/modpacks/publish", &p).await["code"], -1);
    p.test.healthy_millis = 10000;
    let r = post(&app, "/modpacks/publish", &p).await;
    assert_eq!(r["data"]["status"], "building", "{r}");
    assert!(service.verify_pending().await.unwrap());
    let r = post(&app, "/modpacks/publish", &p).await;
    let receipt: wire::Receipt =
        serde_json::from_value(r["data"].clone()).unwrap_or_else(|_| panic!("{r}"));
    assert_eq!(receipt.status, wire::Status::Ready);
    let pin = receipt.revision;
    let pack = pin.modpack_id;
    let check = json!({"target":{"operation":"new_version","modpackId":pack},"versionName":"1.0"});
    assert_eq!(
        post(&app, "/modpacks/check", &check).await["data"],
        "revision_required"
    );
    let explicit = json!({"target":{"operation":"revision","modpackId":pack,"versionId":pin.version_id,"expectedLatest":1},"versionName":"1.0"});
    assert_eq!(
        post(&app, "/modpacks/check", &explicit).await["data"],
        "available"
    );
    let list = send(&app, "GET", "/modpacks", "").await;
    assert_eq!(list["data"]["items"], json!([]), "{list}");
    let mine = send(&app, "GET", "/modpacks?scope=mine", "").await;
    assert_eq!(
        mine["data"]["items"][0]["modpackId"],
        pack.to_string(),
        "{mine}"
    );
    assert_eq!(mine["data"]["items"][0]["canManage"], true);
    let card = &mine["data"]["items"][0];
    assert_eq!(card["summary"], "支持本地联机");
    assert_eq!(card["categories"], json!(["TECH"]));
    assert_eq!(card["iconUrl"], "https://cdn.modrinth.com/test.png");
    let manage = format!("/modpacks/{pack}/manage");
    for invalid in [
        json!({"iconUrl":"https://modrinth.com.invalid/icon"}),
        json!({"sourceUrl":"file:///test"}),
        json!({"name":"  "}),
    ] {
        assert_eq!(
            post(&app, &manage, &json!({"action":"info","metadata":invalid})).await["code"],
            -1
        );
    }
    assert_eq!(post(&app,&manage,&json!({"action":"info","metadata":{"name":"新名字","categories":["MAGIC"],"sourceUrl":""}})).await["code"],0);
    let mine = send(&app, "GET", "/modpacks?scope=mine", "").await;
    let card = &mine["data"]["items"][0];
    assert_eq!(card["categories"], json!(["MAGIC"]));
    assert!(card["sourceUrl"].is_null());
    assert_eq!(card["summary"], "支持本地联机");
    let versions = send(&app, "GET", &format!("/modpacks/{pack}/versions"), "").await;
    assert_eq!(versions["data"][0]["revId"], 1, "{versions}");
    assert_eq!(versions["data"][0]["size"], 3, "{versions}");
    assert_eq!(versions["data"][0]["canRevise"], true);
    assert!(versions["data"][0]["uploaderName"].is_string());
    let url = format!("/modpacks/{pack}/manifest");
    let r = send(&app, "GET", &url, "").await;
    let manifest: wire::InstallManifest =
        serde_json::from_value(r["data"].clone()).unwrap_or_else(|_| panic!("{r}"));
    assert_eq!(manifest.content, p.draft.content);
    assert_eq!(manifest.name, "新名字");
    assert_eq!(manifest.revision, pin);
    assert_eq!(versions["data"].as_array().unwrap().len(), 1);
    let url_blob = format!(
        "/modpacks/{pack}/blobs/{hash}?versionId={}&revId=1",
        pin.version_id
    );
    let download = app
        .clone()
        .oneshot(Request::get(&url_blob).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        download.into_body().collect().await.unwrap().to_bytes(),
        b"abc".as_slice()
    );
    let unpinned = send(
        &app,
        "POST",
        "/hosts",
        initial_pack("错误", TEST_PLAYER, pack, None),
    )
    .await;
    assert_eq!(unpinned["code"], -1, "{unpinned}");
    let create = initial_pack("锁定原版", TEST_PLAYER, pack, Some((pin.version_id, 1)));
    let host = send(&app, "POST", "/hosts", create.clone()).await;
    assert_eq!(host["code"], 0, "{host}");
    let host_id = host["data"]["id"].as_str().unwrap();
    let detail = send(&app, "GET", &format!("/hosts/{host_id}"), "").await;
    assert_eq!(detail["data"]["modpackRevId"], 1, "{detail}");
    assert_eq!(detail["data"]["modpackSource"], "v2");
    let yanked = post(
        &app,
        &format!("/modpacks/{pack}/manage"),
        &json!({"action":"yank","versionId":pin.version_id,"revId":1}),
    )
    .await;
    assert_eq!(yanked["data"], 1, "{yanked}");
    assert_eq!(send(&app, "GET", &url, "").await["code"], -1);
    assert_eq!(
        send(&app, "GET", &format!("{url}?hostId={host_id}"), "").await["code"],
        0
    );
    assert_eq!(send(&app, "POST", "/hosts", create).await, host);
}

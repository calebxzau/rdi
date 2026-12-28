use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::Request,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt;

fn test_keys() -> keys::Keys {
    let jwt = SigningKey::from_bytes(&[7; 32]);
    let ticket = SigningKey::from_bytes(&[9; 32]);
    let mut trusted = crate::tickets::TicketKeys::default();
    trusted.add(ticket.verifying_key());
    keys::Keys::load(
        keys::JwtConfig {
            kid: "test-1".into(),
            private_key: STANDARD.encode(jwt.to_bytes()),
            public_keys: [(
                "test-1".into(),
                STANDARD.encode(jwt.verifying_key().to_bytes()),
            )]
            .into(),
        },
        keys::KeyConfig {
            kid: "dm-1".into(),
            private_key: STANDARD.encode(ticket.to_bytes()),
        },
        &trusted,
    )
    .unwrap()
}

fn contract() -> Value {
    serde_json::from_str(include_str!(
        "../../../../common/account-vectors/contract.json"
    ))
    .unwrap()
}

#[test]
fn shared_jwt_and_ticket_vectors() {
    let vector: Value =
        serde_json::from_str(include_str!("../../../../common/account-vectors/jwt.json")).unwrap();
    let claims = &contract()["jwt"];
    let id = claims["sub"].as_str().unwrap().parse().unwrap();
    let oid = claims["uid"].as_str().unwrap();
    let now = claims["iat"].as_i64().unwrap();
    let keys = test_keys();
    let (jwt, exp) = keys.login(id, oid, now);
    assert_eq!(jwt, vector["token"]);
    assert_eq!(exp, now + 3600);
    assert_eq!(keys.verify(&jwt, exp - 1), Some((id, oid.into())));
    assert!(keys.verify(&jwt, exp).is_none());
    assert!(keys.verify(&jwt, now - 1).is_none());
    assert!(keys.verify(&jwt.replace("eyJ", "eyK"), now).is_none());
    let room = Uuid::now_v7();
    let mut tickets = crate::tickets::TicketKeys::default();
    tickets.add(SigningKey::from_bytes(&[9; 32]).verifying_key());
    for (aud, host, ttl) in [
        ("api", None, 1800),
        ("join", Some(room), 60),
        ("tunnel", Some(room), 60),
    ] {
        let ticket = keys.ticket(id, "New_1", aud, host).unwrap();
        assert_eq!(tickets.verify(&ticket, aud, host).unwrap().id, id);
        let payload = URL_SAFE_NO_PAD
            .decode(ticket.split_once('.').unwrap().0)
            .unwrap();
        let payload: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(
            payload["exp"].as_i64().unwrap() - payload["iat"].as_i64().unwrap(),
            ttl
        );
        assert!(keys.verify(&ticket, now).is_none());
        assert!(tickets.verify(&jwt, aud, host).is_err());
    }
    assert!(keys.ticket(id, "New_1", "api", Some(room)).is_none());
    assert!(keys.ticket(id, "New_1", "join", None).is_none());
    assert!(keys.ticket(id, "New_1", "other", None).is_none());
}

#[test]
fn registration_validation_matches_kotlin() {
    assert!(store::validate_pwd("😀😀😀").is_ok());
    assert!(store::validate_pwd("12345").is_err());
    assert!(store::validate_pwd("😀😀😀😀😀😀😀😀😀").is_err());
    assert!(store::validate_name("一1").is_ok());
    assert!(store::validate_name("一").is_err());
    assert!(store::validate_name("𠀀_").is_ok());
    assert!(store::validate_name("123-").is_err());
    assert!(store::validate_qq("12345").is_ok());
    assert!(store::validate_qq("1234").is_err());
    assert!(store::validate_qq("00000a").is_err());
    let mut cloth = store::Cloth::default();
    cloth.cape = Some("ftp://invalid.example".into());
    assert!(cloth.validate().is_err());
}

fn settings() -> dm_config::Settings {
    let input = include_str!("../../../dm-deploy/config.example.toml")
        .replace("password = ''", "password = 'test'")
        .replace("gateway_token = ''", "gateway_token = 'test'");
    let mut settings = dm_config::Settings::parse(&input).unwrap();
    let ticket = SigningKey::from_bytes(&[9; 32]);
    settings.auth.ticket_public_keys = vec![STANDARD.encode(ticket.verifying_key().to_bytes())];
    settings.jwt.as_mut().unwrap().private_key = STANDARD.encode([7; 32]);
    settings.ticket.as_mut().unwrap().private_key = STANDARD.encode(ticket.to_bytes());
    settings
}

#[test]
fn single_config_requires_both_signers_and_one_hour_tokens() {
    let mut s = settings();
    s.jwt = None;
    assert!(AccountConfig::from_settings(s).is_err());
    let mut s = settings();
    s.ticket = None;
    assert!(AccountConfig::from_settings(s).is_err());
    let mut s = settings();
    s.auth.access_token_minutes = 30;
    assert!(AccountConfig::from_settings(s).is_err());
    let mut s = settings();
    s.jwt.as_mut().unwrap().private_key = STANDARD.encode([9; 32]);
    assert!(AccountConfig::from_settings(s).is_err());
    let mut s = settings();
    s.jwt.as_mut().unwrap().public_keys.insert(
        "account-1".into(),
        STANDARD.encode(SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes()),
    );
    assert!(AccountConfig::from_settings(s).is_err());
    let mut s = settings();
    s.ticket.as_mut().unwrap().private_key = STANDARD.encode([8; 32]);
    assert!(AccountConfig::from_settings(s).is_err());
}

#[test]
fn kotlin_ticket_key_and_automatic_jwt_public_key() {
    let mut s = settings();
    // RFC 8410 PKCS#8 v1, as exported by the old Java signer.
    let mut der = hex::decode("302e020100300506032b657004220420").unwrap();
    der.extend_from_slice(&[9; 32]);
    s.ticket.as_mut().unwrap().private_key = STANDARD.encode(der);
    s.auth.password_key = None;
    let (_, accounts) = AccountConfig::from_settings(s).unwrap();
    assert_eq!(accounts.password_key, "__rdi__");
    assert_eq!(
        accounts.jwt_public_key(),
        format!(
            "[jwt.publicKeys]\n\"account-1\" = \"{}\"",
            STANDARD.encode(SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes())
        )
    );
    let id = Uuid::now_v7();
    let oid = "66a000000000000000000001";
    let (token, _) = accounts.keys.login(id, oid, 42);
    assert_eq!(accounts.keys.verify(&token, 43), Some((id, oid.into())));
}

pub(super) async fn service(pool: PgPool) -> Accounts {
    sqlx::raw_sql(include_str!(
        "../../../master/src/main/resources/db/migration/V1__create_account_schema.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!("../../../account-store/upgrade.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let cipher = PasswordCipher::initialize(&mut *pool.acquire().await.unwrap(), "test")
        .await
        .unwrap();
    let service = Arc::new(Service {
        pool,
        cipher,
        keys: test_keys(),
        list_enabled: true,
        msa: msa::Verifier::new().unwrap(),
        limits: Default::default(),
        receipts: Default::default(),
    });
    let fixture = contract();
    for (idx, identity) in fixture["identities"].as_array().unwrap().iter().enumerate() {
        let id = identity["uuid"].as_str().unwrap().parse::<Uuid>().unwrap();
        sqlx::query("INSERT INTO account(id,legacy_oid,name,qq,pwd,skin,cape) VALUES ($1,$2,$3,$4,$5,$6,$7)")
            .bind(id).bind(identity["id"].as_str().unwrap()).bind(identity["name"].as_str().unwrap())
            .bind(if idx == 0 { "12346" } else { "12345" })
            .bind(service.encrypt(id, "testonly").unwrap()).bind("https://example.test/skin").bind("null")
            .execute(&service.pool).await.unwrap();
    }
    service
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    token: &str,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(
            "127.0.0.1:18800".parse::<SocketAddr>().unwrap(),
        ))
        .header("content-type", "application/json");
    if !token.is_empty() {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 65536).await.unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&bytes).unwrap(),
    )
}

#[sqlx::test(migrations = false)]
#[ignore = "requires isolated PostgreSQL"]
async fn lifecycle(pool: PgPool) {
    let service = service(pool).await;
    let app = router(service.clone());
    let vector = contract();
    let login = vector["login"].clone();
    let (status, headers, body) = call(&app, "POST", "/player/login", login.clone(), "").await;
    assert_eq!(status, StatusCode::OK);
    let jwt = headers["jwt"].to_str().unwrap();
    assert_eq!(headers["x-rdi-dm-list-enabled"], "true");
    let mut expected = vector["response"].clone();
    expected["data"]["expiresAt"] = body["data"]["expiresAt"].clone();
    assert_eq!(expected, body);
    assert_ne!(body["data"]["uuid"], "6b36ec80-c080-4a2b-d500-000100000000");
    let renew = vector["renew"].clone();
    for req in [login, renew.clone(), renew.clone()] {
        assert_eq!(
            call(&app, "POST", "/player/login", req, "").await.0,
            StatusCode::OK
        );
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_log")
        .fetch_one(&service.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let ip: String = sqlx::query_scalar("SELECT host(ip) FROM auth_log")
        .fetch_one(&service.pool)
        .await
        .unwrap();
    assert_eq!(ip, "127.0.0.1");
    assert_eq!(
        call(
            &app,
            "PUT",
            "/player/profile",
            json!({"pwd":"new-password","name":"Changed","qq":"12348"}),
            jwt
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "POST", "/player/login", renew.clone(), "")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let mut renew = renew;
    renew["pwd"] = json!("new-password");
    assert_eq!(
        call(&app, "POST", "/player/login", renew, "").await.0,
        StatusCode::OK
    );
    let (_, _, ticket) = call(&app, "POST", "/player/dm-ticket", json!({"aud":"api"}), jwt).await;
    let token = ticket["data"].as_str().unwrap();
    let mut keys = crate::tickets::TicketKeys::default();
    keys.add(SigningKey::from_bytes(&[9; 32]).verifying_key());
    assert_eq!(keys.verify(token, "api", None).unwrap().name, "Changed");
    assert_eq!(
        call(
            &app,
            "POST",
            "/player/dm-ticket",
            json!({"aud":"api","sub":Uuid::now_v7()}),
            jwt
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/player/dm-ticket",
            json!({"aud":"api"}),
            token
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let old = &vector["identities"][0];
    let wrong = service
        .keys
        .login(
            old["uuid"].as_str().unwrap().parse().unwrap(),
            body["data"]["_id"].as_str().unwrap(),
            unix_seconds(),
        )
        .0;
    assert_eq!(
        call(
            &app,
            "PUT",
            "/player/profile",
            json!({"name":"Wrong"}),
            &wrong
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let batch = format!(
        "/player/infos?uuids={}%0A{}",
        body["data"]["uuid"].as_str().unwrap(),
        Uuid::now_v7()
    );
    let (_, _, profiles) = call(&app, "GET", &batch, Value::Null, "").await;
    assert_eq!(
        profiles["data"],
        json!([{"id":body["data"]["_id"],"uuid":body["data"]["uuid"],"name":"Changed","cloth":body["data"]["cloth"]}])
    );
    assert_eq!(
        call(&app, "GET", "/player/by-qq/12348", Value::Null, "")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", "/player/by-qq/12348", Value::Null, jwt)
            .await
            .2["data"],
        profiles["data"][0]
    );
    let uuid = body["data"]["uuid"].as_str().unwrap();
    let clothes = format!("/mc-profile/{uuid}/clothes");
    let (_, _, v4) = call(
        &app,
        "GET",
        &format!("{clothes}?authlibVer=4"),
        Value::Null,
        "",
    )
    .await;
    let (_, _, v6) = call(&app, "GET", &clothes, Value::Null, "").await;
    assert_eq!(v4["SKIN"], v6["skin"]);
    assert_eq!(v4["SKIN"]["metadata"]["model"], "slim");
    let (_, _, game) = call(
        &app,
        "GET",
        &format!("/session/minecraft/profile/{}", uuid.replace('-', "")),
        Value::Null,
        "",
    )
    .await;
    assert_eq!(game["name"], "Changed");
    assert_eq!(game["id"], uuid.replace('-', ""));
    let value = STANDARD
        .decode(game["properties"][0]["value"].as_str().unwrap())
        .unwrap();
    let textures: Value = serde_json::from_slice(&value).unwrap();
    assert_eq!(textures["textures"], v4);
    sqlx::query("UPDATE auth_log SET logged_at=now()-interval '90 days'")
        .execute(&service.pool)
        .await
        .unwrap();
    service.cleanup().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_log")
        .fetch_one(&service.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires isolated PostgreSQL"]
async fn microsoft_registration_and_binding(pool: PgPool) {
    use axum::{http::HeaderMap, routing::get};
    let mut service = service(pool).await;
    let msid = Uuid::now_v7();
    let endpoint = Router::new().route("/profile", get(move |headers: HeaderMap| async move {
        match headers.get("authorization").and_then(|v| v.to_str().ok()) {
            Some("Bearer mock") => Json(json!({
                "id":msid.simple().to_string(),
                "skins":[{"state":"INACTIVE","url":"https://example.test/unselected"},{"state":"ACTIVE","variant":"SLIM","url":"https://example.test/active"}],
                "capes":[{"state":"ACTIVE","url":"https://example.test/cape"}]
            })).into_response(),
            Some("Bearer redirect") => axum::response::Redirect::temporary("/profile").into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(socket, endpoint).await.unwrap() });
    Arc::get_mut(&mut service).unwrap().msa.url = format!("http://{addr}/profile");
    let app = router(service.clone());
    let mut request = json!({"name":"New_2","qq":"12347","pwd":"testonly","msa":{"uuid":msid,"name":"MS","token":"mock"}});
    for invalid in ["wrong", "redirect"] {
        request["msa"]["token"] = json!(invalid);
        assert_ne!(
            call(&app, "POST", "/player/register", request.clone(), "")
                .await
                .0,
            StatusCode::OK
        );
    }
    request["msa"]["token"] = json!("mock");
    request["msa"]["uuid"] = json!(Uuid::now_v7());
    assert_eq!(
        call(&app, "POST", "/player/register", request.clone(), "")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    request["msa"]["uuid"] = json!(msid);
    let (a, b) = tokio::join!(
        call(&app, "POST", "/player/register", request.clone(), ""),
        call(&app, "POST", "/player/register", request.clone(), "")
    );
    assert_eq!(a.0, StatusCode::OK);
    assert_eq!(b.0, StatusCode::OK);
    let (id, oid, skin, cape): (Uuid, String, String, String) =
        sqlx::query_as("SELECT id,legacy_oid,skin,cape FROM account WHERE msid=$1")
            .bind(msid)
            .fetch_one(&service.pool)
            .await
            .unwrap();
    assert_eq!(id.get_version_num(), 7);
    assert_eq!(
        u64::from_str_radix(&oid[..8], 16).unwrap(),
        id.get_timestamp().unwrap().to_unix().0
    );
    assert_eq!(skin, "https://example.test/active");
    assert_eq!(cape, "https://example.test/cape");
    let (_, headers, _) = call(
        &app,
        "POST",
        "/player/login",
        contract()["login"].clone(),
        "",
    )
    .await;
    let jwt = headers["jwt"].to_str().unwrap();
    assert_eq!(
        call(&app, "POST", "/player/bind-ms", request["msa"].clone(), jwt)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (_, _, match_rows) =
        call(&app, "POST", "/player/msid-match", json!([msid, msid]), jwt).await;
    assert_eq!(
        match_rows["data"],
        json!([{"id":oid,"uuid":id,"name":"New_2","msid":msid}])
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/player/reset-pwd/msa",
            json!({"newPwd":"updated","msa":request["msa"]}),
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/player/login",
            json!({"uuid":id,"pwd":"updated","renew":true}),
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    task.abort();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires isolated PostgreSQL with role creation privileges"]
async fn restricted_roles(pool: PgPool) {
    let _service = service(pool.clone()).await;
    let suffix = Uuid::now_v7().simple().to_string();
    let (owner, legacy, dm) = (
        format!("owner_{suffix}"),
        format!("legacy_{suffix}"),
        format!("dm_{suffix}"),
    );
    let create = format!(
        "CREATE ROLE {owner}; CREATE ROLE {legacy} LOGIN PASSWORD 'test'; CREATE ROLE {dm} LOGIN PASSWORD 'test';"
    );
    sqlx::raw_sql(&create).execute(&pool).await.unwrap();
    let grants = concat!(
        include_str!("../../../account-store/finalize.sql"),
        include_str!("../../../account-store/split-grants.sql"),
    )
    .replace("@owner@", &owner)
    .replace("@legacy@", &legacy)
    .replace("@dm@", &dm);
    sqlx::raw_sql(&grants).execute(&pool).await.unwrap();
    let options = pool.connect_options().as_ref().clone().password("test");
    let dm_pool = PgPool::connect_with(options.clone().username(&dm))
        .await
        .unwrap();
    let legacy_pool = PgPool::connect_with(options.username(&legacy))
        .await
        .unwrap();
    rdi_account_store::check_dm_permissions(&dm_pool, None)
        .await
        .unwrap();
    assert!(PasswordCipher::load(&dm_pool, "wrong").await.is_err());
    assert!(PasswordCipher::load(&dm_pool, "test").await.is_ok());
    sqlx::query("SELECT id, legacy_oid FROM account")
        .execute(&legacy_pool)
        .await
        .unwrap();
    for statement in [
        "SELECT pwd FROM account",
        "UPDATE account SET name=name",
        "DELETE FROM account",
        "SELECT * FROM receipt",
        "SELECT * FROM auth_log",
        "SELECT * FROM account_crypto_meta",
    ] {
        assert!(sqlx::query(statement).execute(&legacy_pool).await.is_err());
    }
    sqlx::query("UPDATE account SET name=name RETURNING pwd")
        .execute(&dm_pool)
        .await
        .unwrap();
    for statement in [
        "UPDATE account SET id=id",
        "UPDATE account SET legacy_oid=legacy_oid",
        "DELETE FROM account",
        "DELETE FROM account_crypto_meta",
        "UPDATE account_crypto_meta SET salt=salt",
    ] {
        assert!(sqlx::query(statement).execute(&dm_pool).await.is_err());
    }
    let login = contract()["login"].clone();
    let mut settings = settings();
    settings.auth.password_key = Some("test".into());
    let (mut config, accounts) = AccountConfig::from_settings(settings).unwrap();
    let dir = tempfile::tempdir().unwrap();
    config.data_dir = dir.path().into();
    config.modpack.data_dir = dir.path().join("modpack");
    config.database = Some(dm_pool.connect_options().as_ref().clone());
    sqlx::raw_sql(&format!("GRANT CREATE ON SCHEMA public TO {dm}"))
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::new(config).await.unwrap();
    let gateway = crate::http::gateway_router(state.clone());
    let app = crate::http::router(state.clone(), accounts).await.unwrap();
    let req = Request::post("/player/login").body(Body::empty()).unwrap();
    assert_eq!(
        gateway.oneshot(req).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let req = Request::post("/player/login")
        .extension(ConnectInfo(
            "203.0.113.1:8080".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "POST", "/player/login", login, "").await.0,
        StatusCode::OK
    );
    state.repo.pool().close().await;
    assert_eq!(
        call(
            &app,
            "POST",
            "/player/login",
            contract()["login"].clone(),
            ""
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE,
        "hosts and accounts must share one pool"
    );
    for (grant, revoke) in [
        (
            format!("GRANT {owner} TO {dm}"),
            format!("REVOKE {owner} FROM {dm}"),
        ),
        (
            format!("GRANT UPDATE(id) ON account TO {dm}"),
            format!("REVOKE UPDATE(id) ON account FROM {dm}"),
        ),
        (
            format!("REVOKE SELECT ON account_crypto_meta FROM {dm}"),
            format!("GRANT SELECT ON account_crypto_meta TO {dm}"),
        ),
    ] {
        sqlx::raw_sql(&grant).execute(&pool).await.unwrap();
        assert!(
            rdi_account_store::check_dm_permissions(&dm_pool, None)
                .await
                .is_err()
        );
        sqlx::raw_sql(&revoke).execute(&pool).await.unwrap();
        rdi_account_store::check_dm_permissions(&dm_pool, None)
            .await
            .unwrap();
    }
    dm_pool.close().await;
    legacy_pool.close().await;
    let cleanup =
        format!("DROP OWNED BY {owner},{legacy},{dm} CASCADE; DROP ROLE {owner},{legacy},{dm};");
    sqlx::raw_sql(&cleanup).execute(&pool).await.unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires isolated PostgreSQL"]
async fn aliases_shared_ip_and_login_failures(pool: PgPool) {
    let service = service(pool).await;
    let app = router(service.clone());
    let fixture = contract();
    let old = &fixture["identities"][0];
    let new = &fixture["identities"][1];
    let mut login = fixture["login"].clone();
    login["usr"] = json!(old["id"].as_str().unwrap().to_uppercase());
    login["spec"] = json!(json!({
        "os":"test", "model":"test", "cpu":{"name":"CPU","cores":1,"threads":1,"frequency":1000},
        "gpus":[], "mems":[], "disk":[], "display":[], "videoMode":vec!["test"; 16]
    }).to_string());
    let (_, _, response) = call(&app, "POST", "/player/login", login.clone(), "").await;
    assert_eq!(response["data"]["uuid"], old["uuid"]);
    let modes: i32 =
        sqlx::query_scalar("SELECT jsonb_array_length(spec->'videoMode') FROM auth_log")
            .fetch_one(&service.pool)
            .await
            .unwrap();
    assert_eq!(modes, 10);
    login["usr"] = new["name"].clone();
    assert_eq!(
        call(&app, "POST", "/player/login", login, "").await.0,
        StatusCode::BAD_REQUEST
    );
    let mut renew = fixture["renew"].clone();
    for _ in 0..45 {
        assert_eq!(
            call(&app, "POST", "/player/login", renew.clone(), "")
                .await
                .0,
            StatusCode::OK
        );
    }
    renew["pwd"] = json!("incorrect");
    for _ in 0..8 {
        assert_eq!(
            call(&app, "POST", "/player/login", renew.clone(), "")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        call(&app, "POST", "/player/login", renew, "").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/player/login",
            json!({"uuid":old["uuid"],"pwd":"testonly","renew":true}),
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
}

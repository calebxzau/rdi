use super::*;
use crate::v3::{Cache, Entries, Mode, SyncRequest};
use serde_json::{Value, json};

fn api(player: Uuid) -> String {
    valid_ticket(tickets::AUDIENCE_API, player, None)
}

async fn request(app: &Router, actor: Uuid, method: &str, path: &str, body: Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {}", api(actor)))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn public_pages_preserve_roles_and_exclude_guests_from_my_hosts(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let member = Uuid::now_v7();
    let guest = Uuid::now_v7();
    let older = room_with_creator(&state, TEST_PLAYER).await;
    let private = room_with_creator(&state, TEST_PLAYER).await;
    let newer = room_with_creator(&state, TEST_PLAYER).await;
    state.repo.test_invite(older, member).await;
    state.repo.test_account(guest).await;
    let app = router(state.clone());
    for host in [older, newer] {
        let reply = request(
            &app,
            TEST_PLAYER,
            "PATCH",
            &format!("/hosts/{host}"),
            json!({"isPublic":true}),
        )
        .await;
        assert_eq!(reply["data"]["isPublic"], true, "{reply}");
    }
    let mine = player_call(&app, "GET", "/hosts", &api(member)).await;
    assert_eq!(mine["data"].as_array().unwrap().len(), 1);
    assert_eq!(mine["data"][0]["id"], older.to_string());
    assert_eq!(mine["data"][0]["isPublic"], true);
    let owner = player_call(&app, "GET", "/hosts", &api(TEST_PLAYER)).await;
    assert_eq!(owner["data"][1]["id"], private.to_string());
    assert_eq!(owner["data"][1]["isPublic"], false);
    assert_eq!(
        player_call(&app, "GET", "/hosts", &api(guest)).await["data"],
        json!([])
    );

    let first = player_call(&app, "GET", "/hosts/public?limit=1", &api(member)).await;
    assert_eq!(first["data"]["items"][0]["role"], "GUEST");
    assert_eq!(first["data"]["items"][0]["memberCount"], 1);
    assert_eq!(first["data"]["nextBefore"], newer.to_string());
    let second = player_call(
        &app,
        "GET",
        &format!("/hosts/public?before={newer}"),
        &api(member),
    )
    .await;
    assert_eq!(second["data"]["items"], mine["data"]);
    assert_eq!(second["data"]["nextBefore"], Value::Null);
    let page = player_call(&app, "GET", "/hosts/public", &api(TEST_PLAYER)).await;
    assert_eq!(
        page["data"]["items"],
        json!([owner["data"][0], owner["data"][2]])
    );
    let first = player_call(&app, "GET", "/hosts/directory?limit=2", &api(member)).await;
    assert_eq!(first["data"]["items"][0]["id"], newer.to_string());
    assert_eq!(
        first["data"]["items"][1],
        json!({"id":private,"name":"room","isPublic":false,"role":"LOCKED"})
    );
    assert_eq!(first["data"]["nextBefore"], private.to_string());
    let second = player_call(
        &app,
        "GET",
        &format!("/hosts/directory?before={private}"),
        &api(member),
    )
    .await;
    assert_eq!(second["data"]["items"], mine["data"]);
    assert_eq!(second["data"]["nextBefore"], Value::Null);
    assert_eq!(
        status_with(&app, "GET", "/hosts/directory", None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        player_call(&app, "GET", &format!("/hosts/{private}"), &api(member)).await["msg"],
        NO_HOST_ACCESS
    );
    assert_eq!(
        status_with(&app, "GET", "/hosts/public", None).await,
        StatusCode::UNAUTHORIZED
    );
    for query in ["limit=0", "limit=51", "before=bad"] {
        assert_ne!(
            player_call(&app, "GET", &format!("/hosts/public?{query}"), &api(guest)).await["code"],
            0
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn configured_host_admin_has_owner_access_until_revoked(pool: sqlx::PgPool) {
    let dir = tempdir().unwrap();
    let admin = Uuid::now_v7();
    let missing = Uuid::now_v7();
    let mut config = test_config(dir.path());
    config.host_admins = std::collections::HashSet::from([admin, missing]).into();
    let state = pg_state(config, pool).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let other = room_with_creator(&state, TEST_PLAYER).await;
    state.repo.test_account(admin).await;
    state.repo.test_invite(other, admin).await;
    let guest = Uuid::now_v7();
    state.repo.test_account(guest).await;
    gateway_ready(&state).await;
    let app = authed_router(state.clone());
    let path = format!("/hosts/{host}");
    let members = format!("{path}/members");
    let detail = player_call(&app, "GET", &path, &api(admin)).await;
    assert_eq!(detail["data"]["role"], "OWNER");
    assert_eq!(detail["data"]["creatorId"], TEST_PLAYER.to_string());
    assert_eq!(state.repo.role(host, admin).await.unwrap(), None);
    assert_eq!(
        state.repo.role(other, admin).await.unwrap(),
        Some(HostRole::Member)
    );
    assert_eq!(
        player_call(&app, "GET", &path, &api(missing)).await["msg"],
        NO_HOST_ACCESS
    );
    let directory = player_call(&app, "GET", "/hosts/directory", &api(admin)).await;
    assert_eq!(directory["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(directory["data"]["items"][1]["memberCount"], 1);
    assert_eq!(directory["data"]["items"][1]["role"], "OWNER");
    let mine = player_call(&app, "GET", "/hosts", &api(admin)).await;
    assert_eq!(mine["data"].as_array().unwrap().len(), 1);
    assert_eq!(mine["data"][0]["id"], other.to_string());
    assert_eq!(mine["data"][0]["role"], "OWNER");
    assert_eq!(
        player_call(&app, "GET", "/hosts/public", &api(admin)).await["data"]["items"],
        json!([])
    );
    assert_eq!(
        request(
            &app,
            admin,
            "PATCH",
            &path,
            json!({"name":"managed","isPublic":true})
        )
        .await["code"],
        0
    );
    assert_eq!(
        request(&app, admin, "PATCH", &path, json!({"isPublic":false})).await["code"],
        0
    );
    assert_eq!(
        player_call(&app, "GET", &format!("{path}/mods"), &api(admin)).await["code"],
        0
    );
    assert_eq!(
        player_call(&app, "GET", &members, &api(admin)).await["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        request(&app, admin, "POST", &members, json!({"qq":"10002"})).await["data"]["id"],
        guest.to_string()
    );
    assert_eq!(
        player_call(&app, "DELETE", &format!("{members}/{guest}"), &api(admin)).await["code"],
        0
    );
    assert_ne!(
        player_call(
            &app,
            "DELETE",
            &format!("{members}/{TEST_PLAYER}"),
            &api(admin)
        )
        .await["code"],
        0
    );
    let prefetch = SyncRequest {
        mode: Mode::Prefetch,
        cache: Cache::Empty,
        candidate: Uuid::now_v7(),
    };
    let sync = |actor| {
        let req = Request::post(format!("{path}/world-checkpoint/sync"))
            .header(header::AUTHORIZATION, format!("Bearer {}", api(actor)))
            .body(Body::from(prefetch.encode().unwrap()))
            .unwrap();
        app.clone().oneshot(req)
    };
    assert_eq!(sync(admin).await.unwrap().status(), StatusCode::OK);
    assert_eq!(sync(guest).await.unwrap().status(), StatusCode::FORBIDDEN);
    let candidate = Uuid::now_v7();
    let tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, admin, Some(host));
    assert_eq!(
        register(&app, host, None, &tunnel).await["refusal"],
        "notOwner"
    );
    let takeover = format!("{path}/takeover");
    let claim = || {
        request(
            &app,
            admin,
            "POST",
            &takeover,
            json!({"candidateId":candidate}),
        )
    };
    assert_eq!(claim().await["data"]["outcome"], "Pending");
    tokio::time::sleep(crate::takeover::ELECTION_WINDOW).await;
    let granted = claim().await;
    let claim_id = serde_json::from_value(granted["data"]["claimId"].clone()).unwrap();
    assert_eq!(
        register(&app, host, Some(claim_id), &tunnel).await["allowed"],
        true
    );
    let session = Uuid::now_v7();
    let session_data = json!({"hostId":host, "sessionId":session, "gamePort":25565});
    let online = call(
        &app,
        "PUT",
        format!("/gateway/hosts/{host}"),
        Some(session_data.clone()),
    )
    .await;
    assert_eq!(online["code"], 0);
    assert_ne!(
        player_call(&app, "DELETE", &path, &api(admin)).await["code"],
        0
    );
    let chunk = json!({"dimensionId":"minecraft:overworld","chunkX":1,"chunkZ":2});
    let marked = call(
        &app,
        "PUT",
        format!("{path}/sync-chunks"),
        Some(json!({
            "playerId":admin, "sessionId":session, "expectedRevision":0, "chunk":chunk
        })),
    )
    .await;
    assert_eq!(marked["data"]["outcome"], "Added");
    let owner_path = format!("{path}/owner/sync-chunks");
    assert_eq!(
        player_call(&app, "GET", &owner_path, &api(admin)).await["data"]["revision"],
        1
    );
    assert_eq!(
        request(
            &app,
            admin,
            "DELETE",
            &owner_path,
            json!({"expectedRevision":1,"chunk":chunk})
        )
        .await["data"]["outcome"],
        "Removed"
    );
    state.presence.offline(GW, host, session).await.unwrap();
    assert_eq!(register(&app, host, None, &tunnel).await["allowed"], true);
    assert_eq!(
        player_call(&app, "DELETE", &format!("/hosts/{other}"), &api(admin)).await["code"],
        0
    );

    // A restart reloads the administrator set. An old gateway session cannot restore access.
    let mut config = state.config.clone();
    config.host_admins = Default::default();
    let restarted = AppState::with_storage(config, state.repo.clone(), state.store.clone());
    gateway_ready(&restarted).await;
    let app = authed_router(restarted);
    assert_eq!(
        player_call(&app, "GET", &path, &api(admin)).await["msg"],
        NO_HOST_ACCESS
    );
    assert_eq!(
        player_call(&app, "GET", "/hosts/directory", &api(admin)).await["data"]["items"][0]["role"],
        "LOCKED"
    );
    assert_ne!(
        player_call(&app, "GET", &owner_path, &api(admin)).await["code"],
        0
    );
    assert_eq!(
        register(&app, host, None, &tunnel).await["refusal"],
        "notOwner"
    );
    let recovered = call(
        &app,
        "PUT",
        "/gateway/sessions".into(),
        Some(json!({"sessions":[session_data]})),
    )
    .await;
    assert_eq!(recovered["data"]["rejected"][0]["reason"], "NotMember");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn guest_can_take_over_and_reconnect_only_while_public(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let member = Uuid::now_v7();
    let guest = Uuid::now_v7();
    state.repo.test_invite(host, member).await;
    state.repo.test_account(guest).await;
    let app = authed_router(state.clone());
    let path = format!("/hosts/{host}");
    let patch = |body| request(&app, TEST_PLAYER, "PATCH", &path, body);
    let hide = || patch(json!({"isPublic":false, "name":"private"}));
    let detail = async |player| player_call(&app, "GET", &path, &api(player)).await;
    let tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, guest, Some(host));
    assert_eq!(detail(guest).await["msg"], NO_HOST_ACCESS);
    assert_ne!(patch(json!({"isPublic":true})).await["code"], 0);
    gateway_ready(&state).await;
    for body in [
        json!({}),
        json!({"name":null}),
        json!({"isPublic":null}),
        json!({"name":" ", "isPublic":true}),
    ] {
        assert_ne!(patch(body).await["code"], 0);
    }
    let upload = state.host_upload_slot(host).acquire_owned().await.unwrap();
    assert_ne!(patch(json!({"isPublic":true})).await["code"], 0);
    drop(upload);
    assert_eq!(
        patch(json!({"name":" public ", "isPublic":true})).await["data"]["name"],
        "public"
    );
    assert_eq!(detail(guest).await["data"]["role"], "GUEST");
    assert_eq!(detail(member).await["data"]["role"], "MEMBER");
    assert_eq!(detail(TEST_PLAYER).await["data"]["role"], "OWNER");
    let mods = format!("{path}/mods");
    assert_eq!(
        player_call(&app, "GET", &mods, &api(guest)).await["code"],
        0
    );
    for actor in [member, guest] {
        assert_ne!(
            request(&app, actor, "PATCH", &path, json!({"isPublic":false})).await["code"],
            0
        );
        assert_ne!(
            player_call(&app, "DELETE", &path, &api(actor)).await["code"],
            0
        );
        assert_ne!(
            request(
                &app,
                actor,
                "POST",
                &format!("{path}/members"),
                json!({"qq":"10002"})
            )
            .await["code"],
            0
        );
    }
    for (method, target) in [
        ("GET", format!("{path}/members")),
        ("DELETE", format!("{path}/members/{member}")),
    ] {
        assert_eq!(
            player_call(&app, method, &target, &api(guest)).await["msg"],
            NO_HOST_ACCESS
        );
    }
    assert_eq!(
        register(&app, host, None, &tunnel).await["refusal"],
        "notOwner"
    );
    let candidate = Uuid::now_v7();
    let report = format!("{path}/candidates/{candidate}");
    let metrics = json!({
        "registryFingerprint":crate::mods::tests::part(&[("minecraft","a")]).overall,
        "maxMemoryBytes": 8u64 << 30, "cpuCores": 8
    });
    assert_eq!(
        request(&app, guest, "PUT", &report, metrics.clone()).await["code"],
        0
    );
    let takeover = format!("{path}/takeover");
    let claim = || {
        request(
            &app,
            guest,
            "POST",
            &takeover,
            json!({"candidateId":candidate}),
        )
    };
    assert_eq!(claim().await["data"]["outcome"], "Pending");
    assert_ne!(hide().await["code"], 0);
    tokio::time::sleep(crate::takeover::ELECTION_WINDOW).await;
    let granted = claim().await;
    assert_eq!(granted["data"]["outcome"], "Granted", "{granted}");
    let claim_id = serde_json::from_value(granted["data"]["claimId"].clone()).unwrap();
    assert_ne!(hide().await["code"], 0);
    assert_eq!(
        register(&app, host, Some(claim_id), &tunnel).await["allowed"],
        true
    );
    assert_ne!(hide().await["code"], 0);
    let session = Uuid::now_v7();
    let online = || {
        call(
            &app,
            "PUT",
            format!("/gateway/hosts/{host}"),
            Some(json!({"sessionId":session,"gamePort":25565})),
        )
    };
    assert_eq!(online().await["code"], 0);
    assert_eq!(patch(json!({"name":"online"})).await["code"], 0);
    assert_ne!(hide().await["code"], 0);
    for (actor, allowed) in [(guest, true), (Uuid::now_v7(), false)] {
        let request = Request::get(format!("{path}/session/members/{actor}"))
            .header("X-DM-Session", session.to_string())
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["data"],
            allowed
        );
    }
    assert!(state.presence.leaving(host, session).await);
    assert_ne!(hide().await["code"], 0);
    state.presence.offline(GW, host, session).await.unwrap();
    assert_eq!(register(&app, host, None, &tunnel).await["allowed"], true);
    assert_eq!(online().await["code"], 0);
    state.presence.offline(GW, host, session).await.unwrap();
    assert_eq!(hide().await["data"]["isPublic"], false);
    assert_eq!(detail(guest).await["msg"], NO_HOST_ACCESS);
    assert_eq!(
        detail(member).await["data"]["lastHostId"],
        guest.to_string()
    );
    assert_eq!(
        player_call(&app, "GET", &mods, &api(guest)).await["msg"],
        NO_HOST_ACCESS
    );
    assert_eq!(claim().await["msg"], NO_HOST_ACCESS);
    assert_eq!(
        register(&app, host, None, &tunnel).await["refusal"],
        "notOwner"
    );
    assert_ne!(online().await["code"], 0);
    let sync = call(
        &app,
        "PUT",
        "/gateway/sessions".into(),
        Some(json!({
            "sessions":[{"hostId":host,"sessionId":session,"gamePort":25565}]
        })),
    )
    .await;
    assert_eq!(sync["data"]["rejected"][0]["reason"], "NotMember");
    assert_eq!(state.repo.role(host, guest).await.unwrap(), None);
    assert_eq!(state.repo.members(host).await.unwrap().len(), 2);
    assert_eq!(
        request(&app, member, "PUT", &report, metrics).await["code"],
        0
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn public_world_downloads_still_require_a_claim_for_takeover(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let guest = Uuid::now_v7();
    state.repo.test_account(guest).await;
    let app = router(state.clone());
    let path = format!("/hosts/{host}");
    let send = |endpoint: &str, bytes: Vec<u8>| {
        let request = Request::post(format!("{path}/world-checkpoint/{endpoint}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", api(guest)))
            .body(Body::from(bytes))
            .unwrap();
        app.clone().oneshot(request)
    };
    let candidate = Uuid::now_v7();
    let sync = |mode| {
        SyncRequest {
            mode,
            cache: Cache::Empty,
            candidate,
        }
        .encode()
        .unwrap()
    };
    let target = state.worlds.latest(host).unwrap().id;
    let entries = Entries {
        target,
        indices: vec![0],
    }
    .encode()
    .unwrap();
    for public in [false, true, false] {
        assert_eq!(
            request(
                &app,
                TEST_PLAYER,
                "PATCH",
                &path,
                json!({"isPublic":public})
            )
            .await["code"],
            0
        );
        let expected = if public {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        for (endpoint, body) in [("sync", sync(Mode::Prefetch)), ("entries", entries.clone())] {
            let response = send(endpoint, body).await.unwrap();
            assert_eq!(response.status(), expected);
            response.into_body().collect().await.unwrap();
        }
    }
    assert_eq!(
        request(&app, TEST_PLAYER, "PATCH", &path, json!({"isPublic":true})).await["code"],
        0
    );
    assert_eq!(
        send("sync", sync(Mode::Takeover)).await.unwrap().status(),
        StatusCode::CONFLICT
    );
}

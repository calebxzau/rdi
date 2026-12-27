use super::*;
use serde_json::json;

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn creator_moderation_is_ticket_scoped_and_public_visitors_own_their_marks(
    pool: sqlx::PgPool,
) {
    let (_dir, state) = auth_state(pool).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let member = Uuid::now_v7();
    let guest = Uuid::now_v7();
    state.repo.test_invite(host, member).await;
    state.repo.test_account(guest).await;
    gateway_ready(&state).await;
    let session = host_online(&state, host).await;
    let app = authed_router(state.clone());
    let path = format!("/hosts/{host}/sync-chunks");
    let owner_path = format!("/hosts/{host}/owner/sync-chunks");
    let chunk = json!({"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":8});
    let mutate = |player, revision| {
        Some(json!({
            "sessionId":session, "playerId":player,
            "expectedRevision":revision, "chunk":chunk
        }))
    };
    let remove = |revision| Some(json!({"expectedRevision":revision, "chunk":chunk}));

    assert_eq!(
        call(&app, "PUT", path.clone(), mutate(guest, 0)).await["code"],
        -1
    );
    state
        .repo
        .update_host(host, None, Some(true))
        .await
        .unwrap();
    assert_eq!(
        call(&app, "PUT", path.clone(), mutate(guest, 0)).await["data"]["outcome"],
        "Added"
    );
    assert_eq!(state.repo.role(host, guest).await.unwrap(), None);
    for player in [member, TEST_PLAYER] {
        for method in ["PUT", "DELETE"] {
            let reply = call(&app, method, path.clone(), mutate(player, 1)).await;
            assert_eq!(reply["data"]["reason"], "OwnedByOther");
        }
    }
    assert_eq!(
        call(&app, "DELETE", path.clone(), mutate(guest, 1)).await["data"]["outcome"],
        "Removed"
    );
    assert_eq!(
        call(&app, "PUT", path.clone(), mutate(guest, 2)).await["data"]["revision"],
        3
    );
    state
        .repo
        .update_host(host, None, Some(false))
        .await
        .unwrap();
    assert_eq!(
        call(&app, "DELETE", path.clone(), mutate(guest, 3)).await["code"],
        -1
    );

    let owner_list = call(&app, "GET", owner_path.clone(), None).await;
    assert_eq!(
        owner_list["data"]["chunks"][0]["ownerId"],
        guest.to_string()
    );
    assert_eq!(
        call(&app, "DELETE", owner_path.clone(), remove(2)).await["data"]["reason"],
        "RevisionConflict"
    );
    let mut forged = remove(3).unwrap();
    forged["playerId"] = json!(TEST_PLAYER);
    assert_eq!(
        call(&app, "DELETE", owner_path.clone(), Some(forged)).await["data"]["reason"],
        "InvalidRequest"
    );
    for player in [member, guest] {
        let token = valid_ticket(tickets::AUDIENCE_API, player, None);
        assert_eq!(
            player_call(&app, "GET", &owner_path, &token).await["code"],
            -1
        );
        let req = Request::delete(&owner_path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(remove(3).unwrap().to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["code"], -1);
    }
    let result = call(&app, "DELETE", owner_path.clone(), remove(3)).await;
    assert_eq!(result["data"]["outcome"], "Removed");
    assert_eq!(result["data"]["revision"], 4);
    let snapshot = state.repo.read_sync_chunks(host).await.unwrap();
    assert!(snapshot.chunks.is_empty());
    assert!(snapshot.membership_revisions.is_empty());
    assert_eq!(
        call(&app, "PUT", path, mutate(member, 4)).await["data"]["outcome"],
        "Added"
    );
    state.presence.offline(GW, host, session).await.unwrap();
    let offline = call(&app, "GET", owner_path.clone(), None).await;
    assert_eq!(offline["data"]["revision"], 5);
    assert_eq!(offline["data"]["chunks"][0]["ownerId"], member.to_string());
    let result = call(&app, "DELETE", owner_path.clone(), remove(5)).await;
    assert_eq!(result["data"]["outcome"], "Removed");
    assert_eq!(result["data"]["chunks"], json!([]));
    let repeated = call(&app, "DELETE", owner_path, remove(6)).await;
    assert_eq!(repeated["data"]["outcome"], "AlreadyAbsent");
    assert_eq!(repeated["data"]["revision"], 7);
}

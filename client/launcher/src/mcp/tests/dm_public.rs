use super::*;
use crate::play::room::uuid_of;

const ID: &str = "0193d3a4-1111-7000-8000-000000000001";
const OTHER: &str = "0193d3a4-1111-7000-8000-000000000002";
const LOCKED: &str = "0193d3a4-1111-7000-8000-000000000003";
const PLAYER: &str = "01a2ce8b-d541-7345-8abc-5f23ac19105f";

fn fixture(snapshot: Value) -> (FakeServer, Live) {
    let host = json!({"id":ID, "name":"玩家世界", "state":"Offline", "isPublic":true,
        "creatorId":"66a00000-0000-0000-0000-000100000000", "role":"OWNER",
        "modpackId":uuid_of(PACK).unwrap(), "packVer":"1.0", "memberCount":1});
    let mut guest = host.clone();
    guest["id"] = json!(OTHER);
    guest["role"] = json!("GUEST");
    guest["creatorId"] = json!(PLAYER);
    let server = FakeServer::new(vec![
        ("/player/dm-ticket".into(), json!("local-test")),
        ("/modpack/infos".into(), json!([{"id":PACK, "name":"甲包","mcVer":"V211","modloader":"neoforge"}])),
        ("/hosts/public".into(), json!({"items":[guest], "nextBefore":OTHER})),
        ("/hosts/directory".into(), json!({"items":[
            {"id":LOCKED, "name":"私人世界", "isPublic":false, "role":"LOCKED"}, guest
        ], "nextBefore":OTHER})),
        (format!("/hosts/{ID}"), host),
        (format!("/hosts/{OTHER}"), guest),
        (format!("/hosts/{ID}/owner/sync-chunks"), snapshot),
    ]);
    let (context, ui) = context_with_ui();
    signed_in(&ui, &server);
    (server, Live::with_context(context))
}

#[test]
fn directory_preserves_locked_rows_without_fetching_private_data() {
    let (server, live) = fixture(json!({}));
    let page = live.wire("host_query", json!({"action":"list","scope":"directory","limit":2}), false);
    let locked = page.lines().find(|line| line.contains(LOCKED)).unwrap();
    assert!(locked.contains("私人世界") && locked.contains("locked | false") && !locked.contains(PACK), "{locked}");
    assert!(page.find(LOCKED) < page.find(OTHER) && page.contains(&format!("next_before={OTHER}")), "{page}");
    assert!(!page.contains("Missing modpack"));
    let hits = server.hits.lock().unwrap();
    assert!(hits.iter().any(|path| path == "/hosts/directory"));
    assert!(!hits.iter().any(|path| path.contains(LOCKED) || path.starts_with("/host/")));
}

#[test]
fn effective_owner_can_manage_a_private_host_without_owning_it() {
    let server = FakeServer::new(vec![
        ("/player/dm-ticket".into(), json!("local-test")),
        (format!("/hosts/{ID}"), json!({"id":ID, "name":"私人世界", "state":"Offline", "isPublic":false,
            "creatorId":PLAYER, "role":"OWNER", "modpackId":uuid_of(PACK).unwrap(), "packVer":"1.0"})),
    ]);
    let (context, ui) = context_with_ui();
    signed_in(&ui, &server);
    let live = Live::with_context(context);
    live.wire("host_manage", json!({"action":"set_public","host_id":ID,"is_public":false}), false);
    live.wire("host_manage", json!({"action":"member_remove","host_id":ID,"player_id":PLAYER}), true);
    let requests = server.requests.lock().unwrap();
    assert!(requests.iter().any(|r| r.starts_with(&format!("PATCH /hosts/{ID} "))));
    assert!(!requests.iter().any(|r| r.starts_with("DELETE ")));
}

#[test]
fn public_scope_does_not_change_membership_or_let_guests_manage() {
    let (server, live) = fixture(json!({"revision":7,"limits":{"maxTotal":256},"chunks":[
        {"ownerId":PLAYER,"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":5}
    ]}));
    let page = live.wire("host_query", json!({"action":"list","scope":"public","limit":1}), false);
    assert!(page.contains("guest") && page.contains("is_public") && page.contains(&format!("next_before={OTHER}")), "{page}");
    live.wire("host_query", json!({"action":"list","scope":"public","limit":51}), true);
    live.wire("host_query", json!({"action":"list","before":OTHER}), true);
    for host in [HOST, OTHER] {
        live.wire("host_query", json!({"action":"sync_chunk_list","host_id":host}), true);
        live.wire("host_manage", json!({"action":"set_public","host_id":host,"is_public":false}), true);
    }
    live.wire("host_manage", json!({"action":"set_public","host_id":ID}), true);
    live.wire("host_manage", json!({"action":"set_public","host_id":ID,"is_public":true}), false);
    let list = live.wire("host_query", json!({"action":"sync_chunk_list","host_id":ID}), false);
    assert!(list.contains(PLAYER) && list.contains("revision 7") && list.contains("-3 | 5"), "{list}");
    let requests = server.requests.lock().unwrap();
    assert!(!requests.iter().any(|r| r.contains("/host/my") || r.contains(&format!("{OTHER}/owner/"))));
    let writes: Vec<_> = requests.iter().filter(|r| r.starts_with("PATCH ")).cloned().collect();
    assert_eq!(writes, [format!(r#"PATCH /hosts/{ID} {{"isPublic":true}}"#)]);
}

#[test]
fn owner_removal_needs_coordinates_and_an_acknowledged_revision() {
    let (server, live) = fixture(json!({"revision":8,"limits":{"maxTotal":256},"chunks":[],"outcome":"Removed"}));
    let mut args = json!({"action":"sync_chunk_remove","host_id":ID,"chunk_x":-3,"chunk_z":5,
        "dimension_id":"minecraft:overworld"});
    live.wire("host_manage", args.clone(), true);
    args["expected_revision"] = json!(7);
    for (field, invalid) in [("chunk_z",json!(2147483648_i64)),("dimension_id",json!("invalid")),("host_id",json!(OTHER))] {
        let mut bad = args.clone();
        bad[field] = invalid;
        live.wire("host_manage", bad, true);
    }
    let result = live.wire("host_manage", args.clone(), false);
    assert!(result.contains("removed") && result.contains("revision 8"), "{result}");
    let prefix = format!("DELETE /hosts/{ID}/owner/sync-chunks ");
    {
        let requests = server.requests.lock().unwrap();
        let deletes: Vec<_> = requests.iter().filter(|r| r.starts_with("DELETE ")).collect();
        assert_eq!(deletes.len(), 1);
        let body: Value = serde_json::from_str(deletes[0].strip_prefix(&prefix).unwrap()).unwrap();
        assert_eq!(body, json!({"expectedRevision":7,"chunk":{"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":5}}));
    }
    args["expected_revision"] = json!(6);
    live.wire("host_manage", args, true);
}

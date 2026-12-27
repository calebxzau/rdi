use super::tools::{Context, HostId, parse_host_id, signed_in, string_arg};
use crate::{
    api::{Client, dm},
    rooms::{
        model::{Friend, HostDetail, Member, Role},
        permissions::{self, Me, Pane},
        requests,
    },
};
use anyhow::{Context as _, Result, bail, ensure};
use rdi_dm::client::sync_chunks::{Key, Outcome};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn schema(name: &str) -> Value {
    let host = json!({"type": "string", "description": "Host ID from host_query action=list."});
    let qq = json!({"type": "string", "pattern": "^[0-9]{1,20}$", "description": "The player's QQ number."});
    let properties = match name {
        "player_get" => json!({"qq": qq}),
        "host_member_list" | "host_sync_chunk_list" => json!({"host_id": host}),
        "host_set_public" => json!({"host_id": host, "is_public": {"type":"boolean"}}),
        "host_sync_chunk_remove" => json!({
            "host_id": host,
            "expected_revision": {"type":"integer","minimum":0,"maximum":i64::MAX - 1},
            "dimension_id": {"type":"string","minLength":1},
            "chunk_x": {"type":"integer","minimum":i32::MIN,"maximum":i32::MAX},
            "chunk_z": {"type":"integer","minimum":i32::MIN,"maximum":i32::MAX}
        }),
        "host_member_add" => json!({"host_id": host, "qq": qq}),
        "host_member_remove" => json!({
            "host_id": host,
            "player_id": {"type": "string", "description": "Player ID from host_query action=member_list or player_get."}
        }),
        "host_rename" => json!({"host_id": host, "name": {"type": "string", "minLength": 1}}),
        _ => unreachable!("unknown host member tool"),
    };
    let required: Vec<_> = properties.as_object().unwrap().keys().collect();
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn qq(arguments: &Value) -> Result<&str> {
    let qq = string_arg(arguments, "qq")?;
    ensure!(qq.len() <= 20 && qq.bytes().all(|b| b.is_ascii_digit()), "Expected a QQ number of up to 20 digits.");
    Ok(qq)
}

fn player(friend: Friend) -> Result<Value> {
    Ok(json!({"name": friend.name, "player_id": friend.id, "dm_player_id": friend.uuid}))
}

pub(super) async fn run(context: &Context, name: &str, arguments: &Value) -> Result<Value> {
    let fields = &schema(name)["properties"];
    for field in arguments.as_object().context("Expected an object.")?.keys() {
        ensure!(fields.get(field).is_some(), "Unknown argument {field}.");
    }
    let api = signed_in(context).await?.api;
    if name == "player_get" {
        return player(requests::friend_by_qq(api.server(), qq(arguments)?).await?);
    }
    let host = parse_host_id(arguments)?;
    let host_id = string_arg(arguments, "host_id")?;
    let result = match name {
        "host_set_public" | "host_sync_chunk_list" | "host_sync_chunk_remove" => {
            let HostId::Dm(id) = host else { bail!("This action requires a DM host.") };
            let info = require_owner(&api, id).await?;
            if name == "host_set_public" {
                let public = arguments["is_public"].as_bool().context("Specify is_public.")?;
                ensure!(info.is_idle(), "Wait until the DM host is offline and no takeover is pending.");
                api.dm_set_public(id, public).await?;
                Ok(json!({"host_id":id, "is_public":public}))
            } else if name == "host_sync_chunk_list" {
                let snapshot = api.dm_owner_chunks(id).await?;
                let chunks = snapshot.chunks.into_iter().map(|(key, owner)| json!({
                    "dimension_id":key.dimension_id, "chunk_x":key.chunk_x,
                    "chunk_z":key.chunk_z, "owner_id":owner,
                })).collect::<Vec<_>>();
                return Ok(json!({"host_id":id, "revision":snapshot.revision, "max_total":snapshot.max_total, "chunks":chunks}));
            } else {
                let coord = |field: &str| arguments[field].as_i64().and_then(|n| i32::try_from(n).ok()).context("Invalid chunk coordinate.");
                let key = Key {
                    dimension_id: string_arg(arguments, "dimension_id")?.to_owned(),
                    chunk_x: coord("chunk_x")?,
                    chunk_z: coord("chunk_z")?,
                };
                let expected = arguments["expected_revision"].as_i64().context("Specify expected_revision from sync_chunk_list.")?;
                let (outcome, revision) = api.dm_remove_chunk(id, expected, &key).await?;
                return Ok(json!({"host_id":id, "revision":revision, "removed":outcome == Outcome::Removed,
                    "dimension_id":key.dimension_id, "chunk_x":key.chunk_x, "chunk_z":key.chunk_z}));
            }
        }
        "host_member_list" => {
            let members = match host {
                HostId::Cloud(id) => cloud_members(&api, id).await?,
                HostId::Dm(id) => api.dm_members(id).await?.into_iter().map(dm_member).collect(),
            };
            return Ok(json!({"host_id": host_id, "members": members}));
        }
        "host_member_add" => {
            let qq = qq(arguments)?;
            match host {
                HostId::Cloud(id) => {
                    require_manager(&api, id).await?;
                    requests::invite(api.server(), id, qq).await?;
                }
                HostId::Dm(id) => {
                    require_owner(&api, id).await?;
                    api.dm_invite(id, qq).await?;
                }
            }
            Ok(json!({"host_id": host_id, "qq": qq}))
        }
        "host_member_remove" => {
            let player_id = string_arg(arguments, "player_id")?;
            remove(&api, host, player_id).await?;
            Ok(json!({"host_id": host_id, "player_id": player_id}))
        }
        "host_rename" => {
            let name = string_arg(arguments, "name")?;
            ensure!(!name.chars().any(char::is_control), "Host names cannot contain control characters.");
            match host {
                HostId::Cloud(id) => {
                    require_manager(&api, id).await?;
                    // Master applies only the supplied OptionsDto fields, including during play.
                    api.server().put::<()>(&format!("/host/{id}/options"), Some(&json!({"name": name}))).await?;
                }
                HostId::Dm(id) => {
                    require_owner(&api, id).await?;
                    api.dm_rename(id, name).await?;
                }
            }
            Ok(json!({"host_id": host_id, "name": name}))
        }
        _ => bail!("Unknown host member tool."),
    };
    context.bridge.hosts_changed();
    result
}

async fn require_manager(api: &Client, id: &str) -> Result<HostDetail> {
    let host = requests::detail(api.server(), id).await?;
    let me = Me { id: &api.uid()?, is_dav: api.is_dav() };
    ensure!(permissions::can_manage(&host, me), "Only the host owner or an admin can do this.");
    Ok(host)
}

async fn require_owner(api: &Client, id: Uuid) -> Result<dm::HostDetail> {
    let detail = api.dm_host_detail(id).await?;
    ensure!(detail.host.role == dm::Role::Owner, "Only the DM host owner can do this.");
    Ok(detail)
}

async fn cloud_members(api: &Client, id: &str) -> Result<Vec<Value>> {
    let members = permissions::sorted(requests::members(api.server(), id).await?);
    if members.is_empty() {
        return Ok(Vec::new());
    }
    let ids = members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join("\n");
    let profiles: Vec<Friend> = api.get_query("/player/infos", &[("ids", ids)]).await?;
    Ok(members.into_iter().map(|member| {
        // A missing account is represented by a placeholder profile with a different ID.
        let name = profiles.iter().find(|p| p.id == member.id).map(|p| &p.name);
        json!({"player_id": member.id, "name": name, "role": member.role.wire()})
    }).collect())
}

fn dm_member(member: dm::Member) -> Value {
    let role = match member.role {
        dm::Role::Owner => "OWNER",
        dm::Role::Member => "MEMBER",
        dm::Role::Guest => "GUEST",
    };
    json!({"player_id": member.id, "name": member.name, "role": role})
}

async fn dm_player_id(api: &Client, id: &str) -> Result<Uuid> {
    if id.len() == 24 {
        ensure!(id.bytes().all(|b| b.is_ascii_hexdigit()), "Expected a player ObjectId.");
        let id = id.to_ascii_lowercase();
        let profiles: Vec<Friend> = api.get_query("/player/infos", &[("ids", id.clone())]).await?;
        return profiles.into_iter().find(|p| p.id == id).map(|p| p.uuid).context("Player not found.");
    }
    Uuid::parse_str(id).context("Expected a DM player UUID or a player ObjectId.")
}

async fn remove(api: &Client, host: HostId<'_>, player_id: &str) -> Result<()> {
    let uid = api.uid()?;
    match host {
        HostId::Cloud(id) => {
            let target = player_id.to_ascii_lowercase();
            ensure!(target.len() == 24 && target.bytes().all(|b| b.is_ascii_hexdigit()), "Expected a player ObjectId.");
            let host = require_manager(api, id).await?;
            let members = requests::members(api.server(), id).await?;
            check_kick(&host, &members, Me { id: &uid, is_dav: api.is_dav() }, &target)?;
            requests::kick(api.server(), id, &target).await
        }
        HostId::Dm(id) => {
            let target = dm_player_id(api, player_id).await?;
            // DM's DELETE route also lets a member leave by supplying their own UUID.
            ensure!(target != api.account_uuid()?, "You cannot remove yourself.");
            let host = require_owner(api, id).await?.host;
            ensure!(target != host.creator_id, "You cannot remove the host owner.");
            let members = api.dm_members(id).await?;
            ensure!(members.iter().any(|m| m.id == target && m.role == dm::Role::Member), "Player is not a removable member.");
            api.dm_remove_member(id, target).await
        }
    }
}

fn check_kick(host: &HostDetail, members: &[Member], me: Me<'_>, target: &str) -> Result<()> {
    ensure!(!target.eq_ignore_ascii_case(me.id), "You cannot remove yourself.");
    ensure!(target != host.owner_id, "You cannot remove the host owner.");
    let member = members.iter().find(|m| m.id == target).context("Player is not a host member.")?;
    ensure!(Pane::new(host, members, me).can_kick(member), "You lack permission to remove this member.");
    // Master requires the actual owner role to remove another admin.
    if member.role == Role::Admin {
        ensure!(members.iter().any(|m| m.id == me.id && m.role == Role::Owner), "Only the host owner can remove an admin.");
    }
    ensure!(members.len() > 2, "Cloud hosts must retain at least two members.");
    Ok(())
}

pub(super) fn render(name: &str, value: &Value) -> String {
    let host = value["host_id"].as_str().unwrap_or_default();
    let player = value["player_id"].as_str().unwrap_or_default();
    match name {
        "player_get" => format!("{} | player_id {player} | dm_player_id {}", value["name"], value["dm_player_id"].as_str().unwrap_or_default()),
        "host_member_list" => {
            let count = value["members"].as_array().map_or(0, Vec::len);
            let mut out = format!("Host {host} | {count} members");
            super::render::table(&mut out, &value["members"], &["player_id", "name", "role"]);
            out
        }
        "host_member_add" => format!("Added QQ {} to host {host}.", value["qq"].as_str().unwrap_or_default()),
        "host_member_remove" => format!("Removed player {player} from host {host}."),
        "host_rename" => format!("Renamed host {host} to {}.", value["name"]),
        "host_set_public" if value["is_public"] == true =>
            format!("DM host {host} is public. Any signed-in player can download, edit and take over the save."),
        "host_set_public" => format!("DM host {host} is private. Access is limited to the owner and invited members."),
        "host_sync_chunk_list" => {
            let count = value["chunks"].as_array().map_or(0, Vec::len);
            let mut out = format!("Host {host} | revision {} | {count}/{} sync chunks", value["revision"], value["max_total"]);
            super::render::table(&mut out, &value["chunks"], &["dimension_id", "chunk_x", "chunk_z", "owner_id"]);
            out
        }
        "host_sync_chunk_remove" => {
            let outcome = if value["removed"] == true { "removed" } else { "already absent" };
            format!("Host {host} | sync mark {} ({}, {}) {outcome} | revision {}",
                value["dimension_id"].as_str().unwrap_or_default(), value["chunk_x"], value["chunk_z"], value["revision"])
        }
        _ => unreachable!("unknown host member tool"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "6b36ec80c0804a2bd5000001";
    const UUID: &str = "01a2ce8b-d541-7345-8abc-5f23ac19105f";

    #[tokio::test]
    async fn lookup_and_dm_member_table_ids_work_for_removal() {
        let body = json!({"code":0,"data":[{"id":ID,"uuid":UUID,"name":"Player"}]}).to_string();
        let (server, request) = crate::api::server::tests::mock("200 OK", Some("application/json"), &body, None).await;
        let api = Client::for_test(server, "66a000000000000000000001", "Me");
        let profile = player(Friend { id: ID.into(), uuid: UUID.parse().unwrap(), name: "Player".into() }).unwrap();
        assert_eq!(profile["player_id"], ID);
        assert_eq!(profile["dm_player_id"], UUID);
        let id = dm_player_id(&api, ID).await.unwrap();
        assert!(request.await.unwrap().starts_with(&format!("GET /player/infos?ids={ID} ")));
        assert_eq!(id, dm_player_id(&api, UUID).await.unwrap());
        let member = dm_member(dm::Member {
            id, name: "Player".into(), role: dm::Role::Member, skin: "private".into(), is_slim: false,
        });
        let table = render("host_member_list", &json!({"host_id": UUID, "members": [member]}));
        assert!(table.contains("player_id | name | role"));
        assert!(table.contains(&format!("{UUID} | Player | MEMBER")));
        assert!(!table.contains("private"));
        assert!(dm_player_id(&api, "../member").await.is_err());
    }

    #[test]
    fn qq_is_a_digit_string_and_preserves_leading_zeroes() {
        assert_eq!(qq(&json!({"qq": "012345"})).unwrap(), "012345");
        assert!(qq(&json!({"qq": 12345})).is_err());
        assert!(qq(&json!({"qq": "123/45"})).is_err());
        assert_eq!(schema("host_member_add")["properties"]["qq"]["type"], "string");
    }

    #[test]
    fn kick_requires_permission_and_cannot_remove_the_actor_or_owner() {
        let host: HostDetail = serde_json::from_value(json!({
            "_id": ID, "name": "Host", "ownerId": "owner", "packVer": "1", "version": 2,
            "difficulty": 2, "gameMode": 0, "levelType": "normal",
            "members": [
                {"id": "owner", "role": "OWNER"}, {"id": "admin", "role": "ADMIN"},
                {"id": "member", "role": "MEMBER"}
            ]
        })).unwrap();
        let check = |actor, target| check_kick(&host, &host.members, Me { id: actor, is_dav: false }, target);
        assert!(check("owner", "admin").is_ok());
        assert!(check("admin", "member").is_ok());
        assert!(check("admin", "admin").is_err());
        assert!(check("admin", "owner").is_err());
        assert!(check("member", "admin").is_err());
        assert!(check("owner", "absent").is_err());
    }
}

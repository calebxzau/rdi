//! Host identity selects the service. A DM host can pin an immutable V2 revision.
use crate::modpack_v2::{self, dm_task, install as instances};
use super::tools::{self, Context, HostId, NOT_SIGNED_IN, bool_arg, string_arg};
use crate::api::{Client, dm};
use crate::dm::capabilities;
use crate::pack_install;
use crate::play::room::{self, Brief};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(super) async fn run(context: &Context, name: &str, arguments: &Value) -> Result<Value> {
    if name == "host_list" {
        let account = tools::signed_in(context).await?;
        if matches!(arguments["scope"].as_str(), Some("public" | "directory")) {
            let before = tools::optional_string(arguments, "before")?
                .map(Uuid::parse_str).transpose().context("Invalid DM host cursor.")?;
            let limit = arguments["limit"].as_u64().unwrap_or(20);
            ensure!((1..=50).contains(&limit), "Expected a page size from 1 to 50.");
            let page = if arguments["scope"] == "directory" {
                account.api.dm_directory(before, limit as u32).await?
            } else {
                account.api.dm_public_hosts(before, limit as u32).await?.into()
            };
            let mut list = dm_rows(&account.api, page.items).await;
            list["next_before"] = json!(page.next_before);
            return Ok(list);
        }
        ensure!(arguments.get("before").is_none() && arguments.get("limit").is_none(), "Pagination requires scope=public or directory.");
        let (cloud, dm) = tokio::join!(cloud_list_hosts(&account.api), dm_list(&account.api));
        return combine_lists(cloud, dm);
    }
    match (name, tools::parse_host_id(arguments)?) {
        ("host_get", HostId::Cloud(id)) => cloud_get_host(context, id).await,
        ("host_get", HostId::Dm(id)) => dm_detail(context, id).await,
        ("host_play", host) => play(context, host, arguments).await,
        ("host_modpack_install", host) => install(context, host, arguments).await,
        _ => unreachable!("unknown host tool"),
    }
}

fn combine_lists(cloud: Result<Value>, dm: Result<Value>) -> Result<Value> {
    let both_failed = cloud.is_err() && dm.is_err();
    let mut hosts = Vec::new();
    let mut warnings = Vec::new();
    for (source, result) in [("Cloud", cloud), ("DM", dm)] {
        match result {
            Ok(mut list) => {
                hosts.append(list["hosts"].as_array_mut().context("Missing host list")?);
                if let Some(issues) = list["warnings"].as_array_mut() {
                    warnings.append(issues);
                }
            }
            Err(error) => {
                tracing::warn!(source, error = %format!("{error:#}"), "Cannot list hosts");
                warnings.push(json!(format!("{source} hosts unavailable.")));
            }
        }
    }
    if both_failed {
        bail!("Both cloud and DM host lists are unavailable.");
    }
    let status = if warnings.is_empty() { "ok" } else { "partial" };
    Ok(json!({"hosts": hosts, "status": status, "warnings": warnings}))
}

async fn cloud_list_hosts(api: &Client) -> Result<Value> {
    let uid = api.uid()?;
    let hosts: Vec<crate::api::model::HostBrief> = api.get("/host/my").await.context("读取我的房间失败")?;
    let hosts: Vec<Value> = hosts
        .into_iter()
        .map(|h| {
            json!({
                "type": "cloud", "host_id": h.id,
                "role": if h.owner_id.as_deref() == Some(&uid) { Some("owner".to_owned()) } else { h.role.map(|role| role.wire().to_ascii_lowercase()) },
                "name": h.name,
                "modpack": h.modpack_name,
                "modpack_version": h.pack_ver,
                "status": match h.status {
                    crate::api::model::HostStatus::Playable => "playable",
                    crate::api::model::HostStatus::Started => "started",
                    crate::api::model::HostStatus::Stopped => "stopped",
                    crate::api::model::HostStatus::Other => "unknown",
                },
                "can_play": h.playable,
                "online_players": h.online_player_ids.len(),
            })
        })
        .collect();
    Ok(json!({"hosts": hosts}))
}

async fn cloud_get_host(context: &Context, id: &str) -> Result<Value> {
    use crate::rooms::{model::Role, permissions::{self, Me}, requests};
    let account = tools::signed_in(context).await?;
    let detail = requests::detail(account.api.server(), id).await.context("获取房间信息失败")?;
    let uid = account.api.uid()?;
    let me = Me { id: &uid, is_dav: account.api.is_dav() };
    let role = if detail.owner_id == uid {
        Role::Owner
    } else {
        detail.members.iter().find(|m| m.id == uid).map_or(Role::Guest, |m| m.role)
    };
    let can_manage = permissions::can_manage(&detail, me);
    let can_play = permissions::can_play(&detail, me);
    let installed = pack_install::state_in(&context.tasks, &context.versions, &detail.modpack.id, &detail.pack_ver);
    use super::host_creation::{DIFFICULTIES, MODES};
    Ok(json!({
        "type": "cloud", "host_id": detail.id, "name": detail.name,
        "role": role.wire().to_ascii_lowercase(), "owner_id": detail.owner_id,
        "can_play": can_play,
        "permissions": {
            "can_play": can_play, "can_manage": can_manage, "can_rename": can_manage,
            "can_view_members": permissions::can_view_members(&detail, me),
            "can_invite": can_manage, "can_remove_members": can_manage,
            "can_leave": matches!(role, Role::Admin | Role::Member),
        },
        "modpack": {"id": detail.modpack.id, "name": detail.modpack.name, "version": detail.pack_ver},
        "modpack_on_this_computer": installation(installed),
        "settings": {
            "difficulty": DIFFICULTIES.get(detail.difficulty as usize),
            "game_mode": MODES.get(detail.game_mode as usize),
            "terrain": detail.level_type, "whitelist": detail.whitelist, "allow_cheats": detail.allow_cheats,
            "game_rules": detail.game_rules,
        },
        "extra_mods": detail.extra_mods.len(),
        "disabled_mods": detail.disabled_mods.len(),
        "supported": crate::local_packs::mc_version_name(&detail.modpack.mc_ver).is_some_and(|mc| crate::mc_install::meta::runtime(mc, &detail.modpack.modloader).is_ok()),
    }))
}

fn installation(state: pack_install::State) -> Value {
    match state {
        pack_install::State::Installed => json!({"state": "installed"}),
        pack_install::State::Installing(task) => json!({"state": "installing", "task_id": task}),
        pack_install::State::Missing => json!({"state": "missing"}),
    }
}

async fn play(context: &Context, host: HostId<'_>, arguments: &Value) -> Result<Value> {
    let allow_duplicate = bool_arg(arguments, "allow_duplicate")?;
    let kit = context.bridge.room().await?.context(NOT_SIGNED_IN)?;
    let request = room::RoomStart {
        expected: None,
        host_id: match host {
            HostId::Cloud(id) => id.to_owned(),
            HostId::Dm(id) => id.to_string(),
        },
        window: kit.window,
        allow_duplicate,
    };
    let java = (context.java)();
    let entered = match host {
        HostId::Cloud(_) => room::enter(&kit.api, &kit.tasks, &context.versions, java, kit.deps, request).await?,
        HostId::Dm(_) => room::enter_dm(&kit.api, &kit.tasks, &context.versions, java, kit.deps, request).await?,
    };
    Ok(tools::entered_result(entered))
}

fn host_install_update(arguments: &Value) -> Result<crate::pack_install::Update> {
    let update = crate::pack_install::Update {
        from_version: arguments
            .get("from_version")
            .map(|_| string_arg(arguments, "from_version").map(str::to_owned))
            .transpose()?,
        migrate_user_data: bool_arg(arguments, "migrate_user_data")?,
        copy_saves: bool_arg(arguments, "copy_saves")?,
        remove_old_version: bool_arg(arguments, "remove_old_version")?,
        repair: false,
    };
    update.check_release()?;
    if update.remove_old_version && !update.migrate_user_data || update.copy_saves && !update.migrate_user_data {
        bail!("请先选择保留个人数据");
    }
    if update.migrate_user_data && update.from_version.is_none() {
        bail!("请选择旧版本");
    }
    Ok(update)
}

async fn install(context: &Context, host: HostId<'_>, arguments: &Value) -> Result<Value> {
    let update = host_install_update(arguments)?;
    let include_extras = bool_arg(arguments, "include_extras")?;
    let kit = context.bridge.install().await?.context(NOT_SIGNED_IN)?;
    let deps = tokio::task::spawn_blocking(kit.deps).await.context("准备安装失败")?;
    let check = match host {
        HostId::Cloud(id) => room::pack_check(&kit.api, id, &deps.tasks, &deps.versions).await?,
        HostId::Dm(id) => {
            let (detail, pack) = dm_pack(&kit.api, &deps.versions, id).await?;
            let host = detail.host;
            ensure!(capabilities::for_pack(&pack).join, "该整合包的游戏版本或加载器不支持DM房间");
            if let Some(r) = host.revision()? {
                ensure!(!include_extras && update == pack_install::Update::default(), "DM修订不支持迁移单人存档或替换其他版本");
                let key = dm_task(r);
                if let Some(task) = deps.tasks.active(&key) { return Ok(json!({"result":"installing","task_id":task})); }
                let task = deps.tasks.begin(format!("安装房间整合包 {} Rev{}",pack.name,r.rev_id),key).context("正在安装房间整合包")?;
                let run = task.id().to_owned();
                tokio::spawn(async move {
                    let result = async {
                        let m = modpack_v2::manifest(&kit.api, r, Some(id)).await?;
                        modpack_v2::install_online(&kit.api,&deps,&m,Some(id),&task).await?;
                        Ok(())
                    }.await;
                    task.complete(result);
                });
                return Ok(json!({"result":"started","task_id":run,"modpack":pack.name,"modpack_version":host.pack_ver,"rev_id":r.rev_id}));
            }
            match pack_install::state(&deps, &pack.id, &host.pack_ver) {
                pack_install::State::Installed => room::PackCheck::Installed,
                pack_install::State::Installing(task) => room::PackCheck::Installing(task),
                pack_install::State::Missing => room::PackCheck::Missing(room::PackNeeded {
                    modpack_id: pack.id, version: host.pack_ver, name: pack.name, size: None,
                }),
            }
        }
    };
    let pack = match check {
        room::PackCheck::Installed => return Ok(json!({"result": "installed"})),
        room::PackCheck::Installing(task) => return Ok(json!({"result": "installing", "task_id": task})),
        room::PackCheck::Missing(pack) => pack,
    };
    let request = crate::pack_install::InstallRequest {
        update,
        modpack_id: pack.modpack_id,
        version: pack.version.clone(),
        include_extras,
    };
    let task = tokio::task::spawn_blocking(move || crate::pack_install::start(&deps, request))
        .await
        .context("开始安装整合包失败")??;
    Ok(json!({"result": "started", "task_id": task, "modpack": pack.name, "modpack_version": pack.version}))
}

fn dm_summary(host: &dm::Host, pack: Option<&Brief>) -> Value {
    let status = match host.state {
        dm::State::Online => "online",
        dm::State::Leaving => "leaving",
        dm::State::Offline => "offline",
        dm::State::Unavailable => "unavailable",
    };
    let role = match host.role {
        dm::Role::Owner => "owner",
        dm::Role::Member => "member",
        dm::Role::Guest => "guest",
    };
    json!({
        "type": "dm", "host_id": host.id, "name": host.name, "is_public": host.is_public,
        "status": status, "role": role, "can_play": pack.is_some_and(|pack| capabilities::for_pack(pack).can_play(host.state)),
    })
}

async fn dm_list(api: &Client) -> Result<Value> {
    let rows = api.dm_hosts().await?.into_iter().map(dm::DirectoryEntry::Accessible).collect();
    Ok(dm_rows(api, rows).await)
}

async fn dm_rows(api: &Client, entries: Vec<dm::DirectoryEntry>) -> Value {
    // Locked rows carry no pack or player data and must never trigger follow-up requests.
    let mut ids = HashSet::new();
    let mut revisions = HashMap::new();
    let mut accessible = 0;
    let mut hosts = Vec::with_capacity(entries.len());
    for entry in entries {
        let dm::DirectoryEntry::Accessible(host) = &entry else {
            hosts.push((entry, None));
            continue;
        };
        accessible += 1;
        let id = match room::dm_pack_id(host) {
            Ok(id) => Some(id),
            Err(error) => {
                tracing::warn!(host_id = %host.id, %error, "Invalid DM modpack");
                None
            }
        };
        if let Some(id) = &id {
            match host.revision() {
                Ok(None) => { ids.insert(id.clone()); }
                Ok(Some(r)) => match modpack_v2::manifest(api, r, Some(host.id)).await {
                    Ok(m) => { revisions.insert(host.id, room::v2_brief(&m)); }
                    Err(e) => tracing::warn!(%e,host=%host.id,"Cannot load DM revision"),
                },
                Err(e) => tracing::warn!(%e,host=%host.id,"Invalid DM revision"),
            }
        }
        hosts.push((entry, id));
    }
    let mut packs = HashMap::new();
    if !ids.is_empty() {
        match api.post::<Vec<Brief>>("/modpack/infos", &json!(ids)).await {
            Ok(briefs) => packs.extend(briefs.into_iter().map(|pack| (pack.id.to_ascii_lowercase(), pack))),
            Err(error) => tracing::warn!(%error, "Cannot load DM modpacks"),
        }
    }
    let mut missing = 0;
    let rows = hosts.into_iter().map(|(entry, id)| {
        let host = match entry {
            dm::DirectoryEntry::Accessible(host) => host,
            dm::DirectoryEntry::Locked { id, name } => return json!({
                "type":"dm", "host_id":id, "name":name, "role":"locked", "is_public":false, "can_play":false
            }),
        };
        let pack = match host.modpack_source {
            rdi_modpack::Source::V1 => id.as_ref().and_then(|id| packs.get(id)),
            rdi_modpack::Source::V2 => revisions.get(&host.id),
        };
        let mut row = dm_summary(&host, pack);
        row["modpack_source"] = json!(host.modpack_source);
        row["version_id"] = json!(host.modpack_version_id);
        row["rev_id"] = json!(host.modpack_rev_id);
        row["member_count"] = json!(host.member_count);
        row["modpack_version"] = json!(host.pack_ver);
        if let Some(id) = id {
            row["modpack_id"] = json!(id);
        }
        if let Some(pack) = pack {
            row["modpack"] = json!(pack.name);
            row["supported"] = json!(capabilities::for_pack(pack).join);
        } else {
            missing += 1;
        }
        row
    }).collect::<Vec<_>>();
    let warnings = if missing > 0 {
        vec![format!("Missing modpack information for {missing} of {accessible} DM hosts.")]
    } else {
        Vec::new()
    };
    json!({"hosts": rows, "warnings": warnings})
}

async fn dm_pack(api: &Client, versions: &std::path::Path, id: Uuid) -> Result<(dm::HostDetail, Brief)> {
    let detail = api.dm_host_detail(id).await.context("获取DM房间信息失败")?;
    let host = &detail.host;
    let pack_id = room::dm_pack_id(host)?;
    let pack = if let Some(r) = host.revision()? {
        room::v2_brief(&modpack_v2::manifest(api, r, Some(host.id)).await?)
    } else { room::installed_brief(api.server(), versions, &pack_id, &host.pack_ver).await? };
    Ok((detail, pack))
}

async fn dm_detail(context: &Context, id: Uuid) -> Result<Value> {
    let account = tools::signed_in(context).await?;
    let (detail, pack) = dm_pack(&account.api, &context.versions, id).await?;
    let host = &detail.host;
    let state = if let Some(r) = host.revision()? {
        if let Some(task) = context.tasks.active(&dm_task(r)) { pack_install::State::Installing(task) }
        else if instances::installed(&instances::select(&context.versions,r,true)?)?.is_some_and(|m| m.revision==r) {pack_install::State::Installed}
        else {pack_install::State::Missing}
    } else { pack_install::state_in(&context.tasks, &context.versions, &pack.id, &host.pack_ver) };
    Ok(dm_detail_value(host, &pack, state, detail.is_idle()))
}

fn dm_detail_value(host: &dm::Host, pack: &Brief, state: pack_install::State, idle: bool) -> Value {
    let mut detail = dm_summary(host, Some(pack));
    let owner = host.role == dm::Role::Owner;
    detail["owner_id"] = json!(host.creator_id);
    detail["permissions"] = json!({
        "can_play": detail["can_play"],
        "can_view_members": host.can_view_members(),
        "can_set_public": owner && idle,
        "can_manage_sync_chunks": owner,
        "can_manage": owner,
        "can_rename": owner,
        "can_invite": owner,
        "can_remove_members": owner,
        "can_leave": host.role == dm::Role::Member,
    });
    detail["modpack"] = json!({"id": pack.id, "name": pack.name, "version": host.pack_ver});
    if host.modpack_source == rdi_modpack::Source::V2 {
        detail["modpack"]["source"] = json!("v2");
        detail["modpack"]["version_id"] = json!(host.modpack_version_id);
        detail["modpack"]["rev_id"] = json!(host.modpack_rev_id);
    }
    detail["supported"] = json!(capabilities::for_pack(pack).join);
    detail["modpack_on_this_computer"] = installation(state);
    detail
}

pub(super) fn render(name: &str, value: &Value) -> String {
    if name == "host_get" {
        return super::render::yaml(value);
    }
    let count = value["hosts"].as_array().map_or(0, Vec::len);
    let mut out = if count == 0 && value["status"] != "partial" {
        "No hosts.".to_owned()
    } else {
        format!("Hosts found: {count}")
    };
    super::render::table(&mut out, &value["hosts"], &[
        "type", "host_id", "name", "status", "role", "can_play", "modpack", "modpack_id", "modpack_version",
        "modpack_source", "version_id", "rev_id", "supported", "online_players", "member_count", "is_public",
    ]);
    if let Some(cursor) = value["next_before"].as_str() {
        out.push_str(&format!("\nnext_before={cursor}"));
    }
    if let Some(warnings) = value["warnings"].as_array() {
        for warning in warnings.iter().filter_map(Value::as_str) {
            out.push('\n');
            out.push_str(warning);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    fn host() -> dm::Host {
        serde_json::from_value(json!({
            "id": "0193d3a4-1111-7000-8000-000000000001",
            "name": "好友联机",
            "state": "Offline",
            "creatorId": "66a00000-0000-0000-0000-00aa00000000",
            "role": "MEMBER",
            "modpackId": "66a00000-0000-0000-0000-000200000000",
            "packVer": "1.0",
        })).unwrap()
    }

    #[test]
    fn dm_pack_uses_object_id_and_rejects_invalid_versions() {
        let mut host = host();
        assert_eq!(room::dm_pack_id(&host).unwrap(), "66a000000000000000000002");
        host.pack_ver = "../other".into();
        assert!(room::dm_pack_id(&host).is_err());
        host.pack_ver = "1.0".into();
        host.modpack_id = host.id;
        assert!(room::dm_pack_id(&host).is_err());
    }

    #[test]
    fn dm_detail_distinguishes_membership_presence_and_installation() {
        let mut host = host();
        let mut pack = Brief {
            id: room::dm_pack_id(&host).unwrap(),
            name: "测试整合包".into(),
            mc_ver: "V211".into(),
            modloader: "neoforge".into(),
            icon: None,
        };
        let member = dm_detail_value(&host, &pack, pack_install::State::Installing("run-1".into()), true);
        assert_eq!(member["status"], "offline");
        assert_eq!(member["can_play"], true);
        assert_eq!(member["permissions"]["can_leave"], true);
        assert_eq!(member["permissions"]["can_rename"], false);
        assert_eq!(member["supported"], true);
        assert_eq!(member["modpack_on_this_computer"], json!({"state": "installing", "task_id": "run-1"}));
        let yaml = render("host_get", &member);
        assert!(yaml.contains("type: dm") && yaml.contains("task_id: run-1"));

        host.role = dm::Role::Guest;
        host.is_public = true;
        let guest = dm_detail_value(&host, &pack, pack_install::State::Installed, true);
        assert_eq!(guest["role"], "guest");
        assert_eq!(guest["is_public"], true);
        assert_eq!(guest["can_play"], true);
        for field in ["can_leave", "can_view_members", "can_set_public", "can_manage_sync_chunks"] {
            assert_eq!(guest["permissions"][field], false);
        }
        host.role = dm::Role::Owner;
        host.state = dm::State::Leaving;
        pack.mc_ver = "V201".into();
        pack.modloader = "forge".into();
        let owner = dm_detail_value(&host, &pack, pack_install::State::Installed, false);
        assert_eq!(owner["status"], "leaving");
        assert_eq!(owner["can_play"], true);
        assert_eq!(owner["permissions"]["can_play"], true);
        assert_eq!(owner["permissions"]["can_remove_members"], true);
        assert_eq!(owner["permissions"]["can_leave"], false);
        assert_eq!(owner["supported"], true);
        pack.modloader = "Fabric".into();
        let fabric = dm_detail_value(&host, &pack, pack_install::State::Installed, false);
        assert_eq!(fabric["can_play"], true);
        pack.mc_ver = "V071".into();
        pack.modloader = "forge".into();
        let unsupported = dm_detail_value(&host, &pack, pack_install::State::Installed, false);
        assert_eq!(unsupported["can_play"], false);
        assert_eq!(unsupported["supported"], false);
        assert_eq!(owner["modpack_on_this_computer"]["state"], "installed");
    }

    #[test]
    fn partial_lists_keep_accessible_hosts_and_name_the_failed_source() {
        let cloud = json!({"hosts": [{"type": "cloud", "host_id": "66a000000000000000000002"}]});
        let dm = json!({"hosts": [dm_summary(&host(), None)]});
        let both = combine_lists(Ok(cloud.clone()), Ok(dm.clone())).unwrap();
        assert_eq!(both["status"], "ok");
        let text = render("host_list", &both);
        assert!(text.contains("cloud | 66a000000000000000000002"));
        assert!(text.contains("dm | 0193d3a4-1111-7000-8000-000000000001"));

        let partial = combine_lists(Ok(cloud), Err(anyhow!("unavailable"))).unwrap();
        assert_eq!(partial["status"], "partial");
        assert!(render("host_list", &partial).contains("DM hosts unavailable."));
        let partial = combine_lists(Err(anyhow!("unavailable")), Ok(dm)).unwrap();
        assert_eq!(partial["hosts"][0]["type"], "dm");
        assert!(render("host_list", &partial).contains("Cloud hosts unavailable."));
        assert!(combine_lists(Err(anyhow!("unavailable")), Err(anyhow!("unavailable"))).is_err());
    }
}

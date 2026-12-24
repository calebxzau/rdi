//! Host identity selects the service. DM host IDs stay UUIDs, while their modpacks
//! use the same ObjectId, version directory and install tasks as traditional hosts.
use super::tools::{self, Context, HostId, NOT_SIGNED_IN, bool_arg, string_arg};
use crate::api::{Client, dm};
use crate::pack_install;
use crate::play::room::{self, Brief};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(super) async fn run(context: &Context, name: &str, arguments: &Value) -> Result<Value> {
    if name == "host_list" {
        let account = tools::signed_in(context).await?;
        let (traditional, dm) = tokio::join!(traditional_list_hosts(&account.api), dm_list(&account.api));
        return combine_lists(traditional, dm);
    }
    match (name, tools::parse_host_id(arguments)?) {
        ("host_get", HostId::Traditional(id)) => traditional_get_host(context, id).await,
        ("host_get", HostId::Dm(id)) => dm_detail(context, id).await,
        ("host_play", host) => play(context, host, arguments).await,
        ("host_modpack_install", host) => install(context, host, arguments).await,
        _ => unreachable!("unknown host tool"),
    }
}

fn combine_lists(traditional: Result<Value>, dm: Result<Value>) -> Result<Value> {
    let both_failed = traditional.is_err() && dm.is_err();
    let mut hosts = Vec::new();
    let mut warnings = Vec::new();
    for (source, result) in [("Traditional", traditional), ("DM", dm)] {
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
        bail!("Both traditional and DM host lists are unavailable.");
    }
    let status = if warnings.is_empty() { "ok" } else { "partial" };
    Ok(json!({"hosts": hosts, "status": status, "warnings": warnings}))
}

async fn traditional_list_hosts(api: &Client) -> Result<Value> {
    let uid = api.uid()?;
    let hosts: Vec<crate::api::model::HostBrief> = api.get("/host/my").await.context("读取我的房间失败")?;
    let hosts: Vec<Value> = hosts
        .into_iter()
        .map(|h| {
            json!({
                "type": "traditional", "host_id": h.id,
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

async fn traditional_get_host(context: &Context, id: &str) -> Result<Value> {
    use crate::rooms::{model::Role, permissions::{self, Me}, requests};
    let account = tools::signed_in(context).await?;
    let detail = requests::detail(account.api.server(), id).await.context("获取房间信息失败")?;
    let uid = account.api.uid()?;
    let me = Me { id: &uid, is_dav: account.api.is_dav };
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
        "type": "traditional", "host_id": detail.id, "name": detail.name,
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
            HostId::Traditional(id) => id.to_owned(),
            HostId::Dm(id) => id.to_string(),
        },
        window: kit.window,
        allow_duplicate,
    };
    let java = (context.java)();
    let entered = match host {
        HostId::Traditional(_) => room::enter(&kit.api, &kit.tasks, &context.versions, java, kit.deps, request).await?,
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
        HostId::Traditional(id) => room::pack_check(&kit.api, id, &deps.tasks, &deps.versions).await?,
        HostId::Dm(id) => {
            let (host, pack) = dm_pack(&kit.api, id).await?;
            ensure!(supported(&pack), "当前仅1.21.1 NeoForge整合包支持DM房间");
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

fn pack_id(host: &dm::Host) -> Result<String> {
    let id = crate::rooms_ui::uuid_object_id(&host.modpack_id.to_string()).context("房间整合包信息有误")?;
    pack_install::check_ids(&id, &host.pack_ver)?;
    Ok(id)
}

fn supported(pack: &Brief) -> bool {
    room::supported(pack) == Some(("1.21.1", "neoforge"))
}

fn dm_summary(host: &dm::Host) -> Value {
    let status = match host.state {
        dm::State::Online => "online",
        dm::State::Leaving => "leaving",
        dm::State::Offline => "offline",
        dm::State::Unavailable => "unavailable",
    };
    let role = match host.role {
        dm::Role::Owner => "owner",
        dm::Role::Member => "member",
    };
    // A member can start a DM host when it is offline.
    json!({
        "type": "dm", "host_id": host.id, "name": host.name,
        "status": status, "role": role, "can_play": matches!(host.state, dm::State::Online | dm::State::Offline),
    })
}

async fn dm_list(api: &Client) -> Result<Value> {
    let hosts = api.dm_hosts().await?;
    let mut ids = HashSet::new();
    let mut rows = Vec::with_capacity(hosts.len());
    for host in hosts {
        let mut row = dm_summary(&host);
        row["member_count"] = json!(host.member_count);
        row["modpack_version"] = json!(host.pack_ver);
        match pack_id(&host) {
            Ok(id) => {
                row["modpack_id"] = json!(id);
                ids.insert(id);
            }
            Err(error) => tracing::warn!(host_id = %host.id, %error, "Invalid DM modpack"),
        }
        rows.push(row);
    }
    let mut packs = HashMap::new();
    if !ids.is_empty() {
        match api.post::<Vec<Brief>>("/modpack/infos", &json!(ids)).await {
            Ok(briefs) => packs.extend(briefs.into_iter().map(|pack| (pack.id.to_ascii_lowercase(), pack))),
            Err(error) => tracing::warn!(%error, "Cannot load DM modpacks"),
        }
    }
    let mut missing = 0;
    for row in &mut rows {
        if let Some(pack) = row["modpack_id"].as_str().and_then(|id| packs.get(id)) {
            row["modpack"] = json!(pack.name);
            row["supported"] = json!(supported(pack));
        } else {
            missing += 1;
        }
    }
    let warnings = if missing > 0 {
        vec![format!("Missing modpack information for {missing} of {} DM hosts.", rows.len())]
    } else {
        Vec::new()
    };
    Ok(json!({"hosts": rows, "warnings": warnings}))
}

async fn dm_pack(api: &Client, id: Uuid) -> Result<(dm::Host, Brief)> {
    let host = api.dm_host(id).await.context("获取DM房间信息失败")?;
    ensure!(host.id == id, "DM房间编号与请求不符");
    let pack_id = pack_id(&host)?;
    let packs: Vec<Brief> = api.post("/modpack/infos", &json!([pack_id])).await.context("获取房间整合包信息失败")?;
    let pack = packs.into_iter().find(|pack| pack.id.eq_ignore_ascii_case(&pack_id)).context("房间整合包不存在")?;
    Ok((host, pack))
}

async fn dm_detail(context: &Context, id: Uuid) -> Result<Value> {
    let account = tools::signed_in(context).await?;
    let (host, pack) = dm_pack(&account.api, id).await?;
    let state = pack_install::state_in(&context.tasks, &context.versions, &pack.id, &host.pack_ver);
    Ok(dm_detail_value(&host, &pack, state))
}

fn dm_detail_value(host: &dm::Host, pack: &Brief, state: pack_install::State) -> Value {
    let mut detail = dm_summary(host);
    let owner = host.role == dm::Role::Owner;
    detail["owner_id"] = json!(host.creator_id);
    detail["permissions"] = json!({
        "can_play": detail["can_play"],
        "can_view_members": true,
        "can_manage": owner,
        "can_rename": owner,
        "can_invite": owner,
        "can_remove_members": owner,
        "can_leave": !owner,
    });
    detail["modpack"] = json!({"id": pack.id, "name": pack.name, "version": host.pack_ver});
    detail["supported"] = json!(supported(pack));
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
        "supported", "online_players", "member_count",
    ]);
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
        assert_eq!(pack_id(&host).unwrap(), "66a000000000000000000002");
        host.pack_ver = "../other".into();
        assert!(pack_id(&host).is_err());
        host.pack_ver = "1.0".into();
        host.modpack_id = host.id;
        assert!(pack_id(&host).is_err());
    }

    #[test]
    fn dm_detail_distinguishes_membership_presence_and_installation() {
        let mut host = host();
        let mut pack = Brief {
            id: pack_id(&host).unwrap(),
            name: "测试整合包".into(),
            mc_ver: "V211".into(),
            modloader: "neoforge".into(),
            icon: None,
        };
        let member = dm_detail_value(&host, &pack, pack_install::State::Installing("run-1".into()));
        assert_eq!(member["status"], "offline");
        assert_eq!(member["can_play"], true);
        assert_eq!(member["permissions"]["can_leave"], true);
        assert_eq!(member["permissions"]["can_rename"], false);
        assert_eq!(member["supported"], true);
        assert_eq!(member["modpack_on_this_computer"], json!({"state": "installing", "task_id": "run-1"}));
        let yaml = render("host_get", &member);
        assert!(yaml.contains("type: dm") && yaml.contains("task_id: run-1"));

        host.role = dm::Role::Owner;
        host.state = dm::State::Leaving;
        pack.mc_ver = "V201".into();
        pack.modloader = "forge".into();
        let owner = dm_detail_value(&host, &pack, pack_install::State::Installed);
        assert_eq!(owner["status"], "leaving");
        assert_eq!(owner["can_play"], false);
        assert_eq!(owner["permissions"]["can_play"], false);
        assert_eq!(owner["permissions"]["can_remove_members"], true);
        assert_eq!(owner["permissions"]["can_leave"], false);
        assert_eq!(owner["supported"], false);
        assert_eq!(owner["modpack_on_this_computer"]["state"], "installed");
    }

    #[test]
    fn partial_lists_keep_accessible_hosts_and_name_the_failed_source() {
        let traditional = json!({"hosts": [{"type": "traditional", "host_id": "66a000000000000000000002"}]});
        let dm = json!({"hosts": [dm_summary(&host())]});
        let both = combine_lists(Ok(traditional.clone()), Ok(dm.clone())).unwrap();
        assert_eq!(both["status"], "ok");
        let text = render("host_list", &both);
        assert!(text.contains("traditional | 66a000000000000000000002"));
        assert!(text.contains("dm | 0193d3a4-1111-7000-8000-000000000001"));

        let partial = combine_lists(Ok(traditional), Err(anyhow!("unavailable"))).unwrap();
        assert_eq!(partial["status"], "partial");
        assert!(render("host_list", &partial).contains("DM hosts unavailable."));
        let partial = combine_lists(Err(anyhow!("unavailable")), Ok(dm)).unwrap();
        assert_eq!(partial["hosts"][0]["type"], "dm");
        assert!(render("host_list", &partial).contains("Traditional hosts unavailable."));
        assert!(combine_lists(Err(anyhow!("unavailable")), Err(anyhow!("unavailable"))).is_err());
    }
}

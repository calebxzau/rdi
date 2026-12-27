//! Cloud hosts use the launcher's creation form by default. Explicit DM requests
//! need the player's running single-player world.
use super::tools::{Context, signed_in, string_arg};
use crate::{
    api::{Client, dm, model::HostBrief},
    dm::capabilities,
    pack_install::{self, State},
    play::room::{Brief, supported, uuid_of},
    plaza::model::{Detail, Version, visible},
    rooms::{
        form::{FormState, MAX_MEMBERS, Submission},
        game_rules::{self, Draft, ValueType},
        model::BaseWorldBinding,
        requests,
    },
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

pub(super) const DIFFICULTIES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];
pub(super) const MODES: [&str; 2] = ["survival", "creative"];
const TERRAINS: [&str; 3] = ["normal", "flat", "skyblock"];
const COMMAND: &str = "/rdi host create";

pub(super) fn schema(name: &str) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "modpack_id": {"type":"string", "pattern":"^[a-fA-F0-9]{24}$"},
            "version": {"type":"string", "description":"Exact name of a published, built version."},
            "host_type": {"type":"string", "enum":["cloud","dm"], "default":"cloud",
                "description":"Use dm only when the player explicitly requests DM or hosting on their own computer."}
        },
        "required": ["modpack_id", "version"],
        "additionalProperties": false
    });
    if name == "host_creation_options_get" {
        schema["properties"]["rule_query"] = json!({
            "type":"string", "description":"Filter game rules by ID, name or description."
        });
    } else {
        let fields = json!({
            "name": {"type":"string", "description":"Host name. Defaults to the launcher suggestion."},
            "difficulty": {"type":"string", "enum":DIFFICULTIES},
            "game_mode": {"type":"string", "enum":MODES},
            "terrain": {"type":"string", "description":"normal, flat, skyblock or a custom namespace:path ID."},
            "template": {"type":"string", "description":"Ready template ID. Omit terrain when choosing a template."},
            "whitelist": {"type":"boolean"},
            "allow_cheats": {"type":"boolean"},
            "game_rules": {"type":"object", "additionalProperties":{"type":["boolean","integer"]},
                "description":"Rule IDs and typed values from host_query action=creation_options."},
            "friend_qqs": {"type":"array", "minItems":1, "maxItems":MAX_MEMBERS-1, "uniqueItems":true,
                "items":{"type":"string","pattern":"^[0-9]{1,20}$"},
                "description":"Required for cloud hosts. Invite at least one other player."}
        });
        schema["properties"].as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    }
    schema
}

fn published_version<'a>(detail: &'a Detail, version: &str, uid: &str, is_dav: bool) -> Result<&'a Version> {
    let is_author = crate::plaza::author::is_author(detail, uid, is_dav);
    let version = detail.versions.iter()
        .find(|v| v.name == version && visible(v, uid, is_author))
        .context("The requested modpack version is unavailable.")?;
    ensure!(version.status == "OK", "Choose a version with a successful build.");
    Ok(version)
}

pub(super) async fn run(context: &Context, name: &str, arguments: &Value) -> Result<Value> {
    let options = name == "host_creation_options_get";
    let fields = &schema(name)["properties"];
    for key in arguments.as_object().context("Expected an object.")?.keys() {
        ensure!(fields.get(key).is_some(), "Unknown argument {key}.");
    }
    let host_type = match arguments.get("host_type") {
        None => "cloud",
        Some(value) => value.as_str()
            .filter(|v| matches!(*v, "cloud" | "dm"))
            .context("host_type must be cloud or dm.")?,
    };
    let pack_id = string_arg(arguments, "modpack_id")?.to_ascii_lowercase();
    let version = string_arg(arguments, "version")?;
    ensure!(arguments["version"] == version, "Use the exact published version name.");
    pack_install::check_ids(&pack_id, version)?;
    // Master interprets this value as a moving target, even if a version has that name.
    ensure!(version != "latest", "Use an explicit version name instead of latest.");
    let account = signed_in(context).await?;
    let api = &account.api;
    let uid = api.uid()?;
    let detail: Detail = api.get(&format!("/modpack/{pack_id}/detail")).await?;
    let selected = published_version(&detail, version, &uid, api.is_dav())?;
    let brief = Brief {
        id: pack_id.clone(), name: detail.name.clone(), mc_ver: detail.mc_ver.clone(),
        modloader: detail.modloader.clone(), icon: None,
    };
    let (minecraft, loader) = supported(&brief).context("Unsupported Minecraft version or loader.")?;
    let loader = loader.to_ascii_lowercase();
    let mut result = json!({
        "modpack_id": pack_id, "modpack": detail.name, "version": version,
        "minecraft": minecraft, "loader": loader
    });
    let dm = capabilities::for_game(minecraft, &loader, true);
    match (host_type, minecraft, loader.as_str()) {
        ("dm", ..) if dm.host => {
            crate::dm::launch::check_backend(dm)?;
            let state = pack_install::state_in(&context.tasks, &context.versions, &pack_id, version);
            let existing = owned_dm_host(&api.dm_hosts().await?, api.account_uuid()?, &pack_id)?;
            describe_dm(&mut result, state, existing, options);
        }
        ("cloud", "1.20.1", "forge" | "fabric") | ("cloud", "1.21.1", "neoforge") => {
            let mut form = FormState::create(&uid, &account.name, &pack_id, &detail.name, version, &detail.mc_ver);
            // A valid modpack name may include spaces, while host names cannot.
            form.host_name = form.host_name.replace(' ', "_");
            if crate::base_world::validate_name(&form.host_name).is_err() {
                form.host_name = "我的世界".into();
            }
            let binding = selected.base_world.as_ref().map(|world| BaseWorldBinding {
                id: world.id.clone(), required: world.required,
            });
            form.binding_loaded(Ok(binding));
            if options || arguments.get("template").is_some() || (form.binding.is_some() && arguments.get("terrain").is_none()) {
                let generation = if form.required() { form.load_worlds() } else { form.open_world_dialog() }
                    .context("Unable to load templates.")?;
                let worlds = requests::ready_base_worlds(api.server()).await?;
                form.worlds_loaded(generation, Ok(worlds));
            }
            result["type"] = json!("cloud");
            if options {
                let query = arguments.get("rule_query").map(|_| string_arg(arguments, "rule_query")).transpose()?;
                result["existing_host"] = owned_cloud_host(api, &uid, &pack_id).await?;
                describe_options(&mut result, &form, query)?;
            } else {
                apply_settings(&mut form, arguments)?;
                let qqs = friend_qqs(arguments)?;
                for qq in qqs {
                    form.open_friend_dialog();
                    form.update_friend_qq(qq);
                    let (generation, number) = form.add_friend().context("Invalid friend QQ number.")?;
                    let friend = requests::friend_by_qq(api.server(), &number).await?;
                    form.friend_found(generation, Ok(friend));
                    if let Some(message) = &form.friend_error {
                        bail!("{message}");
                    }
                }
                let Some(Submission::Create(request)) = form.submit() else {
                    bail!("{}", form.status.as_deref().unwrap_or("Host creation failed validation."));
                };
                requests::create(api.server(), &request).await?;
                context.bridge.hosts_changed();
                result["status"] = json!("accepted");
                result["name"] = json!(request.name);
            }
        }
        _ => bail!("Cannot create a {host_type} host for Minecraft {minecraft} with {loader}."),
    }
    Ok(result)
}

fn describe_dm(result: &mut Value, state: State, existing: Value, options: bool) {
    let installed = matches!(state, State::Installed);
    if let State::Installing(task) = &state {
        result["task_id"] = json!(task);
    }
    let instructions = if !existing.is_null() {
        "You already own a DM host for this modpack. Open that host.".to_owned()
    } else {
        let install = match state {
            State::Installed => "",
            State::Installing(_) => "Wait for installation to finish. ",
            State::Missing => "Install this version first. ",
        };
        format!("{install}Ask before large downloads or duplicate launches. Launch this version with RDI in single-player, open a world with LAN disabled. Only the player may run {COMMAND} in game. Never run it for them or fall back to cloud creation. The host save and single-player save are separate. Unsynced chunks can be lost. Verify ownership with host_query action=list before reporting success.")
    };
    result["type"] = json!("dm");
    result["installed"] = json!(installed);
    result["existing_host"] = existing;
    result["command"] = json!(COMMAND);
    result["instructions"] = json!(instructions);
    if !options {
        result["status"] = json!("not_created");
    }
}

fn owned_dm_host(hosts: &[dm::Host], creator: Uuid, pack_id: &str) -> Result<Value> {
    let pack = Uuid::parse_str(&uuid_of(pack_id)?)?;
    // DM limits each creator to one host per modpack across all versions.
    Ok(hosts.iter()
        .find(|host| host.role == dm::Role::Owner && host.creator_id == creator && host.modpack_id == pack)
        .map_or(Value::Null, |host| json!({"host_id":host.id, "name":host.name, "version":host.pack_ver})))
}

async fn owned_cloud_host(api: &Client, uid: &str, pack_id: &str) -> Result<Value> {
    // Host summaries contain the modpack name only. Match on the ID from the detail.
    let hosts: Vec<HostBrief> = api.get("/host/my").await?;
    for host in hosts.into_iter().filter(|h| h.owner_id.as_deref() == Some(uid)) {
        let detail = requests::detail(api.server(), &host.id).await?;
        if detail.owner_id == uid && detail.modpack.id.eq_ignore_ascii_case(pack_id) {
            return Ok(json!({"host_id":detail.id, "name":detail.name, "version":detail.pack_ver}));
        }
    }
    Ok(Value::Null)
}

fn describe_options(result: &mut Value, form: &FormState, query: Option<&str>) -> Result<()> {
    result["instructions"] = json!("Respect required templates. Verify each friend with player_get. Confirm name, settings, template and invites with the player before host_create. Verify readiness with host_query action=list.");
    result["defaults"] = json!({
        "name":form.host_name, "difficulty":DIFFICULTIES[form.difficulty as usize],
        "game_mode":MODES[form.game_mode as usize], "whitelist":form.whitelist,
        "allow_cheats":form.allow_cheats, "game_rules":form.game_rules,
        "terrain":form.binding.is_none().then_some("normal"),
        "template":form.binding.as_ref().map(|b| &b.id)
    });
    result["constraints"] = json!({
        "name":"3–32 display units. Letters, digits, Chinese characters, dot, underscore or hyphen. Chinese characters count twice.",
        "difficulty":DIFFICULTIES, "game_mode":MODES,
        "terrain":if form.required() { &[][..] } else { &TERRAINS[..] },
        "custom_terrain":if form.required() { None } else { Some("namespace:path") },
        "world":"Choose terrain or one template. A required binding locks this choice.",
        "friend_qqs": {"minimum":1, "maximum":MAX_MEMBERS-1, "format":"Distinct players other than yourself, each QQ number as 1–20 digits."}
    });
    result["binding"] = form.binding.as_ref().map_or(Value::Null, |b| json!({
        "id":b.id, "required":b.required, "available":form.selected_world().is_some()
    }));
    result["templates"] = Value::Array(form.worlds.iter()
        .filter(|world| !form.required() || form.selected_world.as_deref() == Some(&world.id))
        .map(|world| json!({"id":world.id, "name":world.name, "level_type":world.level_type}))
        .collect());
    let catalog = game_rules::categories().iter().flat_map(|category| &category.rules);
    let Some(query) = query.map(str::to_lowercase) else {
        result["game_rules"] = json!({"count":catalog.count(), "hint":"Use rule_query to find rules by ID, name or description."});
        return Ok(());
    };
    let mut rules = json!({});
    for rule in catalog {
        if ![&rule.id, &rule.name, &rule.description].iter().any(|text| text.to_lowercase().contains(&query))
        {
            continue;
        }
        let default = match rule.value_type {
            ValueType::Boolean => json!(rule.value.parse::<bool>()?),
            ValueType::Integer => json!(rule.value.parse::<i32>()?),
        };
        rules[&rule.id] = json!({"default":default, "name":rule.name, "description":rule.description});
    }
    result["game_rules"] = rules;
    Ok(())
}

fn apply_settings(form: &mut FormState, args: &Value) -> Result<()> {
    let choice = |key: &str, choices: &[&str], default: i32| -> Result<i32> {
        if args.get(key).is_none() {
            return Ok(default);
        }
        let value = string_arg(args, key)?;
        choices.iter().position(|choice| *choice == value).map(|i| i as i32)
            .with_context(|| format!("Choose {key} from {}.", choices.join(", ")))
    };
    if args.get("name").is_some() {
        form.host_name = string_arg(args, "name")?.into();
    }
    ensure!(!form.host_name.contains(' ') && crate::base_world::validate_name(&form.host_name).is_ok(),
        "Use a host name of 3–32 display units with letters, digits, Chinese characters, dot, underscore or hyphen.");
    form.difficulty = choice("difficulty", &DIFFICULTIES, form.difficulty)?;
    form.game_mode = choice("game_mode", &MODES, form.game_mode)?;
    for (key, flag) in [("whitelist", &mut form.whitelist), ("allow_cheats", &mut form.allow_cheats)] {
        if let Some(value) = args.get(key) {
            *flag = value.as_bool().with_context(|| format!("{key} must be a boolean."))?;
        }
    }
    if let Some(rules) = args.get("game_rules") {
        let mut draft = Draft::default();
        for (id, value) in rules.as_object().context("game_rules must be an object.")? {
            let rule = game_rules::rule(id).with_context(|| format!("Unknown game rule {id}."))?;
            match rule.value_type {
                ValueType::Boolean => draft.toggle(id, value.as_bool().with_context(|| format!("{id} requires a boolean."))?),
                ValueType::Integer => {
                    let number = value.as_i64().and_then(|n| i32::try_from(n).ok())
                        .with_context(|| format!("{id} requires a signed 32-bit integer."))?;
                    draft.update_override(id, &number.to_string());
                }
            }
        }
        form.game_rules = draft.rules;
    }
    ensure!(args.get("template").is_none() || args.get("terrain").is_none(), "Choose either template or terrain.");
    if args.get("template").is_some() {
        let id = string_arg(args, "template")?;
        if form.required() {
            ensure!(form.selected_world.as_deref() == Some(id), "This version requires its bound template.");
        } else {
            ensure!(form.commit_world(id), "Select a ready template from host_query action=creation_options.");
        }
    } else if args.get("terrain").is_some() {
        ensure!(!form.required(), "This version requires its bound template.");
        let terrain = string_arg(args, "terrain")?;
        if let Some(index) = TERRAINS.iter().position(|value| *value == terrain) {
            form.select_level_choice(index as i32);
        } else {
            crate::base_world::validate_level_type(terrain).map_err(|_| anyhow::anyhow!("Use a custom terrain ID in namespace:path format."))?;
            form.update_custom_text(terrain);
            ensure!(form.apply_custom(), "Invalid custom terrain.");
        }
    }
    if let Some(message) = &form.binding_error {
        bail!("{message}");
    }
    Ok(())
}

fn friend_qqs(args: &Value) -> Result<Vec<&str>> {
    let friends = args["friend_qqs"].as_array().context("Provide friend_qqs as an array of QQ numbers.")?;
    ensure!((1..MAX_MEMBERS).contains(&friends.len()), "Invite 1–{} friends.", MAX_MEMBERS - 1);
    let mut seen = HashSet::new();
    friends.iter().map(|value| {
        let qq = value.as_str().filter(|s| (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
            .context("Each QQ number must be a string of 1–20 digits.")?;
        ensure!(seen.insert(qq), "Provide distinct QQ numbers.");
        Ok(qq)
    }).collect()
}

pub(super) fn render(name: &str, value: &Value) -> String {
    if name == "host_creation_options_get" {
        return super::render::yaml(value);
    }
    if value["status"] == "accepted" {
        return format!("Cloud host creation accepted for {}. Check host_query action=list for readiness.", value["name"]);
    }
    let existing = &value["existing_host"];
    if !existing.is_null() {
        return format!("DM host not created. You already own {} ({}, version {}).",
            existing["name"], existing["host_id"].as_str().unwrap_or_default(), existing["version"]);
    }
    format!("DM host not created. {} {}. {}",
        value["modpack"], value["version"], value["instructions"].as_str().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tests::{FakeServer, Live, context_with_ui, signed_in};

    const PACK: &str = "66c000000000000000000002";
    const ME: &str = "66a000000000000000000001";
    const FRIEND: &str = "66a000000000000000000002";
    const TEMPLATE: &str = "0193d3a4-1111-7000-8000-000000000001";

    fn detail(mc: &str, loader: &str, binding: Value) -> Value {
        json!({
            "name":"测试整合包", "authorId":ME, "modloader":loader, "mcVer":mc,
            "versions":[{"name":"1.0", "status":"OK", "time":1, "baseWorld":binding},
                        {"name":"2.0", "status":"BUILDING", "time":2}]
        })
    }

    fn context(detail: Value, worlds: Value) -> (Context, FakeServer) {
        let server = FakeServer::new(vec![
            (format!("/modpack/{PACK}/detail"), detail),
            ("/baseworld".into(), worlds),
            ("/host/my".into(), json!([])),
            ("/player/by-qq/10001".into(), json!({"id":FRIEND, "uuid":"01a2ce8b-d541-7345-8abc-5f23ac19105f", "name":"好友"})),
            ("/player/by-qq/10002".into(), json!({"id":ME, "uuid":"66a00000-0000-0000-0000-000100000000", "name":"自己"})),
            ("/host/v2".into(), Value::Null),
        ]);
        let (context, ui) = context_with_ui();
        signed_in(&ui, &server);
        (context, server)
    }

    #[tokio::test]
    async fn fabric_options_and_creation_use_the_same_defaults_and_rule_types() {
        let (context, server) = context(detail("V201", "Fabric", Value::Null), json!([]));
        let mut args = json!({"modpack_id":PACK, "version":"1.0", "rule_query":"keepinventory"});
        let options = run(&context, "host_creation_options_get", &args).await.unwrap();
        assert_eq!(options["type"], "cloud");
        assert_eq!(options["loader"], "fabric");
        assert_eq!(options["defaults"]["difficulty"], "hard");
        assert_eq!(options["defaults"]["game_mode"], "survival");
        assert_eq!(options["defaults"]["whitelist"], true);
        assert_eq!(options["game_rules"]["keepInventory"]["default"], false);
        assert_eq!(options["game_rules"].as_object().unwrap().len(), 1);
        assert!(!server.hits.lock().unwrap().iter().any(|path| path == "/host/v2"));
        args.as_object_mut().unwrap().remove("rule_query");
        let summary = run(&context, "host_creation_options_get", &args).await.unwrap();
        assert!(summary["game_rules"]["count"].as_u64().unwrap() > 1);
        assert!(summary["game_rules"].get("keepInventory").is_none());
        args["friend_qqs"] = json!(["10001"]);
        args["game_rules"] = json!({"keepInventory":true, "randomTickSpeed":10});
        args["terrain"] = json!("flat");
        let result = run(&context, "host_create", &args).await.unwrap();
        assert_eq!(result["status"], "accepted");
        let requests = server.requests.lock().unwrap();
        let body = requests.last().unwrap().strip_prefix("POST /host/v2 ").unwrap();
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["name"], options["defaults"]["name"]);
        assert_eq!(body["difficulty"], 3);
        assert_eq!(body["gameMode"], 0);
        assert_eq!(body["levelType"], "minecraft:flat");
        assert_eq!(body["initialMemberIds"], json!([FRIEND]));
        assert_eq!(body["gameRules"], json!({"keepInventory":"true","randomTickSpeed":"10"}));
    }

    #[test]
    fn neoforge_defaults_to_cloud_over_http_without_contacting_dm() {
        for explicit in [false, true] {
            let (context, server) = context(detail("V211", "neoforge", Value::Null), json!([]));
            let live = Live::with_context(context);
            let mut args = json!({"action":"creation_options", "modpack_id":PACK, "version":"1.0"});
            if explicit {
                args["host_type"] = json!("cloud");
            }
            let options = live.wire("host_query", args.clone(), false);
            let options: Value = serde_norway::from_str(&options).unwrap();
            assert_eq!(options["type"], "cloud");
            assert_eq!(options["minecraft"], "1.21.1");
            assert!(options.get("command").is_none());
            args.as_object_mut().unwrap().remove("action");
            assert!(live.wire("host_create", args.clone(), true).contains("friend_qqs"));
            args["friend_qqs"] = json!(["10001"]);
            let reply = live.wire("host_create", args, false);
            assert!(reply.contains("Cloud host creation accepted"), "{reply}");
            let requests = server.requests.lock().unwrap();
            let posts: Vec<_> = requests.iter().filter_map(|s| s.strip_prefix("POST /host/v2 ")).collect();
            assert_eq!(posts.len(), 1);
            let body: Value = serde_json::from_str(posts[0]).unwrap();
            assert_eq!(body["modpackId"], PACK);
            assert_eq!(body["packVer"], "1.0");
            assert_eq!(body["initialMemberIds"], json!([FRIEND]));
            assert!(body.get("host_type").is_none());
            assert!(!requests.iter().any(|r| r.contains("/player/dm-ticket") || r.contains("/hosts")));
        }
    }

    #[tokio::test]
    async fn cloud_rejection_on_neoforge_does_not_switch_to_dm() {
        let server = FakeServer::new(vec![
            (format!("/modpack/{PACK}/detail"), detail("V211", "neoforge", Value::Null)),
            ("/player/by-qq/10001".into(), json!({"id":FRIEND, "uuid":"01a2ce8b-d541-7345-8abc-5f23ac19105f", "name":"好友"})),
            ("/host/v2".into(), json!({"__error":"已拥有该整合包的房间"})),
        ]);
        let (context, ui) = context_with_ui();
        signed_in(&ui, &server);
        let args = json!({"modpack_id":PACK, "version":"1.0", "friend_qqs":["10001"]});
        let error = run(&context, "host_create", &args).await.unwrap_err();
        assert!(format!("{error:#}").contains("已拥有该整合包的房间"), "{error:#}");
        let hits = server.hits.lock().unwrap();
        assert_eq!(hits.iter().filter(|path| *path == "/host/v2").count(), 1);
        assert!(!hits.iter().any(|path| path == "/player/dm-ticket" || path == "/hosts"));
    }

    #[tokio::test]
    async fn required_template_locks_terrain_and_supplies_its_level_type() {
        let binding = json!({"id":TEMPLATE, "required":true});
        let worlds = json!([{"id":TEMPLATE, "name":"地图", "levelType":"minecraft:flat"}]);
        let (context, server) = context(detail("V201", "forge", binding), worlds);
        let mut args = json!({"modpack_id":PACK, "version":"1.0", "friend_qqs":["10001"], "terrain":"normal"});
        assert!(run(&context, "host_create", &args).await.is_err());
        assert!(!server.hits.lock().unwrap().iter().any(|path| path == "/host/v2"));
        args.as_object_mut().unwrap().remove("terrain");
        run(&context, "host_create", &args).await.unwrap();
        let requests = server.requests.lock().unwrap();
        let body = requests.last().unwrap().strip_prefix("POST /host/v2 ").unwrap();
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["baseWorldId"], TEMPLATE);
        assert_eq!(body["levelType"], "minecraft:flat");
    }

    #[tokio::test]
    async fn invalid_options_and_members_never_submit() {
        let (context, server) = context(detail("V201", "forge", Value::Null), json!([]));
        for invalid in [
            json!({"version":"2.0"}), json!({"version":"1.0 "}), json!({"version":"latest"}), json!({"difficulty":"extreme"}),
            json!({"game_mode":"spectator"}), json!({"terrain":"other"}), json!({"template":TEMPLATE}),
            json!({"allow_cheats":"true"}), json!({"game_rules":{"unknown":true}}),
            json!({"game_rules":{"keepInventory":1}}), json!({"game_rules":{"randomTickSpeed":2147483648_i64}}),
            json!({"friend_qqs":[]}), json!({"friend_qqs":[10001]}), json!({"friend_qqs":["10002"]}),
            json!({"friend_qqs":["10001","10001"]}), json!({"host_type":null}), json!({"host_type":"auto"}),
        ] {
            let mut args = json!({"modpack_id":PACK, "version":"1.0", "friend_qqs":["10001"]});
            args.as_object_mut().unwrap().extend(invalid.as_object().unwrap().clone());
            assert!(run(&context, "host_create", &args).await.is_err(), "{args}");
        }
        assert!(!server.hits.lock().unwrap().iter().any(|path| path == "/host/v2"));
    }

    #[tokio::test]
    async fn dm_lookup_failure_and_unsupported_runtime_cannot_fall_back_to_cloud_creation() {
        for (mc, loader, host_type) in [
            ("V211", "neoforge", "dm"), ("V201", "forge", "dm"), ("V201", "Fabric", "dm"),
            ("V071", "forge", "dm"), ("V071", "forge", "cloud"), ("V211", "forge", "cloud"),
        ] {
            let (context, server) = context(detail(mc, loader, Value::Null), json!([]));
            let args = json!({"modpack_id":PACK, "version":"1.0", "host_type":host_type, "friend_qqs":["10001"]});
            assert!(run(&context, "host_create", &args).await.is_err());
            let hits = server.hits.lock().unwrap();
            assert!(!hits.iter().any(|path| path == "/host/v2"));
            let rollback = std::env::var("RDI_DM_BACKEND").as_deref() == Ok("kotlin");
            let lookup = host_type == "dm" && (mc == "V211" || (mc == "V201" && !rollback));
            assert_eq!(hits.iter().any(|path| path == "/player/dm-ticket"), lookup);
        }
    }

    #[test]
    fn dm_creation_reports_the_in_game_step_without_claiming_success() {
        let mut result = json!({"modpack":"测试包", "version":"1.0"});
        describe_dm(&mut result, State::Installed, Value::Null, false);
        assert_eq!(result["status"], "not_created");
        assert_eq!(result["installed"], true);
        assert_eq!(result["command"], "/rdi host create");
        let action = render("host_create", &result);
        assert!(action.contains("not created") && action.contains("single-player") && action.contains(COMMAND));
        describe_dm(&mut result, State::Missing, Value::Null, false);
        assert_eq!(result["installed"], false);
        assert!(render("host_create", &result).contains("Install this version first"));
        describe_dm(&mut result, State::Installing("t1".into()), Value::Null, true);
        assert_eq!(result["task_id"], "t1");
    }

    #[test]
    fn dm_lookup_matches_only_the_creators_own_host_across_versions() {
        let me = Uuid::parse_str("01a2ce8b-d541-7345-8abc-5f23ac19105f").unwrap();
        let mut host = dm::Host {
            id: Uuid::now_v7(), name:"我的世界".into(), state:dm::State::Offline,
            creator_id:me, is_public:false,
            role:dm::Role::Member, member_count: None, modpack_id:Uuid::parse_str(&uuid_of(PACK).unwrap()).unwrap(),
            pack_ver:"0.9".into(), modpack_source:Default::default(), modpack_version_id:None, modpack_rev_id:None,
        };
        assert!(owned_dm_host(std::slice::from_ref(&host), me, PACK).unwrap().is_null());
        host.role = dm::Role::Owner;
        assert!(owned_dm_host(std::slice::from_ref(&host), Uuid::now_v7(), PACK).unwrap().is_null());
        assert_eq!(owned_dm_host(&[host], me, PACK).unwrap()["version"], "0.9");
    }
}

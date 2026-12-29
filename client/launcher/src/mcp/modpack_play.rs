//! Install a published RDI version and play it alone through the same paths as the launcher UI.
use super::tools::{Context, NOT_SIGNED_IN, string_arg};
use crate::{
    api::Client,
    java_runtime,
    pack_install::{self, InstallRequest, State, Update},
    play::{Admitted, room::{self, Brief, SoloStart}},
};
use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use crate::modpack_v2::{self, catalog, install as instances};
use uuid::Uuid;
use serde_json::{Value, json};

fn option(name: &str) -> (&'static str, &'static str) {
    match name {
        "modpack_install" => ("include_extras", "Include resource packs and shaders."),
        "modpack_play" => ("allow_duplicate", "Start a second copy only with the player's approval. Both games share saves and configs."),
        _ => unreachable!("unknown modpack tool"),
    }
}

pub(super) fn schema(name: &str) -> Value {
    let (flag, description) = option(name);
    let mut schema = json!({
        "type": "object",
        "properties": {
            "modpack_id": {"type": "string", "description": "V1 ObjectId or V2 UUID."},
            "version_id":{"type":"string","description":"V2 version UUID. Use with rev_id to pin a revision."},
            "rev_id":{"type":"integer","minimum":1,"maximum":i32::MAX},
            "version": {"type": "string", "minLength": 1, "description": "Exact published version name."}
        },
        "required": ["modpack_id"],
        "additionalProperties": false
    });
    schema["properties"][flag] = json!({"type": "boolean", "default": false, "description": description});
    schema
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishedVersion {
    modpack_id: String,
    name: String,
    status: String,
    total_size: Option<u64>,
}

/// Solo play can also open retired versions from the UI. Require a live, built release here.
async fn published(api: &Client, id: &str, version: &str) -> Result<(String, Option<String>)> {
    let pack: Brief = api.get(&format!("/modpack/{id}/brief")).await.context("Could not read the modpack")?;
    ensure!(pack.id.eq_ignore_ascii_case(id), "The returned modpack ID differs from modpack_id.");
    ensure!(room::supported(&pack).is_some(), "Unsupported Minecraft version or loader for this modpack.");
    let path = format!("/modpack/{id}/version/{}", pack_install::encode_segment(version));
    let release: PublishedVersion = api.get(&path).await.context("Could not read the published version")?;
    ensure!(
        release.modpack_id.eq_ignore_ascii_case(id) && release.name == version,
        "The returned modpack ID or version differs from the request."
    );
    ensure!(release.status == "OK", "This version is unavailable (build status {}).", release.status);
    Ok((pack.name, release.total_size.map(crate::packs::human_file_size)))
}

pub(super) async fn run(context: &Context, name: &str, arguments: &Value) -> Result<Value> {
    let (flag, _) = option(name);
    let fields = arguments.as_object().context("Expected an object.")?;
    for key in fields.keys() {
        ensure!(matches!(key.as_str(), "modpack_id" | "version" | "version_id" | "rev_id") || key == flag, "Unknown field {key} in {name}.");
    }
    let id = string_arg(arguments, "modpack_id")?.to_ascii_lowercase();
    let enabled = match fields.get(flag) {
        Some(value) => value.as_bool().with_context(|| format!("{flag} must be a boolean."))?,
        None => false,
    };

    if let Ok(pack) = Uuid::parse_str(&id) {
        ensure!(pack.get_version_num() == 7, "V2 needs a UUIDv7.");
        return v2(context,name,pack,arguments,enabled).await;
    }
    ensure!(!fields.contains_key("version_id") && !fields.contains_key("rev_id"), "V2 IDs cannot select a V1 version.");
    let version = string_arg(arguments, "version")?;
    ensure!(version != "latest" && arguments["version"] == version, "Use the exact published version name.");
    pack_install::check_ids(&id, version).map_err(|_| anyhow::anyhow!("Invalid modpack_id or version."))?;
    let mut result = match name {
        "modpack_install" => install(context, &id, version, enabled).await?,
        "modpack_play" => play(context, &id, version, enabled).await?,
        _ => bail!("Unknown modpack tool."),
    };
    result["modpack_id"] = json!(id);
    result["version"] = json!(version);
    Ok(result)
}

async fn v2(context:&Context, name:&str, pack:Uuid, args:&Value, enabled:bool) -> Result<Value> {
    let version = args.get("version").map(|_|string_arg(args,"version")).transpose()?;
    let id = args.get("version_id").map(|_|Uuid::parse_str(string_arg(args,"version_id")?).context("Invalid version_id")).transpose()?;
    let number = args.get("rev_id").map(|n|n.as_i64().and_then(|n|i32::try_from(n).ok()).filter(|n|*n>0).context("Invalid rev_id")).transpose()?;
    ensure!(number.is_none() || id.is_some(), "Specify version_id with rev_id.");
    let account = super::tools::signed_in(context).await?;
    let revision = if let (Some(version_id),Some(rev_id)) = (id,number) {
        rdi_modpack::Revision{modpack_id:pack,version_id,rev_id}
    } else {
        let v = catalog::versions(&account.api,pack).await?.into_iter()
            .find(|v|id.is_none_or(|id|id==v.version_id) && version.is_none_or(|n|n==v.name))
            .context("No matching published V2 revision.")?;
        rdi_modpack::Revision{modpack_id:pack,version_id:v.version_id,rev_id:v.rev_id}
    };
    let m = modpack_v2::manifest(&account.api,revision,None).await?;
    ensure!(version.is_none_or(|n|n==m.version_name),"The version name does not match the V2 revision.");
    let dir = instances::main_dir(&context.versions,revision.version_id);
    let mut out = if let Some(task) = context.tasks.active(&crate::plaza::v2::task_key(revision)) {
        json!({"result":"installing","task_id":task})
    } else if name == "modpack_install" {
        let kit = context.bridge.install().await?.context(NOT_SIGNED_IN)?;
        ensure!(kit.api.uid()?==account.api.uid()?,"Account changed.");
        let deps = tokio::task::spawn_blocking(kit.deps).await?;
        let task = crate::plaza::v2::start(kit.api,deps,m.clone())?;
        json!({"result":"started","task_id":task})
    } else if !instances::installed(&dir)?.is_some_and(|local| local.revision==revision && local.content==m.content) {
        json!({"result":"need_install"})
    } else if (context.java)()==java_runtime::State::Missing {
        json!({"result":"java_missing"})
    } else {
        let kit = context.bridge.room().await?.context(NOT_SIGNED_IN)?;
        ensure!(kit.api.uid()?==account.api.uid()?,"Account changed.");
        let request = SoloStart {version_id:format!("v2-{}",revision.version_id),window:kit.window,allow_duplicate:enabled};
        let deps=tokio::task::spawn_blocking(kit.deps).await?;
        match room::start_revision(&deps,request,&m,None).await? {
            Admitted::Duplicate => json!({"result":"duplicate"}),
            Admitted::Started(session) => json!({"result":"started","session":session}),
        }
    };
    out["modpack"]=json!(m.name);
    out["modpack_id"]=json!(pack);
    out["version"]=json!(m.version_name);
    out["version_id"]=json!(revision.version_id);
    out["rev_id"]=json!(revision.rev_id);
    Ok(out)
}

async fn install(context: &Context, id: &str, version: &str, include_extras: bool) -> Result<Value> {
    let kit = context.bridge.install().await?.context(NOT_SIGNED_IN)?;
    let deps = tokio::task::spawn_blocking(kit.deps).await.context("Could not prepare installation")?;
    let update = Update::default();
    let key = pack_install::task_key(id, version);
    if let Some(task) = deps.tasks.active_install(&key, &(update.clone(), include_extras))? {
        return Ok(json!({"result": "installing", "task_id": task}));
    }
    let (pack, _) = published(&kit.api, id, version).await?;
    let request = InstallRequest { update, modpack_id: id.to_owned(), version: version.to_owned(), include_extras };
    tokio::task::spawn_blocking(move || {
        if pack_install::state(&deps, &request.modpack_id, &request.version) == State::Installed {
            return Ok(json!({"result": "installed", "modpack": pack}));
        }
        let task = pack_install::start(&deps, request)?;
        Ok(json!({"result": "started", "task_id": task, "modpack": pack}))
    }).await.context("Could not start installation")?
}

async fn play(context: &Context, id: &str, version: &str, allow_duplicate: bool) -> Result<Value> {
    let kit = context.bridge.room().await?.context(NOT_SIGNED_IN)?;
    if let Some(task) = kit.tasks.active(&pack_install::task_key(id, version)) {
        return Ok(json!({"result": "installing", "task_id": task}));
    }
    if (context.java)() == java_runtime::State::Missing {
        return Ok(json!({"result": "java_missing"}));
    }
    let (pack, size) = published(&kit.api, id, version).await?;
    match pack_install::state_in(&kit.tasks, &context.versions, id, version) {
        State::Missing => return Ok(json!({"result": "need_install", "modpack": pack, "size": size})),
        State::Installing(task) => return Ok(json!({"result": "installing", "task_id": task})),
        State::Installed => {}
    }
    let request = SoloStart { version_id: pack_install::version_id(id, version), window: kit.window, allow_duplicate };
    let deps = tokio::task::spawn_blocking(kit.deps).await.context("Could not prepare single-player mode")?;
    Ok(match room::start_solo(&deps, request).await? {
        Admitted::Duplicate => json!({"result": "duplicate"}),
        Admitted::Started(session) => json!({"result": "started", "session": session}),
    })
}

pub(super) fn render(name: &str, value: &Value) -> String {
    let field = |key: &str| value[key].as_str().unwrap_or_default();
    let task = field("task_id");
    match (name, field("result")) {
        ("modpack_install", "installed") => "Already installed. Next: call modpack_play.".into(),
        ("modpack_install", "started") | (_, "installing") => {
            format!("Installing, task_id={task}. Next: follow with task_get, then call modpack_play once done.")
        }
        ("modpack_play", "need_install") => {
            let size = value["size"].as_str().map(|size| format!(" ({size})")).unwrap_or_default();
            format!("{} {} needs installation{size}. Next: ask the player before calling modpack_install.", value["modpack"], value["version"])
        }
        ("modpack_play", "java_missing") => "Java 25 setup failed. Check the download task and retry play in the launcher.".into(),
        ("modpack_play", "duplicate") => "This version is already running. Next: retry with allow_duplicate=true only if the player accepts the risk to shared saves and configs.".into(),
        ("modpack_play", "started") => format!("Starting single-player, session={}. Next: check launcher_status_get.", field("session")),
        _ => "Unknown modpack action result. Check launcher_status_get.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{bridge, tests::{FakeServer, context_with_ui, runtime, signed_in}};

    const ID: &str = "66c000000000000000000002";
    const VERSION: &str = "2.0 beta";

    fn args() -> Value {
        json!({"modpack_id": ID.to_ascii_uppercase(), "version": VERSION})
    }

    fn server(release: Value) -> FakeServer {
        FakeServer::new(vec![
            (format!("/modpack/{ID}/brief"), json!({"id":ID, "name":"测试包", "mcVer":"V211", "modloader":"neoforge"})),
            (format!("/modpack/{ID}/version/2.0%20beta"), release),
        ])
    }

    #[test]
    fn invalid_arguments_fail_before_contacting_the_launcher() {
        let rt = runtime();
        let (context, _) = context_with_ui();
        for (name, args) in [
            ("modpack_install", json!({"modpack_id":"local_abc", "version":"1"})),
            ("modpack_play", json!({"modpack_id":ID, "version":"../1"})),
            ("modpack_play", json!({"modpack_id":ID, "version":" 1"})),
            ("modpack_install", json!({"modpack_id":ID, "version":"latest"})),
            ("modpack_install", json!({"modpack_id":ID, "version":"1", "migrate_user_data":true})),
            ("modpack_install", json!({"modpack_id":ID, "version":"1", "remove_old_version":true})),
            ("modpack_play", json!({"modpack_id":ID, "version":"1", "allow_duplicate":"yes"})),
        ] {
            let error = rt.block_on(run(&context, name, &args)).unwrap_err();
            assert_ne!(error.to_string(), NOT_SIGNED_IN);
        }
        assert!(schema("modpack_install")["properties"].get("allow_duplicate").is_none());
        assert!(schema("modpack_play")["properties"].get("include_extras").is_none());
    }

    #[test]
    fn play_requires_the_exact_built_release() {
        let rt = runtime();
        let (context, ui) = context_with_ui();
        for release in [
            json!({"modpackId":ID, "name":VERSION, "status":"BUILDING"}),
            json!({"modpackId":ID, "name":"2.0", "status":"OK"}),
            json!({"modpackId":"66c000000000000000000003", "name":VERSION, "status":"OK"}),
        ] {
            let server = server(release);
            signed_in(&ui, &server);
            assert!(rt.block_on(run(&context, "modpack_play", &args())).is_err());
        }
        let server = server(json!({"modpackId":ID, "name":VERSION, "status":"OK", "totalSize":1048576}));
        signed_in(&ui, &server);
        let result = rt.block_on(run(&context, "modpack_play", &args())).unwrap();
        assert_eq!(result["result"], "need_install");
        assert_eq!(result["modpack_id"], ID);
        assert_eq!(result["size"], "1.0MB");
        assert!(render("modpack_play", &result).contains("modpack_install"));
        assert!(context.sessions.views().is_empty());
        assert!(context.tasks.list().is_empty());
    }

    #[test]
    fn play_reports_active_install_and_missing_java_without_starting_a_game() {
        let rt = runtime();
        let (mut context, ui) = context_with_ui();
        let server = FakeServer::new(vec![]);
        let api = server.client();
        let tasks = context.tasks.clone();
        *ui.room.lock().unwrap() = Some(Box::new(move || bridge::RoomKit {
            api: api.clone(),
            tasks: tasks.clone(),
            deps: Box::new(|| unreachable!()),
            window: (1280, 720),
        }));
        let key = pack_install::task_key(ID, VERSION);
        let task = context.tasks.begin("Installing".into(), key).unwrap();
        let result = rt.block_on(run(&context, "modpack_play", &args())).unwrap();
        assert_eq!(result["result"], "installing");
        assert_eq!(result["task_id"], task.id());
        task.complete(Ok(()));
        context.java = || java_runtime::State::Missing;
        let result = rt.block_on(run(&context, "modpack_play", &args())).unwrap();
        assert_eq!(result["result"], "java_missing");
        assert!(server.hits.lock().unwrap().is_empty());
        assert!(context.sessions.views().is_empty());
    }

    #[test]
    fn install_keeps_an_existing_version_and_its_saves() {
        let rt = runtime();
        let (mut context, ui) = context_with_ui();
        let dir = crate::test_dir::TestDir::new("rdi-mcp-install");
        context.versions = dir.join("versions");
        let existing = context.versions.join(pack_install::version_id(ID, VERSION));
        std::fs::create_dir_all(existing.join("mods")).unwrap();
        std::fs::create_dir_all(existing.join("saves")).unwrap();
        let save = existing.join("saves/world.dat");
        std::fs::write(&save, b"world").unwrap();
        let server = server(json!({"modpackId":ID, "name":VERSION, "status":"OK"}));
        let api = server.client();
        let deps = pack_install::Deps {
            server: api.server().clone(),
            tasks: context.tasks.clone(),
            store: crate::content_store::Store {
                root: dir.join("dlc"),
                downloader: crate::download::Downloader { http: api.public_http() },
            },
            catalog: std::sync::Arc::new(crate::catalog::Catalog::new(api.public_http(), &dir)),
            runtime: rt.handle().clone(),
            versions: context.versions.clone(),
            prefer_mirror: false,
            sessions: context.sessions.clone(),
        };
        *ui.install.lock().unwrap() = Some(Box::new(move || {
            let deps = deps.clone();
            bridge::InstallKit { api: api.clone(), deps: Box::new(move || deps) }
        }));
        let result = rt.block_on(run(&context, "modpack_install", &args())).unwrap();
        assert_eq!(result["result"], "installed");
        assert_eq!(std::fs::read(save).unwrap(), b"world");
        assert!(context.tasks.list().is_empty());
    }

    #[test]
    fn action_text_is_one_line_and_keeps_follow_up_ids() {
        for (name, result, expected) in [
            ("modpack_install", json!({"result":"started", "task_id":"t1"}), "task_id=t1"),
            ("modpack_play", json!({"result":"installing", "task_id":"t2"}), "task_id=t2"),
            ("modpack_play", json!({"result":"started", "session":"s1"}), "session=s1"),
            ("modpack_play", json!({"result":"duplicate"}), "allow_duplicate=true"),
        ] {
            let text = render(name, &result);
            assert!(text.contains(expected) && text.contains("Next:") && !text.contains('\n'), "{text}");
        }
    }
}

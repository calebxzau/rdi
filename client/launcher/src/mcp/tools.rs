//! The launcher's MCP tools. Each tool builds a structured value (`run_op`), which `render` turns
//! into concise actions, compact tables or YAML (launcher AGENTS.md). Failures are tool results with
//! `isError` and an English explanation. No tool returns the login token, the
//! MCP token, passwords or Microsoft tokens, and there is no generic HTTP or file tool.
use super::bridge::Bridge;
use super::protocol::{self, RpcError};
use crate::play::room::Entered;
use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

pub const NOT_SIGNED_IN: &str = "请先在启动器登录";
pub const DEFAULT_LOG_TAIL: u64 = 100;
pub const MAX_LOG_TAIL: u64 = 500;

/// What the tools reach; every handle is `Send + Sync`.
#[derive(Clone)]
pub struct Context {
    pub sessions: crate::play::Sessions,
    pub tasks: crate::tasks::Manager,
    pub bridge: Bridge,
    pub search: crate::catalog::search::Handle,
    pub inspect: std::sync::Arc<crate::mod_inspect::store::InspectStore>,
    pub(crate) pixel: std::sync::Arc<super::pixel::Store>,
    pub launcher_version: String,
    /// Where installed packs live (`local_packs::versions_dir`).
    pub versions: std::path::PathBuf,
    /// The Java 25 search state (`java_runtime::state`); tests pass their own.
    pub java: fn() -> crate::java_runtime::State,
    /// The upload draft of the upload tools (one at a time).
    pub drafts: crate::upload::drafts::Drafts,
    /// The agent behind the requests, for the title bar.
    pub agent: super::agent::Seen,
}

use super::dispatch::{self, InternalOp, ResolvedCall};

fn no_arguments() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}
fn host_id_schema() -> Value {
    json!({"type": "object", "properties": {"host_id": {"type": "string", "description": "The host (房间) id from host_query action=list."}},
        "required": ["host_id"], "additionalProperties": false})
}
fn install_host_schema() -> Value {
    let mut schema = host_id_schema();
    schema["properties"]["from_version"] =
        json!({"type":"string","description":"Installed source version of the same modpack. Required when migrating."});
    for (name, description) in [
        ("migrate_user_data", "Keep personal files and settings from from_version."),
        ("copy_saves", "Also copy single-player worlds when keeping the old version."),
        (
            "remove_old_version",
            "Move the old version to the recycle bin after migrating all data. Requires explicit permission.",
        ),
        ("include_extras", "Include resource and shader packs."),
    ] {
        schema["properties"][name] = json!({"type":"boolean","default":false,"description":description});
    }
    schema
}
fn play_host_schema() -> Value {
    json!({"type": "object", "properties": {
        "host_id": {"type": "string", "description": "The host (房间) id from host_query action=list."},
        "allow_duplicate": {"type": "boolean", "description": "Start although the same modpack already runs. Only after the player agreed: two copies can conflict over saves and configs."}},
        "required": ["host_id"], "additionalProperties": false})
}
fn task_id_schema() -> Value {
    json!({"type": "object", "properties": {"id": {"type": "string", "description": "The task id."}},
        "required": ["id"], "additionalProperties": false})
}
fn task_get_schema() -> Value {
    let mut schema = task_id_schema();
    schema["properties"]["wait_seconds"] = json!({"type":"integer","minimum":0,"maximum":120,"default":25,"description":"Wait at most this many seconds. Use 0 for an immediate snapshot."});
    schema["properties"]["after_event"] = json!({"type":"integer","minimum":0,"description":"The last event number returned for this task, initially 0."});
    schema
}
fn game_log_schema() -> Value {
    json!({"type": "object", "properties": {
        "session": {"type": "string", "description": "The game session id from launcher_status_get. May be left out when one game runs."},
        "tail": {"type": "integer", "minimum": 1, "maximum": MAX_LOG_TAIL, "description": "How many of the newest lines; default 100."}},
        "additionalProperties": false})
}
fn game_tools_schema() -> Value {
    json!({"type": "object", "properties": {
        "session": {"type": "string", "description": "The game session id from launcher_status_get. May be left out when one game has game tools."}},
        "additionalProperties": false})
}
fn game_call_schema() -> Value {
    json!({"type": "object", "properties": {
        "tool": {"type": "string", "description": "The name of an in-game tool from game_tool_list."},
        "arguments": {"type": "object", "description": "The in-game tool's arguments, as its input schema in game_tool_list describes."},
        "session": {"type": "string", "description": "The game session id from launcher_status_get. May be left out when one game has game tools."}},
        "required": ["tool"], "additionalProperties": false})
}
fn upload_check_schema() -> Value {
    let categories: Vec<String> = crate::upload::draft::CATEGORIES.iter().map(|(name, label)| format!("{name} ({label})")).collect();
    json!({"type": "object", "properties": {
        "path": {"type": "string", "description": "Full path of the modpack on this computer: a CurseForge or Modrinth export (.zip) or its unpacked folder."},
        "source": {"type": "string", "enum": ["v1", "v2"], "default": "v1", "description": "Use v2 only when explicitly requested by the player."},
        "name": {"type": "string", "description": "Modpack name; defaults to the name in the pack. Ignored for a new version of an existing pack."},
        "version": {"type": "string", "description": "Version name; defaults to the version in the pack. Spaces become underscores."},
        "categories": {"type": "array", "items": {"type": "string"}, "description": format!("1 to 4 category names for a new pack: {}", categories.join(", "))},
        "info": {"type": "string", "description": "Short introduction (简介) of a new pack, 10 to 100 characters."},
        "icon_url": {"type": "string", "description": "Icon image address of a new pack, on the pack's publishing site (CurseForge, Modrinth, MC百科, bilibili and similar)."},
        "source_url": {"type": "string", "description": "Optional address of the pack's publishing page."},
        "confirmed_new": {"type": "boolean", "description": "Set only after the player confirms a separate new pack when similar names were found."},
        "update_modpack_id": {"type": "string", "description": "The existing plaza pack selected by the player. Omit to match by name."}},
        "required": ["path"], "additionalProperties": false})
}
fn draft_id_schema() -> Value {
    json!({"type": "object", "properties": {"draft_id": {"type": "string", "description": "The draft_id from modpack_upload_draft_manage action=create."}},
        "required": ["draft_id"], "additionalProperties": false})
}
fn version_props() -> serde_json::Map<String, Value> {
    let value = json!({
        "modpack_id": {"type": "string", "description": "The modpack (整合包) id, from modpack_query action=uploadable_list."},
        "version": {"type": "string", "description": "The version name, as modpack_query action=uploadable_list lists it."}});
    value.as_object().cloned().unwrap_or_default()
}
fn version_schema_with(extra: Value, required: &[&str]) -> Value {
    let mut properties = version_props();
    if let Some(extra) = extra.as_object() {
        properties.extend(extra.clone());
    }
    let mut needed = vec!["modpack_id", "version"];
    needed.extend_from_slice(required);
    json!({"type": "object", "properties": properties, "required": needed, "additionalProperties": false})
}
fn version_schema() -> Value {
    version_schema_with(json!({}), &[])
}
fn version_mod_list_schema() -> Value {
    version_schema_with(json!({
        "side": {"type": "string", "enum": ["client", "server", "both", "unknown"], "description": "Only the mods of this side."},
        "query": {"type": "string", "description": "Only the mods whose name or slug contains this text."}}), &[])
}
fn version_mod_add_schema() -> Value {
    version_schema_with(json!({
        "jar_paths": {"type": "array", "items": {"type": "string"}, "description": "Full paths of the mod jars on this computer."},
        "side": {"type": "string", "enum": ["client", "server", "both"], "description": "Give every added mod this side instead of the platforms' tags."}}), &["jar_paths"])
}
fn mod_fields() -> Value {
    json!({
            "mod": {"type": "string", "description": "The mod as the mod list names it: its slug, or its full id when slugs repeat."},
            "side": {"type": "string", "enum": ["client", "server", "both"]},
            "platform": {"type": "string"},
            "project_id": {"type": "string"},
            "slug": {"type": "string"},
            "file_id": {"type": "string"},
            "hash": {"type": "string"},
            "urls": {"type": "array", "items": {"type": "string"}, "description": "Download addresses; replaces the old ones."}
    })
}
fn version_mod_edit_schema() -> Value {
    version_schema_with(json!({
        "changes": {"type": "array", "description": "One entry per mod; fields left out stay as they are.", "items": {"type": "object", "properties": mod_fields(),
            "required": ["mod"], "additionalProperties": false}}}), &["changes"])
}
fn version_mod_delete_schema() -> Value {
    version_schema_with(json!({
        "mods": {"type": "array", "items": {"type": "string"}, "description": "The mods as modpack_query action=version_mod_list names them."}}), &["mods"])
}
fn upload_draft_schema() -> Value {
    json!({"type": "object", "properties": {
        "draft_id": {"type": "string", "description": "The draft_id from modpack_upload_draft_manage action=create."},
        "query":{"type":"string","description":"Substring of slug, file ID, Mod ID or version. Use with mods."},
        "offset":{"type":"integer","minimum":0},
        "limit":{"type":"integer","minimum":1,"maximum":100,"default":20},
        "mods": {"type": "string", "enum": super::render::ModFilter::NAMES,
            "description": "List mods with all or missing_jar. V1 also accepts client, server, both, unknown or review. Omit this field when polling a test."}},
        "required": ["draft_id"], "additionalProperties": false})
}
fn diagnose_schema() -> Value {
    let mut schema = draft_id_schema();
    schema["properties"]["target"] = json!({"type":"string","enum":["client","server","join_server"],"description":"Use client for V2 singleplayer. V1 accepts client (default), server or join_server."});
    schema["properties"]["thread_dump"] = json!({"type":"boolean","description":"Take a fresh JVM thread sample for V1 only. Defaults to false."});
    schema["properties"]["log_lines"] = json!({"type":"integer","minimum":0,"maximum":100,"default":20});
    schema
}
fn upload_test_schema() -> Value {
    json!({"type": "object", "properties": {
        "draft_id": {"type": "string", "description": "The draft_id from modpack_upload_draft_manage action=create."},
        "reviewed_risks":{"type":"boolean","description":"Set true after reviewing this draft's current high-risk evidence to proceed despite advisory findings. No extra player confirmation is needed for review."},
        "diagnostics":{"type":"string","enum":["exceptions"],"description":"Join only. Record JFR exception stacks from client startup. Omit for a normal test."},
        "reuse_server":{"type":"boolean","default":false,"description":"Opt in on both runs. Keep a ready local test server for up to 3 minutes after a client startup failure. Only unchanged server mods and draft files may reuse it."},
        "target": {"type": "string", "enum": ["join", "server", "singleplayer"], "description": "V2 uses singleplayer only. V1 defaults to join."}},
        "required": ["draft_id"], "additionalProperties": false})
}

fn upload_edit_schema() -> Value {
    let mut fields = mod_fields();
    fields["op"] = json!({"type":"string","enum":["add","edit","delete","upgrade","embed"]});
    fields["version"] = json!({"type":"string","description":"With op=upgrade, exact file ID, filename, version, or latest-compatible for the newest release of this same project. Confirm substitutions with the player."});
    fields["jar_path"] =
        json!({"type":"string","description":"Absolute path of a local Modrinth or CurseForge jar to add or replace a mod. Optional side."});
    let categories: Vec<String> = crate::upload::draft::CATEGORIES.iter().map(|(name, label)| format!("{name} ({label})")).collect();
    json!({"type": "object", "properties": {
        "draft_id": {"type": "string", "description": "The draft_id from modpack_upload_draft_manage action=create."},
        "update_modpack_id": {"type": "string", "minLength": 1, "description": "Switch to uploading a version of this plaza modpack. May include version and source_url. Mutually exclusive with confirmed_new=true."},
        "source": {"type": "string", "enum": ["v1", "v2"], "description": "To switch systems, also select update_modpack_id or confirmed_new=true. Only switch to v2 at the player's explicit request."},
        "confirmed_new": {"type": "boolean", "default": false, "description": "Switch to a new modpack after the player confirms it is distinct. Provide its name and other new-pack fields as needed. An existing modpack with the same name blocks the switch."},
        "name": {"type": "string", "description": "Modpack name of a new pack."},
        "version": {"type": "string", "description": "Version name. Spaces become underscores."},
        "categories": {"type": "array", "items": {"type": "string"}, "description": format!("1 to 4 category names for a new pack: {}", categories.join(", "))},
        "info": {"type": "string", "description": "Short introduction (简介) of a new pack, 10 to 100 characters."},
        "icon_url": {"type": "string", "description": "Icon image address of a new pack."},
        "source_url": {"type": "string", "description": "Optional address of the pack's publishing page."},
        "v2":{"type":"object","description":"V2 only. Choose start mode and confirm original maps from analyze. Use alone.",
            "properties":{"start":{"type":"object","properties":{"mode":{"type":"string","enum":["create","bundled"]},"directory":{"type":"string"}},"required":["mode"]},
                "maps":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"evidence":{"type":"string"}},"required":["id","evidence"]}},
                "visibility":{"type":"string","enum":["listed","unlisted"]},
                "revision":{"type":"object","properties":{"version_id":{"type":"string"},"expected_latest":{"type":["integer","null"]},"base_rev":{"type":["integer","null"]}},"required":["version_id"]}},
            "required":["start"]},
        "undo":{"type":"boolean","description":"Undo the previous Mod list or side edit in this session. Use alone."},
        "mod_changes": {"type":"array", "minItems":1, "description":"Atomic batch. For delete give mod. Use embed alone with mod to move a recognized mod into a private draft copy only when required. Never embed for loading screen changes. For edit give mod and changed fields. For add or a version change use jar_path, or supply platform (mr/cf/github), project_id, slug, file_id, hash and urls (optional for cf). Changing file_id requires the new hash. V2 uses one mod list and rejects side. V1 defaults to both for manual adds. Use each original mod once.",
            "items":{"type":"object","properties":fields,"required":["op"],"additionalProperties":false}},
        "mod_sides": {"type": "array", "minItems": 1, "description": "V1 only. Mods whose side_locked is true cannot change.",
            "items": {"type": "object", "properties": {
                "mod": {"type": "string", "description": "The mod as the mod column of modpack_upload_draft_query action=get names it: its slug, or its full id when slugs repeat."},
                "side": {"type": "string", "enum": ["client", "server", "both"], "description": "client: only players' games load it; server: only the host (房间) server; both: both."}},
                "required": ["mod", "side"], "additionalProperties": false}},
        "server_pack_path": {"type": "string", "description": "Full path of the pack's server files (服务端整合包, a .zip or folder holding mods). A launcher task reads it and merges its mods into the draft; follow it with task_get."}},
        "required": ["draft_id"], "additionalProperties": false})
}
fn stop_game_schema() -> Value {
    json!({"type": "object", "properties": {
        "session": {"type": "string", "description": "The game session id from launcher_status_get."},
        "force": {"type": "boolean", "description": "Kill the game at once instead of asking it to close."}},
        "required": ["session"], "additionalProperties": false})
}
fn restart_game_schema() -> Value {
    json!({"type": "object", "properties": {
        "session": {"type": "string", "description": "The game session id from launcher_status_get or an earlier host_play."}},
        "required": ["session"], "additionalProperties": false})
}

// Detailed per-operation schemas are also used for validation and offline help.
impl InternalOp {
    pub(super) fn schema(self) -> Value {
        use InternalOp::*;
        match self {
            LauncherStatusGet => no_arguments(),
            TaskList => no_arguments(),
            TaskGet => task_get_schema(),
            TaskCancel => task_id_schema(),
            PlayerGet => super::host_members::schema("player_get"),
            HostList => json!({"type":"object", "properties":{
                "scope":{"type":"string","enum":["mine","public","directory"],"default":"mine","description":"Mine includes cloud and DM memberships. Public lists public DM hosts. Directory includes locked private DM hosts."},
                "before":{"type":"string","description":"Public or directory cursor from next_before."},
                "limit":{"type":"integer","minimum":1,"maximum":50,"description":"Public or directory page size. Defaults to 20."}
            }, "additionalProperties":false}),
            HostGet => host_id_schema(),
            HostCreationOptionsGet => super::host_creation::schema("host_creation_options_get"),
            HostMemberList => super::host_members::schema("host_member_list"),
            HostSetPublic | HostSyncChunkList | HostSyncChunkRemove => super::host_members::schema(self.key()),
            HostRename => super::host_members::schema("host_rename"),
            HostMemberAdd => super::host_members::schema("host_member_add"),
            HostMemberRemove => super::host_members::schema("host_member_remove"),
            HostCreate => super::host_creation::schema("host_create"),
            HostPlay => play_host_schema(),
            HostModpackInstall => install_host_schema(),
            GameLogGet => game_log_schema(),
            GameStop => stop_game_schema(),
            GameRestart => restart_game_schema(),
            GameToolList => game_tools_schema(),
            GameToolCall => game_call_schema(),
            ModpackSearch => super::modpack_query::schema("modpack_search"),
            ModpackVersionList => super::modpack_query::schema("modpack_version_list"),
            ModpackInstalledList => no_arguments(),
            ModpackUploadableList => json!({"type":"object","properties":{
                "source":{"type":"string","enum":["v1","v2"],"description":"Only query this system. Omit to query both."},
                "before":{"type":"string","description":"Resume V2 results using next_v2."},
                "limit":{"type":"integer","minimum":1,"maximum":100}
            },"additionalProperties":false}),
            ModpackVersionModList => version_mod_list_schema(),
            PreviewImport | ArchiveImport | PreviewExport | ArchiveExport => super::modpack_archive::schema(self),
            ModpackInstall => super::modpack_play::schema("modpack_install"),
            ModpackPlay => super::modpack_play::schema("modpack_play"),
            ModpackEdit => json!({"type":"object","properties":{"modpack_id":{"type":"string"},"name":{"type":"string"},"info":{"type":"string"},"icon_url":{"type":"string"},"source_url":{"type":"string"},"categories":{"type":"array","items":{"type":"string"}},
                "v2":{"type":"object","description":"V2 only. Choose one operation.",
                    "properties":{"action":{"type":"string","enum":["visibility","contributions","maintainer","yank"]},
                        "value":{"type":"string","enum":["listed","unlisted"]},"open":{"type":"boolean"},
                        "account_id":{"type":"string"},"enabled":{"type":"boolean"},"version_id":{"type":"string"},
                        "rev_id":{"type":"integer","minimum":1}},
                    "required":["action"],"additionalProperties":false}
            },"required":["modpack_id"],"additionalProperties":false}),
            ModpackVersionModAdd => version_mod_add_schema(),
            ModpackVersionModEdit => version_mod_edit_schema(),
            ModpackVersionRebuild => version_schema(),
            ModpackVersionModDelete => version_mod_delete_schema(),
            ModpackVersionDelete => version_schema(),
            ModSearch => super::mod_catalog::schema(),
            ModGet => super::mod_get::schema(),
            ModDependencyResolve => super::mod_dependency::schema(),
            ModFileInspect => super::inspect::file_schema(),
            BytecodeInspect => super::inspect::bytecode_schema(),
            DraftList => no_arguments(),
            DraftGet => upload_draft_schema(),
            DraftAnalyze => super::preflight::schema(),
            DraftDiagnose => diagnose_schema(),
            DraftCreate => upload_check_schema(),
            DraftEdit => upload_edit_schema(),
            DraftTest => upload_test_schema(),
            DraftExec => json!({"type":"object","properties":{
            "draft_id":{"type":"string"},
            "command":{"type":"string","description":"Bashkit script. Each call starts a fresh shell in /pack."},
            "read_only":{"type":"boolean","description":"Mount the draft read-only and preserve test results. Default true."}
        },"required":["draft_id","command"],"additionalProperties":false}),
            DraftSubmit => json!({"type":"object","properties":{
                "draft_id":{"type":"string"},
                "skip_test":{"type":"boolean","default":false,"description":"Only davickk may skip the V1 join or V2 singleplayer test for this submission."},
                "install":{"type":"boolean","description":"Optional V2 local installation after publication. Retry resumes installation only."}
            },"required":["draft_id"],"additionalProperties":false}),
            DraftDiscard => draft_id_schema(),
            PixelProjectManage => super::pixel::project_schema(),
            PixelCanvasEdit => super::pixel::edit_schema(),
            PixelImageInspect => super::pixel::inspect_schema(),
            DraftRefresh => draft_id_schema(),
        }
    }
}

pub fn list(context: &Context) -> Value {
    let mut list = dispatch::public_tools();
    super::game::catalog::extend(&context.sessions, &mut list);
    list
}

pub async fn call(context: &Context, name: &str, arguments: &Value) -> Result<Value, RpcError> {
    let (op, args) = match dispatch::resolve(name, arguments)? {
        Ok(ResolvedCall::Help(text)) => return Ok(protocol::text_result(text, false)),
        Ok(ResolvedCall::Run(op, args)) => (op, args),
        Err(error) => return Ok(protocol::text_result(error.to_string(), true)),
    };
    use InternalOp::*;
    if matches!(op, DraftList | DraftCreate | DraftGet | DraftEdit | DraftRefresh | DraftAnalyze | DraftDiagnose
        | DraftTest | DraftExec | DraftSubmit | DraftDiscard) && let Err(error) = signed_in(context).await
    {
        return Ok(failed(op, &error));
    }
    tracing::info!(tool = name, operation = ?op, "AI助手调用工具");
    Ok(match run_op(context, op, &args).await {
        Ok(value) if op == InternalOp::GameToolCall => value,
        Ok(value) => response(op, &args, &value),
        Err(error) => failed(op, &error),
    })
}

/// Keep the typed business result internal. Some MCP clients prefer structuredContent
/// over text, bypassing continuation hints, safety notes and compact formatting.
pub(super) fn response(op: InternalOp, arguments: &Value, value: &Value) -> Value {
    use InternalOp::*;
    let text = super::render::render(op.key(), arguments, value);
    if op == PixelImageInspect && let Some(data) = value["png"].as_str() {
        return protocol::png_result(&text, data);
    }
    let catalog = matches!(op, ModSearch | ModGet | ModDependencyResolve | ModFileInspect | BytecodeInspect);
    let dm_command_required = op == HostCreate && value["status"] == "not_created";
    protocol::text_result(text, dm_command_required || (catalog && value["status"] == "error"))
}

fn failed(op: InternalOp, error: &anyhow::Error) -> Value {
    let name = dispatch::label(op);
    tracing::info!(tool = name, error = %format!("{error:#}"), "AI助手工具返回错误");
    protocol::text_result(super::render::failure(&name, &format!("{error:#}")), true)
}

pub(super) async fn run_op(context: &Context, op: InternalOp, arguments: &Value) -> Result<Value> {
    use InternalOp::*;
    let name = op.key();
    match op {
        LauncherStatusGet => get_status(context).await,
        ModpackSearch | ModpackVersionList => super::modpack_query::run(context, name, arguments).await,
        PreviewImport | ArchiveImport | PreviewExport | ArchiveExport => super::modpack_archive::run(context, op, arguments).await,
        ModpackInstall | ModpackPlay => super::modpack_play::run(context, name, arguments).await,
        HostCreationOptionsGet | HostCreate => super::host_creation::run(context, name, arguments).await,
        PlayerGet | HostMemberList | HostMemberAdd | HostMemberRemove | HostRename
        | HostSetPublic | HostSyncChunkList | HostSyncChunkRemove => super::host_members::run(context, name, arguments).await,
        HostList | HostGet | HostPlay | HostModpackInstall => super::hosts::run(context, name, arguments).await,
        ModpackInstalledList => list_modpacks(context).await,
        TaskList => Ok(json!({"tasks": context.tasks.list().iter().map(task_summary).collect::<Vec<_>>()})),
        TaskGet => get_task(context, arguments).await,
        TaskCancel => cancel_task(context, arguments),
        GameLogGet => get_game_log(context, arguments),
        GameStop => stop_game(context, arguments),
        GameRestart => restart_game(context, arguments).await,
        ModSearch => Ok(super::mod_catalog::search(context, arguments).await),
        ModGet => Ok(super::mod_get::get(context, arguments).await),
        ModDependencyResolve => Ok(super::mod_dependency::run(context, arguments).await),
        ModFileInspect | BytecodeInspect => Ok(super::inspect::run(context, name, arguments).await),
        PixelProjectManage | PixelCanvasEdit | PixelImageInspect => super::pixel::run(context, name, arguments).await,
        ModpackEdit => super::versions::edit_info(context, arguments).await,
        ModpackUploadableList => list_my_modpacks(context, arguments).await,
        DraftCreate => upload_modpack_check(context, arguments).await,
        DraftList => Ok(context.drafts.list()),
        DraftAnalyze => super::preflight::analyze(context, arguments).await,
        DraftGet => get_upload_draft(context, arguments).await,
        DraftDiagnose => diagnose(context, arguments).await,
        DraftExec => draft_exec(context, arguments).await,
        DraftEdit => upload_modpack_edit(context, arguments).await,
        DraftRefresh => super::preflight::refresh(context, arguments).await,
        DraftDiscard => upload_modpack_discard(context, arguments),
        DraftTest => upload_modpack_test(context, arguments).await,
        DraftSubmit => upload_modpack(context, arguments).await,
        ModpackVersionModList => super::versions::list(context, arguments).await,
        ModpackVersionModAdd => super::versions::add(context, arguments).await,
        ModpackVersionModEdit => super::versions::edit(context, arguments).await,
        ModpackVersionModDelete => super::versions::delete(context, arguments).await,
        ModpackVersionDelete => super::versions::delete_version(context, arguments).await,
        ModpackVersionRebuild => super::versions::rebuild(context, arguments).await,
        GameToolList => game_tools(context, arguments).await,
        // The game's MCP result itself; `call` passes it on without `render`.
        GameToolCall => game_call(context, arguments).await,
    }
}

pub(super) fn string_arg<'a>(arguments: &'a Value, name: &str) -> Result<&'a str> {
    match arguments.get(name) {
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(value.trim()),
        Some(Value::String(_)) | None | Some(Value::Null) => bail!("缺少参数{name}"),
        Some(_) => bail!("参数{name}必须是字符串"),
    }
}

pub(super) fn optional_string<'a>(arguments: &'a Value, name: &str) -> Result<Option<&'a str>> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.trim().is_empty() => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim())),
        Some(_) => bail!("参数{name}必须是字符串"),
    }
}

pub(super) fn bool_arg(arguments: &Value, name: &str) -> Result<bool> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("参数{name}必须是true或false"),
    }
}

/// Existing cloud hosts keep their ObjectIds, even if their pack also supports DM.
#[derive(Clone, Copy, Debug)]
pub(super) enum HostId<'a> {
    Cloud(&'a str),
    Dm(uuid::Uuid),
}

pub(super) fn parse_host_id(arguments: &Value) -> Result<HostId<'_>> {
    let id = string_arg(arguments, "host_id")?;
    if id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(HostId::Cloud(id));
    }
    uuid::Uuid::try_parse(id).map(HostId::Dm).map_err(|_| anyhow::anyhow!("房间编号无效：{id}"))
}

/// A task snapshot reduced to what an agent needs.
pub fn task_summary(task: &Value) -> Value {
    let status = match task["status"].as_u64() {
        Some(0) => "queued",
        Some(1) => "running",
        Some(2) => "done",
        Some(3) => "failed",
        Some(4) => "cancelled",
        _ => "unknown",
    };
    let fraction = task["fraction"].as_f64().filter(|f| *f >= 0.0);
    json!({
        "id": task["runId"],
        "can_cancel": task["canCancel"],
        "publication": task["publication"],
        "warnings": task["warnings"],
        "title": task["title"],
        "status": status,
        "message": task["message"],
        "progress_percent": fraction.map(|f| (f.clamp(0.0, 1.0) * 100.0).round() as u32),
        "error": task["error"].as_str().filter(|e| !e.is_empty()),
    })
}

fn game_tools_state(ai: &crate::play::GameAi) -> &'static str {
    match ai {
        crate::play::GameAi::Disconnected => "disconnected",
        crate::play::GameAi::Ready => "available",
        crate::play::GameAi::Waiting => "starting",
        crate::play::GameAi::Unsupported => "unsupported",
    }
}

fn game_state(view: &crate::play::SessionView) -> &'static str {
    if view.preparing {
        "starting"
    } else if view.running {
        "running"
    } else {
        "ended"
    }
}

/// The games that are starting or running.
pub fn running_games(sessions: &crate::play::Sessions) -> Vec<Value> {
    sessions
        .views()
        .into_iter()
        .filter(|s| s.preparing || s.running)
        .map(|s| json!({"session": s.id, "title": s.title, "state": game_state(&s), "game_tools": game_tools_state(&s.ai)}))
        .collect()
}

/// The game a tool works on: the given session, or the only one `wanted` accepts.
pub fn pick_session(sessions: &crate::play::Sessions, given: Option<&str>, wanted: impl Fn(&crate::play::SessionView) -> bool) -> Result<crate::play::SessionView> {
    let views = sessions.views();
    let list = |views: &[&crate::play::SessionView]| {
        views.iter().map(|v| format!("{}（{}）", v.id, v.title)).collect::<Vec<_>>().join("、")
    };
    if let Some(id) = given {
        return views.iter().find(|v| v.id == id).cloned().context(format!("找不到这个游戏：{id}"));
    }
    let candidates: Vec<&crate::play::SessionView> = views.iter().filter(|v| wanted(v)).collect();
    match candidates.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("没有正在运行的游戏"),
        many => bail!("有多个游戏，请用session参数指定其中一个：{}", list(many)),
    }
}

pub(super) async fn signed_in(context: &Context) -> Result<super::bridge::Account> {
    context.bridge.account().await?.context(NOT_SIGNED_IN)
}

async fn get_status(context: &Context) -> Result<Value> {
    let account = context.bridge.account().await?;
    let mut games = running_games(&context.sessions);
    let mut queries = tokio::task::JoinSet::new();
    for (index, game) in games.iter_mut().enumerate() {
        let Some(id) = game["session"].as_str() else { continue };
        let Ok(link) = context.sessions.connection(id) else { continue };
        let status = link.events().borrow().clone();
        if let Some(state) = status.state {
            if status.responsive && status.ready && link.supports("dm.v1")
                && let Some(dm) = context.sessions.dm_session(id)
                && (state["hosting"] == true || dm.attached())
            {
                queries.spawn(async move {
                    let result = super::game::dm_status(&link, &dm).await;
                    (index, result)
                });
            }
            game["game_state"] = state["state"].clone();
        }
        if let Some(progress) = status.progress {
            game["shutdown"] = progress;
        }
    }
    while let Some(result) = queries.join_next().await {
        let (index, result) = result?;
        games[index]["dm"] = result.unwrap_or_else(|error| json!({"error":error.to_string()}));
    }
    let tasks: Vec<Value> = context.tasks.list().iter().filter(|t| t["terminal"] != true).map(task_summary).collect();
    Ok(json!({
        "launcher_version": context.launcher_version,
        "signed_in": account.is_some(),
        "player": account.map(|a| a.name),
        "games": games,
        "active_tasks": tasks,
    }))
}

/// The answer of `host_play` for each way entering can end.
pub fn entered_result(entered: Entered) -> Value {
    match entered {
        Entered::Started(session) => json!({"result": "started", "session": session}),
        Entered::Duplicate => json!({"result": "duplicate"}),
        Entered::NeedInstall(pack) => json!({"result": "need_install", "modpack": pack.name, "modpack_version": pack.version,
            "size": pack.size.map(crate::packs::human_file_size)}),
        Entered::Installing(task) => json!({"result": "installing", "task_id": task}),
        Entered::JavaMissing => json!({"result": "java_missing"}),
    }
}

async fn list_modpacks(context: &Context) -> Result<Value> {
    let account = signed_in(context).await?;
    let list = crate::local_packs::load(&account.api).await;
    let packs: Vec<Value> = list
        .packs
        .iter()
        .map(|p| json!({"id": p.id, "name": p.name, "version": p.version, "kind": if p.local { "local" } else { "rdi" }}))
        .collect();
    Ok(json!({"modpacks": packs, "error": (!list.error.is_empty()).then_some(list.error)}))
}

fn task_snapshot(context: &Context, arguments: &Value) -> Result<(String, Value)> {
    let id = string_arg(arguments, "id")?;
    let task = context.tasks.snapshot(id).context(format!("找不到这个任务：{id}"))?;
    Ok((id.to_owned(), task))
}

async fn get_task(context: &Context, arguments: &Value) -> Result<Value> {
    let id = string_arg(arguments, "id")?;
    let number = |key: &str, default| match arguments.get(key) {
        None => Ok(default),
        Some(value) => value.as_u64().with_context(|| format!("{key} must be a nonnegative integer.")),
    };
    let wait = number("wait_seconds", 25)?;
    anyhow::ensure!(wait <= 120, "Wait at most 120 seconds.");
    let task = context.tasks.wait_snapshot(id, number("after_event", 0)?, std::time::Duration::from_secs(wait)).await?;
    let mut summary = task_summary(&task);
    let steps: Vec<Value> = task["rows"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|r| r["depth"] == 1)
                .map(|r| {
                    let status = match r["status"].as_u64() {
                        Some(1) => "running",
                        Some(2) => "done",
                        Some(3) => "failed",
                        Some(4) => "cancelled",
                        _ => "waiting",
                    };
                    json!({"title": r["title"], "status": status, "detail": r["detail"]})
                })
                .collect()
        })
        .unwrap_or_default();
    summary["steps"] = json!(steps);
    for key in ["events", "event_id", "transfer"] {
        summary[key] = task[key].clone();
    }
    if let Some(details) = task["details"].as_object() {
        summary.as_object_mut().unwrap().extend(details.clone());
        if matches!(summary["status"].as_str(), Some("queued" | "running"))
            && (summary["next_action"]["kind"] == "wait" || summary["next_action"]["kind"] == "retry_exceptions" || task["cancel_requested"] == true)
        {
            let cursor = summary["event_id"].as_u64().unwrap_or_default();
            let mut next = dispatch::public_call(InternalOp::TaskGet, json!({"id":id,"after_event":cursor}));
            next["kind"] = json!("wait");
            next["instruction"] = json!(format!("Call task_get again with id={id} and after_event={cursor}."));
            summary["next_action"] = next;
        }
    }
    Ok(summary)
}

fn cancel_task(context: &Context, arguments: &Value) -> Result<Value> {
    let (id, task) = task_snapshot(context, arguments)?;
    if task["terminal"] == true {
        bail!("任务已结束，无法取消");
    }
    context.tasks.request_cancel(&id)?;
    Ok(json!({"result": "cancelling", "task_id": id}))
}

fn get_game_log(context: &Context, arguments: &Value) -> Result<Value> {
    let given = optional_string(arguments, "session")?;
    let tail = match arguments.get("tail") {
        None | Some(Value::Null) => DEFAULT_LOG_TAIL,
        Some(value) => value.as_u64().filter(|t| *t >= 1).context("参数tail必须是正整数")?.min(MAX_LOG_TAIL),
    };
    let alive = |v: &crate::play::SessionView| v.preparing || v.running;
    let view = match pick_session(&context.sessions, given, alive) {
        Err(_) if given.is_none() && !context.sessions.views().iter().any(alive) => {
            context.sessions.views().pop().context("还没有启动过游戏")?
        }
        other => other?,
    };
    let lines = context.sessions.lines(&view.id);
    let skip = lines.len().saturating_sub(tail as usize);
    Ok(json!({"session": view.id, "title": view.title, "state": game_state(&view), "total_lines": lines.len(),
        "lines": &lines[skip..]}))
}

fn stop_game(context: &Context, arguments: &Value) -> Result<Value> {
    let id = string_arg(arguments, "session")?;
    let force = bool_arg(arguments, "force")?;
    let view = pick_session(&context.sessions, Some(id), |_| true)?;
    if !(view.preparing || view.running) {
        bail!("这个游戏已经结束");
    }
    context.sessions.stop(&view.id, force)?;
    let result = if context.sessions.session_alive(&view.id) { "stopping" } else { "stopped" };
    Ok(json!({"result": result, "session": view.id, "force": force}))
}

async fn restart_game(context: &Context, arguments: &Value) -> Result<Value> {
    let id = string_arg(arguments, "session")?;
    let view = pick_session(&context.sessions, Some(id), |_| true)?;
    if view.restarting {
        bail!("这个游戏正在重新启动");
    }
    if !view.can_restart {
        bail!("这个游戏不能重新启动");
    }
    let kit = context.bridge.room().await?.context(NOT_SIGNED_IN)?;
    // A 正版 pack whose saved login ran out opens the Microsoft sign-in page, as the 游戏 menu does.
    let on_link = crate::play::restart::open_sign_in;
    let session = crate::play::restart::restart(&kit.api, kit.deps, &context.sessions, &view.id, kit.window, on_link).await?;
    Ok(json!({"result": "restarted", "session": session, "previous_session": view.id}))
}

const GAME_STARTING: &str = "游戏还在启动，请稍后再试";
const GAME_UNSUPPORTED: &str = "这个游戏不支持AI操作";

pub fn game_connection(sessions: &crate::play::Sessions, given: Option<&str>) -> Result<(crate::play::SessionView, crate::ipc::Session)> {
    use crate::play::GameAi;
    let alive = |v: &crate::play::SessionView| v.preparing || v.running;
    let view = match given {
        Some(_) => {
            let view = pick_session(sessions, given, |_| true)?;
            if !alive(&view) {
                bail!("这个游戏已经结束");
            }
            view
        }
        None => {
            let views = sessions.views();
            let ready: Vec<&crate::play::SessionView> = views.iter().filter(|v| alive(v) && matches!(v.ai, GameAi::Ready)).collect();
            match ready.as_slice() {
                [one] => (*one).clone(),
                [] if views.iter().any(|v| alive(v) && v.ai == GameAi::Waiting) => bail!(GAME_STARTING),
                [] if views.iter().any(|v| alive(v) && v.ai == GameAi::Disconnected) => bail!("游戏通信中断或暂时无响应"),
                [] if views.iter().any(alive) => bail!(GAME_UNSUPPORTED),
                [] => bail!("没有正在运行的游戏"),
                many => {
                    let list: Vec<String> = many.iter().map(|v| format!("{}（{}）", v.id, v.title)).collect();
                    bail!("有多个游戏，请用session参数指定其中一个：{}", list.join("、"))
                }
            }
        }
    };
    match &view.ai {
        GameAi::Ready => {
            let link = sessions.connection(&view.id)?;
            Ok((view, link))
        }
        GameAi::Disconnected => bail!("游戏通信中断或暂时无响应"),
        GameAi::Waiting => bail!(GAME_STARTING),
        GameAi::Unsupported => bail!(GAME_UNSUPPORTED),
    }
}

async fn game_tools(context: &Context, arguments: &Value) -> Result<Value> {
    let (view, link) = game_connection(&context.sessions, optional_string(arguments, "session")?)?;
    Ok(json!({"session": view.id, "title": view.title, "tools": super::game::tools(&link)}))
}

async fn game_call(context: &Context, arguments: &Value) -> Result<Value> {
    let tool = string_arg(arguments, "tool")?;
    let inner = match arguments.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => bail!("参数arguments必须是对象"),
    };
    let (view, link) = game_connection(&context.sessions, optional_string(arguments, "session")?)?;
    tracing::info!(tool, session = %view.id, "AI助手调用游戏工具");
    let cache = context.sessions.game_cache(&view.id)?;
    super::game::execute(crate::game::GameClient::new(&link, &cache), tool, &inner).await
}

async fn list_my_modpacks(context: &Context, arguments: &Value) -> Result<Value> {
    let account = signed_in(context).await?;
    let source = optional_string(arguments, "source")?;
    let before = optional_string(arguments, "before")?.map(uuid::Uuid::parse_str).transpose()?;
    let limit = arguments["limit"].as_u64().unwrap_or(50) as u32;
    let v1 = async {
        let packs = crate::upload::api::uploadable(&account.api).await?;
        Ok::<_, anyhow::Error>(packs.into_iter().map(|p| json!({"source":"v1","id":p.id,"name":p.name,"versions":p.versions,"categories":p.categories})).collect::<Vec<_>>())
    };
    let v2 = async {
        let page = crate::modpack_v2::catalog::list(&account.api, "uploadable", "", before, limit).await?;
        let rows = page.items.into_iter().map(|p| json!({"source":"v2","id":p.modpack_id,"name":p.name,
            "versions":p.version_name.into_iter().collect::<Vec<_>>(), "version_id":p.version_id, "rev_id":p.rev_id,
            "can_manage":p.can_manage,"can_contribute":p.can_contribute,"open_contributions":p.open_contributions})).collect::<Vec<_>>();
        Ok::<_, anyhow::Error>((rows, page.next))
    };
    if source == Some("v1") {
        anyhow::ensure!(before.is_none(), "V1列表不使用V2分页位置");
        return Ok(json!({"modpacks":v1.await?}));
    }
    if source == Some("v2") || before.is_some() {
        let (rows, next) = v2.await?;
        return Ok(json!({"modpacks":rows,"next_v2":next}));
    }
    let (a,b) = tokio::join!(v1,v2);
    let mut missing = Vec::new();
    let mut rows = match a {
        Ok(rows) => rows,
        Err(error) => {
            missing.push(format!("V1 {error:#}"));
            Vec::new()
        }
    };
    let next = match b {
        Ok((v2, next)) => {
            rows.extend(v2);
            next
        }
        Err(error) => {
            missing.push(format!("V2 {error:#}"));
            None
        }
    };
    anyhow::ensure!(missing.len() < 2, "可上传列表读取失败 {}", missing.join("，"));
    Ok(json!({"modpacks":rows,"next_v2":next,"missing":missing}))
}

fn string_list(arguments: &Value, name: &str) -> Result<Vec<String>> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(|s| s.trim().to_owned()).with_context(|| format!("参数{name}必须是字符串数组")))
            .collect(),
        Some(_) => bail!("参数{name}必须是字符串数组"),
    }
}

fn upload_source(arguments: &Value) -> Result<Option<rdi_modpack::Source>> {
    arguments.get("source").map(|v| serde_json::from_value(v.clone())).transpose().context("args.source必须是v1或v2")
}

async fn upload_modpack_check(context: &Context, arguments: &Value) -> Result<Value> {
    let path = std::path::PathBuf::from(string_arg(arguments, "path")?);
    if !path.is_absolute() {
        bail!("请提供整合包的完整路径");
    }
    let update = optional_string(arguments, "update_modpack_id")?.map(str::to_owned);
    let draft = crate::upload::draft::Draft {
        name: optional_string(arguments, "name")?.unwrap_or_default().to_owned(),
        version: optional_string(arguments, "version")?.unwrap_or_default().to_owned(),
        categories: string_list(arguments, "categories")?,
        icon_url: optional_string(arguments, "icon_url")?.unwrap_or_default().to_owned(),
        source_url: optional_string(arguments, "source_url")?.unwrap_or_default().to_owned(),
        info: optional_string(arguments, "info")?.unwrap_or_default().to_owned(),
    };
    let account = signed_in(context).await?;
    let confirmed_new = arguments.get("confirmed_new").map(|v| v.as_bool().context("confirmed_new必须是布尔值")).transpose()?.unwrap_or(false);
    let check = crate::upload::check(&account.api, crate::upload::Request {
        path: path.clone(), source: upload_source(arguments)?, draft, update_modpack_id: update, confirmed_new,
    }).await?;
    let deps = install_deps(context).await?;
    let (id, dropped) = context.drafts.create(check, path, deps.store.root.clone());
    cancel_dropped(context, dropped);
    let task = context.drafts.start_read(deps, &id)?;
    let mut view = draft_view(context, &id).await?;
    view["reading_task_id"] = json!(task);
    Ok(view)
}

pub(super) async fn install_deps(context: &Context) -> Result<crate::pack_install::Deps> {
    let kit = context.bridge.install().await?.context(NOT_SIGNED_IN)?;
    tokio::task::spawn_blocking(kit.deps).await.context("准备读取整合包失败")
}

/// A replaced or discarded draft whose pack is still being read: its task stops and removes
/// the work folder.
fn cancel_dropped(context: &Context, dropped: crate::upload::drafts::Dropped) {
    if let Some(task) = dropped.0 {
        context.tasks.cancel(&task);
    }
}

fn draft_id(arguments: &Value) -> Result<&str> {
    string_arg(arguments, "draft_id")
}

/// The draft as the tools return it. The first view of a read pack opens every jar, so it runs
/// on a blocking thread.
async fn draft_view(context: &Context, id: &str) -> Result<Value> {
    let (drafts, id) = (context.drafts.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || drafts.peek(&id, |draft| Ok(draft.view()))).await.context("读取上传草稿失败")?
}

async fn diagnose(context: &Context, arguments: &Value) -> Result<Value> {
    use crate::upload::testrun::Target;
    anyhow::ensure!(arguments.get("diagnostics").is_none(), "Pass diagnostics=exceptions to modpack_upload_draft_manage action=test when starting a join test.");
    let (target, server) = match optional_string(arguments, "target")?.as_deref().unwrap_or("client") {
        "client" => (Target::Join, false),
        "server" => (Target::Server, true),
        "join_server" => (Target::Join, true),
        _ => bail!("Choose client, server or join_server."),
    };
    let tail = match arguments.get("log_lines") {
        Some(n) => n.as_u64().filter(|n| *n <= 100).context("Choose 0 to 100 log lines.")?,
        None => 20,
    };
    let dump = bool_arg(arguments, "thread_dump")?;
    let id = draft_id(arguments)?.to_owned();
    let drafts = context.drafts.clone();
    let tasks = context.tasks.clone();
    tokio::task::spawn_blocking(move || {
        let tests = drafts.peek(&id, |draft| Ok(draft.tests.clone()))?;
        if drafts.peek(&id, |draft| Ok(draft.v2.is_some()))? {
            anyhow::ensure!(!server && !dump, "V2单人测试仅支持客户端日志");
            let mut view = tests.singleplayer_view();
            if let Some(lines) = view["last_lines"].as_array_mut() {
                lines.drain(..lines.len().saturating_sub(tail as usize));
            }
            view["target"] = json!("singleplayer");
            view["draft_id"] = json!(id);
            return Ok(view);
        }
        tests.diagnose(&id, target, server, tail as usize, dump, &tasks)
    }).await.context("Could not run test diagnostics.")?
}

async fn draft_exec(context: &Context, arguments: &Value) -> Result<Value> {
    let id = draft_id(arguments)?.to_owned();
    let mut args = arguments.clone();
    args.as_object_mut().context("缺少草稿命令参数")?.remove("draft_id");
    let request = serde_json::from_value(args).context("草稿命令参数无效")?;
    let drafts = context.drafts.clone();
    tokio::task::spawn_blocking(move || drafts.with(&id, |draft| crate::upload::files::exec(draft, request)))
        .await.context("草稿命令执行失败")?
}

async fn get_upload_draft(context: &Context, arguments: &Value) -> Result<Value> {
    // `render` lists the mods `mods` names; checked here so a typo is an error, not an empty list.
    if let Some(mods) = optional_string(arguments, "mods")?
        && super::render::ModFilter::parse(mods).is_none()
    {
        bail!("参数mods只能是{}", super::render::ModFilter::NAMES.join("、"));
    }
    let mut v = draft_view(context, draft_id(arguments)?).await?;
    super::preflight::filter(&mut v, arguments)?;
    Ok(v)
}

fn check_edit_fields(value: &Value, properties: &Value, scope: &str) -> Result<()> {
    let fields = value.as_object().with_context(|| format!("{scope} must be an object."))?;
    if let Some(name) = fields.keys().find(|name| properties.get(name.as_str()).is_none()) {
        bail!("Unknown field {name} in {scope}.");
    }
    Ok(())
}

fn edit_list<'a>(arguments: &'a Value, name: &str) -> Result<&'a [Value]> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) if !items.is_empty() => Ok(items),
        Some(Value::Array(_)) => bail!("{name} must contain at least one entry."),
        Some(_) => bail!("{name} must be an array."),
    }
}

fn mod_sides(items: &[Value], properties: &Value) -> Result<Vec<(String, crate::pack_install::mods::Side)>> {
    items
        .iter()
        .map(|item| {
            check_edit_fields(item, properties, "mod_sides entry")?;
            let name = item.get("mod").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).context("mod_sides的每一项都需要mod")?;
            let side = item.get("side").and_then(Value::as_str).context("mod_sides的每一项都需要side")?;
            Ok((name.to_owned(), crate::upload::drafts::parse_side(side)?))
        })
        .collect()
}

async fn upload_modpack_edit(context: &Context, arguments: &Value) -> Result<Value> {
    use crate::upload::TargetChange;

    let schema = upload_edit_schema();
    let properties = &schema["properties"];
    check_edit_fields(arguments, properties, "modpack_upload_draft_manage action=edit args")?;
    let id = draft_id(arguments)?.to_owned();
    let undo = bool_arg(arguments, "undo")?;
    let update_id = arguments.get("update_modpack_id").filter(|value| !value.is_null()).map(|value| {
        value.as_str().map(str::trim).filter(|id| !id.is_empty()).context("update_modpack_id must be a non-empty string.")
    }).transpose()?;
    let target = match (update_id, bool_arg(arguments, "confirmed_new")?) {
        (Some(_), true) => bail!("Choose either update_modpack_id or confirmed_new=true."),
        (Some(id), false) => TargetChange::Update(id.to_owned()),
        (None, true) => TargetChange::New,
        (None, false) => TargetChange::Keep,
    };
    if arguments["version"].as_str().is_some_and(|version| version.trim().is_empty()) {
        bail!("版本号不能为空");
    }
    let change = crate::upload::FormChange {
        source: upload_source(arguments)?,
        name: optional_string(arguments, "name")?.map(str::to_owned),
        version: optional_string(arguments, "version")?.map(str::to_owned),
        categories: arguments.get("categories").filter(|v| !v.is_null()).map(|_| string_list(arguments, "categories")).transpose()?,
        icon_url: optional_string(arguments, "icon_url")?.map(str::to_owned),
        source_url: optional_string(arguments, "source_url")?.map(str::to_owned),
        info: optional_string(arguments, "info")?.map(str::to_owned),
    };
    let sides = edit_list(arguments, "mod_sides")?;
    let changes = edit_list(arguments, "mod_changes")?;
    let server_pack = optional_string(arguments, "server_pack_path")?.map(std::path::PathBuf::from);
    let edit_form = !change.is_empty() || !matches!(&target, TargetChange::Keep);
    let v2 = arguments.get("v2").filter(|value| !value.is_null());
    let operation_count = [edit_form, !sides.is_empty(), !changes.is_empty(), server_pack.is_some(), undo, v2.is_some()]
        .into_iter().filter(|present| *present).count();
    if operation_count != 1 {
        bail!("Choose exactly one operation per call: form fields, mod_changes, mod_sides, server_pack_path, or undo=true.");
    }
    if let Some(value) = v2 {
        let choices = serde_json::from_value(value.clone())?;
        let drafts = context.drafts.clone();
        let key = id.clone();
        tokio::task::spawn_blocking(move || drafts.with(&key, |draft| crate::upload::v2::edit(draft, choices))).await??;
        return draft_view(context, &id).await;
    }
    if undo {
        context.drafts.with(&id, |d| d.undo())?;
        return draft_view(context, &id).await;
    }
    if server_pack.as_ref().is_some_and(|p| !p.is_absolute()) {
        bail!("请提供服务端整合包的完整路径");
    }
    if !changes.is_empty() {
        let fields = &properties["mod_changes"]["items"]["properties"];
        let mut changes = changes.to_vec();
        for item in &mut changes {
            check_edit_fields(item, fields, "mod_changes entry")?;
            item.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        }
        let deps =
            if changes.iter().any(|c| c.get("jar_path").is_some() || c["op"] == "upgrade") { Some(install_deps(context).await?) } else { None };
        let drafts = context.drafts.clone();
        let key = id.clone();
        let changed = tokio::task::spawn_blocking(move || super::draft_mods::apply(&drafts, &key, &changes, deps.as_ref()))
            .await.context("修改草稿Mod失败")??;
        let mut view = draft_view(context, &id).await?;
        view["mods_changed"] = json!(changed);
        return Ok(view);
    }
    let sides = mod_sides(sides, &properties["mod_sides"]["items"]["properties"])?;
    let changed_sides = if sides.is_empty() {
        None
    } else {
        Some(context.drafts.with(&id, |draft| {
            draft.set_sides(&sides).map_err(|error| {
                let targets_embedded = draft.analysis.as_ref().and_then(|a| a["files"].as_array()).is_some_and(|files| {
                    files.iter().any(|row| row["embedded"] == true && sides.iter().any(|(name, _)| {
                        row["mod"] == name.as_str() || row["facts"]["ids"].get(name).is_some()
                    }))
                });
                if targets_embedded {
                    anyhow::anyhow!("{error:#}\n{}", super::preflight::EMBEDDED_SIDE_HINT)
                } else {
                    error
                }
            })
        })?)
    };
    if edit_form {
        let account = signed_in(context).await?;
        context.drafts.edit_form(&id, &account.api, change, target).await?;
    }
    let server_task = match server_pack {
        Some(file) => {
            let deps = install_deps(context).await?;
            Some(context.drafts.start_server_read(deps, &id, file)?)
        }
        None => None,
    };
    let mut view = draft_view(context, &id).await?;
    if let Some(count) = changed_sides {
        view["sides_changed"] = json!(count);
    }
    if let Some(task) = server_task {
        view["server_pack_task_id"] = json!(task);
    }
    Ok(view)
}

async fn upload_modpack(context: &Context, arguments: &Value) -> Result<Value> {
    let id = draft_id(arguments)?.to_owned();
    let options = crate::upload::submit::Options {
        skip_test: arguments.get("skip_test").map(|_| bool_arg(arguments, "skip_test")).transpose()?,
        install: bool_arg(arguments, "install")?,
    };
    let v2 = context.drafts.peek(&id, |draft| Ok(draft.v2.is_some()))?;
    // Use one signed-in session for both the permission check and upload dependencies.
    let kit = context.bridge.install().await?.context(NOT_SIGNED_IN)?;
    let needs = crate::upload::submit::Needs {
        api: kit.api,
        deps: tokio::task::spawn_blocking(kit.deps).await.context("准备读取整合包失败")?,
        runtime_dir: crate::play::runtime::default_dir(),
        tools: crate::paths::data_dir().join("tools"),
    };
    let started = crate::upload::submit::start(&context.drafts, &id, needs, options).await?;
    let (result, task) = match started {
        crate::upload::submit::Started::Task(task) => ("started", task),
        crate::upload::submit::Started::Running(task) => ("already_running", task),
    };
    Ok(json!({"result":result, "task_id":task, "source":if v2 {"v2"} else {"v1"}}))
}

async fn upload_modpack_test(context: &Context, arguments: &Value) -> Result<Value> {
    let id = draft_id(arguments)?.to_owned();
    if context.drafts.peek(&id, |d| Ok(d.v2.is_some()))? {
        anyhow::ensure!(optional_string(arguments, "target")?.is_none_or(|t| t == "singleplayer")
            && !bool_arg(arguments, "reuse_server")? && arguments.get("diagnostics").is_none(), "V2仅支持单人世界测试");
        if context.drafts.peek(&id, |d| Ok(d.analysis.is_none()))? {
            let task = context.drafts.start_analysis(install_deps(context).await?, &id)?;
            return Ok(json!({"result":"preflight","draft_id":id,"task_id":task}));
        }
        let account = signed_in(context).await?;
        let kit = context.bridge.room().await?.context(NOT_SIGNED_IN)?;
        let window = kit.window;
        let room = tokio::task::spawn_blocking(kit.deps).await.context("准备单人世界测试失败")?;
        let needs = crate::upload::tester::Needs { room, window, reuse_server:false, record_exceptions:false, reviewed_revision:None };
        let task = context.drafts.start_singleplayer(&id, needs, account.api)?;
        return Ok(json!({"result":"started","task_id":task,"target":"singleplayer"}));
    }
    let target = match arguments.get("target").filter(|v| !v.is_null()) {
        None => crate::upload::testrun::Target::Join,
        Some(_) => crate::upload::testrun::Target::parse(string_arg(arguments, "target")?)?,
    };
    let record_exceptions = match arguments.get("diagnostics") {
        None => false,
        Some(mode) if mode == "exceptions" && target == crate::upload::testrun::Target::Join => true,
        _ => bail!("Use diagnostics=exceptions only for a join test, or omit diagnostics."),
    };
    let reviewed = bool_arg(arguments, "reviewed_risks")?;
    let scan = context.drafts.with(&id, |d| {
        Ok(d.analysis.as_ref().map(|r| {
            let risks = r["issues"].as_array().into_iter().flatten().filter(|v| v["severity"] == "high").take(8).collect::<Vec<_>>();
            json!({"summary":r["summary"],"risks":risks,"revision":d.revision})
        }))
    })?;
    let Some(scan) = scan else {
        let task = context.drafts.start_analysis(install_deps(context).await?, &id)?;
        return Ok(json!({"result":"preflight","draft_id":id,"task_id":task}));
    };
    if !reviewed && scan["summary"]["high"].as_u64().unwrap_or_default() > 0 {
        return Ok(json!({"result":"review","draft_id":id,"summary":scan["summary"],"issues":scan["risks"]}));
    }
    let task = start_test_with_options(context, id, target, bool_arg(arguments, "reuse_server")?, record_exceptions, scan["revision"].as_u64()).await?;
    Ok(json!({"result": "started", "task_id": task, "target": target.name(), "record_exceptions":record_exceptions}))
}

pub(crate) async fn start_draft_test(context: &Context, id: String, target: crate::upload::testrun::Target) -> Result<String> {
    start_test_with_options(context, id, target, false, false, None).await
}

async fn start_test_with_options(
    context: &Context,
    id: String,
    target: crate::upload::testrun::Target,
    reuse_server: bool,
    record_exceptions: bool,
    reviewed_revision: Option<u64>,
) -> Result<String> {
    // The draft is checked before asking the UI thread for the deps.
    context.drafts.with(&id, |_| Ok(()))?;
    let kit = context.bridge.room().await?.context(NOT_SIGNED_IN)?;
    let window = kit.window;
    let room = tokio::task::spawn_blocking(kit.deps).await.context("准备整合包测试失败")?;
    let drafts = context.drafts.clone();
    let needs = crate::upload::tester::Needs { room, window, reuse_server, record_exceptions, reviewed_revision };
    tokio::task::spawn_blocking(move || drafts.start_test(&id, target, needs)).await.context("开始整合包测试失败")?
}

fn upload_modpack_discard(context: &Context, arguments: &Value) -> Result<Value> {
    let dropped = context.drafts.discard(draft_id(arguments)?)?;
    cancel_dropped(context, dropped);
    Ok(json!({"result": "discarded"}))
}

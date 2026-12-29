//! Launcher MCP results use short English text. Keep identifiers and continuation
//! arguments explicit, use tables for repeated rows and YAML for nested evidence.
//! Logs, command output and file contents retain their original text.
mod catalog;

use catalog::{mod_dependency, mod_get, mod_search};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write as _;

/// Which mods `modpack_upload_draft_query action=get` lists (`mods` argument); none by default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModFilter {
    All,
    Side(&'static str),
    MissingJar,
    Review,
}

impl ModFilter {
    pub const NAMES: [&'static str; 7] = ["all", "client", "server", "both", "unknown", "missing_jar", "review"];

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "all" => Self::All,
            "client" => Self::Side("client"),
            "server" => Self::Side("server"),
            "both" => Self::Side("both"),
            "unknown" => Self::Side("unknown"),
            "missing_jar" => Self::MissingJar,
            "review" => Self::Review,
            _ => return None,
        })
    }

    pub(super) fn keeps(self, m: &Value) -> bool {
        match self {
            Self::All => true,
            Self::Side(side) => m["side"] == side,
            Self::MissingJar => m["jar"].is_null(),
            Self::Review => m["side_evidence"]["review"] == true,
        }
    }

    /// `3 mods with side client`; `No mods with side client` for none.
    fn describe(self, count: usize) -> String {
        let mods = if count == 0 { "No mods".to_owned() } else { plural(count, "mod", "mods") };
        match self {
            Self::All => mods,
            Self::Side(side) => format!("{mods} with side {side}"),
            Self::MissingJar => format!("{mods} with no downloaded jar"),
            Self::Review => format!("{mods} for side review"),
        }
    }
}

/// The text of a successful tool result. `arguments` are the call's, already checked.
pub fn render(tool: &str, arguments: &Value, value: &Value) -> String {
    let text = match tool {
        "launcher_status_get" => status(value),
        "modpack_search" | "modpack_version_list" => super::modpack_query::render(tool, value),
        "modpack_archive_preview_import" | "modpack_archive_preview_export" | "modpack_archive_import" | "modpack_archive_export" =>
            super::modpack_archive::render(value),
        "modpack_install" | "modpack_play" => super::modpack_play::render(tool, value),
        "host_creation_options_get" | "host_create" => super::host_creation::render(tool, value),
        "player_get" | "host_member_list" | "host_member_add" | "host_member_remove" | "host_rename"
        | "host_set_public" | "host_sync_chunk_list" | "host_sync_chunk_remove" => super::host_members::render(tool, value),
        "host_list" | "host_get" => super::hosts::render(tool, value),
        "host_play" => entered(value),
        "host_modpack_install" => install(value),
        "modpack_installed_list" => modpacks(value),
        "task_list" => tasks(value),
        "task_get" => task(value),
        "task_cancel" => format!("Cancelling task {}.", s(&value["task_id"])),
        "game_log_get" => game_log(value),
        "game_stop" => stopped(value),
        "game_restart" => restarted(value),
        "game_tool_list" => game_tools(value),
        "modpack_uploadable_list" => my_modpacks(value),
        "draft_refresh" | "modpack_upload_draft_analyze" => super::preflight::describe(value),
        "modpack_upload_draft_list" => {
            let mut out = format!("Upload drafts: {}", list(&value["drafts"]).len());
            table(&mut out, &value["drafts"], &["draft_id", "source", "name", "version", "status", "test", "published", "analysis"]);
            out
        }
        "mod_search" => mod_search(value),
        "mod_get" => mod_get(value),
        "mod_dependency_resolve" => mod_dependency(value),
        "mod_file_inspect" | "bytecode_inspect" => return super::inspect::render(value),
        "pixel_project_manage" | "pixel_canvas_edit" | "pixel_image_inspect" => s(&value["text"]).to_owned(),
        "modpack_edit" if value["updated"]["action"] == "yank" => format!("modpack_id={} 已撤回{}个修订", s(&value["modpack_id"]), value["result"]),
        "modpack_edit" => format!("updated modpack_id={}\n{}", s(&value["modpack_id"]), yaml(&value["updated"])),
        "modpack_upload_draft_create" => checked(value),
        "modpack_upload_draft_get" => draft(value, arguments["mods"].as_str().and_then(ModFilter::parse)),
        "modpack_upload_draft_exec" => return command_output(value),
        "modpack_upload_test_diagnose" if value["target"] == "singleplayer" => yaml(value),
        "modpack_upload_test_diagnose" => {
            let mut out = String::new();
            catalog::fields(&mut out, value, &["draft_id", "task_id", "target", "status"]);
            let _ = write!(out, "\n{}", s(&value["diagnostic"]));
            test_feedback_lines(&mut out, value, "");
            out
        }
        "modpack_upload_draft_edit" => edited(value),
        "modpack_upload_draft_test" => test_started(value),
        "modpack_upload_draft_submit" => upload_started(value),
        "modpack_upload_draft_discard" => "discarded".into(),
        "modpack_version_mod_list" => version_mods(value),
        "modpack_version_mod_add" => format!(
            "Adding the mods of {} to {}, task_id={}.\nNext: follow it with task_get; its done message names the added mods and the jars left out, with the reason. Then check the sides with modpack_query action=version_mod_list.",
            plural(value["jars"].as_u64().unwrap_or(0) as usize, "jar", "jars"), version_label(value), s(&value["task_id"])
        ),
        "modpack_version_mod_edit" => format!("Changed {} of {}: {}.", plural(list(&value["changed"]).len(), "mod", "mods"), version_label(value), joined(&value["changed"], ", ")),
        "modpack_version_mod_delete" => format!("Deleted {} from {}: {}.", plural(list(&value["deleted"]).len(), "mod", "mods"), version_label(value), joined(&value["deleted"], ", ")),
        "modpack_version_delete" => format!("Deleted {}.", version_label(value)),
        "modpack_version_rebuild" => format!(
            "Rebuilding {}; its mods cannot change until the build is done.\nNext: poll modpack_query action=version_mod_list until the status is OK (FAIL means the build failed).",
            version_label(value)
        ),
        _ => format!("No result description is registered for {tool}."),
    };
    text.trim_end().to_owned()
}

/// YAML for nested evidence. A JSON flow value is also valid YAML on serializer failure.
pub(super) fn yaml(value: &Value) -> String {
    match serde_norway::to_string(value) {
        Ok(text) => text.trim_end_matches('\n').to_owned(),
        Err(error) => {
            tracing::warn!(%error, "Cannot format MCP evidence as block YAML");
            value.to_string()
        }
    }
}

/// A table row always occupies one line. Quote fields with ambiguous boundaries,
/// including literal "-" (reserved for absent values).
fn cell(text: &str) -> String {
    if text.is_empty() || text == "-" || text.trim() != text
        || text.contains(['|', '"', '\\', '\u{2028}', '\u{2029}', '\u{85}']) || text.chars().any(char::is_control)
    {
        return Value::String(text.to_owned()).to_string().replace('|', "\\u007c")
            .replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029").replace('\u{85}', "\\u0085");
    }
    text.to_owned()
}

fn field(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(text) => cell(text),
        Value::Array(items) if items.iter().all(|v| v.as_str().is_some_and(|s| !s.contains(','))) =>
            items.iter().map(field).collect::<Vec<_>>().join(","),
        _ => value.to_string().replace('|', "\\u007c"),
    }
}

pub(super) fn table(out: &mut String, rows: &Value, columns: &[&str]) {
    let Some(rows) = rows.as_array().filter(|rows| !rows.is_empty()) else { return };
    let keys: Vec<_> = columns.iter().copied().filter(|&key| rows.iter().any(|r| {
        !r[key].is_null() && !r[key].as_array().is_some_and(Vec::is_empty)
    })).collect();
    let headings: Vec<_> = keys.iter().map(|&key| if key == "id" { "file_id" } else { key }).collect();
    let _ = write!(out, "\n{}", headings.join(" | "));
    for row in rows {
        let line = keys.iter().map(|&k| field(&row[k])).collect::<Vec<_>>().join(" | ");
        let _ = write!(out, "\n{line}");
    }
}

/// A string field, empty when missing.
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A field's text when it says something: a non-blank string or a number.
fn present(v: &Value) -> Option<String> {
    match v {
        Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn list(v: &Value) -> Vec<&Value> {
    v.as_array().map(|a| a.iter().collect()).unwrap_or_default()
}

fn joined(v: &Value, separator: &str) -> String {
    list(v).iter().filter_map(|x| present(x)).collect::<Vec<_>>().join(separator)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The latest task state, including the cause of failure.
fn task_line(t: &Value) -> String {
    let mut line = format!("task_id={} \"{}\" {}", s(&t["id"]), english(s(&t["title"])), s(&t["status"]));
    if let Some(percent) = t["progress_percent"].as_u64().filter(|_| t["status"] == "running") {
        let _ = write!(line, " {percent}%");
    }
    let message = if t["transfer"].is_null() { present(&t["message"]) } else { None };
    if let Some(detail) = present(&t["error"]).or(message) {
        let _ = write!(line, ": {}", english(&detail));
    }
    line
}

fn game_line(g: &Value) -> String {
    let mut line = format!("session={} \"{}\" {}, game tools {}", s(&g["session"]), s(&g["title"]), s(&g["state"]), s(&g["game_tools"]));
    if let Some(state) = g["game_state"].as_str() {
        let _ = write!(line, ", {state}");
    }
    let dm = &g["dm"];
    if let Some(error) = dm["error"].as_str() {
        let _ = write!(line, ", DM query failed ({error})");
    } else if dm["hosting"] == true || dm["dmSessionId"].is_string() {
        let _ = write!(line, ", DM host={} state={} writer={}", s(&dm["hostId"]), s(&dm["state"]), s(&dm["writer"]));
        if let Some(sequence) = dm["confirmed"]["sequence"].as_u64() {
            let _ = write!(line, " confirmed={sequence}");
        }
        if let Some(reason) = dm["failure"].as_str() {
            let _ = write!(line, " failure={reason}");
        }
    }
    if let Some(phase) = g["shutdown"]["phase"].as_str() {
        let _ = write!(line, ", shutdown={phase} sync={}", s(&g["shutdown"]["sync"]));
    }
    line
}

fn status(v: &Value) -> String {
    let mut out = match present(&v["player"]).filter(|_| v["signed_in"] == true) {
        Some(player) => format!("Signed in as {player}. Launcher {}.", s(&v["launcher_version"])),
        None => format!("Not signed in. mod_catalog_query action=search, mod_catalog_query action=get and mod_catalog_query action=resolve_dependencies work without a draft. Ask for sign-in only when required. Launcher {}.", s(&v["launcher_version"])),
    };
    let (games, tasks) = (list(&v["games"]), list(&v["active_tasks"]));
    if games.is_empty() && tasks.is_empty() {
        out.push_str(" No running games or active tasks.");
        return out;
    }
    if !games.is_empty() {
        out.push_str("\nGames:");
        games.iter().for_each(|g| { let _ = write!(out, "\n  {}", game_line(g)); });
    }
    if !tasks.is_empty() {
        out.push_str("\nActive tasks:");
        tasks.iter().for_each(|t| { let _ = write!(out, "\n  {}", task_line(t)); });
    }
    out
}

fn entered(v: &Value) -> String {
    match s(&v["result"]) {
        "started" => format!(
            "The game is starting, session={}; it can take minutes.\nNext: follow it with launcher_status_get or game_log_get; game_tool_list works once game tools are available.",
            s(&v["session"])
        ),
        "duplicate" => "This modpack is already running. Starting it again can make the two games clash over saves, configs, logs or the mod cache.\nNext: only if the player agrees, call host_play again with allow_duplicate=true.".into(),
        "need_install" => {
            let size = present(&v["size"]).map(|size| format!(" ({size})")).unwrap_or_default();
            format!(
                "The modpack {} {} is not on this computer{size}.\nNext: ask the player, call host_modpack_install, then host_play once its task is done.",
                s(&v["modpack"]), s(&v["modpack_version"])
            )
        }
        "installing" => format!("The modpack is downloading, task_id={}.\nNext: call host_play once the task is done.", s(&v["task_id"])),
        "java_missing" => "Java 25 setup failed. Check the download task and retry play in the launcher.".into(),
        _ => "The launcher returned an unknown play outcome. Check launcher_status_get.".into(),
    }
}

fn install(v: &Value) -> String {
    match s(&v["result"]) {
        "installed" => "The modpack is installed.\nNext: call host_play.".into(),
        "installing" => format!("The modpack is downloading, task_id={}.", s(&v["task_id"])),
        _ => format!(
            "Installing the modpack {} {}, task_id={}.\nNext: follow it with task_get, then call host_play.",
            s(&v["modpack"]), s(&v["modpack_version"]), s(&v["task_id"])
        ),
    }
}

fn modpacks(v: &Value) -> String {
    let packs = list(&v["modpacks"]);
    let mut out = if packs.is_empty() {
        "No modpacks on this computer.".to_owned()
    } else {
        format!("{} on this computer:", plural(packs.len(), "modpack", "modpacks"))
    };
    for p in packs {
        let _ = write!(out, "\n  Modpack {} is {} {}, from {}.", s(&p["id"]), s(&p["name"]), s(&p["version"]), s(&p["kind"]));
    }
    if let Some(error) = present(&v["error"]) {
        let _ = write!(out, "\nSome modpacks could not be read: {}", english(&error));
    }
    out
}

fn tasks(v: &Value) -> String {
    let tasks = list(&v["tasks"]);
    if tasks.is_empty() {
        return "No tasks.".into();
    }
    let mut out = format!("{}:", plural(tasks.len(), "task", "tasks"));
    tasks.iter().for_each(|t| { let _ = write!(out, "\n  {}", task_line(t)); });
    out
}

fn task(v: &Value) -> String {
    let mut out = task_line(v);
    catalog::fields(&mut out, v, &["draft_id", "event_id", "can_cancel"]);
    if v["publication"].is_object() {
        let _ = write!(out, "\nPublication {}", v["publication"]);
    }
    for warning in list(&v["warnings"]) {
        let _ = write!(out, "\n{}", s(warning));
    }
    for step in list(&v["steps"]) {
        let _ = write!(out, "\n  {} {}", s(&step["status"]), english(s(&step["title"])));
        if let Some(detail) = present(&step["detail"]) {
            let _ = write!(out, ": {}", english(&detail));
        }
    }
    for event in list(&v["events"]) {
        let _ = write!(out, "\n{}", s(event));
    }
    if v["transfer"].is_object() {
        let t = &v["transfer"];
        let _ = write!(out, "\nThe server has received {} of {}. The recent rate is {}, averaging {} this run. Last confirmation {}s ago. Retries so far {}.",
            size(t["completed"].as_u64().unwrap_or_default()), size(t["total"].as_u64().unwrap_or_default()),
            crate::upload::publish::human_speed(t["speed"].as_f64().unwrap_or_default()),
            crate::upload::publish::human_speed(t["average"].as_f64().unwrap_or_default()), t["idle"], t["retries"]);
        if let Some(seconds) = t["eta"].as_u64().filter(|n| *n>0) {
            let _ = write!(out, " About {seconds}s remaining.");
        }
    }
    if v["next_action"].is_object() {
        test_feedback_lines(&mut out, v, "");
    } else if let Some(cursor) = v["event_id"].as_u64() && matches!(s(&v["status"]), "queued" | "running") {
        let _ = write!(out, "\nCall task_get again with id={} and after_event={cursor}.", s(&v["id"]));
    }
    out
}

fn game_log(v: &Value) -> String {
    let lines = list(&v["lines"]);
    let total = v["total_lines"].as_u64().unwrap_or(0);
    let head = format!("Game session={} \"{}\" {}", s(&v["session"]), s(&v["title"]), s(&v["state"]));
    if lines.is_empty() {
        return format!("{head}, no log lines yet.");
    }
    let mut out = format!("{head}, {total} log lines; the last {}:", lines.len());
    lines.iter().for_each(|line| { let _ = write!(out, "\n{}", s(line)); });
    out
}

fn stopped(v: &Value) -> String {
    if v["force"] == true { format!("Force-stopped game {}.", s(&v["session"])) } else { format!("Stopped game {}.", s(&v["session"])) }
}

fn restarted(v: &Value) -> String {
    format!(
        "The game is restarting as session={} (was {}); it can take minutes.\nNext: use session={} from now on.",
        s(&v["session"]), s(&v["previous_session"]), s(&v["session"])
    )
}

fn game_tools(v: &Value) -> String {
    let tools = list(&v["tools"]);
    let head = format!("game session={} \"{}\"", s(&v["session"]), s(&v["title"]));
    if tools.is_empty() {
        return format!("No tools in {head}.");
    }
    let mut out = format!("{} in {head}:", plural(tools.len(), "tool", "tools"));
    for tool in tools {
        let description = s(&tool["description"]).trim().replace('\n', "\n  ");
        let _ = write!(out, "\n- {}: {description}", s(&tool["name"]));
        if let Some(schema) = tool.get("inputSchema").filter(|schema| !schema.is_null()) {
            describe_arguments(&mut out, schema);
        }
    }
    out.push_str("\nNext: call one with game_tool_call, tool = its name, arguments as given.");
    out
}

fn my_modpacks(v: &Value) -> String {
    let packs = list(&v["modpacks"]);
    if packs.is_empty() && list(&v["missing"]).is_empty() {
        return "No uploadable modpacks in the selected results.".into();
    }
    let mut out = format!("{} can take a new version:", plural(packs.len(), "modpack", "modpacks"));
    if let Some(next) = present(&v["next_v2"]) {
        let _ = write!(out, "\nMore V2 packs: source=v2 before={next}");
    }
    for error in list(&v["missing"]) {
        let _ = write!(out, "\nIncomplete list: {}", s(error));
    }
    for p in packs {
        let _ = write!(out, "\n  modpack_id={} {}", s(&p["id"]), s(&p["name"]));
        if p["source"] == "v2" {
            let _ = write!(out, " V2 can_contribute={} can_manage={} version_id={} rev_id={}",
                p["can_contribute"], p["can_manage"], s(&p["version_id"]), p["rev_id"]);
        }
        let categories = joined(&p["categories"], ", ");
        if !categories.is_empty() {
            let _ = write!(out, "; categories {categories}");
        }
        let versions = joined(&p["versions"], ", ");
        if !versions.is_empty() {
            let _ = write!(out, "; versions {versions} (newest first)");
        }
    }
    out
}

/// `version 1.0.1 of 星门归途 (modpack_id=…)`.
fn version_label(v: &Value) -> String {
    format!("version {} of {} (modpack_id={})", s(&v["version"]), s(&v["modpack"]), s(&v["modpack_id"]))
}

fn version_mods(v: &Value) -> String {
    let mut out = format!("{}: status {}, {}", capitalized(&version_label(v)), s(&v["status"]), plural(v["total"].as_u64().unwrap_or(0) as usize, "mod", "mods"));
    match (v["can_manage"] == true, s(&v["status"])) {
        (false, _) => out.push_str("; the player can view it but not change it (only its uploader, the modpack's author and davickk can)."),
        (true, "OK") => out.push_str("; the player can change it."),
        (true, "WAIT" | "BUILDING") => out.push_str("; it is being built, so its mods cannot change until the status is OK."),
        (true, _) => out.push_str("; its build failed, so rebuild it (modpack_release_manage action=rebuild) before changing its mods."),
    }
    let c = &v["counts"];
    let _ = write!(out, "\nMods: both {}, client {}, server {}, unknown {}", c["both"], c["client"], c["server"], c["unknown"]);
    let rows = list(&v["mods"]);
    let mut which = Vec::new();
    if let Some(side) = present(&v["filter"]["side"]) {
        which.push(format!("with side {side}"));
    }
    if let Some(query) = present(&v["filter"]["query"]) {
        which.push(format!("matching \"{query}\""));
    }
    let which = if which.is_empty() { String::new() } else { format!(" {}", which.join(" ")) };
    if rows.is_empty() {
        let _ = write!(out, "\nNo mods{which}.");
        return out;
    }
    let _ = write!(out, "\n{}{which}:", plural(rows.len(), "mod", "mods"));
    for m in rows {
        let _ = write!(out, "\n  {} runs on {} ({} project_id={}, file_id={}).", s(&m["name"]), s(&m["side"]), s(&m["platform"]), s(&m["project_id"]), s(&m["file_id"]));
    }
    out
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// The upload flow, told once on draft creation.
const UPLOAD_FLOW: &str = "Steps: let the automatic downloads and preflight finish. Review modpack_upload_draft_query action=analyze, including loading_configs candidates and related mods, before modpack_upload_draft_manage action=test. Use modpack_upload_draft_manage action=edit to change the target or form in this draft. Retest after content or side changes. Use modpack_upload_draft_submit once the player approves the target, version, form and mod sides.";

fn draft_state(v: &Value) -> String {
    let status = &v["status"];
    if status == "ready" {
        return "ready".into();
    }
    if let Some(reading) = status.get("reading") {
        let what = if reading["what"] == "server_pack" { "server pack" } else { "modpack" };
        return format!("reading the {what} (task_id={})", s(&reading["task_id"]));
    }
    format!("reading failed: {}", s(&status["failed"]))
}

fn form_line(form: &Value) -> String {
    let field = |label: &str, value: String| format!("{label} {}", if value.is_empty() { "(empty)".to_owned() } else { value });
    [
        field("name", s(&form["name"]).to_owned()),
        field("version", s(&form["version"]).to_owned()),
        field("categories", joined(&form["categories"], ", ")),
        field("info", s(&form["info"]).to_owned()),
        field("icon", s(&form["icon_url"]).to_owned()),
        field("source", s(&form["source_url"]).to_owned()),
    ]
    .join("; ")
}

fn problems_and_check(out: &mut String, v: &Value) {
    let problems = list(&v["problems"]);
    if problems.is_empty() {
        out.push_str("\nForm problems: none");
    } else {
        out.push_str("\nForm problems:");
        problems.iter().for_each(|p| { let _ = write!(out, "\n  - {}", s(p)); });
    }
    let check = match &v["preflight"] {
        Value::String(state) if state == "passed" => "passed".to_owned(),
        Value::String(_) => "not_run".to_owned(),
        other => format!("failed: {}", s(&other["failed"])),
    };
    let _ = write!(out, "\nServer check: {check}");
}

fn mod_counts(v: &Value) -> Option<String> {
    let mods = v["mods"].as_array()?;
    let count = |side: &str| mods.iter().filter(|m| m["side"] == side).count();
    let locked = mods.iter().filter(|m| m["side_locked"] == true).count();
    let mut line = format!(
        "Mods: {}; both {}, client {}, server {}, unknown {}; {} missing",
        mods.len(), count("both"), count("client"), count("server"), count("unknown"),
        plural(v["jars_missing"].as_u64().unwrap_or(0) as usize, "jar", "jars")
    );
    if locked > 0 {
        let _ = write!(line, "; {} locked by the mod files", plural(locked, "side", "sides"));
    }
    if mods.iter().any(|m| m["side_evidence"].is_object()) {
        let used = |source: &str| mods.iter().filter(|m| m["side_evidence"]["source"] == source).count();
        let review = mods.iter().filter(|m| ModFilter::Review.keeps(m)).count();
        let conflicts = mods.iter().filter(|m| ModFilter::Review.keeps(m) && m["side_evidence"]["conflict"] == true).count();
        let _ = write!(line, "\nSide reuse from exact files: local {}, Master {}. Review {review} including {conflicts} conflicts.",
            used("local"), used("master"));
    }
    Some(line)
}

fn test_feedback_lines(out: &mut String, v: &Value, indent: &str) {
    if let Some(attempts) = v["join_attempts"].as_u64() {
        let _ = write!(
            out,
            "\n{indent}Join attempts {attempts}, stage {}, JFR {}.",
            s(&v["stage"]),
            s(&v["jfr_status"])
        );
    }
    let repeat = &v["repeated_failure"];
    if let Some(count) = repeat["count"].as_u64().filter(|n| *n >= 2) {
        let _ = write!(
            out,
            "\n{indent}Same evidence in {count} consecutive failed join tests through attempt {} at {}. {}",
            repeat["last_attempt"], s(&repeat["stage"]), s(&repeat["evidence"])
        );
    }
    if let Some(action) = v.get("next_action").filter(|a| a.is_object()) {
        let _ = write!(out, "\n{indent}next_action:");
        for line in yaml(action).lines() {
            let _ = write!(out, "\n{indent}  {line}");
        }
    }
}

/// The tests; with `console`, also the last lines of the ones that did not pass.
fn tests_lines(out: &mut String, tests: &Value, console: bool) {
    out.push_str("\nTests:");
    let mut logs = Vec::new();
    for (key, label) in [("join", "join test"), ("server", "server test")] {
        let t = &tests[key];
        let status = s(&t["status"]);
        let _ = write!(out, "\n  {label} {status}");
        if let Some(task) = present(&t["task_id"]) {
            let _ = write!(out, " task_id={task}");
        }
        match status {
            "passed" => {
                if let Some(seconds) = present(&t["pass_seconds"]) {
                    let _ = write!(out, " ({seconds} s)");
                }
            }
            "running" => {
                if let Some(stage) = present(&t["stage"]) {
                    let _ = write!(out, ", stage {stage}");
                }
            }
            "failed" | "stopped" => {
                if let Some(stage) = present(&t["stage"]) {
                    let _ = write!(out, " at stage {stage}");
                }
                if let Some(error) = present(&t["error"]) {
                    let _ = write!(out, ": {}", english(&error));
                }
                if console && !list(&t["last_lines"]).is_empty() {
                    logs.push((label, list(&t["last_lines"])));
                }
            }
            _ => {}
        }
        if matches!(status, "failed" | "stopped") {
            for file in list(&t["files"]) {
                let _ = write!(out, "\n    log: {}", s(file));
            }
        }
        if let Some(text) = present(&t["diagnostic"]) {
            let _ = write!(out, "\n    {text}");
        }
        if key == "join" {
            test_feedback_lines(out, t, "    ");
        }
        if key == "server" && status == "not_run" {
            out.push_str(" (optional, the join test covers it)");
        }
    }
    for (label, lines) in logs {
        let _ = write!(out, "\nLast {} of the {label}:", plural(lines.len(), "line", "lines"));
        lines.iter().for_each(|line| { let _ = write!(out, "\n{}", s(line)); });
    }
}

fn upload_target(out: &mut String, v: &Value) {
    let target = &v["upload_as"];
    if target == "new_modpack" {
        out.push_str("\nUpload as: a new modpack (V1)");
        if !list(&v["problems"]).is_empty() {
            out.push_str("\nFor categories, intro and icon requirements use modpack_upload_draft_manage action=help topic=edit.form.");
        }
    } else if let Some(target) = target.get("new_version_of") {
        let _ = write!(out, "\nUpload as: a new version of {} (modpack_id={}) (V1)", s(&target["name"]), s(&target["id"]));
    }
}

/// The draft without its mod rows, as shown by default when polling.
fn draft_summary(out: &mut String, v: &Value) {
    if v["source"] == "v2" {
        let _ = write!(out, "\nModpack V2 {} {}\n{}", s(&v["form"]["name"]), s(&v["form"]["version"]),
            serde_norway::to_string(&v["v2"]).expect("V2 draft"));
        let _ = write!(out, "\nForm: {}", form_line(&v["form"]));
        problems_and_check(out, v);
        if let Some(mods) = v["mods"].as_array() {
            let _ = write!(out, "\n{} mods for singleplayer and DM, {} missing", mods.len(), v["jars_missing"]);
        }
        if let Some(notice) = present(&v["notice"]) {
            let _ = write!(out, "\n{notice}");
        }
        let test = &v["tests"]["singleplayer"];
        let _ = write!(out, "\nSingleplayer {}", s(&test["status"]));
        catalog::fields(out, test, &["task_id", "stage", "error"]);
        if matches!(s(&test["status"]), "failed" | "stopped") {
            out.push_str("\nRead modpack_upload_draft_query action=diagnose target=client for the log tail.");
        }
        return;
    }
    upload_target(out, v);
    catalog::fields(out, v, &["undo_available"]);
    let pack = &v["pack"];
    let _ = write!(
        out,
        "\nPack: {} export {} {}, Minecraft {} {}, at {}",
        s(&pack["format"]), s(&pack["name"]), s(&pack["version"]), s(&pack["minecraft"]), s(&pack["loader"]), s(&pack["path"])
    );
    let _ = write!(out, "\nForm: {}", form_line(&v["form"]));
    problems_and_check(out, v);
    if let Some(notice) = present(&v["notice"]) {
        let _ = write!(out, "\nNotice: {notice}");
    }
    if let Some(counts) = mod_counts(v) {
        let _ = write!(out, "\n{counts}");
        let extras = v["extras"].as_u64().unwrap_or(0);
        let server = present(&v["server_pack"]).unwrap_or_else(|| "none".into());
        let _ = write!(out, "\nResource and shader packs: {extras}; server pack: {server}");
        let warnings = list(&v["warnings"]);
        if !warnings.is_empty() {
            out.push_str("\nWarnings:");
            warnings.iter().for_each(|w| { let _ = write!(out, "\n  - {}", s(w)); });
        }
    }
    if v["publication"].is_object() {
        let _ = write!(out, "\nPublication {}", v["publication"]);
    } else if let Some(id) = present(&v["published"]) {
        if id == "pending" {
            out.push_str("\nPublication pending confirmation. Retry checks the plaza before local installation. No second upload.");
        } else {
            let _ = write!(out, "\nPublished {id}. Retry submission to resume installation only.");
        }
    }
    let scan = &v["analysis"];
    if scan.is_object() {
        let _ = write!(
            out,
            "\nPreflight: {} jars, {} cached, {} high-risk findings, {} incomplete. See modpack_upload_draft_query action=analyze.",
            scan["scanned"], scan["cached"], scan["high"], scan["partial"]
        );
        for risk in list(&v["risks"]) {
            let _ = write!(out, "\n  {} [{}] {}: {}", s(&risk["severity"]), s(&risk["check"]), s(&risk["mod"]), s(&risk["detail"]));
        }
    }
    tests_lines(out, &v["tests"], true);
    content_hint(out, v);
}

/// What the join test cannot see: a client-only mod that brings blocks or items.
fn content_hint(out: &mut String, v: &Value) {
    let mods = list(&v["mods"]);
    let names: Vec<String> = mod_names(&mods).into_iter().zip(&mods).filter(|(_, m)| m["client_with_content"] == true).map(|(name, _)| cell(&name)).collect();
    if !names.is_empty() {
        let _ = write!(
            out,
            "\nMarked client, but with block drops or recipes in the jar, so possibly needed on the server too (the join test cannot tell): {}. Look at registration guards and server scripts before deciding whether both sides need them.",
            names.join(", ")
        );
    }
}

/// How the agent names a mod: its slug when no other mod has it, else the full id. Both work in
/// `modpack_upload_draft_manage action=edit`.
fn mod_names(mods: &[&Value]) -> Vec<String> {
    let mut slugs: HashMap<String, usize> = HashMap::new();
    for m in mods {
        *slugs.entry(s(&m["slug"]).to_lowercase()).or_default() += 1;
    }
    mods.iter()
        .map(|m| {
            let slug = s(&m["slug"]);
            if !slug.is_empty() && slugs[&slug.to_lowercase()] == 1 { slug.to_owned() } else { s(&m["id"]).to_owned() }
        })
        .collect()
}

fn mod_rows(out: &mut String, v: &Value, filter: ModFilter) {
    let Some(all) = v["mods"].as_array() else {
        out.push_str("\nThe mod rows come once the pack is read.");
        return;
    };
    let all: Vec<&Value> = all.iter().collect();
    let rows: Vec<&Value> = if let Some(ids) = v["indices"].as_array() {
        let _ = write!(out, "\nMatched {} mods, offset {}.", v["matched"], v["offset"]);
        ids.iter()
            .filter_map(|i| {
                let i = i.as_u64()? as usize;
                all.get(i).copied()
            })
            .collect()
    } else {
        all.into_iter().filter(|m| filter.keeps(m)).collect()
    };
    if rows.is_empty() {
        let _ = write!(out, "\n{}.", filter.describe(0));
        return;
    }
    let next = v["offset"].as_u64().unwrap_or_default() + rows.len() as u64;
    if v["matched"].as_u64().is_some_and(|total| total > next) {
        let _ = write!(out, " Repeat with offset={next}.");
    }
    // Jars sit in the launcher's cache; the folder is given once when they share it.
    let jars: Vec<&str> = rows.iter().filter_map(|m| m["jar"].as_str()).collect();
    let parents: Vec<Option<&std::path::Path>> =
        jars.iter().map(|jar| std::path::Path::new(jar).parent().filter(|p| !p.as_os_str().is_empty())).collect();
    let folder = parents.first().copied().flatten().filter(|first| parents.iter().all(|p| *p == Some(*first)));
    let _ = write!(out, "\n{}", filter.describe(rows.len()));
    if let Some(folder) = folder {
        let _ = write!(out, "; the jars are in {}", cell(&folder.display().to_string()));
    }
    let v2 = v["source"] == "v2";
    if v2 {
        out.push_str("\nid | slug | mod_id | version | jar | file_in_pack");
    } else {
        out.push_str(":\nid | slug | side | mod_id | version | jar | evidence (votes=client/server/both)");
    }
    for m in rows {
        let jar = match m["jar"].as_str() {
            None => "not downloaded".to_owned(),
            Some(jar) if folder.is_some() => std::path::Path::new(jar).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| jar.to_owned()),
            Some(jar) => jar.to_owned(),
        };
        if v2 {
            let _ = write!(out, "\n{} | {} | {} | {} | {} | {}", field(&m["id"]), field(&m["slug"]),
                field(&m["mod_id"]), field(&m["mod_version"]), cell(&jar), field(&m["file_in_pack"]));
            continue;
        }
        let mut notes = Vec::new();
        for flag in ["side_locked", "client_only_override", "client_with_content"] {
            if m[flag] == true {
                notes.push(flag.to_owned());
            }
        }
        let evidence = &m["side_evidence"];
        if let Some(source) = evidence["source"].as_str() {
            notes.push(format!("source={source}"));
        }
        for flag in ["review", "conflict"] {
            if evidence[flag] == true {
                notes.push(flag.to_owned());
            }
        }
        for level in ["local", "file", "project", "slug"] {
            let votes = &evidence[level];
            if votes.is_object() {
                notes.push(format!("{level}={}/{}/{}", votes["client"], votes["server"], votes["both"]));
            }
        }
        if let Some(file) = present(&m["file_in_pack"]) {
            notes.push(format!("in_pack={file}"));
        }
        let _ = write!(out, "\n{} | {} | {} | {} | {} | {} | {}", field(&m["id"]), field(&m["slug"]),
            field(&m["side"]), field(&m["mod_id"]), field(&m["mod_version"]), cell(&jar),
            if notes.is_empty() { "-".into() } else { cell(&notes.join(" ")) });
    }
}

fn draft(v: &Value, filter: Option<ModFilter>) -> String {
    let mut out = format!("draft_id={} {}", s(&v["draft_id"]), draft_state(v));
    draft_summary(&mut out, v);
    match filter {
        Some(filter) => mod_rows(&mut out, v, filter),
        None if v["source"] == "v2" && v["mods"].is_array() => {
            out.push_str("\nList mods with mods=all|missing_jar");
        }
        None if v["mods"].is_array() => {
            let _ = write!(out, "\nMod rows: mods={}", ModFilter::NAMES.join("|"));
        }
        None => {}
    }
    out
}

fn checked(v: &Value) -> String {
    let mut out = format!("created draft_id={} {} (not uploaded)", s(&v["draft_id"]), draft_state(v));
    draft_summary(&mut out, v);
    if v["source"] == "v2" {
        out.push_str("\nUse modpack_upload_draft_query action=analyze. Verify map origins from the release files. Select only author originals with evidence and the opening method in action=edit args.v2. Run action=test target=singleplayer before submission.");
    } else {
        let _ = write!(out, "\n{UPLOAD_FLOW}");
    }
    out.push_str("\nOnly if davickk asks to skip the test, set skip_test=true on modpack_upload_draft_submit for this submission.");
    if let Some(task) = present(&v["reading_task_id"]) {
        let _ = write!(out, "\nNext: task_get id={task}, then modpack_upload_draft_query action=get.");
    }
    out
}

fn edited(v: &Value) -> String {
    if v["source"] == "v2" {
        return draft(v, None);
    }
    let changed = v["sides_changed"].as_u64();
    let mut out = format!("updated draft_id={}", s(&v["draft_id"]));
    if let Some(count) = changed {
        let _ = write!(out, " sides_changed={count}");
    }
    catalog::fields(&mut out, v, &["undo_available"]);
    upload_target(&mut out, v);
    let _ = write!(out, "\nForm: {}", form_line(&v["form"]));
    problems_and_check(&mut out, v);
    if let Some(counts) = mod_counts(v) {
        let _ = write!(out, "\n{counts}");
    }
    if let Some(task) = present(&v["server_pack_task_id"]) {
        let _ = write!(out, "\nReading the server pack, task_id={task}; both tests start over once it is read.");
    }
    if v["mods_changed"] == true {
        out.push_str("\nMod list changed. Previous passes no longer count. Run modpack_upload_draft_manage action=refresh, review modpack_upload_draft_query action=analyze and rerun the join test.");
    } else if v["mods_changed"] == false {
        out.push_str("\nNo mod changes.");
    }
    if changed.is_some_and(|count| count > 0) {
        out.push_str("\nThe test results below are from before the side change; a passed test no longer counts.");
    }
    // The console of the failure this edit answers was already read.
    tests_lines(&mut out, &v["tests"], false);
    out
}

fn test_started(v: &Value) -> String {
    if v["result"] == "preflight" {
        return format!(
            "result=preflight draft_id={} task_id={}. Java has not started. Follow task_get, review modpack_upload_draft_query action=analyze and repeat the test.",
            s(&v["draft_id"]), s(&v["task_id"])
        );
    }
    if v["result"] == "review" {
        return format!(
            "result=review draft_id={}. Java has not started. Check these findings, correct confirmed issues or repeat the same test options with reviewed_risks=true.\n{}",
            s(&v["draft_id"]), super::preflight::describe(v)
        );
    }
    let task = s(&v["task_id"]);
    let mut out = format!("started task_id={task} target={}", s(&v["target"]));
    if v["target"] == "singleplayer" {
        out.push_str("\nThe isolated client opens the selected world automatically and checks for 10 responsive seconds. Call task_get now. Until the task ends, pass the latest event_id as after_event without sleeping between calls. Downloads report every second. A slow transfer alone is no reason to cancel.");
    }
    if v["target"] == "join" {
        out.push_str("\nKeep the game open.");
        if v["record_exceptions"] == true {
            out.push_str(" JFR enabled. Check modpack_upload_draft_query action=diagnose target=client before editing.");
        }
    }
    let _ = write!(out, "\ntask_get id={task}");
    out
}

fn upload_started(v: &Value) -> String {
    let task = s(&v["task_id"]);
    if v["source"] == "v2" {
        return format!("{} task_id={task} source=v2\nFollow task_get id={task}. Check publication.revision with modpack_query action=version_list using modpack_id. Report local_status separately.", s(&v["result"]));
    }
    format!("{} task_id={task}\nNext: task_get id={task}. Verify publication and local installation separately. Use modpack_query action=version_mod_list and action=installed_list.", s(&v["result"]))
}

#[path = "prose.rs"]
mod prose;
use prose::*;
pub(super) use prose::{describe_arguments, failure};

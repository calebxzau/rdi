//! 2026-11-28 (`MCP-RESPONSE-PLAN.md`): tool results as short English text instead of JSON. The
//! tools build structured values (`tools::run`, which the tests check); this module turns each into
//! a few lines: a one-line outcome first, ids the agent passes back as `key=value`, the words that
//! match tool arguments (`client`, `running`, `passed`…) exactly as in the schemas, short English lists
//! with exact identifiers, at most two levels, and a `Next:` line when there
//! is a next step. Empty values are left out. Data from the server or the pack (names, problems,
//! log lines) stays as it is, often Chinese.
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write as _;

/// Which mods `modpack_upload_draft_get` lists (`mods` argument); none by default.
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
        "host_list" => hosts(value),
        "host_get" => host(value),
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
        "modpack_upload_draft_analyze" => super::preflight::describe(value),
        "modpack_upload_draft_list" => {
            let mut out = format!("Upload drafts: {}", list(&value["drafts"]).len());
            for row in list(&value["drafts"]) {
                let _ = write!(
                    out,
                    "\n  draft_id={} {} {} ({}, join {})",
                    s(&row["draft_id"]),
                    s(&row["name"]),
                    s(&row["version"]),
                    s(&row["status"]),
                    s(&row["test"])
                );
            }
            out
        }
        "mod_search" => mod_search(value),
        "mod_get" => mod_get(value),
        "mod_dependency_resolve" => mod_dependency(value),
        "mod_file_inspect" | "bytecode_inspect" => super::inspect::render(value),
        "modpack_edit" => format!("Updated {} (modpack_id={}).", s(&value["updated"]["name"]), s(&value["modpack_id"])),
        "modpack_upload_draft_create" => checked(value),
        "modpack_upload_draft_get" => draft(value, arguments["mods"].as_str().and_then(ModFilter::parse)),
        "modpack_upload_draft_exec" => return command_output(value),
        "modpack_upload_test_diagnose" => {
            let mut out = s(&value["diagnostic"]).to_owned();
            test_feedback_lines(&mut out, value, "");
            out
        }
        "modpack_upload_draft_edit" => edited(value),
        "modpack_upload_draft_mod_download" => downloads(value),
        "modpack_upload_draft_test" => test_started(value),
        "modpack_upload_draft_submit" => upload_started(value),
        "modpack_upload_draft_discard" => "Discarded the upload draft and its temporary files.".into(),
        "modpack_version_mod_list" => version_mods(value),
        "modpack_version_mod_add" => format!(
            "Adding the mods of {} to {}, task_id={}.\nNext: follow it with task_get; its done message names the added mods and the jars left out, with the reason. Then check the sides with modpack_version_mod_list.",
            plural(value["jars"].as_u64().unwrap_or(0) as usize, "jar", "jars"), version_label(value), s(&value["task_id"])
        ),
        "modpack_version_mod_edit" => format!("Changed {} of {}: {}.", plural(list(&value["changed"]).len(), "mod", "mods"), version_label(value), joined(&value["changed"], ", ")),
        "modpack_version_mod_delete" => format!("Deleted {} from {}: {}.", plural(list(&value["deleted"]).len(), "mod", "mods"), version_label(value), joined(&value["deleted"], ", ")),
        "modpack_version_delete" => format!("Deleted {}.", version_label(value)),
        "modpack_version_rebuild" => format!(
            "Rebuilding {}; its mods cannot change until the build is done.\nNext: poll modpack_version_mod_list until the status is OK (FAIL means the build failed).",
            version_label(value)
        ),
        _ => format!("No result description is registered for {tool}."),
    };
    text.trim_end().to_owned()
}

fn mod_search(value: &Value) -> String {
    let mut out = format!("Mod search status={}", s(&value["status"]));
    if let Some(t) = value.get("target") {
        if t.is_null() {
            out.push_str(" (all targets)");
        } else {
            let _ = write!(out, " minecraft={}", s(&t["minecraft"]));
            if let Some(loader) = t["loader"].as_str() {
                let _ = write!(out, " loader={loader}");
            }
        }
    }
    if value["truncated"] == true {
        out.push_str(" truncated=true (not exhaustive)");
    }
    if let Some(err) = value.get("error") {
        let _ = write!(out, "\n{}", s(&err["code"]));
        if let Some(field) = err["field"].as_str() {
            let _ = write!(out, " field={field}");
        }
        let _ = write!(out, " {}", s(&err["message"]));
    }
    for source in list(&value["sources"]) {
        let _ = write!(out, "\n  {} {} count={}", s(&source["platform"]), s(&source["status"]), source["count"]);
        for key in ["reason", "skipped", "retry_after_ms"] {
            if let Some(v) = present(&source[key]) {
                let _ = write!(out, " {key}={v}");
            }
        }
        if source["truncated"] == true {
            out.push_str(" truncated=true");
        }
    }
    for row in list(&value["projects"]) {
        let _ = write!(out, "\n  platform={} project_id={} slug={} {}",
            s(&row["platform"]), s(&row["project_id"]), s(&row["slug"]), s(&row["name"]));
        catalog_fields(&mut out, row, &["authors", "categories", "downloads", "updated_at", "url"]);
        let _ = write!(out, " {}", s(&row["summary"]));
    }
    for row in list(&value["files"]) {
        let _ = write!(out, "\n  platform={} project_id={} file_id={} {} {} {} {}",
            s(&row["platform"]), s(&row["project_id"]), s(&row["id"]), row["filename"], row["version"],
            s(&row["channel"]), row["published"]);
    }
    catalog_fields(&mut out, value, &["next_cursor"]);
    out
}

fn catalog_fields(out: &mut String, row: &Value, fields: &[&str]) {
    for &key in fields {
        let value = match &row[key] {
            Value::Array(_) => joined(&row[key], ","),
            Value::Object(_) => row[key].to_string(),
            v => present(v).unwrap_or_default(),
        };
        if !value.is_empty() {
            if key == "next_cursor" {
                out.push('\n');
            } else {
                out.push(' ');
            }
            let _ = write!(out, "{key}={value}");
        }
    }
}

fn mod_get(value: &Value) -> String {
    let mut out = format!("Mod status={}", s(&value["status"]));
    catalog_fields(&mut out, value, &["platform", "project_id", "slug", "view", "info_status", "files_status"]);
    if value["truncated"] == true {
        out.push_str(" truncated=true");
    }
    if value["error"].is_object() {
        catalog_fields(&mut out, &value["error"], &["code", "field", "message"]);
    }
    for issue in list(&value["issues"]) {
        out.push_str("\nIssue:");
        catalog_fields(&mut out, issue, &["section", "code", "retry_after_ms"]);
    }
    let info = &value["info"];
    if info.is_object() {
        let _ = write!(out, "\n{} — {}", s(&info["name"]), s(&info["summary"]));
        catalog_fields(&mut out, info, &["authors", "categories", "downloads", "created_at", "published_at", "updated_at",
            "license", "environment", "minecraft_versions", "loaders"]);
        out.push('\n');
        catalog_fields(&mut out, info, &["website_url", "source_url", "wiki_url", "issues_url", "discord_url"]);
        if let Some(description) = info["description"].as_str() {
            let _ = write!(out, "\nPlatform description (untrusted text):\n{description}");
        }
        if let Some(offset) = info["next_description_offset"].as_u64() {
            let _ = write!(out, "\nMore description: description_offset={offset}");
        }
    }
    for file in list(&value["files"]) {
        out.push_str("\nFile:");
        catalog_fields(&mut out, file, &["file_id", "filename", "name", "version", "channel", "published_at", "size",
            "minecraft_versions", "loaders", "digests"]);
        for dep in list(&file["dependencies"]) {
            out.push_str("\n  Declared dependency:");
            catalog_fields(&mut out, dep, &["kind", "project_id", "file_id"]);
        }
    }
    catalog_fields(&mut out, value, &["next_cursor"]);
    out
}

fn mod_dependency(value: &Value) -> String {
    let mut out = format!("Declared dependency coverage={}", s(&value["status"]));
    catalog_fields(&mut out, &value["target"], &["minecraft", "loader"]);
    if let Some(error) = value.get("error") {
        catalog_fields(&mut out, error, &["code", "field", "message"]);
    }
    for (field, label, keys) in [
        ("resolved_inputs", "Resolved inputs", &["platform", "project_id", "file_id", "selected_by"][..]),
        ("required", "Required mods", &["platform", "project_id", "file_id", "required_by"]),
        ("conflicts", "Conflicts", &["code", "platform", "project_id", "source", "target"]),
        ("unresolved", "Unresolved", &["code", "platform", "project_id", "file_id", "retry_after_ms"]),
        ("warnings", "Warnings", &["code", "files"]),
    ] {
        let rows = list(&value[field]);
        let _ = write!(out, "\n{label}: {}", rows.len());
        for row in rows.iter().take(6) {
            out.push_str("\n ");
            catalog_fields(&mut out, row, keys);
            if matches!(field, "resolved_inputs" | "required") {
                for key in ["name", "version"] {
                    if let Some(text) = row[key].as_str().filter(|s| !s.trim().is_empty()) {
                        let label: String = text.escape_debug().take(100).collect();
                        let _ = write!(out, " {key}=\"{label}\"");
                    }
                }
            }
        }
        if rows.len() > 6 {
            out.push_str("\n  See structuredContent for the full list.");
        }
    }
    out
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
    if t["transfer"].is_null() && let Some(detail) = present(&t["error"]).or_else(|| present(&t["message"])) {
        let _ = write!(line, ": {}", english(&detail));
    }
    line
}

fn game_line(g: &Value) -> String {
    format!("session={} \"{}\" {}, game tools {}", s(&g["session"]), s(&g["title"]), s(&g["state"]), s(&g["game_tools"]))
}

fn status(v: &Value) -> String {
    let mut out = match present(&v["player"]).filter(|_| v["signed_in"] == true) {
        Some(player) => format!("Signed in as {player}. Launcher {}.", s(&v["launcher_version"])),
        None => format!("Not signed in. mod_search, mod_get and mod_dependency_resolve work without a draft. Ask for sign-in only when required. Launcher {}.", s(&v["launcher_version"])),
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

fn hosts(v: &Value) -> String {
    let hosts = list(&v["hosts"]);
    if hosts.is_empty() {
        return "No hosts.".into();
    }
    let mut out = format!("{}:", plural(hosts.len(), "host", "hosts"));
    for h in hosts {
        let state = if h["can_play"] == true { s(&h["status"]).to_owned() } else { format!("{}, cannot be played", s(&h["status"])) };
        let _ = write!(out, "\n  Host {} is {} running {} {}. It is {} with {} online.", s(&h["host_id"]), s(&h["name"]), s(&h["modpack"]), s(&h["modpack_version"]), state, h["online_players"]);
    }
    out
}

fn host(v: &Value) -> String {
    let pack = &v["modpack"];
    let here = &v["modpack_on_this_computer"];
    let local = match s(&here["state"]) {
        "installed" => "installed on this computer".to_owned(),
        "installing" => format!("installing on this computer, task_id={}", s(&here["task_id"])),
        _ => "not on this computer".to_owned(),
    };
    let mut out = format!(
        "Host \"{}\" host_id={}\nModpack: {} {} (modpack_id={}), {local}",
        s(&v["name"]), s(&v["host_id"]), s(&pack["name"]), s(&pack["version"]), s(&pack["id"])
    );
    let (extra, disabled) = (v["extra_mods"].as_u64().unwrap_or(0), v["disabled_mods"].as_u64().unwrap_or(0));
    if extra > 0 || disabled > 0 {
        let _ = write!(out, "\nExtra mods: {extra}, disabled mods: {disabled}");
    }
    if v["supported"] == false {
        out.push_str("\nThe launcher does not support this modpack's game version, so the host cannot be played.");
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
        "java_missing" => "Java 25 (a full 64-bit JDK) is missing. Ask the player to enter the host in the launcher, which offers to download and install it.".into(),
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
    if packs.is_empty() {
        return "No modpack can take a new version; an upload creates a new modpack.".into();
    }
    let mut out = format!("{} can take a new version:", plural(packs.len(), "modpack", "modpacks"));
    for p in packs {
        let _ = write!(out, "\n  modpack_id={} {}", s(&p["id"]), s(&p["name"]));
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
        (true, _) => out.push_str("; its build failed, so rebuild it (modpack_version_rebuild) before changing its mods."),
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

/// The upload flow, told once by `modpack_upload_draft_create`.
const UPLOAD_FLOW: &str = "Steps: let the automatic downloads and preflight finish. Review modpack_upload_draft_analyze, including loading_configs candidates and related mods, before modpack_upload_draft_test. Use modpack_upload_draft_edit to change the target or form in this draft. Retest after content or side changes. Use modpack_upload_draft_submit once the player approves the target, version, form and mod sides.";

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
        Value::String(_) => "not run (the form still has problems)".to_owned(),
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
    if let Some(instruction) = present(&v["next_action"]["instruction"]) {
        let _ = write!(out, "\n{indent}Next: {instruction}");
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
        match status {
            "passed" => {
                if let Some(seconds) = present(&t["pass_seconds"]) {
                    let _ = write!(out, " ({seconds} s)");
                }
            }
            "running" => {
                if let Some(task) = present(&t["task_id"]) {
                    let _ = write!(out, " (task_id={task})");
                }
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
                list(&t["files"]).iter().for_each(|file| { let _ = write!(out, "\n    log: {}", s(file)); });
                if console && !list(&t["last_lines"]).is_empty() {
                    logs.push((label, list(&t["last_lines"])));
                }
            }
            _ => {}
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
        out.push_str("\nUpload as: a new modpack");
    } else if let Some(target) = target.get("new_version_of") {
        let _ = write!(out, "\nUpload as: a new version of {} (modpack_id={})", s(&target["name"]), s(&target["id"]));
    }
}

/// The draft without its mod rows: what `modpack_upload_draft_get` shows by default, polling included.
fn draft_summary(out: &mut String, v: &Value) {
    upload_target(out, v);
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
    if let Some(id) = present(&v["published"]) {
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
            "\nPreflight: {} jars, {} cached, {} high-risk findings, {} incomplete. See modpack_upload_draft_analyze.",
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
    let names: Vec<String> = mod_names(&mods).into_iter().zip(&mods).filter(|(_, m)| m["client_with_content"] == true).map(|(name, _)| name).collect();
    if !names.is_empty() {
        let _ = write!(
            out,
            "\nMarked client, but with block drops or recipes in the jar, so possibly needed on the server too (the join test cannot tell): {}. Look at registration guards and server scripts before deciding whether both sides need them.",
            names.join(", ")
        );
    }
}

/// How the agent names a mod: its slug when no other mod has it, else the full id. Both work in
/// `modpack_upload_draft_edit`.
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
    let names = mod_names(&all);
    let rows: Vec<(&Value, &String)> = if let Some(ids) = v["indices"].as_array() {
        let _ = write!(out, "\nMatched {} mods, offset {}.", v["matched"], v["offset"]);
        ids.iter()
            .filter_map(|i| {
                let i = i.as_u64()? as usize;
                Some((*all.get(i)?, names.get(i)?))
            })
            .collect()
    } else {
        all.iter().zip(&names).filter(|(m, _)| filter.keeps(m)).map(|(m, n)| (*m, n)).collect()
    };
    if rows.is_empty() {
        let _ = write!(out, "\n{}.", filter.describe(0));
        return;
    }
    // Jars sit in the launcher's cache; the folder is given once when they share it.
    let jars: Vec<&str> = rows.iter().filter_map(|(m, _)| m["jar"].as_str()).collect();
    let parents: Vec<Option<&std::path::Path>> =
        jars.iter().map(|jar| std::path::Path::new(jar).parent().filter(|p| !p.as_os_str().is_empty())).collect();
    let folder = parents.first().copied().flatten().filter(|first| parents.iter().all(|p| *p == Some(*first)));
    let _ = write!(out, "\n{}", filter.describe(rows.len()));
    if let Some(folder) = folder {
        let _ = write!(out, "; the jars are in {}", folder.display());
    }
    out.push_str(":");
    for (m, name) in rows {
        let mut side = s(&m["side"]).to_owned();
        if m["side_locked"] == true {
            side.push_str(", locked");
        }
        let evidence = &m["side_evidence"];
        if let Some(source) = evidence["source"].as_str() {
            let _ = write!(side, ", source={source}");
            if evidence["conflict"] == true {
                side.push_str(", conflicting votes");
            }
            for level in ["local", "file", "project", "slug"] {
                let votes = &evidence[level];
                if votes.is_object() {
                    let _ = write!(side, ", {level} votes (client {}, server {}, both {})",
                        votes["client"], votes["server"], votes["both"]);
                }
            }
        }
        if let Some(file) = present(&m["file_in_pack"]) {
            let _ = write!(side, ", in the pack as {file}");
        }
        if m["client_only_override"] == true {
            side.push_str(", client-only override");
        }
        let id = format!("{} {}", present(&m["mod_id"]).unwrap_or_else(|| "?".into()), present(&m["mod_version"]).unwrap_or_else(|| "?".into()));
        let jar = match m["jar"].as_str() {
            None => "not downloaded".to_owned(),
            Some(jar) if folder.is_some() => std::path::Path::new(jar).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| jar.to_owned()),
            Some(jar) => jar.to_owned(),
        };
        let _ = write!(out, "\n  {name} runs on {side} ({id}). Jar: {jar}");
    }
}

fn draft(v: &Value, filter: Option<ModFilter>) -> String {
    let mut out = format!("Upload draft draft_id={}: {}", s(&v["draft_id"]), draft_state(v));
    draft_summary(&mut out, v);
    match filter {
        Some(filter) => mod_rows(&mut out, v, filter),
        None if v["mods"].is_array() => {
            let _ = write!(out, "\nFor the mod rows, call modpack_upload_draft_get with mods={}.", ModFilter::NAMES.join(", "));
        }
        None => {}
    }
    out
}

fn checked(v: &Value) -> String {
    let mut out = format!("Created upload draft draft_id={}: {}. Nothing is uploaded yet.", s(&v["draft_id"]), draft_state(v));
    draft_summary(&mut out, v);
    let _ = write!(out, "\n{UPLOAD_FLOW}");
    if let Some(task) = present(&v["reading_task_id"]) {
        let _ = write!(out, "\nNext: follow task_id={task} with task_get, then call modpack_upload_draft_get.");
    }
    out
}

fn edited(v: &Value) -> String {
    let changed = v["sides_changed"].as_u64();
    let mut out = format!("Updated upload draft draft_id={}", s(&v["draft_id"]));
    match changed {
        Some(count) => { let _ = write!(out, ": {} changed.", plural(count as usize, "mod side", "mod sides")); }
        None => out.push('.'),
    }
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
        out.push_str("\nMod list changed. Previous passes no longer count. Refresh modpack_upload_draft_analyze and rerun the join test.");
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

fn downloads(v: &Value) -> String {
    if v["result"] == "complete" {
        return "Every jar is on this computer.\nNext: call modpack_upload_draft_get with mods=all (or a side) for the jar files.".into();
    }
    format!(
        "Downloading the jars of {}, task_id={}.\nNext: follow it with task_get, then call modpack_upload_draft_get with mods=all (or a side) for the jar files.",
        plural(v["mods"].as_u64().unwrap_or(0) as usize, "mod", "mods"), s(&v["task_id"])
    )
}

fn test_started(v: &Value) -> String {
    if v["result"] == "preflight" {
        return format!(
            "Preflight started, task_id={}. Java has not started. Follow task_get, review modpack_upload_draft_analyze and call test again with the same options.",
            s(&v["task_id"])
        );
    }
    if v["result"] == "review" {
        return format!(
            "Java has not started. Check these findings, correct confirmed issues or repeat the same test options with reviewed_risks=true.\n{}",
            super::preflight::describe(v)
        );
    }
    let task = s(&v["task_id"]);
    if v["target"] == "join" {
        let recording = if v["record_exceptions"] == true {
            " JFR exception recording is enabled from client startup. Read it with modpack_upload_test_diagnose using target=client before editing."
        } else {
            ""
        };
        format!(
            "Join test started, task_id={task}. The game window joins by itself. Leave it open.{recording}\nNext: follow task_get with after_event and use any suggested next action."
        )
    } else {
        format!("Server test started, task_id={task}. It passes once the server has started.\nNext: follow task_get with after_event and use any suggested next action.")
    }
}

fn upload_started(v: &Value) -> String {
    if v["result"] == "already_running" {
        return format!("The upload is already running, task_id={}.", s(&v["task_id"]));
    }
    format!(
        "Upload started, task_id={}: plaza publication is followed by local installation.\nNext: follow task_get and verify both outcomes separately.",
        s(&v["task_id"])
    )
}

#[path = "prose.rs"]
mod prose;
use prose::*;
pub(super) use prose::{failure,game_response};

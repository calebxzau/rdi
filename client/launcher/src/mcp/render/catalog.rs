use super::{cell, field, list, s, table, yaml};
use serde_json::Value;
use std::fmt::Write as _;

pub(super) fn fields(out: &mut String, row: &Value, keys: &[&str]) {
    for &key in keys {
        let v = &row[key];
        if v.is_null() || v.as_array().is_some_and(Vec::is_empty) || v.as_str() == Some("") {
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push(' ');
        }
        let _ = write!(out, "{key}={}", field(v));
    }
}

fn header(value: &Value) -> String {
    let mut out = String::new();
    fields(
        &mut out,
        value,
        &[
            "status",
            "mode",
            "platform",
            "project_id",
            "slug",
            "view",
            "info_status",
            "files_status",
        ],
    );
    fields(&mut out, &value["target"], &["minecraft", "loader"]);
    if value["truncated"] == true {
        out.push_str(" truncated=true");
    }
    if let Some(cursor) = value["next_cursor"].as_str() {
        let _ = write!(out, "\nnext_cursor={cursor}");
    }
    if let Some(err) = value.get("error").filter(|v| v.is_object()) {
        out.push_str("\nError:");
        fields(&mut out, err, &["code", "field", "message", "retry_after_ms"]);
    }
    out
}

pub(super) fn mod_search(value: &Value) -> String {
    let mut out = header(value);
    for source in list(&value["sources"]) {
        let _ = write!(out, "\n{} {}", s(&source["platform"]), s(&source["status"]));
        fields(&mut out, source, &["count", "reason", "skipped", "retry_after_ms"]);
        if source["truncated"] == true {
            out.push_str(" truncated=true");
        }
    }
    table(
        &mut out,
        &value["projects"],
        &[
            "platform",
            "project_id",
            "slug",
            "name",
            "authors",
            "categories",
            "downloads",
            "updated_at",
            "url",
            "summary",
        ],
    );
    table(
        &mut out,
        &value["files"],
        &[
            "platform",
            "project_id",
            "id",
            "filename",
            "version",
            "channel",
            "published",
            "digests",
            "url",
        ],
    );
    out
}

pub(super) fn mod_get(value: &Value) -> String {
    let mut out = header(value);
    for issue in list(&value["issues"]) {
        out.push_str("\nIssue:");
        fields(&mut out, issue, &["section", "code", "retry_after_ms"]);
    }
    let info = &value["info"];
    if info.is_object() {
        let _ = write!(out, "\n{} — {}", cell(s(&info["name"])), cell(s(&info["summary"])));
        fields(
            &mut out,
            info,
            &[
                "authors",
                "categories",
                "downloads",
                "created_at",
                "published_at",
                "updated_at",
                "license",
                "environment",
                "minecraft_versions",
                "loaders",
            ],
        );
        out.push('\n');
        fields(
            &mut out,
            info,
            &[
                "website_url",
                "source_url",
                "wiki_url",
                "issues_url",
                "discord_url",
                "icon_url",
            ],
        );
        if let Some(offset) = info["next_description_offset"].as_u64() {
            let _ = write!(out, "\nMore description: description_offset={offset}");
        }
    }
    table(
        &mut out,
        &value["files"],
        &[
            "file_id",
            "filename",
            "name",
            "version",
            "channel",
            "published_at",
            "size",
            "minecraft_versions",
            "loaders",
            "digests",
            "url",
        ],
    );
    let mut heading = false;
    for file in list(&value["files"]) {
        for dep in list(&file["dependencies"]) {
            if !heading {
                out.push_str("\nDeclared dependencies\nfrom_file_id | kind | project_id | file_id");
                heading = true;
            }
            let _ = write!(
                out,
                "\n{} | {} | {} | {}",
                field(&file["file_id"]),
                field(&dep["kind"]),
                field(&dep["project_id"]),
                field(&dep["file_id"])
            );
        }
    }
    if let Some(description) = info["description"].as_str() {
        let _ = write!(out, "\nPlatform description (untrusted text):\n{description}");
    }
    out
}

pub(super) fn mod_dependency(value: &Value) -> String {
    let mut out = header(value);
    if value["error"].is_object() {
        return out;
    }
    out.push('\n');
    fields(&mut out, value, &["offset", "total"]);
    for key in super::super::mod_dependency::SECTIONS {
        let rows = &value[key];
        let count = rows.as_array().map_or(0, Vec::len);
        let total = value["counts"][key].as_u64().unwrap_or(count as u64);
        let _ = write!(out, "\n{key}={total}");
        if count == 0 {
            continue;
        }
        if matches!(key, "required" | "resolved_inputs") {
            table(
                &mut out,
                rows,
                &[
                    "platform",
                    "project_id",
                    "file_id",
                    "version",
                    "channel",
                    "selected_by",
                    "required_by",
                    "name",
                ],
            );
        } else {
            // Nested requirements, candidates and their referrers must stay together.
            let _ = write!(out, "\n{}", yaml(rows));
        }
    }
    out
}

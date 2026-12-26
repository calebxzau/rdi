//! All V2 share operations use the same validated file selection as the launcher.
use super::{
    dispatch::InternalOp,
    tools::{Context, NOT_SIGNED_IN, string_arg},
};
use crate::rdipack3::share::{self, Request};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::{fmt::Write as _, path::PathBuf};

pub(super) fn schema(op: InternalOp) -> Value {
    use InternalOp::*;
    let mut schema =
        json!({"type":"object","properties":{},"required":[],"additionalProperties":false});
    if matches!(op, PreviewExport | ArchiveExport) {
        schema["properties"]["instance_id"] = json!({"type":"string","minLength":1,"description":"Exact installed instance ID from modpack_query action=installed_list."});
        schema["required"]
            .as_array_mut()
            .unwrap()
            .push(json!("instance_id"));
    }
    if op != PreviewExport {
        schema["properties"]["path"] =
            json!({"type":"string","minLength":1,"description":"Absolute .rdipack3 file path."});
        schema["required"]
            .as_array_mut()
            .unwrap()
            .push(json!("path"));
    }
    if op != PreviewImport {
        schema["properties"]["local_paths"] = json!({
            "type":"array","maxItems":100000,"items":{"type":"string","minLength":1},
            "description":"Only the player-approved relative paths of local mods or changed configs. Omit for published files only."
        });
    }
    schema
}

fn request(op: InternalOp, args: &Value) -> Result<Request> {
    use InternalOp::*;
    let path = if op == PreviewExport {
        None
    } else {
        let path = PathBuf::from(string_arg(args, "path")?);
        ensure!(
            path.is_absolute()
                && path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("rdipack3")),
            "需要完整的.rdipack3文件路径"
        );
        Some(path)
    };
    let local_paths = args
        .get("local_paths")
        .map(|v| serde_json::from_value::<Vec<String>>(v.clone()))
        .transpose()?
        .unwrap_or_default();
    for relative in &local_paths {
        rdi_modpack::validate_path(relative)?;
    }
    Ok(if matches!(op, PreviewExport | ArchiveExport) {
        let instance_id = string_arg(args, "instance_id")?.to_owned();
        rdi_modpack::validate_path(&instance_id)?;
        ensure!(!instance_id.contains('/'), "无效的整合包实例标识");
        Request::Export {
            instance_id,
            path,
            local_paths,
        }
    } else {
        Request::Import {
            path: path.context("缺少文件路径")?,
            local_paths,
        }
    })
}

pub(super) async fn run(context: &Context, op: InternalOp, args: &Value) -> Result<Value> {
    let request = request(op, args)?;
    let kit = context.bridge.install().await?.context(NOT_SIGNED_IN)?;
    tokio::task::spawn_blocking(move || {
        let deps = (kit.deps)();
        if matches!(op, InternalOp::PreviewImport | InternalOp::PreviewExport) {
            let result = share::preview(&kit.api, &deps, &request, &Default::default())?;
            Ok(serde_json::to_value(result)?)
        } else {
            Ok(json!({"task_id":share::start(kit.api, deps, request)?}))
        }
    })
    .await
    .context("整合包分享任务异常")?
}

pub(super) fn render(value: &Value) -> String {
    if let Some(task) = value["task_id"].as_str() {
        return format!("已开始整合包分享任务，使用task_get查看进度。\ntask_id={task}");
    }
    let preview = &value["preview"];
    let revision = &preview["revision"];
    let mut text = format!(
        "{} · {} · Rev{}\n原件{}个，本地文件{}个，共{}字节",
        revision["modpackId"].as_str().unwrap_or_default(),
        revision["versionId"].as_str().unwrap_or_default(),
        revision["revId"],
        preview["base"].as_array().map_or(0, Vec::len),
        preview["local"].as_array().map_or(0, Vec::len),
        preview["total_bytes"]
    );
    if let Some(files) = preview["local"].as_array() {
        for file in files.iter().take(100) {
            let _ = write!(text, "\n{}\t{}字节", file["path"], file["size"]);
        }
        if files.len() > 100 {
            let _ = write!(text, "\n另有{}个本地文件", files.len() - 100);
        }
    }
    for (label, paths) in [
        ("跳过", &preview["skipped"]),
        ("需要重新取得原件", &value["missing_originals"]),
    ] {
        if let Some(paths) = paths.as_array().filter(|v| !v.is_empty()) {
            let _ = write!(text, "\n{label}{}个", paths.len());
            for path in paths.iter().take(10) {
                let _ = write!(text, "\n{path}");
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::{
        dispatch::{ResolvedCall, resolve},
        tests::{context_with_ui, runtime},
    };
    use super::*;

    #[test]
    fn archive_actions_require_valid_paths_and_never_implicitly_select_local_changes() {
        let name = "modpack_archive_manage";
        let path = std::env::temp_dir().join("分享.rdipack3");
        let args = json!({"action":"import","path":path});
        let ResolvedCall::Run(op, args) = resolve(name, &args).unwrap().unwrap() else {
            panic!()
        };
        let Request::Import { local_paths, .. } = request(op, &args).unwrap() else {
            panic!()
        };
        assert!(local_paths.is_empty());
        for invalid in [
            json!({"action":"preview_import","path":path,"local_paths":["config/test.toml"]}),
            json!({"action":"import","path":path,"instance_id":"id"}),
            json!({"action":"export","path":path}),
            json!({"action":"export","path":path,"instance_id":"id","include_local":true}),
        ] {
            assert!(resolve(name, &invalid).unwrap().is_err());
        }
        for args in [
            json!({"path":"relative.rdipack3"}),
            json!({"path":path.with_extension("rdipack2")}),
            json!({"path":path,"local_paths":["../mods/a.jar"]}),
        ] {
            assert!(request(InternalOp::ArchiveImport, &args).is_err());
        }
        let (context, _ui) = context_with_ui();
        let result = runtime().block_on(run(&context, op, &args));
        assert!(result.unwrap_err().to_string().contains(NOT_SIGNED_IN));
    }

    #[test]
    fn previews_show_paths_and_sizes_without_configuration_contents() {
        let result = render(&json!({"preview":{
            "revision":{"modpackId":"pack","versionId":"version","revId":1},
            "base":[{"path":"mods/a.jar","size":10}],
            "local":[{"path":"config/foo.toml","size":5}],"total_bytes":15,"skipped":[]
        }}));
        assert!(
            result.contains("Rev1")
                && result.contains("config/foo.toml")
                && result.contains("15字节")
        );
    }
}

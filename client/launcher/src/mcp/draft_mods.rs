//! Apply a batch to one snapshot. Catalog lookups and hashing never hold the draft mutex.
use super::mod_ops::{check_jar, replacement, resolve};
use crate::{
    pack_install::{
        Deps,
        mods::{Mod, Side},
    },
    plaza::edit,
    upload::{
        drafts::{Drafts, parse_side},
        prepare,
        reader::EmbeddedMod,
    },
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::path::Path;

fn local_mod(path: &Path, deps: &Deps, minecraft: &str) -> Result<Mod> {
    check_jar(path)?;
    let (mut mods, rejected) = edit::match_jars(&deps.runtime, &deps.catalog, &[path.to_owned()], minecraft, &|_| {})?;
    ensure!(rejected.is_empty(), "{}", rejected.join("；"));
    ensure!(mods.len() == 1, "无法唯一识别Mod：{}", path.display());
    let mut m = mods.remove(0);
    if m.side == Side::Unknown {
        m.side = Side::Both;
    }
    // commit_mods verifies then consumes the staged file. Never link the player's original.
    let staged = std::env::temp_dir().join(format!("rdi-mod-{}.jar", uuid::Uuid::now_v7()));
    std::fs::copy(path, &staged)?;
    let source = EmbeddedMod {
        m: m.clone(),
        staged,
        original_name: path.display().to_string(),
    };
    prepare::commit_mods(&deps.store.root, &Default::default(), &[source])?;
    Ok(m)
}

fn changed_mod(old: Option<&Mod>, change: &Value, matched: Option<Mod>) -> Result<Mod> {
    let name = old.map_or("新增Mod", |m| &m.slug);
    let mut m = if let Some(mut m) = matched {
        ensure!(
            change.as_object().unwrap().keys().all(|k| matches!(k.as_str(), "op" | "mod" | "jar_path" | "side" | "version")),
            "jar_path仅支持同时指定运行端"
        );
        if let Some(side) = change.get("side") {
            m.side = parse_side(side.as_str().context("side必须是字符串")?)?;
        } else if let Some(old) = old {
            m.side = old.side;
        }
        m
    } else {
        let blank = Mod {
            platform: String::new(),
            project_id: String::new(),
            file_id: String::new(),
            slug: String::new(),
            hash: String::new(),
            download_urls: vec![],
            side: Side::Both,
            client_only_override: false,
            client_override_replaced: false,
        };
        let mut m = replacement(old.unwrap_or(&blank), name, change)?.replacement;
        if let Some(old) = old {
            let new_file = (m.platform.as_str(), &m.project_id, &m.file_id) != (old.platform.as_str(), &old.project_id, &old.file_id);
            ensure!(!new_file || change["hash"].is_string(), "{name}更换文件时请提供对应的hash");
            if (new_file || m.hash != old.hash) && !change["urls"].is_array() {
                m.download_urls.clear();
            }
        }
        m
    };
    if let Some(old) = old {
        m.client_only_override = old.client_only_override;
        m.client_override_replaced = old.client_override_replaced;
    }
    ensure!(
        matches!(m.platform.as_str(), "cf" | "mr" | "github"),
        "不支持的Mod平台：{}",
        m.platform
    );
    for field in [&m.slug, &m.project_id, &m.file_id] {
        ensure!(
            !field.contains(['/', '\\', ':', '?', '*', '"', '<', '>', '|'])
                && !field.chars().any(char::is_control)
                && !matches!(field.as_str(), "." | ".."),
            "无效的Mod名称或编号：{field}"
        );
    }
    m.hash = m.digest()?.value;
    for url in &m.download_urls {
        let parsed = reqwest::Url::parse(url).context("Mod下载地址无效")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some(),
            "Mod下载地址需要使用HTTP或HTTPS"
        );
    }
    ensure!(
        m.platform == "cf" || !m.download_urls.is_empty() || old.is_some_and(|o| o.hash == m.hash && o.download_urls.is_empty()),
        "{name}需要提供新文件的下载地址urls"
    );
    Ok(m)
}

pub(super) fn apply(drafts: &Drafts, id: &str, changes: &[Value], deps: Option<&Deps>) -> Result<bool> {
    ensure!(!changes.is_empty(), "mod_changes不能为空");
    let (before, minecraft, loader) = drafts.with(id, |draft| {
        ensure!(draft.v2.is_none() || changes.iter().all(|change| change.get("side").is_none()),
            "V2不区分Mod运行端，请去掉side字段");
        Ok((draft.mods_for_edit()?, crate::import::scanner::version_label(&draft.summary.mc_version).to_owned(), draft.summary.loader.clone()))
    })?;
    if let [change] = changes
        && change["op"] == "embed"
    {
        ensure!(change.as_object().is_some_and(|o| o.len() == 2), "embed只接受mod");
        let name = super::tools::string_arg(change, "mod")?.to_owned();
        let index = resolve(&before, &[name], Mod::request_id)?[0];
        return drafts.with(id, |d| d.embed(&before, index));
    }
    let mut targets = Vec::new();
    for change in changes {
        let fields = change.as_object().context("mod_changes的每一项都需要是对象")?;
        ensure!(
            fields.keys().all(|k| matches!(
                k.as_str(),
                "op" | "mod" | "side" | "slug" | "platform" | "project_id" | "file_id" | "hash" | "urls" | "jar_path" | "version"
            )),
            "mod_changes包含未知字段"
        );
        ensure!(change["op"] == "upgrade" || !fields.contains_key("version"), "version仅用于upgrade");
        if change["op"] == "upgrade" {
            ensure!(fields.keys().all(|k| matches!(k.as_str(), "op" | "mod" | "version" | "side")), "upgrade只接受mod、version和side");
        }
        match change["op"].as_str() {
            Some("add") => ensure!(!fields.contains_key("mod"), "新增Mod不需要指定旧mod"),
            Some(op @ ("edit" | "delete" | "upgrade")) => {
                ensure!(op != "delete" || fields.len() == 2, "删除Mod只需要op和mod");
                targets.push(change["mod"].as_str().context("请指定要修改或删除的mod")?.to_owned());
            }
            _ => bail!("mod_changes的op必须是add、edit、upgrade或delete"),
        }
    }
    let indices = if targets.is_empty() {
        vec![]
    } else {
        resolve(&before, &targets, Mod::request_id)?
    };
    let mut indices = indices.into_iter();
    let mut next: Vec<_> = before.iter().cloned().map(Some).collect();
    for change in changes {
        let index = if change["op"] == "add" { None } else { indices.next() };
        if change["op"] == "delete" {
            next[index.unwrap()] = None;
            continue;
        }
        let matched = if change["op"] == "upgrade" {
            let deps = deps.context("缺少Mod匹配服务")?;
            Some(deps.runtime.block_on(super::mod_catalog::upgrade(
                &deps.catalog,
                &before[index.unwrap()],
                super::mod_catalog::target(&minecraft, &loader),
                super::tools::string_arg(change, "version")?,
            ))?)
        } else {
            match change.get("jar_path") {
                None => None,
                Some(path) => {
                    Some(local_mod(Path::new(path.as_str().context("jar_path必须是字符串")?), deps.context("缺少Mod匹配服务")?, &minecraft)?)
                }
            }
        };
        let m = changed_mod(index.map(|i| &before[i]), change, matched)?;
        match index {
            Some(i) => next[i] = Some(m),
            None => next.push(Some(m)),
        }
    }
    let next = next.into_iter().flatten().collect();
    drafts.with(id, |draft| draft.replace_mods(&before, next))
}

#[cfg(test)]
mod tests {
    use crate::{
        mcp::tests::{call, context_with_ui, runtime},
        test_dir::TestDir,
        upload::{
            reader::Loaded,
            source::{Kind, Summary},
        },
    };
    use serde_json::{Value, json};

    #[test]
    fn draft_batch_edits_the_selected_files_or_nothing() {
        let runtime = runtime();
        let (mut ctx, _ui) = context_with_ui();
        let dir = TestDir::new("rdi-draft-mod-edit");
        ctx.drafts = super::Drafts::new(dir.join("root"));
        let make = |slug: &str, id: &str| {
            serde_json::from_value(
                json!({"slug":slug,"platform":"cf","projectId":"42","fileId":id,"hash":id,"downloadUrls":["https://example.org/old"]}),
            )
            .unwrap()
        };
        let pack = Loaded {
            summary: Summary {
                kind: Kind::Modrinth,
                name: "test".into(),
                version: "1".into(),
                mc_version: "V201".into(),
                loader: "forge".into(),
            },
            source_dir: dir.join("work"),
            mods: vec![make("same", "101"), make("same", "102"), make("remove", "103")],
            embedded_names: Default::default(),
            embedded_mods: vec![],
            extras: vec![],
            embedded_extras: vec![],
            contains_mca: false,
        };
        let original = pack.mods.clone();
        let id = ctx.drafts.insert_read(pack, &dir.join("cache"));
        let read = || ctx.drafts.with(&id, |d| Ok(d.pack.as_ref().unwrap().mods.clone())).unwrap();
        let edit = |changes: Value| {
            call(
                &ctx,
                &runtime,
                "modpack_upload_draft_edit",
                json!({"draft_id":id,"mod_changes":changes}),
            )
        };
        for invalid in [
            json!({"op":"delete","mod":"same"}),
            json!({"op":"edit","mod":"cf:42:101:101","file_id":"201"}),
            json!({"op":"edit","mod":"cf:42:101:101","hash":"bad"}),
            json!({"op":"edit","mod":"cf:42:101:101","slug":"../bad"}),
            json!({"op":"delete","mod":"remove"}),
            json!({"op":"add","platform":"cf","slug":"collision","project_id":"42","file_id":"102","hash":"102"}),
        ] {
            let (err, msg) = edit(json!([{"op":"delete","mod":"remove"},invalid]));
            assert!(err, "{msg}");
            assert_eq!(read(), original);
        }
        let (err, result) = edit(json!([
            {"op":"edit","mod":"cf:42:101:101","file_id":"201","hash":"201","side":"server"},
            {"op":"delete","mod":"remove"},
            {"op":"add","platform":"mr","slug":"fresh","project_id":"new","file_id":"a","hash":"ab".repeat(20),"urls":["https://example.org/mod.jar"]}
        ]));
        assert!(!err, "{result}");
        assert_eq!(result["mods_changed"], true);
        assert_eq!(result["jars_missing"], 3);
        let mods = read();
        assert_eq!(mods[0].file_id, "201");
        assert_eq!(mods[0].side, super::Side::Server);
        assert!(mods[0].download_urls.is_empty());
        assert_eq!(mods[1], original[1]);
        assert_eq!(mods[2].slug, "fresh");
        assert_eq!(mods[2].side, super::Side::Both);
    }
}

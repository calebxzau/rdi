//! 2026-11-28 (`MCP-VERSION-MODS-PLAN.md`): the `modpack_version_*` tools change a published
//! modpack version as the plaza version page does (`plaza::edit`, `plaza::model`). The server
//! decides who may change a version (its uploader, the pack's author, davickk) and refuses every
//! deletion while any host uses the pack; the checks here only give a clear answer sooner.
use super::mod_ops;
use super::tools::{Context, optional_string, signed_in, string_arg};
use crate::{
    api::Client,
    pack_install::mods::{Mod, Side},
    plaza::{
        edit,
        model::{Detail, can_manage, visible},
    },
    upload::drafts::{parse_side, side_name},
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;

/// A published version as the tools see it.
struct Target {
    api: Client,
    pack_id: String,
    pack: String,
    version: String,
    status: String,
    mods: Vec<Mod>,
    manager: bool,
    mc_version: String,
}

/// Modpack ids are ObjectIds; anything else never reaches a server path.
fn pack_id(arguments: &Value) -> Result<&str> {
    let id = string_arg(arguments, "modpack_id")?;
    if id.len() != 24 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("整合包编号无效：{id}");
    }
    Ok(id)
}

/// The version from `/modpack/{id}/detail`, if this player may see it.
async fn load(context: &Context, arguments: &Value) -> Result<Target> {
    let id = pack_id(arguments)?.to_owned();
    let name = string_arg(arguments, "version")?.to_owned();
    let api = signed_in(context).await?.api;
    let detail: Detail = api.get(&format!("/modpack/{id}/detail")).await.context("读取整合包失败")?;
    let uid = api.uid()?;
    let is_author = api.is_dav() || detail.author_id == uid;
    let version = detail
        .versions
        .iter()
        .find(|v| v.name == name && visible(v, &uid, is_author))
        .with_context(|| format!("整合包{}没有版本{name}", detail.name))?;
    Ok(Target {
        manager: can_manage(version, &uid, api.is_dav(), &detail.author_id),
        status: version.status.clone(),
        mods: version.mods.clone(),
        version: version.name.clone(),
        mc_version: crate::local_packs::mc_version_name(&detail.mc_ver).unwrap_or(&detail.mc_ver).to_owned(),
        pack: detail.name,
        pack_id: id,
        api,
    })
}

impl Target {
    /// Mods change only by a manager and on a built version, as `can_mutate` on the version page.
    fn require_changeable(&self) -> Result<()> {
        ensure!(self.manager, "只有版本上传者、整合包作者和davickk可以修改整合包{}的版本{}", self.pack, self.version);
        let note = edit::lock_note(&self.status, false);
        ensure!(note.is_empty(), "{note}");
        ensure!(self.status == "OK", "版本{}构建失败，请先重新构建（modpack_release_manage action=rebuild）", self.version);
        Ok(())
    }

    fn names(&self) -> Vec<String> {
        mod_names(&self.mods)
    }

    fn resolve(&self, wanted: &[String]) -> Result<Vec<usize>> {
        mod_ops::resolve(&self.mods, wanted, mod_id)
    }

    fn base(&self) -> Value {
        json!({"modpack_id": self.pack_id, "modpack": self.pack, "version": self.version})
    }
}

/// `platform:project_id:file_id`, which the server's `ModRef` names.
fn mod_id(m: &Mod) -> String {
    format!("{}:{}:{}", m.platform.trim(), m.project_id.trim(), m.file_id.trim())
}

/// The slug when no other mod of the version has it, else the full id.
fn mod_names(mods: &[Mod]) -> Vec<String> {
    let mut slugs: HashMap<String, usize> = HashMap::new();
    for m in mods {
        *slugs.entry(m.slug.trim().to_lowercase()).or_default() += 1;
    }
    mods.iter()
        .map(|m| {
            let slug = m.slug.trim();
            if !slug.is_empty() && slugs[&slug.to_lowercase()] == 1 { slug.to_owned() } else { mod_id(m) }
        })
        .collect()
}

pub(super) async fn list(context: &Context, arguments: &Value) -> Result<Value> {
    let side = optional_string(arguments, "side")?
        .map(|s| if s.eq_ignore_ascii_case("unknown") { Ok(Side::Unknown) } else { parse_side(s) })
        .transpose()?;
    let query = optional_string(arguments, "query")?.map(str::to_lowercase);
    let target = load(context, arguments).await?;
    let names = target.names();
    let count = |side: Side| target.mods.iter().filter(|m| m.side == side).count();
    let rows: Vec<Value> = target
        .mods
        .iter()
        .zip(&names)
        .filter(|(m, _)| side.is_none_or(|s| m.side == s))
        .filter(|(m, name)| {
            query.as_deref().is_none_or(|q| name.to_lowercase().contains(q) || m.slug.to_lowercase().contains(q) || m.project_id.to_lowercase() == q)
        })
        .map(|(m, name)| {
            json!({"name": name, "side": side_name(m.side), "platform": m.platform, "project_id": m.project_id, "file_id": m.file_id})
        })
        .collect();
    let mut value = target.base();
    value["status"] = json!(target.status);
    value["can_manage"] = json!(target.manager);
    value["total"] = json!(target.mods.len());
    value["counts"] = json!({"both": count(Side::Both), "client": count(Side::Client), "server": count(Side::Server), "unknown": count(Side::Unknown)});
    value["filter"] = json!({"side": side.map(side_name), "query": query});
    value["mods"] = json!(rows);
    Ok(value)
}

fn names_arg(arguments: &Value) -> Result<Vec<String>> {
    match arguments.get("mods") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).context("参数mods必须是Mod名称的数组"))
            .collect(),
        None | Some(Value::Null) => bail!("缺少参数mods"),
        Some(_) => bail!("参数mods必须是Mod名称的数组"),
    }
}

pub(super) async fn edit(context: &Context, arguments: &Value) -> Result<Value> {
    let Some(Value::Array(changes)) = arguments.get("changes") else { bail!("参数changes必须是数组") };
    ensure!(!changes.is_empty(), "参数changes不能为空");
    let target = load(context, arguments).await?;
    target.require_changeable()?;
    let wanted: Vec<String> = changes
        .iter()
        .map(|c| c.get("mod").and_then(Value::as_str).map(str::to_owned).context("changes的每一项都需要mod"))
        .collect::<Result<_>>()?;
    let indices = target.resolve(&wanted)?;
    let names = target.names();
    let mut items = Vec::new();
    for (change, index) in changes.iter().zip(&indices) {
        let m = &target.mods[*index];
        items.push(mod_ops::replacement(m, &names[*index], change)?);
    }
    let body = serde_json::to_value(&items)?;
    target.api.server().put::<Value>(&edit::batch_path(&target.pack_id, &target.version), Some(&body)).await.context("修改Mod失败")?;
    let mut value = target.base();
    value["changed"] = json!(indices.iter().map(|i| names[*i].clone()).collect::<Vec<_>>());
    Ok(value)
}

pub(super) async fn delete(context: &Context, arguments: &Value) -> Result<Value> {
    let wanted = names_arg(arguments)?;
    let target = load(context, arguments).await?;
    target.require_changeable()?;
    let indices = target.resolve(&wanted)?;
    let refs: Vec<edit::ModRef> = indices.iter().map(|i| edit::ModRef::of(&target.mods[*i])).collect();
    let body = serde_json::to_value(&refs)?;
    target.api.server().delete::<Value>(&edit::batch_path(&target.pack_id, &target.version), Some(&body)).await.context("删除Mod失败")?;
    let names = target.names();
    let mut value = target.base();
    value["deleted"] = json!(indices.iter().map(|i| names[*i].clone()).collect::<Vec<_>>());
    Ok(value)
}

pub(super) async fn delete_version(context: &Context, arguments: &Value) -> Result<Value> {
    let target = load(context, arguments).await?;
    ensure!(target.manager, "只有版本上传者、整合包作者和davickk可以删除整合包{}的版本{}", target.pack, target.version);
    target.api.server().delete::<Value>(&edit::version_path(&target.pack_id, &target.version), None).await.context("删除版本失败")?;
    Ok(target.base())
}

pub(super) async fn rebuild(context: &Context, arguments: &Value) -> Result<Value> {
    let target = load(context, arguments).await?;
    ensure!(target.manager, "只有版本上传者、整合包作者和davickk可以重新构建整合包{}的版本{}", target.pack, target.version);
    let note = edit::lock_note(&target.status, false);
    ensure!(note.is_empty(), "{note}");
    let path = format!("{}/rebuild", edit::version_path(&target.pack_id, &target.version));
    target.api.server().post_empty::<Value>(&path).await.context("重新构建失败")?;
    Ok(target.base())
}

/// Jars to add: absolute paths of existing `.jar` files, each once.
fn jar_paths(arguments: &Value) -> Result<Vec<std::path::PathBuf>> {
    let Some(Value::Array(items)) = arguments.get("jar_paths") else { bail!("参数jar_paths必须是jar文件完整路径的数组") };
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for item in items {
        let path = std::path::PathBuf::from(item.as_str().context("参数jar_paths必须是jar文件完整路径的数组")?.trim());
        mod_ops::check_jar(&path)?;
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    ensure!(!paths.is_empty(), "参数jar_paths不能为空");
    Ok(paths)
}

/// `添加版本Mod` as a launcher task: the version page's matching (`edit::match_jars`,
/// `edit::filter_for_adding`), then one batch add. The done message names what was added and
/// what was left out.
pub(super) async fn add(context: &Context, arguments: &Value) -> Result<Value> {
    let paths = jar_paths(arguments)?;
    let side = optional_string(arguments, "side")?.map(parse_side).transpose()?;
    let target = load(context, arguments).await?;
    target.require_changeable()?;
    let runtime = tokio::runtime::Handle::current();
    let title = format!("添加Mod到{} {}", target.pack, target.version);
    let dedupe = format!("modpack-version-mod-add:{}:{}", target.pack_id, target.version);
    let jars = paths.len();
    let mut value = target.base();
    let Target { api, pack_id, version, mods: existing, mc_version, .. } = target;
    let worker = runtime.clone();
    let task = context.tasks.submit_steps(&runtime, title, dedupe, &["识别Mod", "添加到版本"], move |ctx| {
        ctx.step(0);
        let catalog = std::sync::Arc::new(crate::catalog::Catalog::new(api.public_http(), &crate::paths::data_dir()));
        let phase = |text: String| ctx.progress(text, None);
        let (found, mut rejected) = edit::match_jars(&worker, &catalog, &paths, &mc_version, &phase)?;
        let filtered = edit::filter_for_adding(found, &existing);
        rejected.extend(filtered.rejected);
        let mut accepted = filtered.accepted;
        if let Some(side) = side {
            accepted.iter_mut().for_each(|m| m.side = side);
        }
        let left_out = if rejected.is_empty() { String::new() } else { format!("；未添加：{}", rejected.join("；")) };
        ensure!(!accepted.is_empty(), "没有可添加的Mod{left_out}");
        ctx.step(1);
        let body = serde_json::to_value(&accepted)?;
        worker.block_on(api.server().post::<Value>(&edit::batch_path(&pack_id, &version), &body)).context("添加Mod失败")?;
        let added: Vec<&str> = accepted.iter().map(|m| m.slug.as_str()).collect();
        ctx.finish(format!("已添加{}个Mod：{}{left_out}", accepted.len(), added.join("、")));
        Ok(())
    });
    value["task_id"] = json!(task);
    value["jars"] = json!(jars);
    Ok(value)
}

pub(super) async fn edit_info(context: &Context, a: &Value) -> Result<Value> {
    use crate::plaza::author::{InfoDraft, is_author};
    let id = string_arg(a, "modpack_id")?;
    if id.len() != 24 {
        let pack = uuid::Uuid::parse_str(id).context("V2整合包编号无效")?;
        let change = v2_change(pack, a)?;
        let api = signed_in(context).await?.api;
        let result: Value = api.pack_request(reqwest::Method::POST, &format!("/modpacks/{pack}/manage"),
            Some(&serde_json::to_vec(&change)?)).await?;
        return Ok(json!({"modpack_id":pack,"updated":change,"result":result}));
    }
    ensure!(a.get("v2").is_none(), "V2管理操作需要V2整合包编号");
    let id = pack_id(a)?;
    let api = signed_in(context).await?.api;
    let detail: Detail = api.get(&format!("/modpack/{id}/detail")).await?;
    ensure!(is_author(&detail, &api.uid()?, api.is_dav()), "无权修改整合包信息");
    let mut form = InfoDraft::of(&detail);
    let original = form.clone();
    for (field, slot) in [("name", &mut form.name), ("icon_url", &mut form.icon_url), ("source_url", &mut form.source_url), ("info", &mut form.info)]
    {
        if let Some(value) = optional_string(a, field)? {
            *slot = value.into();
        }
    }
    if let Some(categories) = a.get("categories") {
        form.categories = serde_json::from_value(categories.clone())?;
        ensure!(crate::upload::draft::unknown_categories(&form.categories).is_empty(), "分类无效");
    }
    ensure!(form != original, "没有修改整合包信息");
    form.check().map_err(anyhow::Error::msg)?;
    if form.icon_url != original.icon_url {
        crate::upload::draft::icon_is_image(&api.public_http(), &form.icon_url).await?;
    }
    api.server().put::<Value>(&format!("/modpack/{id}/options"), Some(&form.body())).await?;
    Ok(json!({"modpack_id":id,"updated":form.body()}))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag="action", rename_all="snake_case", deny_unknown_fields)]
enum V2Change {
    Info { metadata: rdi_modpack::PackInfo },
    Visibility { value: rdi_modpack::Visibility },
    Contributions { open: bool },
    Maintainer { #[serde(rename(serialize="accountId"))] account_id: uuid::Uuid, enabled: bool },
    Yank {
        #[serde(rename(serialize="versionId"))] version_id: uuid::Uuid,
        #[serde(rename(serialize="revId"))] rev_id: Option<i32>,
    },
}

fn v2_change(pack: uuid::Uuid, arguments: &Value) -> Result<V2Change> {
    ensure!(pack.get_version_num() == 7, "V2整合包编号无效");
    if arguments.get("v2").is_none() {
        let metadata = rdi_modpack::PackInfo {
            name: arguments.get("name").map(|_| string_arg(arguments,"name").map(str::to_owned)).transpose()?,
            summary: arguments.get("info").map(|v|serde_json::from_value(v.clone())).transpose()?,
            icon_url: arguments.get("icon_url").map(|v|serde_json::from_value(v.clone())).transpose()?,
            source_url: arguments.get("source_url").map(|v|serde_json::from_value(v.clone())).transpose()?,
            categories: arguments.get("categories").map(|v|serde_json::from_value(v.clone())).transpose()?,
        };
        metadata.check()?;
        if let Some(icon) = &metadata.icon_url {
            crate::upload::draft::icon_address(icon)?;
        }
        return Ok(V2Change::Info {metadata});
    }
    ensure!(arguments.as_object().is_some_and(|a| a.len() == 2), "V2管理只接受单项操作");
    let change: V2Change = serde_json::from_value(arguments.get("v2").context("请提供args.v2管理操作")?.clone())?;
    ensure!(!matches!(change,V2Change::Info {..}), "请通过args直接修改整合包信息");
    if let V2Change::Yank {version_id,rev_id} = &change {
        rdi_modpack::Revision { modpack_id: pack, version_id: *version_id, rev_id: rev_id.unwrap_or(1) }.validate()?;
    }
    Ok(change)
}

#[cfg(test)]
mod v2_tests {
    use super::*;
    #[test]
    fn management_restricts_operations_and_translates_identifiers() {
        let pack = uuid::Uuid::now_v7();
        let version = uuid::Uuid::now_v7();
        let edited = v2_change(pack,&json!({"modpack_id":pack,"name":"新名字","categories":["TECH"],"source_url":""})).unwrap();
        let body = serde_json::to_value(edited).unwrap();
        assert_eq!(body["action"],"info");
        assert_eq!(body["metadata"]["sourceUrl"],"");
        assert_eq!(body["metadata"]["name"],"新名字");
        assert!(v2_change(pack,&json!({"modpack_id":pack})).is_err());
        assert!(v2_change(pack,&json!({"modpack_id":pack,"icon_url":"http://example.org/fake"})).is_err());
        let convert = |args: Value| v2_change(pack,&json!({"modpack_id":pack,"v2":args})).map(|c|serde_json::to_value(c).unwrap());
        assert_eq!(convert(json!({"action":"visibility","value":"unlisted"})).unwrap()["value"],"unlisted");
        assert_eq!(convert(json!({"action":"contributions","open":false})).unwrap()["open"],false);
        assert_eq!(convert(json!({"action":"maintainer","account_id":pack,"enabled":true})).unwrap()["accountId"],pack.to_string());
        assert_eq!(convert(json!({"action":"yank","version_id":version,"rev_id":2})).unwrap()["revId"],2);
        for action in ["purge","block","unknown"] {
            assert!(convert(json!({"action":action,"version_id":version,"rev_id":1})).is_err());
        }
        assert!(convert(json!({"action":"yank","version_id":version,"rev_id":0})).is_err());
        assert!(convert(json!({"action":"contributions","open":false,"value":"listed"})).is_err());
    }
}

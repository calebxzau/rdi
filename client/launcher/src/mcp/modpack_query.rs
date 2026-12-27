//! Read-only access to the RDI plaza and the versions visible to the signed-in player.
use super::tools::{Context, signed_in, string_arg};
use crate::{
    import::scanner,
    local_packs::mc_version_name,
    pack_install::{self, State},
    plaza::{
        author::is_author,
        model::{Detail, PAGE_SIZE, Page, next_offset, pack_id, visible_versions},
    },
};
use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;
use crate::modpack_v2::{self, catalog};
use uuid::Uuid;
use serde_json::{Value, json};
use std::{collections::HashSet, fmt::Write as _};

pub(super) fn schema(name: &str) -> Value {
    match name {
        "modpack_search" => json!({
            "type": "object", "additionalProperties": false,
            "properties": {
                "source": {"type":"string","enum":["all","v1","v2"],"default":"all"},
                "scope":{"type":"string","enum":["listed","mine"],"description":"Use source=v2 scope=mine for owned or maintained packs, including unlisted ones."},
                "before": {"type":"string","description":"V2 cursor. Continue with source=v2."},
                "keyword": {"type": "string", "description": "Text in the modpack name or description."},
                "mc_version": {"type": "string", "description": "Minecraft version, e.g. 1.20.1 or 1.21.1."},
                "loader": {"type": "string", "description": "forge, fabric or neoforge, case-insensitive."},
                "offset": {"type": "integer", "minimum": 0, "maximum": i32::MAX, "default": 0,
                    "description": "Use the previous page's next_offset with the same filters."}
            }
        }),
        "modpack_version_list" => json!({
            "type": "object", "additionalProperties": false, "required": ["modpack_id"],
            "properties": {"modpack_id": {"type": "string", "minLength": 1,
                "description": "The RDI modpack ID from modpack_query action=search."}}
        }),
        _ => unreachable!("unknown modpack query"),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Search {
    source: String,
    scope: String,
    before: Option<Uuid>,
    keyword: String,
    mc_version: String,
    loader: String,
    offset: i32,
}

impl Search {
    fn query(&self) -> Result<Vec<(&'static str, String)>> {
        ensure!(matches!(self.source.as_str(), ""|"v1"|"v2"|"all"),"source must be v1, v2 or all.");
        ensure!(matches!(self.scope.as_str(), ""|"listed") || self.scope=="mine" && self.source=="v2","Use scope=mine with source=v2.");
        ensure!(self.before.is_none() || self.source=="v2","Use before with source=v2.");
        ensure!(self.source!="v2" || self.offset==0,"V2 uses before instead of offset.");
        ensure!(self.offset >= 0, "offset must be a non-negative integer.");
        let mut query = vec![("offset", self.offset.to_string()), ("limit", PAGE_SIZE.to_string())];
        let keyword = self.keyword.trim();
        if !keyword.is_empty() {
            // Master matches q as a regular expression. Treat the player's keyword as literal text.
            query.push(("q", regex::escape(keyword)));
        }
        let mc = self.mc_version.trim();
        if !mc.is_empty() {
            let version = mc_version_name(&mc.to_ascii_uppercase()).unwrap_or(mc);
            ensure!(
                scanner::RUNTIMES.iter().any(|(v, _, _)| scanner::version_label(v) == version),
                "minecraft must be 1.20.1 or 1.21.1."
            );
            query.push(("mcVer", version.into()));
        }
        let loader = self.loader.trim();
        ensure!(
            loader.is_empty() || scanner::RUNTIMES.iter().any(|(_, l, _)| l.eq_ignore_ascii_case(loader)),
            "loader must be forge, fabric or neoforge."
        );
        Ok(query)
    }
}

pub(super) async fn run(context: &Context, name: &str, arguments: &Value) -> Result<Value> {
    match name {
        "modpack_search" => {
            let search: Search = serde_json::from_value(arguments.clone()).context("Invalid modpack search arguments")?;
            let query = search.query()?;
            let api = signed_in(context).await?.api;
            let v1 = search.source != "v2";
            let v2 = search.source != "v1" && search.offset == 0
                && query.iter().all(|(k, v)| *k != "mcVer" || v == "1.21.1")
                && (search.loader.trim().is_empty() || search.loader.trim().eq_ignore_ascii_case("neoforge"));
            let mut result = json!({"offset":search.offset,"modpacks":[]});
            let mut errors = vec![];
            let mut succeeded = false;
            if v1 {
                match api.get_query("/modpack/search", &query).await.and_then(|page| search_result(context, &search, page)) {
                    Ok(value) => { result = value; succeeded = true; }
                    Err(e) if v2 => errors.push(format!("V1 unavailable ({e})")),
                    Err(e) => return Err(e),
                }
            }
            if v2 {
                let scope = if search.scope == "mine" { "mine" } else { "listed" };
                match catalog::list(&api, scope, search.keyword.trim(), search.before, PAGE_SIZE as u32).await {
                    Ok(page) => {
                        result["next_before"] = json!(page.next);
                        let rows = result["modpacks"].as_array_mut().unwrap();
                        for card in page.items {
                            let (install, task) = match (card.version_id, card.rev_id) {
                                (Some(version_id), Some(rev_id)) => v2_state(context, rdi_modpack::Revision {modpack_id:card.modpack_id, version_id, rev_id}),
                                _ => ("unavailable",None),
                            };
                            rows.push(json!({"source":"v2","modpack_id":card.modpack_id,"name":card.name,
                                "author":card.owner_id, "visibility":card.status, "categories":card.categories, "source_url":card.source_url,"mc_version":"1.21.1","loader":"neoforge",
                                "latest_version":card.version_name,"version_id":card.version_id,"rev_id":card.rev_id,
                                "can_contribute":card.can_contribute,"can_manage":card.can_manage,
                                "updated_at":card.published_at.and_then(|ms|uploaded_at(ms as u64)),
                                "install":install,"task_id":task}));
                        }
                    }
                    Err(e) if succeeded => errors.push(format!("V2 unavailable ({e})")),
                    Err(e) => return Err(e.context(errors.join(", "))),
                }
            }
            result["warnings"] = json!(errors);
            Ok(result)
        }
        "modpack_version_list" => {
            let id = string_arg(arguments, "modpack_id")?;
            ensure!(arguments.as_object().is_some_and(|obj| obj.len() == 1), "Only modpack_id is accepted.");
            if let Ok(pack) = Uuid::parse_str(id) {
                ensure!(pack.get_version_num() == 7, "V2 needs a UUIDv7.");
                let api = signed_in(context).await?.api;
                let mut rows = vec![];
                for v in catalog::versions(&api,pack).await? {
                    let r = rdi_modpack::Revision{modpack_id:pack,version_id:v.version_id,rev_id:v.rev_id};
                    let (install, task) = v2_state(context,r);
                    rows.push(json!({"version":v.name,"version_id":v.version_id,"rev_id":v.rev_id,"status":"ready",
                        "size":crate::packs::human_file_size(v.size as u64),"can_revise":v.can_revise,"install":install,
                        "uploaded_at":uploaded_at(v.published_at as u64),"task_id":task,"uploader_id":v.uploader_id,
                        "rev_uploader_id":v.rev_uploader_id}));
                }
                return Ok(json!({"source":"v2","modpack_id":pack,"mc_version":"1.21.1","loader":"neoforge","versions":rows}));
            }
            ensure!(pack_id(id), "modpack_id must be an ObjectId or V2 UUID.");
            let api = signed_in(context).await?.api;
            let detail: Detail = api.get(&format!("/modpack/{id}/detail")).await?;
            version_result(context, id, &detail, &api.uid()?, api.is_dav())
        }
        _ => unreachable!("unknown modpack query"),
    }
}

fn v2_state(context: &Context,r:rdi_modpack::Revision) -> (&'static str,Option<String>) {
    if let Some(task) = context.tasks.active(&crate::plaza::v2::task_key(r)) {
        return ("installing",Some(task));
    }
    let dir = modpack_v2::install::main_dir(&context.versions,r.version_id);
    match modpack_v2::install::installed(&dir) {
        Ok(Some(m)) if m.revision==r => ("installed",None),
        Ok(_) => ("missing",None),
        Err(e) => {
            tracing::warn!(%e,"Cannot inspect Modpack V2 installation");
            ("repair",None)
        }
    }
}

fn installation(context: &Context, id: &str, version: &str) -> Result<(&'static str, Option<String>)> {
    pack_install::check_ids(id, version)?;
    Ok(match pack_install::state_in(&context.tasks, &context.versions, id, version) {
        State::Missing => ("missing", None),
        State::Installing(task) => ("installing", Some(task)),
        State::Installed => ("installed", None),
    })
}

fn uploaded_at(millis: u64) -> Option<String> {
    let time = chrono::DateTime::from_timestamp_millis(i64::try_from(millis).ok()?)?;
    (millis > 0).then(|| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn search_result(context: &Context, search: &Search, page: Page) -> Result<Value> {
    // Master filters q and mcVer before paging. The loader filter applies to the returned page.
    let next = next_offset(search.offset as usize, &page)
        .map(i32::try_from)
        .transpose()
        .context("The next offset exceeds the RDI search limit.")?;
    let loader = search.loader.trim();
    let mut ids = HashSet::new();
    let mut packs = Vec::new();
    for card in page.items {
        if !loader.is_empty() && !card.modloader.eq_ignore_ascii_case(loader) {
            continue;
        }
        if !pack_id(&card.id) || !ids.insert(card.id.to_ascii_lowercase()) {
            continue;
        }
        let (install, task_id) = match &card.latest_version {
            Some(version) => {
                let (state, task_id) = installation(context, &card.id, version)?;
                (Some(state), task_id)
            }
            None => (None, None),
        };
        packs.push(json!({
            "source":"v1", "modpack_id": card.id, "name": card.name, "author": card.author_name,
            "mc_version": mc_version_name(&card.mc_ver).unwrap_or(&card.mc_ver),
            "loader": card.modloader.to_ascii_lowercase(),
            "latest_version": card.latest_version, "install": install, "task_id": task_id,
            "updated_at": uploaded_at(card.last_updated_time), "plays": card.play_count
        }));
    }
    Ok(json!({"modpacks": packs, "offset": search.offset, "next_offset": next}))
}

fn version_result(context: &Context, id: &str, detail: &Detail, uid: &str, is_dav: bool) -> Result<Value> {
    let author = is_author(detail, uid, is_dav);
    let mut versions = Vec::new();
    for version in visible_versions(detail, uid, author) {
        let (install, task_id) = installation(context, id, &version.name)?;
        versions.push(json!({
            "version": version.name, "status": version.status, "mods": version.mods.len(),
            "size": version.total_size.filter(|&bytes| bytes > 0).map(crate::packs::human_file_size),
            "uploaded_at": uploaded_at(version.time),
            "install": install, "task_id": task_id
        }));
    }
    Ok(json!({
        "source":"v1", "modpack_id": id, "name": detail.name, "author": detail.author_name,
        "mc_version": mc_version_name(&detail.mc_ver).unwrap_or(&detail.mc_ver),
        "loader": detail.modloader.to_ascii_lowercase(), "versions": versions
    }))
}

pub(super) fn render(name: &str, value: &Value) -> String {
    let mut out = String::new();
    match name {
        "modpack_search" => {
            let count = value["modpacks"].as_array().map_or(0, Vec::len);
            let _ = write!(out, "RDI plaza, offset={}, matches on this page={count}", value["offset"]);
            super::render::table(&mut out, &value["modpacks"], &[
                "source", "modpack_id", "name", "visibility", "author", "mc_version", "loader", "latest_version", "version_id", "rev_id", "can_contribute", "can_manage", "install", "task_id", "updated_at", "plays",
            ]);
            if let Some(next) = value["next_offset"].as_u64() {
                let _ = write!(out, "\nContinue with source=v1 offset={next} and the same filters.");
            }
            if let Some(next) = value["next_before"].as_str() {
                let _ = write!(out, "\nContinue with source=v2 before={next} and the same filters.");
            }
            for w in value["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let _ = write!(out, "\n{w}");
            }
        }
        "modpack_version_list" => {
            super::render::table(&mut out, &json!([value]), &["modpack_id", "name", "author", "mc_version", "loader"]);
            if value["versions"].as_array().is_some_and(Vec::is_empty) {
                out.push_str("\nNo visible versions.");
            } else {
                super::render::table(&mut out, &value["versions"], &[
                    "version", "version_id", "rev_id", "uploader_id", "rev_uploader_id", "can_revise", "status", "mods", "size", "uploaded_at", "install", "task_id",
                ]);
            }
        }
        _ => unreachable!("unknown modpack query"),
    }
    out.trim_start().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{FakeServer, checked, context_with_ui, runtime, signed_in};

    const PACK: &str = "66c000000000000000000002";
    const ME: &str = "66a000000000000000000001";

    #[test]
    fn v2_search_and_exact_revision_stay_on_the_dm_api() {
        let pack=Uuid::now_v7();
        let version=Uuid::now_v7();
        let owner=Uuid::now_v7();
        let runtime=runtime();
        let (context,ui)=context_with_ui();
        let server=FakeServer::new(vec![
            ("/player/dm-ticket".into(),json!("ticket")),
            ("/modpacks".into(),json!({"next":pack,"items":[{"modpackId":pack,"name":"同名包","summary":"",
                "ownerId":owner,"openContributions":true,"status":"listed","canManage":false,"canContribute":true,
                "versionId":version,"versionName":"1.0","revId":4}]})),
            (format!("/modpacks/{pack}/versions"),json!([{"versionId":version,"name":"1.0","uploaderId":owner,
                "revId":4,"revUploaderId":owner,"uploaderName":"A","revUploaderName":"B","loaderVersion":"21.1.265","note":"","canRevise":true,"publishedAt":1000,"size":4}]))
        ]);
        signed_in(&ui,&server);
        let page=runtime.block_on(checked(&context,"modpack_search",json!({"source":"v2","scope":"mine"})));
        assert!(serde_json::from_value::<Search>(json!({"source":"all","scope":"mine"})).unwrap().query().is_err());
        assert_eq!(page.data["modpacks"][0]["source"],"v2");
        assert_eq!(page.data["next_before"],pack.to_string());
        let listed=runtime.block_on(checked(&context,"modpack_version_list",json!({"modpack_id":pack})));
        assert_eq!(listed.data["versions"][0]["rev_id"],4);
        assert!(listed.text.contains(&version.to_string()));
        assert!(server.hits.lock().unwrap().iter().all(|path| !path.starts_with("/modpack/")));
    }

    #[test]
    fn invalid_arguments_fail_before_sign_in() {
        let runtime = runtime();
        let (context, _) = context_with_ui();
        for args in [
            json!({"keyword": true}), json!({"loader": "quilt"}), json!({"mc_version": "1.19"}),
            json!({"offset": -1}), json!({"offset": 1.5}), json!({"offset": 2147483648u64}),
            json!({"limit": 1}),
        ] {
            let error = runtime.block_on(run(&context, "modpack_search", &args)).unwrap_err();
            assert_ne!(error.to_string(), super::super::tools::NOT_SIGNED_IN);
        }
        for args in [json!({}), json!({"modpack_id": "../other"}), json!({"modpack_id": PACK, "version": "1.0"})] {
            let error = runtime.block_on(run(&context, "modpack_version_list", &args)).unwrap_err();
            assert_ne!(error.to_string(), super::super::tools::NOT_SIGNED_IN);
        }
    }

    #[test]
    fn search_uses_master_filters_and_counts_raw_rows_for_continuation() {
        let args = json!({"keyword": " 魔法+ ", "loader": "Fabric", "mc_version": "1.20.1", "offset": 60});
        let search: Search = serde_json::from_value(args.clone()).unwrap();
        assert_eq!(search.query().unwrap(), [
            ("offset", "60".into()), ("limit", "60".into()), ("q", r"魔法\+".into()), ("mcVer", "1.20.1".into())
        ]);
        let page = json!({"hasMore": true, "items": [
            {"id": PACK, "name": "魔法包", "mcVer": "V201", "modloader": "fabric", "latestVersion": "1.0"},
            {"id": PACK, "name": "魔法包", "mcVer": "V201", "modloader": "fabric"},
            {"id": "66c000000000000000000003", "name": "魔法二", "mcVer": "V201", "modloader": "forge"}
        ]});
        let runtime = runtime();
        let (context, ui) = context_with_ui();
        let server = FakeServer::new(vec![("/modpack/search".into(), page)]);
        signed_in(&ui, &server);
        let result = runtime.block_on(checked(&context, "modpack_search", args));
        assert_eq!(result.data["modpacks"].as_array().unwrap().len(), 1);
        assert_eq!(result.data["modpacks"][0]["install"], "missing");
        assert_eq!(result.data["next_offset"], 63);
        assert!(result.text.contains(PACK) && result.text.contains("魔法包") && result.text.contains("offset=63"));
        let empty = runtime.block_on(checked(&context, "modpack_search", json!({"loader": "neoforge"})));
        assert_eq!(empty.data["modpacks"], json!([]));
        assert!(empty.text.contains("offset=3"));
        assert!(runtime.block_on(run(&context, "modpack_search", &json!({"offset": i32::MAX}))).is_err());
    }

    #[test]
    fn versions_follow_plaza_visibility_and_current_install_state() {
        let runtime = runtime();
        let (mut context, ui) = context_with_ui();
        let dir = crate::test_dir::TestDir::new("rdi-mcp-plaza");
        context.versions = dir.join("versions");
        std::fs::create_dir_all(context.versions.join(format!("{PACK}_1.0/mods"))).unwrap();
        let key = pack_install::task_key(PACK, "2.0");
        let task = context.tasks.begin("Installing".into(), key.clone()).unwrap();
        let detail = json!({
            "name": "甲包", "authorId": "other", "mcVer": "V211", "modloader": "neoforge",
            "versions": [
                {"name": "1.0", "status": "OK", "time": 1000, "totalSize": 1048576},
                {"name": "3.0", "status": "FAIL", "time": 3000, "uploaderId": "other"},
                {"name": "2.0", "status": "BUILDING", "time": 2000, "uploaderId": ME}
            ]
        });
        let server = FakeServer::new(vec![(format!("/modpack/{PACK}/detail"), detail.clone())]);
        signed_in(&ui, &server);
        let result = runtime.block_on(checked(&context, "modpack_version_list", json!({"modpack_id": PACK})));
        let rows = result.data["versions"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["version"], "2.0");
        assert_eq!(rows[0]["install"], "installing");
        assert_eq!(rows[0]["task_id"], context.tasks.active(&key).unwrap());
        assert_eq!(rows[1]["version"], "1.0");
        assert_eq!(rows[1]["install"], "installed");
        assert_eq!(rows[1]["size"], "1.0MB");
        assert_eq!(rows[1]["uploaded_at"], "1970-01-01T00:00:01Z");
        assert!(result.text.contains(PACK) && result.text.contains("甲包") && !result.text.contains("3.0"));
        let detail: Detail = serde_json::from_value(detail).unwrap();
        for (uid, is_dav) in [("other", false), (ME, true)] {
            let result = version_result(&context, PACK, &detail, uid, is_dav).unwrap();
            assert_eq!(result["versions"][0]["version"], "3.0");
        }
        task.complete(Ok(()));
    }
}

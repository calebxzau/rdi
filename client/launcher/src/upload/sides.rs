//! Evidence for the initial upload draft. Only an unambiguous exact match changes a side.
use super::drafts::{Pack, parse_side};
use super::prepare::stable_key;
use super::source::Summary;
use crate::api::server::ServerApi;
use crate::pack_install::mods::{BOTH_SIDE_SLUGS, CLIENT_SIDE_SLUGS, Mod, Side};
use anyhow::{Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Default, Copy, Clone, Deserialize, Serialize)]
pub(super) struct Counts {
    client: u32,
    server: u32,
    both: u32,
}

impl Counts {
    fn unanimous(self) -> Option<Side> {
        match (self.client, self.server, self.both) {
            (1.., 0, 0) => Some(Side::Client),
            (0, 1.., 0) => Some(Side::Server),
            (0, 0, 1..) => Some(Side::Both),
            _ => None,
        }
    }
}

#[derive(serde::Serialize, Debug, Deserialize, Default, Clone)]
struct Matches {
    file: Option<Counts>,
    project: Option<Counts>,
    slug: Option<Counts>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Default, Clone)]
pub(super) struct Evidence {
    local: Option<Counts>,
    master: Matches,
    pub(super) edited: bool,
}

impl Evidence {
    fn exact(&self) -> Option<Counts> {
        self.local.or(self.master.file)
    }

    pub(super) fn source(&self, fixed: Option<&'static str>) -> &'static str {
        if self.edited {
            "manual"
        } else if let Some(reason) = fixed {
            reason
        } else if self.exact().and_then(Counts::unanimous).is_none() {
            "initial"
        } else if self.local.is_some() {
            "local"
        } else {
            "master"
        }
    }

    pub(super) fn view(&self, fixed: Option<&'static str>) -> Value {
        let conflict = self.exact().is_some_and(|c| c.unanimous().is_none());
        let source = self.source(fixed);
        json!({
            "source": source, "conflict": conflict,
            "review": source == "initial",
            "local": self.local, "file": self.master.file,
            "project": self.master.project, "slug": self.master.slug,
        })
    }
}

pub(super) fn fixed(m: &Mod, locked: bool, server_pack: bool, fabric: bool) -> Option<&'static str> {
    if locked {
        Some("jar")
    } else if m.client_only_override || m.client_override_replaced {
        Some("override")
    } else if server_pack {
        Some("server_pack")
    } else if !fabric && (CLIENT_SIDE_SLUGS.contains(&m.normalized_slug().as_str()) || BOTH_SIDE_SLUGS.contains(&m.normalized_slug().as_str())) {
        Some("rule")
    } else {
        None
    }
}

// One vote per pack, with a name fallback for drafts of new packs without an id.
fn local(file: &Path, summary: &Summary, mods: &[&Mod]) -> Result<BTreeMap<String, Evidence>> {
    let db = crate::data_db::read_only(file)?;
    let mut statement = db.prepare(
        "SELECT t.modpack_id,t.modpack_name,h.tested_side
         FROM mod_side_history h JOIN mod_side_test_run t ON t.id=h.run_id
         WHERE h.reusable=1 AND h.platform=?1 AND h.project_id=?2 AND h.file_id=?3
          AND h.hash=?4 AND t.mc_version=?5 AND t.loader=?6
         ORDER BY t.tested_at DESC, t.id DESC",
    )?;
    let loader = summary.loader.to_ascii_lowercase();
    let mut result = BTreeMap::new();
    for m in mods {
        let mut rows = statement.query(params![
            m.platform,
            m.project_id,
            m.file_id,
            m.hash.to_ascii_lowercase(),
            summary.mc_version,
            loader
        ])?;
        let mut seen = HashSet::new();
        let mut counts = Counts::default();
        while let Some(row) = rows.next()? {
            let pack = match row.get::<_, Option<String>>(0)? {
                Some(id) => (true, id),
                None => (false, row.get(1)?),
            };
            if seen.insert(pack) {
                match parse_side(&row.get::<_, String>(2)?)? {
                    Side::Client => counts.client += 1,
                    Side::Server => counts.server += 1,
                    Side::Both => counts.both += 1,
                    Side::Unknown => unreachable!(),
                }
            }
        }
        if !seen.is_empty() {
            result.insert(
                stable_key(m),
                Evidence {
                    local: Some(counts),
                    ..Default::default()
                },
            );
        }
    }
    Ok(result)
}

fn query_key(m: &Mod) -> Option<Value> {
    if !matches!(m.platform.as_str(), "cf" | "mr" | "github") {
        return None;
    }
    let valid = |v: &str| !v.trim().is_empty() && v.len() <= 256;
    let mut key = if valid(&m.project_id) {
        json!({"platform": m.platform, "projectId": m.project_id})
    } else if valid(&m.slug) {
        json!({"platform": m.platform, "slug": m.slug})
    } else {
        return None;
    };
    if valid(&m.file_id) && valid(&m.hash) {
        key["fileId"] = json!(m.file_id);
        key["hash"] = json!(m.hash);
    }
    Some(key)
}

async fn remote(api: &ServerApi, summary: &Summary, missing: &[(String, Value)], results: &mut BTreeMap<String, Evidence>) -> Result<()> {
    for chunk in missing.chunks(512) {
        let body = json!({
            "mcVer": summary.mc_version, "modLoader": summary.loader,
            "mods": chunk.iter().map(|(_,key)| key).collect::<Vec<_>>(),
        });
        let response: Vec<Option<Matches>> = api.post("/modpack/mod-sides", &body).await?;
        ensure!(response.len() == chunk.len(), "分端查询返回数量不符");
        for ((key, _), item) in chunk.iter().zip(response) {
            if let Some(master) = item {
                results.entry(key.clone()).or_default().master = master;
            }
        }
    }
    Ok(())
}

pub(super) async fn apply(pack: &mut Pack, file: &Path, api: &ServerApi) {
    let mods: Vec<_> = pack
        .mods
        .iter()
        .filter(|m| fixed(m, pack.locked.contains(&stable_key(m)), pack.server.is_some(), pack.fabric).is_none())
        .collect();
    if mods.is_empty() {
        return;
    }
    let summary = &pack.loaded.summary;
    let mut results = local(file, summary, &mods).unwrap_or_else(|error| {
        tracing::warn!(error = %format!("{error:#}"), "查询本地Mod分端失败");
        pack.warnings.push("无法读取本地分端记录，继续查询Master".into());
        BTreeMap::new()
    });
    let missing: Vec<_> = mods
        .into_iter()
        .filter(|m| !results.contains_key(&stable_key(m)))
        .filter_map(|m| Some((stable_key(m), query_key(m)?)))
        .collect();
    if let Err(error) = tokio::time::timeout(Duration::from_secs(5), remote(api, summary, &missing, &mut results))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r)
    {
        tracing::warn!(error = %format!("{error:#}"), "查询Master分端失败");
        pack.warnings.push("Master分端查询未完成，未命中项保留初始分端".into());
    }
    for m in &mut pack.mods {
        if let Some(side) = results.get(&stable_key(m)).and_then(Evidence::exact).and_then(Counts::unanimous) {
            m.side = side;
        }
    }
    pack.evidence = results;
}

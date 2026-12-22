use super::*;
use crate::{
    catalog::adapter::cf_loader,
    digests::{Algorithm, Digest},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const PAGE: usize = 50;
const CF_LIMIT: usize = 10_000;
const MAX_OFFSET: usize = 1_000_000;

#[derive(Default, Serialize)]
pub(crate) struct Filters {
    pub minecraft: Option<String>,
    pub loader: Option<String>,
    pub channel: Option<String>,
    pub version: Option<String>,
}

impl Filters {
    fn accepts(&self, row: &Value) -> bool {
        self.minecraft.as_ref().is_none_or(|s| {
            row["minecraft_versions"]
                .as_array()
                .is_some_and(|ls| ls.iter().any(|v| v == s.as_str()))
        }) && self.loader.as_ref().is_none_or(|s| {
            row["loaders"]
                .as_array()
                .is_some_and(|ls| ls.iter().any(|v| v == s.as_str()))
        }) && self.channel.as_ref().is_none_or(|s| row["channel"] == s.as_str())
            && self.version.as_ref().is_none_or(|s| {
                ["version", "filename", "file_id", "name"]
                    .iter()
                    .any(|k| row[*k] == s.as_str())
            })
    }
}

// Offset addresses a remote page. Skip counts source rows, including filtered or malformed rows.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct Position {
    offset: usize,
    skip: usize,
}

impl Position {
    pub fn valid(&self, p: Platform) -> bool {
        (self.offset != 0 || self.skip != 0)
            && match p {
                Platform::Modrinth => self.offset == 0 && self.skip <= MAX_OFFSET,
                Platform::CurseForge => {
                    self.offset < CF_LIMIT && self.skip < PAGE && self.offset + self.skip < CF_LIMIT
                }
            }
    }
}

pub(super) type Key = (ProjectRef, Option<String>, Option<String>, usize);

pub(in crate::catalog) struct Page {
    pub raw: Vec<Value>,
    pub next: Option<usize>,
    pub incomplete_pagination: bool,
}

#[derive(Default)]
pub(crate) struct Listing {
    pub rows: Vec<Value>,
    pub next: Option<Position>,
    pub incomplete: bool,
    pub error: Option<anyhow::Error>,
}

impl Lookup {
    pub(in crate::catalog) async fn file_page(
        &self,
        p: &ProjectRef,
        filters: &Filters,
        offset: usize,
        end: Instant,
    ) -> Result<Arc<Page>> {
        ensure!(
            p.id.len() <= 64 && valid_id(p.platform, &p.id),
            CatalogError::InvalidProject
        );
        ensure!(
            if p.platform == Platform::CurseForge { offset < CF_LIMIT } else { offset == 0 },
            CatalogError::InvalidResponse(p.platform)
        );
        let adapter = self.adapter(p.platform);
        let key = (p.clone(), filters.minecraft.clone(), filters.loader.clone(), offset);
        self.pages
            .get_or_load_until(
                key,
                Some(end),
                |page| {
                    !page.incomplete_pagination && page.raw.iter().all(|raw| {
                        let mut incomplete = false;
                        normalize(&adapter, p, raw, &mut incomplete).is_ok() && !incomplete
                    })
                },
                async {
                    fetch(&adapter, p, filters, offset)
                        .await
                        .map(|page| Some(Arc::new(page)))
                },
            )
            .await?
            .ok_or_else(|| CatalogError::InvalidResponse(p.platform).into())
    }

    pub(crate) async fn files(
        &self,
        p: &ProjectRef,
        filters: &Filters,
        mut pos: Position,
        limit: usize,
        end: Instant,
    ) -> Listing {
        let adapter = self.adapter(p.platform);
        let mut out = Listing::default();
        let mut seen = HashSet::new();
        for _ in 0..10 {
            let page = match self.file_page(p, filters, pos.offset, end).await {
                Ok(page) => page,
                Err(error) => {
                    out.error = Some(error);
                    return out;
                }
            };
            out.incomplete |= page.incomplete_pagination;
            let mut rows: Vec<_> = page.raw.iter().map(|raw| {
                normalize(&adapter, p, raw, &mut out.incomplete).ok()
            }).collect();
            if p.platform == Platform::Modrinth {
                rows.sort_by_cached_key(|row| {
                    std::cmp::Reverse(
                        row.as_ref().and_then(|v| {
                            chrono::DateTime::parse_from_rfc3339(text(v, "published_at")).ok()
                        }),
                    )
                });
            }
            if pos.skip > 0 && pos.skip >= rows.len() {
                out.incomplete = true;
                return out;
            }
            let previous = seen.len();
            for (index, row) in rows.iter().enumerate().skip(pos.skip) {
                let Some(row) = row else {
                    out.incomplete = true;
                    continue;
                };
                if !seen.insert(text(row, "file_id").to_owned()) {
                    out.incomplete = true;
                    continue;
                }
                if filters.accepts(row) {
                    if out.rows.len() == limit {
                        out.next = Some(Position {
                            offset: pos.offset,
                            skip: index,
                        });
                        return out;
                    }
                    out.rows.push(row.clone());
                }
            }
            let Some(offset) = page.next else { return out };
            if previous > 0 && seen.len() == previous && rows.iter().any(Option::is_some) {
                out.incomplete = true;
                return out;
            }
            pos = Position { offset, skip: 0 };
            if out.rows.len() == limit {
                break;
            }
        }
        out.next = Some(pos);
        out
    }
}

async fn fetch(adapter: &Adapter, p: &ProjectRef, f: &Filters, offset: usize) -> Result<Page> {
    let cf = p.platform == Platform::CurseForge;
    let (path, mut query) = if cf {
        (
            format!("mods/{}/files", p.id),
            vec![
                ("index".into(), offset.to_string()),
                ("pageSize".into(), PAGE.min(CF_LIMIT - offset).to_string()),
            ],
        )
    } else {
        (
            format!("project/{}/version", p.id),
            vec![("include_changelog".into(), "false".into())],
        )
    };
    if let Some(mc) = &f.minecraft {
        query.push(if cf {
            ("gameVersion".into(), mc.clone())
        } else {
            ("game_versions".into(), json!([mc]).to_string())
        });
    }
    if let Some(loader) = &f.loader {
        query.push(if cf {
            ("modLoaderType".into(), cf_loader(loader).to_string())
        } else {
            ("loaders".into(), json!([loader]).to_string())
        });
    }
    let mut v = adapter.get(&path, query).await?;
    let invalid = CatalogError::InvalidResponse(p.platform);
    let list = if cf { v.get_mut("data") } else { Some(&mut v) };
    let rows = std::mem::take(
        list.and_then(Value::as_array_mut).ok_or_else(|| invalid.clone())?,
    );
    ensure!(
        rows.len() <= if cf { PAGE.min(CF_LIMIT - offset) } else { MAX_OFFSET },
        invalid
    );
    let mut page = Page {
        raw: rows,
        next: None,
        incomplete_pagination: false,
    };
    if cf {
        let paging = &v["pagination"];
        ensure!(paging["index"].as_u64().is_none_or(|i| i == offset as u64), invalid);
        page.incomplete_pagination = paging["resultCount"]
            .as_u64()
            .is_some_and(|count| count != page.raw.len() as u64);
        let after = offset + page.raw.len();
        match paging["totalCount"].as_u64() {
            Some(total) if total == after as u64 => {}
            Some(total) if total > after as u64 && !page.raw.is_empty() && after < CF_LIMIT => page.next = Some(after),
            _ => page.incomplete_pagination = true,
        }
    }
    Ok(page)
}

// Keep the catalog's primary file selection, validated hashes and relation mapping.
// Never synthesize a CDN link for a file with no public download URL.
fn normalize(adapter: &Adapter, p: &ProjectRef, raw: &Value, incomplete: &mut bool) -> Result<Value> {
    let file = adapter.file(raw, None)?;
    let cf = p.platform == Platform::CurseForge;
    ensure!(
        file.project == *p && valid_id(p.platform, &file.reference.id),
        CatalogError::InvalidResponse(p.platform)
    );
    let entry = if cf {
        raw
    } else {
        let entries = raw["files"]
            .as_array()
            .ok_or(CatalogError::InvalidResponse(p.platform))?;
        entries
            .iter()
            .find(|f| f["primary"] == true)
            .or_else(|| entries.first())
            .ok_or(CatalogError::InvalidResponse(p.platform))?
    };
    let mut digests = json!({});
    for d in &file.digests {
        digests[d.algorithm.suffix()] = json!(d.value);
    }
    if let Some(value) = entry["hashes"]["sha512"].as_str() {
        match Digest::new(Algorithm::Sha512, value) {
            Ok(d) => digests["sha512"] = json!(d.value),
            Err(_) => *incomplete = true,
        }
    }
    let loaders: Vec<_> = if cf {
        file.loaders.iter().map(|s| s.to_ascii_lowercase()).collect()
    } else {
        raw["loaders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    };
    if file.minecraft.iter().all(|s| s.trim().is_empty()) || loaders.is_empty() {
        *incomplete = true;
    }
    let mut dependencies = vec![];
    let raw_deps = raw["dependencies"].as_array();
    if raw_deps.is_some_and(|ds| ds.len() != file.dependencies.len()) {
        *incomplete = true;
    }
    for dep in &file.dependencies {
        let (project_id, file_id) = match &dep.target {
            DependencyTarget::Project(target) => (Some(target.id.as_str()), None),
            DependencyTarget::File(target) => {
                let project = raw_deps
                    .and_then(|ds| ds.iter().find(|d| d["version_id"] == target.id))
                    .and_then(|d| d["project_id"].as_str());
                (project, Some(target.id.as_str()))
            }
        };
        dependencies.push(json!({"project_id":project_id,"file_id":file_id,"kind":format!("{:?}",dep.requirement).to_ascii_lowercase()}));
    }
    let version = file.version.as_deref();
    Ok(json!({
        "platform":if cf {"cf"} else {"mr"},"project_id":p.id,"file_id":file.reference.id,"filename":file.filename,
        "name":file.name,"version":version,"channel":format!("{:?}",file.channel).to_ascii_lowercase(),
        "published_at":raw[if cf {"fileDate"} else {"date_published"}].as_str(),"size":(file.size>0).then_some(file.size),
        "digests":digests,"minecraft_versions":file.minecraft,"loaders":loaders,"dependencies":dependencies,
        "url":url(&entry[if cf {"downloadUrl"} else {"url"}])
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_get_cursor_positions_are_platform_specific() {
        let cf = Platform::CurseForge;
        let mr = Platform::Modrinth;
        assert!(Position { offset: 9999, skip: 0 }.valid(cf));
        assert!(!Position { offset: 9999, skip: 1 }.valid(cf));
        assert!(
            !Position {
                offset: usize::MAX,
                skip: 1
            }
            .valid(cf)
        );
        assert!(!Position { offset: 1, skip: 1 }.valid(mr));
        assert!(Position { offset: 0, skip: 200 }.valid(mr));
        assert!(!Position::default().valid(mr));
    }
}

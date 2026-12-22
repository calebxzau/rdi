//! Read-only single-project metadata. Verify identity before using any returned ID in a path.
mod files;
pub(crate) use files::{Filters, Position};

use super::{
    adapter::{Adapter, text},
    cache::MemoryCache,
    models::*,
    search::valid_id,
    transport::Transport,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

const TTL: Duration = Duration::from_secs(600);

pub(crate) struct Lookup {
    transport: Arc<dyn Transport>,
    projects: MemoryCache<(Platform, String, bool), Arc<Details>>,
    extras: MemoryCache<ProjectRef, Arc<Value>>,
    pages: MemoryCache<files::Key, Arc<files::Page>>,
    releases: MemoryCache<FileRef, Arc<Value>>,
}

pub(crate) struct Details {
    pub project: Project,
    pub info: Value,
    pub body: Option<String>,
    pub distribution_restricted: bool,
}

pub(crate) fn valid_slug(s: &str) -> bool {
    !s.starts_with('.')
        && !s.ends_with('.')
        && (1..=128).contains(&s.len())
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

pub(crate) fn valid_minecraft(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_digit())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

pub(super) fn url(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        reqwest::Url::parse(s).is_ok_and(|u| {
            matches!(u.scheme(), "https" | "http")
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
    })
}

fn names<'a>(list: &'a Value, key: &str) -> Vec<&'a str> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item[key].as_str())
        .collect()
}

impl Lookup {
    pub(crate) fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            projects: MemoryCache::new(TTL, Duration::ZERO, 128),
            extras: MemoryCache::new(TTL, Duration::ZERO, 128),
            pages: MemoryCache::new(TTL, Duration::ZERO, 32),
            releases: MemoryCache::new(TTL, Duration::ZERO, 64),
        }
    }

    fn adapter(&self, platform: Platform) -> Adapter {
        Adapter {
            platform,
            transport: self.transport.clone(),
        }
    }

    pub(crate) async fn project(
        &self,
        platform: Platform,
        selector: &str,
        slug: bool,
        end: Instant,
    ) -> Result<Arc<Details>> {
        ensure!(
            if slug {
                valid_slug(selector)
            } else {
                valid_id(platform, selector)
            },
            CatalogError::InvalidProject
        );
        let adapter = self.adapter(platform);
        let cf = platform == Platform::CurseForge;
        self.projects
            .get_or_load_until((platform, selector.into(), slug), Some(end), |_| true, async {
                let key = if cf && slug {
                    cf_id(&adapter, selector).await?
                } else {
                    selector.into()
                };
                let path = if cf {
                    format!("mods/{key}")
                } else {
                    format!("project/{key}")
                };
                let response = adapter.get(&path, vec![]).await?;
                let v = if cf { &response["data"] } else { &response };
                let p = adapter.project(v)?;
                ensure!(
                    p.kind == ContentType::Mod
                        && (!cf || v["gameId"] == 432)
                        && p.reference.id.len() <= 64
                        && valid_id(platform, &p.reference.id)
                        && valid_slug(&p.slug)
                        && !p.name.trim().is_empty()
                        && ((!cf && slug) || p.reference.id == key)
                        && (!slug || p.slug == selector),
                    CatalogError::InvalidProject
                );
                let info = metadata(&p, v);
                Ok(Some(Arc::new(Details {
                    project: p,
                    info,
                    body: v["body"].as_str().map(str::to_owned),
                    distribution_restricted: cf && v["allowModDistribution"] == false,
                })))
            })
            .await?
            .ok_or_else(|| CatalogError::NotFound(platform).into())
    }

    /// Retain the original download permission, public URL and all hashes. The
    /// install adapter can synthesize a CDN link, which is not valid for inspection.
    pub(crate) async fn release(&self, file: FileRef, end: Instant) -> Result<Option<Arc<Value>>> {
        let platform = file.platform;
        let invalid = CatalogError::InvalidResponse(platform);
        ensure!(file.id.len() <= 64 && valid_id(platform, &file.id), invalid);
        let matches_id = |row: &Value| match platform {
            Platform::CurseForge => row["id"].as_u64().is_some_and(|id| id.to_string() == file.id),
            Platform::Modrinth => row["id"] == file.id.as_str(),
        };
        self.releases.get_or_load_until(file.clone(), Some(end), |row| matches_id(row), async {
            let mut rows = match platform {
                Platform::CurseForge => {
                    let id = file.id.parse::<u64>()?;
                    self.transport.request(platform, reqwest::Method::POST, "mods/files", vec![],
                        Some(json!({"fileIds":[id]}))).await?.get_mut("data")
                        .map(Value::take).ok_or_else(|| invalid.clone())?
                }
                Platform::Modrinth => {
                    self.adapter(platform).get("versions", vec![("ids".into(), json!([file.id]).to_string())]).await?
                }
            };
            let rows = rows.as_array_mut().ok_or(invalid.clone())?;
            ensure!(rows.len() <= 1, invalid);
            Ok(rows.pop().map(Arc::new))
        }).await
    }

    /// The extra endpoint can fail without losing the base metadata.
    pub(crate) async fn extra(&self, p: &ProjectRef, end: Instant) -> Result<Arc<Value>> {
        let adapter = self.adapter(p.platform);
        let invalid = CatalogError::InvalidResponse(p.platform);
        self.extras
            .get_or_load_until(p.clone(), Some(end), |_| true, async {
                let extra = match p.platform {
                    Platform::CurseForge => {
                        let mut v = adapter.get(&format!("mods/{}/description", p.id), vec![]).await?;
                        ensure!(v["data"].is_string(), invalid);
                        v["data"].take()
                    }
                    Platform::Modrinth => {
                        let v = adapter.get(&format!("project/{}/members", p.id), vec![]).await?;
                        let members = v.as_array().ok_or_else(|| invalid.clone())?;
                        let mut authors = vec![];
                        for member in members {
                            let user = &member["user"];
                            let name = user["username"]
                                .as_str()
                                .or_else(|| user["name"].as_str())
                                .filter(|s| !s.trim().is_empty())
                                .ok_or_else(|| invalid.clone())?;
                            authors.push(name);
                        }
                        json!(authors)
                    }
                };
                Ok(Some(Arc::new(extra)))
            })
            .await?
            .ok_or_else(|| CatalogError::NotFound(p.platform).into())
    }
}

async fn cf_id(adapter: &Adapter, slug: &str) -> Result<String> {
    let v = adapter
        .get(
            "mods/search",
            vec![
                ("gameId".into(), "432".into()),
                ("classId".into(), "6".into()),
                ("slug".into(), slug.into()),
            ],
        )
        .await?;
    let rows = v["data"]
        .as_array()
        .ok_or(CatalogError::InvalidResponse(adapter.platform))?;
    let mut exact = rows
        .iter()
        .filter(|r| text(r, "slug") == slug && r["gameId"] == 432 && r["classId"] == 6);
    let row = exact.next().ok_or(CatalogError::NotFound(adapter.platform))?;
    let id = adapter.project(row)?.reference.id;
    ensure!(
        exact.next().is_none() && id.len() <= 64 && valid_id(adapter.platform, &id),
        CatalogError::InvalidProject
    );
    Ok(id)
}

fn metadata(p: &Project, v: &Value) -> Value {
    let cf = p.reference.platform == Platform::CurseForge;
    let mut info = json!({
        "name":p.name,"slug":p.slug,"summary":p.summary,"description":null,
        "icon_url":p.icon,"license":v["license"],
        "created_at":v["dateCreated"].as_str(),
        "downloads":v[if cf {"downloadCount"} else {"downloads"}].as_u64(),
        "published_at":v[if cf {"dateReleased"} else {"published"}].as_str(),
        "updated_at":v[if cf {"dateModified"} else {"updated"}].as_str(),
        "environment":{"client":v["client_side"].as_str(),"server":v["server_side"].as_str()},
        "minecraft_versions":v["game_versions"].as_array(),"loaders":v["loaders"].as_array(),
    });
    if cf {
        let links = &v["links"];
        info["website_url"] = json!(
            url(&links["websiteUrl"])
                .map(str::to_owned)
                .unwrap_or_else(|| format!("https://www.curseforge.com/minecraft/mc-mods/{}", p.slug))
        );
        info["source_url"] = json!(url(&links["sourceUrl"]));
        info["wiki_url"] = json!(url(&links["wikiUrl"]));
        info["issues_url"] = json!(url(&links["issuesUrl"]));
        info["authors"] = json!(names(&v["authors"], "name"));
        info["categories"] = json!(names(&v["categories"], "name"));
    } else {
        info["website_url"] = json!(format!("https://modrinth.com/mod/{}", p.slug));
        info["authors"] = json!([]);
        info["categories"] = json!(v["categories"].as_array());
        for key in ["source_url", "wiki_url", "issues_url", "discord_url"] {
            info[key] = json!(url(&v[key]));
        }
    }
    info
}

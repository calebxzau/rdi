//! Read-only platform evidence. No account, upload, install, identity index or disk cache.
use super::{
    adapter::Adapter,
    cache::MemoryCache,
    models::*,
    transport::{HttpTransport, Transport},
};
use anyhow::{Result, ensure};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::OnceCell, time::Instant};

const PROJECTS: usize = 10;
const PAGE: usize = 50;
const MAX_PAGES: usize = 10;
const DISPLAY: usize = 20;
const TTL: Duration = Duration::from_secs(600);
const BUDGET: Duration = Duration::from_secs(20);

type Generation = Arc<OnceCell<Arc<Search>>>;
#[derive(Clone)]
pub struct Handle {
    current: Arc<Mutex<Generation>>,
    build: Arc<dyn Fn() -> Result<Search> + Send + Sync>,
}
impl Handle {
    pub fn new(build: impl Fn() -> Result<Search> + Send + Sync + 'static) -> Self {
        Self {
            current: Default::default(),
            build: Arc::new(build),
        }
    }
    pub fn launcher() -> Self {
        Self::new(|| {
            let dir = crate::paths::data_dir();
            let mut http = HttpTransport::new(crate::api::server::http_client(&dir)?, true);
            http.preference_file = Some(dir.join("config.toml"));
            http.read_only_search = true;
            Ok(Search::new(Arc::new(http)))
        })
    }
    // Callers already in flight finish with their original proxy and caches.
    pub fn invalidate(&self) {
        *self.current.lock().unwrap() = Default::default();
    }
    pub async fn get(&self) -> Result<Arc<Search>> {
        let cell = self.current.lock().unwrap().clone();
        let build = self.build.clone();
        cell.get_or_try_init(|| async move { tokio::task::spawn_blocking(move || build().map(Arc::new)).await? })
            .await
            .cloned()
    }
}

pub struct Source<T> {
    pub platform: Platform,
    pub items: Vec<T>,
    pub truncated: bool,
    pub skipped: usize,
    pub reason: Option<&'static str>,
    pub retry_after_ms: Option<u64>,
}

impl<T> Source<T> {
    fn new(platform: Platform) -> Self {
        Self {
            platform,
            items: vec![],
            truncated: false,
            skipped: 0,
            reason: None,
            retry_after_ms: None,
        }
    }
    fn fail(&mut self, e: anyhow::Error) {
        self.reason = Some(match e.downcast_ref::<CatalogError>() {
            Some(CatalogError::Timeout) => "timeout",
            Some(CatalogError::InvalidProject) => "invalid_project",
            Some(CatalogError::Unauthorized(_)) => "rejected",
            Some(CatalogError::RateLimited(_, ms)) => {
                self.retry_after_ms = *ms;
                "rate_limited"
            }
            Some(CatalogError::Network(_)) => "network",
            _ => "invalid_response",
        });
    }
    pub fn status(&self) -> &'static str {
        if self.reason.is_some() && self.items.is_empty() && self.reason != Some("incomplete_metadata") {
            "error"
        } else if self.reason.is_some() || (self.truncated && self.items.is_empty()) {
            "partial"
        } else if self.items.is_empty() {
            "empty"
        } else {
            "ok"
        }
    }
}

#[derive(Clone)]
struct Page<T> {
    items: Vec<T>,
    next: Option<usize>,
    skipped: usize,
    unknown_end: bool,
}

// Search always starts at zero with relevance ordering. Only CF files vary by offset.
pub struct Search {
    transport: Arc<dyn Transport>,
    queries: MemoryCache<(Platform, String, Option<Target>), Page<Project>>,
    projects: MemoryCache<ProjectRef, Project>,
    files: MemoryCache<(ProjectRef, Target, usize), Page<File>>,
}

pub fn compatible(file: &File, p: &ProjectRef, t: &Target) -> bool {
    file.project == *p
        && file.reference.platform == p.platform
        && file.minecraft.contains(&t.minecraft)
        && file.loaders.iter().any(|l| l.eq_ignore_ascii_case(&t.loader))
        && file.filename.to_ascii_lowercase().ends_with(".jar")
}

pub fn valid_id(platform: Platform, id: &str) -> bool {
    match platform {
        Platform::Modrinth => !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()),
        Platform::CurseForge => id.bytes().all(|c| c.is_ascii_digit()) && id.parse::<u64>().is_ok_and(|n| n > 0),
    }
}
impl Search {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            queries: MemoryCache::new(TTL, Duration::ZERO, 128),
            projects: MemoryCache::new(TTL, Duration::ZERO, 512),
            files: MemoryCache::new(TTL, Duration::ZERO, 64),
        }
    }

    fn adapter(&self, platform: Platform) -> Adapter {
        Adapter {
            platform,
            transport: self.transport.clone(),
        }
    }

    pub async fn projects(&self, query: &str, target: Option<&Target>) -> [Source<Project>; 2] {
        let end = Instant::now() + BUDGET;
        let (mr, cf) = tokio::join!(
            self.find(Platform::Modrinth, query, target, end),
            self.find(Platform::CurseForge, query, target, end)
        );
        [mr, cf]
    }

    async fn find(&self, platform: Platform, query: &str, target: Option<&Target>, end: Instant) -> Source<Project> {
        let mut result = Source::new(platform);
        let adapter = self.adapter(platform);
        let key = (platform, query.to_owned(), target.cloned());
        let page = self
            .queries
            .get_or_load_until(key, Some(end), |p| p.skipped == 0, async {
                let response = adapter.search_response(query, target, Sort::Relevance, 0, PROJECTS).await?;
                let cf = platform == Platform::CurseForge;
                let rows = response[if cf { "data" } else { "hits" }]
                    .as_array()
                    .ok_or(CatalogError::InvalidResponse(platform))?;
                let total = if cf {
                    &response["pagination"]["totalCount"]
                } else {
                    &response["total_hits"]
                };
                let mut seen = HashSet::new();
                let mut items = vec![];
                let mut skipped = 0;
                for row in rows {
                    if cf && row["gameId"].as_u64().is_some_and(|id| id != 432) {
                        continue;
                    }
                    let Ok(p) = adapter.project(row) else {
                        skipped += 1;
                        continue;
                    };
                    if !valid_id(platform, &p.reference.id)
                        || p.name.trim().is_empty()
                        || p.slug.is_empty()
                        || (cf && (!row["gameId"].is_u64() || !row["classId"].is_u64()))
                        || (!cf && !row["project_type"].is_string())
                    {
                        skipped += 1;
                        continue;
                    }
                    if p.kind == ContentType::Mod && seen.insert(p.reference.clone()) {
                        items.push(p);
                    }
                }
                ensure!(
                    rows.is_empty() || skipped < rows.len(),
                    CatalogError::InvalidResponse(platform)
                );
                let more = total.as_u64().is_none_or(|n| n > rows.len() as u64) || items.len() > PROJECTS;
                items.truncate(PROJECTS);
                Ok(Some(Page {
                    items,
                    skipped,
                    next: None,
                    unknown_end: more,
                }))
            })
            .await;
        match page {
            Ok(Some(p)) => {
                result.items = p.items;
                result.truncated = p.unknown_end;
                result.skipped = p.skipped;
                if p.skipped > 0 {
                    result.reason = Some("incomplete_metadata");
                }
            }
            Ok(None) => unreachable!(),
            Err(e) => result.fail(e),
        }
        result
    }

    pub async fn files(&self, project: &ProjectRef, target: &Target) -> Source<File> {
        let end = Instant::now() + BUDGET;
        let adapter = self.adapter(project.platform);
        let mut out = Source::new(project.platform);
        let identity = self
            .projects
            .get_or_load_until(project.clone(), Some(end), |_| true, async {
                let mut found = adapter.projects(std::slice::from_ref(&project.id)).await?;
                if found.is_empty() {
                    return Ok(None);
                }
                let item = found.remove(&project.id).ok_or(CatalogError::InvalidProject)?;
                ensure!(
                    item.reference == *project && item.kind == ContentType::Mod,
                    CatalogError::InvalidProject
                );
                Ok(Some(item))
            })
            .await;
        match identity {
            Ok(Some(_)) => {}
            Ok(None) => {
                out.reason = Some("project_not_found");
                return out;
            }
            Err(e) => {
                out.fail(e);
                return out;
            }
        }
        let mut offset = 0;
        let mut seen = HashSet::new();
        for _ in 0..MAX_PAGES {
            let page = self
                .files
                .get_or_load_until(
                    (project.clone(), target.clone(), offset),
                    Some(end),
                    |p| p.skipped == 0 && !p.unknown_end && p.next.is_none_or(|next| next > offset),
                    async { parse_files(&adapter, project, target, offset).await.map(Some) },
                )
                .await;
            let page = match page {
                Ok(Some(p)) => p,
                Ok(None) => unreachable!(),
                Err(e) => {
                    out.fail(e);
                    break;
                }
            };
            let old = seen.len();
            let count = page.items.len();
            for f in page.items {
                if seen.insert(f.reference.clone()) && compatible(&f, project, target) {
                    out.items.push(f);
                }
            }
            out.skipped += page.skipped;
            out.truncated = page.unknown_end || page.next.is_some();
            if offset > 0 && count > 0 && seen.len() == old {
                out.truncated = true;
                out.reason = Some("pagination_stalled");
                break;
            }
            let Some(next) = page.next else {
                break;
            };
            if next <= offset {
                out.reason = Some("pagination_stalled");
                break;
            }
            if out.items.len() >= DISPLAY {
                break;
            }
            offset = next;
        }
        if out.reason.is_none() && out.skipped > 0 {
            out.reason = Some("incomplete_metadata");
        }
        out.items.sort_by(|a, b| {
            b.published
                .cmp(&a.published)
                .then_with(|| a.reference.id.cmp(&b.reference.id))
        });
        out.truncated |= out.items.len() > DISPLAY;
        out.items.truncate(DISPLAY);
        out
    }
}

async fn parse_files(adapter: &Adapter, project: &ProjectRef, target: &Target, offset: usize) -> Result<Page<File>> {
    let v = adapter.file_response(project, target, offset, PAGE).await?;
    let cf = project.platform == Platform::CurseForge;
    let rows = if cf { &v["data"] } else { &v };
    let rows = rows.as_array().ok_or(CatalogError::InvalidResponse(project.platform))?;
    let mut items = vec![];
    for row in rows {
        let Ok(f) = adapter.file(row, None) else { continue };
        // MR can explicitly name a loader that RDI does not support. That is a
        // legitimate mismatch, while missing loader data leaves the file undecidable.
        let loader_known = if cf {
            !f.loaders.is_empty()
        } else {
            row["loaders"]
                .as_array()
                .is_some_and(|ls| ls.iter().any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())))
        };
        if valid_id(project.platform, &f.reference.id) && f.minecraft.iter().any(|v| !v.trim().is_empty()) && loader_known {
            items.push(f);
        }
    }
    let skipped = rows.len() - items.len();
    ensure!(
        rows.is_empty() || !items.is_empty(),
        CatalogError::InvalidResponse(project.platform)
    );
    let mut page = Page {
        items,
        skipped,
        next: None,
        unknown_end: false,
    };
    if cf {
        let p = &v["pagination"];
        match (p["index"].as_u64(), p["resultCount"].as_u64(), p["totalCount"].as_u64()) {
            (Some(index), Some(count), Some(total)) => {
                let next = offset + rows.len();
                if index != offset as u64 || count != rows.len() as u64 {
                    page.next = Some(offset);
                } else if (next as u64) < total {
                    page.next = Some(next);
                }
            }
            _ => page.unknown_end = true,
        }
    }
    Ok(page)
}

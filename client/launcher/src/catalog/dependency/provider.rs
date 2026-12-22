use super::{Candidate, Failure, Provider, Release};
use crate::catalog::{
    CatalogError, Channel, Dependency, DependencyTarget, File, FileRef, Platform, ProjectRef,
    Target,
    adapter::{file_channel, file_relation, text},
    lookup::{Details, Filters, Lookup, valid_minecraft},
    search::valid_id,
};
use crate::digests::{Algorithm, Digest};
use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};
use tokio::time::Instant;

pub(crate) struct PlatformProvider<'a> {
    lookup: &'a Lookup,
    end: Instant,
}

impl<'a> PlatformProvider<'a> {
    pub(crate) fn new(lookup: &'a Lookup, end: Instant) -> Self {
        Self { lookup, end }
    }

    fn check_deadline(&self) -> Result<(), Failure> {
        if Instant::now() >= self.end {
            return Err(Failure::new("timeout"));
        }
        Ok(())
    }

    async fn project(&self, project: &ProjectRef) -> Result<std::sync::Arc<Details>, Failure> {
        self.check_deadline()?;
        if !valid_ref(project.platform, &project.id) {
            return Err(Failure::new("identity_mismatch"));
        }
        self.lookup
            .project(project.platform, &project.id, false, self.end)
            .await
            .map_err(|error| source_failure(&error, "project_not_found"))
    }

    async fn release(
        &self,
        mut ranked: RankedFile,
        raw: &Value,
        details: &Details,
        incomplete_listing: bool,
    ) -> Result<Release, Failure> {
        let project = &details.project;
        ranked.file.environment = project.environment;
        let file_dependency_owners =
            read_dependencies(&mut ranked.file, raw, &mut ranked.incomplete);
        self.check_deadline()?;
        let counterpart_slug = tokio::time::timeout_at(
            self.end,
            super::counterpart_slug(project.reference.platform, &project.slug),
        )
        .await
        .map_err(|_| Failure::new("timeout"))?;
        Ok(Release {
            file: ranked.file,
            name: project.name.clone(),
            slug: project.slug.clone(),
            counterpart_slug,
            file_dependency_owners,
            incomplete: incomplete_listing || ranked.incomplete,
            distribution_restricted: details.distribution_restricted,
        })
    }
}

impl Provider for PlatformProvider<'_> {
    async fn get_file(&self, file: &FileRef, target: &Target) -> Result<Release, Failure> {
        self.check_deadline()?;
        if !valid_ref(file.platform, &file.id) {
            return Err(Failure::new("identity_mismatch"));
        }
        let raw = self
            .lookup
            .release(file.clone(), self.end)
            .await
            .map_err(|error| source_failure(&error, "file_not_found"))?
            .ok_or_else(|| Failure::new("file_not_found"))?;
        let (actual, project) = read_references(file.platform, &raw)?;
        if actual != *file {
            return Err(Failure::new("identity_mismatch"));
        }
        let ranked = read_file(actual, project, &raw, target)?;
        let details = self.project(&ranked.file.project).await?;
        self.release(ranked, &raw, &details, false).await
    }

    async fn select_file(&self, project: &ProjectRef, target: &Target) -> Result<Release, Failure> {
        let details = self.project(project).await?;
        let filters = Filters {
            minecraft: Some(target.minecraft.clone()),
            loader: Some(target.loader.to_ascii_lowercase()),
            ..Default::default()
        };
        let mut offset = 0;
        let mut seen = BTreeSet::new();
        let mut incomplete = false;
        let mut best: Option<(RankedFile, Value)> = None;
        let mut alphas: Vec<RankedFile> = Vec::new();
        loop {
            self.check_deadline()?;
            let page = self
                .lookup
                .file_page(project, &filters, offset, self.end)
                .await
                .map_err(|error| source_failure(&error, "file_not_found"))?;
            incomplete |= page.incomplete_pagination;
            let previous = seen.len();
            for raw in &page.raw {
                let Ok((file, owner)) = read_references(project.platform, raw) else {
                    incomplete = true;
                    continue;
                };
                if owner != *project || !seen.insert(file.clone()) {
                    incomplete = true;
                    continue;
                }
                let ranked = match read_file(file, owner, raw, target) {
                    Ok(ranked) => ranked,
                    Err(error) if error.code == "target_mismatch" => continue,
                    Err(_) => {
                        incomplete = true;
                        continue;
                    }
                };
                // An undated exact match leaves its position within the channel uncertain.
                incomplete |= ranked.published.is_none();
                if ranked.file.channel == Channel::Alpha {
                    alphas.push(ranked);
                    alphas.sort_by(RankedFile::compare);
                    alphas.truncate(2);
                } else if best
                    .as_ref()
                    .is_none_or(|(current, _)| ranked.compare(current).is_lt())
                {
                    best = Some((ranked, raw.clone()));
                }
            }
            let Some(next) = page.next else { break };
            if seen.len() == previous {
                incomplete = true;
                break;
            }
            offset = next;
        }
        self.check_deadline()?;
        if let Some((ranked, raw)) = best {
            return self.release(ranked, &raw, &details, incomplete).await;
        }
        let code = if incomplete {
            "incomplete_metadata"
        } else if alphas.is_empty() {
            "no_matching_file"
        } else {
            "alpha_only"
        };
        let mut failure = Failure::new(code);
        failure.candidates = alphas
            .into_iter()
            .map(|r| Candidate {
                file: r.file.reference,
                version: r.file.version,
                channel: r.file.channel,
            })
            .collect();
        Err(failure)
    }
}

fn source_failure(error: &anyhow::Error, not_found: &'static str) -> Failure {
    let code = match error.downcast_ref::<CatalogError>() {
        Some(CatalogError::Timeout) => "timeout",
        Some(CatalogError::NotFound(_)) => not_found,
        Some(CatalogError::InvalidProject) => "identity_mismatch",
        Some(CatalogError::Unauthorized(_)) => "rejected",
        Some(CatalogError::Network(_)) => "network",
        Some(CatalogError::RateLimited(_, retry)) => {
            return Failure {
                retry_after_ms: *retry,
                ..Failure::new("rate_limited")
            };
        }
        _ => "incomplete_metadata",
    };
    Failure::new(code)
}

fn valid_ref(platform: Platform, id: &str) -> bool {
    id.len() <= 64 && valid_id(platform, id)
}

fn remote_id(platform: Platform, value: &Value) -> Result<String, Failure> {
    let id = match platform {
        Platform::CurseForge => value.as_u64().map(|n| n.to_string()),
        Platform::Modrinth => value.as_str().map(str::to_owned),
    };
    id.filter(|id| valid_ref(platform, id))
        .ok_or_else(|| Failure::new("incomplete_metadata"))
}

fn read_references(platform: Platform, raw: &Value) -> Result<(FileRef, ProjectRef), Failure> {
    let cf = platform == Platform::CurseForge;
    if cf && raw.get("gameId").is_some_and(|id| id != 432) {
        return Err(Failure::new("identity_mismatch"));
    }
    let file = FileRef {
        platform,
        id: remote_id(platform, &raw["id"])?,
    };
    let project = ProjectRef {
        platform,
        id: remote_id(platform, &raw[if cf { "modId" } else { "project_id" }])?,
    };
    Ok((file, project))
}

struct RankedFile {
    file: File,
    published: Option<DateTime<FixedOffset>>,
    incomplete: bool,
}

impl RankedFile {
    fn compare(&self, other: &Self) -> Ordering {
        self.file
            .channel
            .cmp(&other.file.channel)
            .then_with(|| other.published.cmp(&self.published))
            .then_with(|| self.file.reference.cmp(&other.file.reference))
    }
}

fn read_file(
    reference: FileRef,
    project: ProjectRef,
    raw: &Value,
    target: &Target,
) -> Result<RankedFile, Failure> {
    let cf = reference.platform == Platform::CurseForge;
    let missing = || Failure::new("incomplete_metadata");
    let raw_versions = raw[if cf { "gameVersions" } else { "game_versions" }]
        .as_array()
        .ok_or_else(missing)?;
    let raw_loaders = if cf {
        raw_versions
    } else {
        raw["loaders"].as_array().ok_or_else(missing)?
    };
    let minecraft: Vec<_> = raw_versions
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| valid_minecraft(s))
        .map(str::to_owned)
        .collect();
    let loaders: Vec<_> = raw_loaders
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_ascii_lowercase)
        .filter(|s| {
            if cf {
                matches!(
                    s.as_str(),
                    "forge" | "fabric" | "neoforge" | "quilt" | "liteloader" | "cauldron"
                )
            } else {
                !s.is_empty() && s.trim() == s
            }
        })
        .collect();
    let invalid_tags = raw_versions
        .iter()
        .chain(raw_loaders)
        .any(|s| s.as_str().is_none_or(|s| s.is_empty() || s.trim() != s));
    if minecraft.is_empty() || loaders.is_empty() {
        return Err(missing());
    }
    if !minecraft.contains(&target.minecraft)
        || !loaders
            .iter()
            .any(|loader| loader.eq_ignore_ascii_case(&target.loader))
    {
        return Err(if invalid_tags {
            missing()
        } else {
            Failure::new("target_mismatch")
        });
    }
    let channel = file_channel(reference.platform, raw).map_err(|_| missing())?;
    let entry = if cf {
        raw
    } else {
        let files = raw["files"].as_array().ok_or_else(missing)?;
        let mut primary = files.iter().filter(|f| f["primary"] == true);
        let entry = primary
            .next()
            .or_else(|| files.first())
            .ok_or_else(missing)?;
        if primary.next().is_some() {
            return Err(Failure::new("identity_mismatch"));
        }
        entry
    };
    let filename = text(entry, if cf { "fileName" } else { "filename" });
    if filename.len() > 512
        || filename.contains(['/', '\\', ':'])
        || filename.chars().any(char::is_control)
        || !filename.to_ascii_lowercase().ends_with(".jar")
    {
        return Err(missing());
    }
    let name = text(raw, if cf { "displayName" } else { "name" }).trim();
    let name = if name.is_empty() { filename } else { name };
    let version = if cf {
        name
    } else {
        text(raw, "version_number").trim()
    };
    let date = text(raw, if cf { "fileDate" } else { "date_published" });
    let published = DateTime::parse_from_rfc3339(date).ok();
    let mut incomplete = invalid_tags || published.is_none();
    let digests = read_digests(entry, cf, &mut incomplete);
    Ok(RankedFile {
        file: File {
            reference,
            project,
            name: name.to_owned(),
            version: (!version.is_empty()).then(|| version.to_owned()),
            filename: filename.to_owned(),
            channel,
            published: date.to_owned(),
            size: entry[if cf { "fileLength" } else { "size" }]
                .as_u64()
                .unwrap_or_default(),
            minecraft,
            loaders,
            environment: Default::default(),
            digests,
            dependencies: Vec::new(),
            url: None,
        },
        published,
        incomplete,
    })
}

fn read_digests(entry: &Value, cf: bool, incomplete: &mut bool) -> Vec<Digest> {
    let hashes = &entry["hashes"];
    let mut digests = Vec::new();
    let mut add = |algorithm, value: &Value| match value
        .as_str()
        .and_then(|s| Digest::new(algorithm, s).ok())
    {
        Some(digest) => digests.push(digest),
        None => *incomplete = true,
    };
    if cf {
        let mut sha1 = hashes
            .as_array()
            .into_iter()
            .flatten()
            .filter(|value| value["algo"] == 1);
        if let Some(value) = sha1.next() {
            if sha1.next().is_none() {
                add(Algorithm::Sha1, &value["value"]);
            } else {
                *incomplete = true;
            }
        }
    } else {
        for (algorithm, key) in [(Algorithm::Sha1, "sha1"), (Algorithm::Sha512, "sha512")] {
            if let Some(value) = hashes.get(key) {
                add(algorithm, value);
            }
        }
    }
    digests
}

fn read_dependencies(
    file: &mut File,
    raw: &Value,
    incomplete: &mut bool,
) -> BTreeMap<FileRef, ProjectRef> {
    let mut owners = BTreeMap::new();
    let Some(rows) = raw["dependencies"].as_array() else {
        *incomplete = true;
        return owners;
    };
    let mut conflicting = BTreeSet::new();
    for row in rows {
        let Some((dependency, owner)) = read_dependency(file.reference.platform, row) else {
            *incomplete = true;
            continue;
        };
        if let (DependencyTarget::File(target), Some(owner)) = (&dependency.target, owner)
            && let Some(previous) = owners.insert(target.clone(), owner.clone())
            && previous != owner
        {
            conflicting.insert(target.clone());
            *incomplete = true;
        }
        file.dependencies.push(dependency);
    }
    if !conflicting.is_empty() {
        owners.retain(|file, _| !conflicting.contains(file));
        file.dependencies.retain(|dependency| {
            !matches!(&dependency.target, DependencyTarget::File(file) if conflicting.contains(file))
        });
    }
    owners
}

fn read_dependency(platform: Platform, row: &Value) -> Option<(Dependency, Option<ProjectRef>)> {
    let cf = platform == Platform::CurseForge;
    let requirement = file_relation(platform, row)?;
    let project_id = &row[if cf { "modId" } else { "project_id" }];
    let file_id = &row[if cf { "fileId" } else { "version_id" }];
    let project = if cf || !project_id.is_null() {
        Some(ProjectRef {
            platform,
            id: remote_id(platform, project_id).ok()?,
        })
    } else {
        None
    };
    let (target, owner) = if !file_id.is_null() && !(cf && file_id == 0) {
        (
            DependencyTarget::File(FileRef {
                platform,
                id: remote_id(platform, file_id).ok()?,
            }),
            project,
        )
    } else {
        (DependencyTarget::Project(project?), None)
    };
    Some((
        Dependency {
            target,
            requirement,
        },
        owner,
    ))
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;

//! Resolve one exact public release. The caller never supplies a URL or credentials.
use super::{InspectError as Error, MAX_JAR};
use crate::catalog::{CatalogError, FileRef, Platform, search::Handle};
use serde_json::Value;
use tokio::time::Instant;

#[derive(Clone, Debug)]
pub(super) struct Release {
    pub platform: Platform,
    pub filename: String,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
    pub size: Option<u64>,
    pub url: Option<String>,
}

fn api(error: anyhow::Error, missing: &'static str) -> Error {
    match error.downcast_ref::<CatalogError>() {
        Some(CatalogError::Timeout) => Error::timeout(),
        Some(CatalogError::RateLimited(_, retry)) => Error {
            retry_after_ms: *retry,
            ..Error::new("rate_limited", "Platform rate limit reached.")
        },
        Some(CatalogError::NotFound(_)) => {
            Error::new(missing, "The platform could not find this identifier.")
        }
        Some(CatalogError::Network(_)) => network(),
        Some(CatalogError::InvalidProject) => mismatch(),
        Some(CatalogError::Unauthorized(_)) => unavailable(),
        _ => incomplete(),
    }
}

fn mismatch() -> Error {
    Error::new(
        "identity_mismatch",
        "The returned release does not match the requested project and file.",
    )
}
fn incomplete() -> Error {
    Error::new(
        "incomplete_metadata",
        "Cannot verify the release from incomplete platform data.",
    )
}
fn unavailable() -> Error {
    Error::new(
        "download_unavailable",
        "No permitted public download for this file.",
    )
}
fn network() -> Error {
    Error::new(
        "network",
        "Could not fetch the selected file from the platform.",
    )
}

fn digest(raw: Option<&Value>, len: usize) -> Result<Option<String>, Error> {
    raw.map(|value| {
        value
            .as_str()
            .filter(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase)
            .ok_or_else(incomplete)
    })
    .transpose()
}

pub(super) async fn resolve(
    handle: &Handle,
    args: &Value,
    deadline: Instant,
) -> Result<Release, Error> {
    let platform = if args["platform"] == "cf" {
        Platform::CurseForge
    } else {
        Platform::Modrinth
    };
    let id = args["file_id"].as_str().unwrap();
    let project = args["project_id"].as_str().unwrap();
    let search = handle.get().await.map_err(|_| {
        Error::new(
            "catalog_unavailable",
            "Could not initialize platform lookup.",
        )
    })?;
    search
        .get
        .project(platform, project, false, deadline)
        .await
        .map_err(|e| api(e, "project_not_found"))?;
    let file = search
        .get
        .release(
            FileRef {
                platform,
                id: id.into(),
            },
            deadline,
        )
        .await
        .map_err(|e| api(e, "file_not_found"))?
        .ok_or_else(|| Error::new("file_not_found", "File ID not found."))?;
    let cf = platform == Platform::CurseForge;
    let matches_id = |v: &Value, s: &str| {
        if cf {
            v.as_u64().is_some_and(|id| id.to_string() == s)
        } else {
            v.as_str() == Some(s)
        }
    };
    if !matches_id(&file["id"], id)
        || !matches_id(&file[if cf { "modId" } else { "project_id" }], project)
    {
        return Err(mismatch());
    }
    let entry = if cf {
        &*file
    } else {
        let files = file["files"].as_array().ok_or_else(incomplete)?;
        let mut primary = files.iter().filter(|v| v["primary"] == true);
        let selected = primary
            .next()
            .or_else(|| files.first())
            .ok_or_else(incomplete)?;
        if primary.next().is_some() {
            return Err(mismatch());
        }
        selected
    };
    if let Some(target) = args["minecraft"].as_str() {
        let versions = file[if cf { "gameVersions" } else { "game_versions" }]
            .as_array()
            .ok_or_else(incomplete)?;
        let loaders = if cf {
            versions
        } else {
            file["loaders"].as_array().ok_or_else(incomplete)?
        };
        let has_loader = |loader: &str| {
            loaders
                .iter()
                .filter_map(Value::as_str)
                .any(|s| s.eq_ignore_ascii_case(loader))
        };
        if !versions
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            || !["neoforge", "forge", "fabric", "quilt"]
                .iter()
                .any(|name| has_loader(name))
        {
            return Err(incomplete());
        }
        if !versions.iter().any(|s| s == target) || !has_loader(args["loader"].as_str().unwrap()) {
            return Err(Error::new(
                "target_mismatch",
                "The release does not declare the requested Minecraft and loader.",
            ));
        }
    }
    let name = entry[if cf { "fileName" } else { "filename" }]
        .as_str()
        .ok_or_else(incomplete)?;
    if name.len() > 512
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || !name.to_ascii_lowercase().ends_with(".jar")
    {
        return Err(incomplete());
    }
    let (sha1, sha512) = if cf {
        let mut hashes = entry["hashes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["algo"] == 1);
        let one = digest(hashes.next().map(|d| &d["value"]), 40)?;
        if hashes.next().is_some() {
            return Err(incomplete());
        }
        (one, None)
    } else {
        (
            digest(entry["hashes"].get("sha1"), 40)?,
            digest(entry["hashes"].get("sha512"), 128)?,
        )
    };
    if sha1.is_none() && sha512.is_none() {
        return Err(Error::new(
            "digest_missing",
            "The platform supplied no usable SHA-1 or SHA-512.",
        ));
    }
    let size = entry[if cf { "fileLength" } else { "size" }]
        .as_u64()
        .filter(|&v| v > 0);
    if size.is_some_and(|n| n > MAX_JAR as u64) {
        return Err(super::too_large());
    }
    let url = entry[if cf { "downloadUrl" } else { "url" }]
        .as_str()
        .map(str::to_owned);
    Ok(Release {
        platform,
        filename: name.into(),
        sha1,
        sha512,
        size,
        url,
    })
}

fn approved(platform: Platform, url: &reqwest::Url) -> bool {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    match (platform, url.host_str()) {
        (_, Some("mod.mcimirror.top")) => true,
        (Platform::CurseForge, Some(host)) => host.ends_with(".forgecdn.net"),
        (Platform::Modrinth, Some("cdn.modrinth.com" | "cdn-raw.modrinth.com")) => true,
        _ => false,
    }
}

impl Release {
    pub(super) fn public_url(&self) -> Result<reqwest::Url, Error> {
        self.url
            .as_deref()
            .and_then(|s| reqwest::Url::parse(s).ok())
            .filter(|url| approved(self.platform, url))
            .ok_or_else(unavailable)
    }
    pub(super) async fn download(&self, url: reqwest::Url) -> Result<Vec<u8>, Error> {
        let platform = self.platform;
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 || !approved(platform, attempt.url()) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        });
        let http =
            crate::api::server::http_client_with_redirects(&crate::paths::data_dir(), policy)
                .map_err(|_| network())?;
        let mut response = http
            .get(url)
            .header("Accept-Encoding", "identity")
            .send()
            .await
            .map_err(http_error)?;
        match response.status().as_u16() {
            200 => {}
            429 => {
                let retry = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .and_then(|s| s.checked_mul(1000));
                return Err(Error {
                    retry_after_ms: retry,
                    ..Error::new("rate_limited", "Download rate limit reached.")
                });
            }
            500..=599 => return Err(network()),
            _ => return Err(unavailable()),
        }
        let mut bytes = vec![];
        if let Some(n) = response.content_length() {
            self.check_size(n, true)?;
        }
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            self.check_size((bytes.len() + chunk.len()) as u64, false)?;
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    pub(super) fn check_size(&self, actual: u64, exact: bool) -> Result<(), Error> {
        if actual > MAX_JAR as u64 {
            return Err(super::too_large());
        }
        if self
            .size
            .is_some_and(|n| actual > n || (exact && actual != n))
        {
            return Err(Error::new(
                "size_mismatch",
                "File size differs from platform metadata.",
            ));
        }
        Ok(())
    }
}
fn http_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::timeout()
    } else {
        network()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_download_hosts_and_bound_streaming_without_content_length() {
        let p = Platform::Modrinth;
        for bad in [
            "http://cdn.modrinth.com/test.jar",
            "https://cdn.modrinth.com.example.org/test.jar",
            "https://cdn.modrinth.com@127.0.0.1/test.jar",
            "https://cdn.modrinth.com:8080/test.jar",
            "https://user:pass@cdn.modrinth.com/test.jar",
            "https://edge.forgecdn.net/test.jar",
        ] {
            assert!(!approved(p, &bad.parse().unwrap()), "{bad}");
        }
        let r = Release {
            platform: p,
            filename: "a.jar".into(),
            sha1: None,
            sha512: None,
            size: None,
            url: None,
        };
        assert!(r.check_size(MAX_JAR as u64, false).is_ok());
        assert_eq!(
            r.check_size(MAX_JAR as u64 + 1, false).unwrap_err().code,
            "limit_exceeded"
        );
    }
}

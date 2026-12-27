use crate::Platform;
use anyhow::{Context, Result, ensure};
use std::fmt::Write;

/// Shared application key distributed with the launcher. Mark the HTTP header sensitive.
pub fn curseforge_api_key() -> &'static [u8] {
    &[
        36u8, 50, 97, 36, 49, 48, 36, 55, 87, 87, 86, 49, 87, 69, 76, 99, 119, 88, 56, 88, 112, 55,
        100, 54, 56, 77, 72, 115, 46, 53, 103, 114, 84, 121, 90, 86, 97, 54, 83, 121, 110, 121,
        101, 83, 121, 77, 104, 49, 114, 115, 69, 56, 57, 110, 73, 97, 48, 57, 122, 79,
    ]
}

impl Platform {
    /// Direct file hosts. GitHub asset redirects are checked separately by dm-master.
    pub fn allows_download_host(self, host: &str) -> bool {
        match self {
            Self::CurseForge => matches!(
                host,
                "edge.forgecdn.net" | "media.forgecdn.net" | "mediafilez.forgecdn.net"
            ),
            Self::Modrinth => matches!(host, "cdn.modrinth.com" | "cdn-raw.modrinth.com"),
            Self::GitHub => host == "github.com",
        }
    }
}

/// Use only platform metadata, never the player's local target path. The caller
/// must validate the returned URL, including an explicit URL supplied by the API.
pub fn curseforge_download_url(
    id: u32,
    file_name: Option<&str>,
    download_url: Option<&str>,
) -> Result<String> {
    if let Some(url) = download_url.filter(|s| !s.trim().is_empty()) {
        return Ok(url.to_owned());
    }
    let name = file_name.context("CurseForge文件缺少下载地址和文件名")?;
    ensure!(
        !name.trim().is_empty()
            && !matches!(name, "." | "..")
            && !name.contains(['/', '\\'])
            && !name.contains(char::is_control),
        "CurseForge文件名无效"
    );
    // Match the launcher's existing CDN layout and Java form encoding.
    let id = id.to_string();
    ensure!(id.len() > 4, "CurseForge文件编号无效: {id}");
    let (prefix, suffix) = id.split_at(4);
    let suffix = suffix.parse::<u32>()?;
    let mut url = format!("https://mediafilez.forgecdn.net/files/{prefix}/{suffix}/");
    for b in name.bytes() {
        match b {
            b' ' => url.push('+'),
            b'.' | b'-' | b'*' | b'_' => url.push(b as char),
            _ if b.is_ascii_alphanumeric() => url.push(b as char),
            _ => write!(url, "%{b:02X}")?,
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curseforge_fallback_uses_the_official_file_name_and_numeric_suffix() {
        let direct = "https://edge.forgecdn.net/mod.jar";
        assert_eq!(
            curseforge_download_url(123, None, Some(direct)).unwrap(),
            direct
        );
        for missing in [None, Some(""), Some("  ")] {
            assert_eq!(
                curseforge_download_url(4567001, Some("包 [1.0]+a.zip"), missing).unwrap(),
                "https://mediafilez.forgecdn.net/files/4567/1/%E5%8C%85+%5B1.0%5D%2Ba.zip"
            );
        }
        assert!(curseforge_download_url(1234, Some("x.jar"), None).is_err());
        assert!(curseforge_download_url(12345, None, None).is_err());
        for bad in ["", " ", ".", "..", "a/b", "a\\b", "a\nb"] {
            assert!(curseforge_download_url(12345, Some(bad), None).is_err());
        }
    }
}

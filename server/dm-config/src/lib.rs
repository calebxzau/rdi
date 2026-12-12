use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub database: Database,
    pub master: Master,
    pub gateway: Gateway,
    pub auth: Auth,
    pub tls: Option<Tls>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    pub host: String,
    pub port: u16,
    pub name: String,
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Master {
    pub port: u16,
    pub data_dir: PathBuf,
    pub max_upload_mib: Option<u64>,
    pub max_world_mib: Option<u64>,
    pub max_journal_mib: Option<u64>,
    pub max_sync_chunks: Option<usize>,
    pub max_hosts_per_player: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    pub public_host: String,
    pub port: u16,
    pub master_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub gateway_token: String,
    pub ticket_public_keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub cert: PathBuf,
    pub key: PathBuf,
}

pub fn config_path(mut args: impl Iterator<Item = String>) -> Result<Option<PathBuf>> {
    let path = match args.next().as_deref() {
        Some("-h" | "--help") => return Ok(None),
        None => "config.toml".into(),
        Some("--config") => PathBuf::from(args.next().context("--config requires a path")?),
        _ => bail!("expected --config PATH or --help"),
    };
    ensure!(
        args.next().is_none(),
        "unexpected arguments after --config PATH"
    );
    Ok(Some(path))
}

pub const LOCAL_GATEWAY: std::net::SocketAddr = std::net::SocketAddr::V4(
    std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 15568),
);

impl Settings {
    pub fn master_url(&self) -> String {
        self.gateway.master_url.clone().unwrap_or_else(|| {
            if self.tls.is_some() {
                format!("http://{LOCAL_GATEWAY}")
            } else {
                format!("http://127.0.0.1:{}", self.master.port)
            }
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let input = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        Self::parse(&input).with_context(|| format!("check {}", path.display()))
    }

    fn parse(input: &str) -> Result<Self> {
        // TOML diagnostics can include raw lines containing credentials.
        let s: Self = toml::from_str(input).map_err(|e: toml::de::Error| {
            let line = e.span().map(|r| {
                input.as_bytes()[..r.start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1
            });
            anyhow::anyhow!(
                "invalid config near line {} (check names, required fields and types)",
                line.unwrap_or(1)
            )
        })?;
        let db = &s.database;
        ensure!(
            !db.host.trim().is_empty()
                && db.port != 0
                && !db.name.trim().is_empty()
                && !db.username.trim().is_empty()
                && !db.password.is_empty(),
            "incomplete database settings"
        );
        ensure!(
            s.master.port != 0
                && s.gateway.port != 0
                && !s.gateway.public_host.trim().is_empty()
                && !s.master.data_dir.as_os_str().is_empty(),
            "invalid master or gateway settings"
        );
        ensure!(
            !s.auth.gateway_token.trim().is_empty() && !s.auth.ticket_public_keys.is_empty(),
            "missing gateway token or ticket keys"
        );
        if let Some(tls) = &s.tls {
            ensure!(
                !tls.cert.as_os_str().is_empty() && !tls.key.as_os_str().is_empty(),
                "empty TLS path"
            );
            ensure!(
                s.master.port != LOCAL_GATEWAY.port() && s.gateway.port != LOCAL_GATEWAY.port(),
                "port 15568 is reserved for local gateway HTTP with TLS"
            );
            let url = s.master_url();
            ensure!(
                url.starts_with("https://")
                    || url.trim_end_matches('/') == format!("http://{LOCAL_GATEWAY}"),
                "TLS requires the local gateway endpoint or an HTTPS gateway.master_url"
            );
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> String {
        include_str!("../../dm-deploy/config.example.toml")
            .replace("password = ''", "password = 'a@b:#%'")
            .replace("gateway_token = ''", "gateway_token = 'test'")
    }

    #[test]
    fn gateway_endpoint_with_and_without_tls() {
        let config = example();
        assert_eq!(
            Settings::parse(&config).unwrap().master_url(),
            "http://127.0.0.1:15566"
        );
        let tls = config + "\n[tls]\ncert='cert'\nkey='key'";
        assert_eq!(
            Settings::parse(&tls).unwrap().master_url(),
            "http://127.0.0.1:15568"
        );
        let custom = |url| {
            Settings::parse(&tls.replace("[gateway]", &format!("[gateway]\nmaster_url='{url}'")))
        };
        assert!(custom("http://127.0.0.1:15568").is_ok());
        assert!(custom("http://example.org:15568").is_err());
        assert_eq!(
            custom("https://example.org").unwrap().master_url(),
            "https://example.org"
        );
        assert!(Settings::parse(&tls.replace("15566", "15568")).is_err());
    }

    #[test]
    fn raw_password_and_paths() {
        assert_eq!(
            Settings::parse(&example()).unwrap().database.password,
            "a@b:#%"
        );
        assert_eq!(
            config_path(std::iter::empty()).unwrap().unwrap(),
            Path::new("config.toml")
        );
        assert_eq!(
            config_path(["--config".into(), "a.toml".into()].into_iter())
                .unwrap()
                .unwrap(),
            Path::new("a.toml")
        );
    }

    #[test]
    fn rejects_typos_and_missing_tls_key_without_printing_secrets() {
        for extra in ["\nunknown = 3", "\n[tls]\ncert='file'", "\nsecret='a@b:#%"] {
            let err = Settings::parse(&(example() + extra)).err().unwrap();
            assert!(!format!("{err:?}").contains("a@b:#%"));
        }
    }
}

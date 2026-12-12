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

impl Settings {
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
                s.gateway
                    .master_url
                    .as_deref()
                    .is_some_and(|u| u.starts_with("https://")),
                "TLS requires an HTTPS gateway.master_url"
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

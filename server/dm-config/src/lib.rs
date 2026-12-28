pub mod tickets;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Required by dm-master. Omit from the gateway configuration.
    pub database: Option<Database>,
    pub master: Master,
    #[serde(default)]
    pub modpack: Modpack,
    pub gateway: Gateway,
    pub auth: Auth,
    // Required for serving accounts, optional for the gateway and offline commands.
    pub jwt: Option<JwtConfig>,
    pub ticket: Option<KeyConfig>,
    pub imap: Option<Imap>,
    pub tls: Option<Tls>,
    #[serde(default = "peak_hours")]
    pub peak_hours: Vec<u8>,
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

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Modpack {
    pub data_dir: PathBuf,
    pub min_free_mib: u64,
    pub admins: Vec<String>,
}

impl Default for Modpack {
    fn default() -> Self {
        Self {
            data_dir: "./modpack".into(),
            min_free_mib: 10240,
            admins: Vec::new(),
        }
    }
}

impl Modpack {
    pub fn min_free_bytes(&self) -> Result<u64> {
        self.min_free_mib
            .checked_mul(1024 * 1024)
            .context("modpack.min_free_mib overflow")
    }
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
    #[serde(default)]
    pub host_admins: Vec<String>,
    pub public_url: Option<String>,
    pub acceleration: Option<Acceleration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    pub public_host: String,
    pub port: u16,
    pub master_url: Option<String>,
    #[serde(default)]
    pub nodes: Vec<GatewayNode>,
}

fn peak_hours() -> Vec<u8> {
    (18..24).collect()
}
fn enabled() -> bool {
    true
}
fn excluded_carriers() -> Vec<String> {
    vec!["电信".into()]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceleration {
    pub url: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default = "enabled")]
    pub peak_hour_only: bool,
    #[serde(default = "excluded_carriers")]
    pub excluded_carriers: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayNode {
    pub id: u32,
    pub name: String,
    pub addr: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub peak_hour_only: bool,
    #[serde(default)]
    pub carriers: Vec<String>,
    #[serde(default)]
    pub provinces: Vec<String>,
    #[serde(default)]
    pub match_outside_china: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub gateway_token: String,
    pub ticket_public_keys: Vec<String>,
    pub password_key: Option<String>,
    #[serde(default = "token_minutes")]
    pub access_token_minutes: u32,
    #[serde(default = "enabled")]
    pub list_enabled: bool,
}

fn token_minutes() -> u32 {
    60
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyConfig {
    pub kid: String,
    pub private_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JwtConfig {
    pub kid: String,
    pub private_key: String,
    #[serde(default)]
    pub public_keys: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Imap {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub folder: String,
    #[serde(default = "imap_timeout_millis")]
    pub connection_timeout_millis: u32,
    #[serde(default = "imap_timeout_millis")]
    pub timeout_millis: u32,
    #[serde(default = "imap_poll_seconds")]
    pub poll_interval_seconds: u32,
}

fn imap_timeout_millis() -> u32 {
    10_000
}

fn imap_poll_seconds() -> u32 {
    5
}

impl Imap {
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.connection_timeout_millis > 0,
            "imap.connectionTimeoutMillis must be positive"
        );
        ensure!(
            self.timeout_millis > 0,
            "imap.timeoutMillis must be positive"
        );
        ensure!(
            self.poll_interval_seconds > 0,
            "imap.pollIntervalSeconds must be positive"
        );
        ensure!(
            self.host.eq_ignore_ascii_case("imap.qq.com") && self.port == 993,
            "QQ IMAP requires imap.qq.com:993"
        );
        ensure!(
            !self.username.trim().is_empty()
                && !self.password.is_empty()
                && !self.folder.trim().is_empty(),
            "incomplete QQ IMAP settings"
        );
        Ok(())
    }

    pub fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.poll_interval_seconds.into())
    }

    pub fn mailbox(&self) -> String {
        format!("{}/{}", self.username.to_ascii_lowercase(), self.folder)
    }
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

    pub fn parse(input: &str) -> Result<Self> {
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
        ensure!(
            s.peak_hours.iter().all(|h| *h < 24),
            "peak_hours must be 0..23"
        );
        let mut ids = std::collections::HashSet::new();
        for node in &s.gateway.nodes {
            ensure!(
                node.id != 0 && ids.insert(node.id),
                "gateway node IDs must be unique and positive (0 is direct)"
            );
            ensure!(
                !node.name.trim().is_empty() && !node.addr.trim().is_empty(),
                "missing gateway node name or address"
            );
            ensure!(
                node.match_outside_china || !node.carriers.is_empty() || !node.provinces.is_empty(),
                "gateway node {} has no selection rules",
                node.id
            );
            ensure!(
                node.carriers
                    .iter()
                    .chain(&node.provinces)
                    .all(|s| !s.trim().is_empty()),
                "empty gateway node filter"
            );
        }
        ensure!(
            !s.modpack.data_dir.as_os_str().is_empty(),
            "empty modpack.data_dir"
        );
        s.modpack.min_free_bytes()?;
        let valid_uuid = |id: &String| {
            id.len() == 36
                && id.bytes().enumerate().all(|(i, b)| match i {
                    8 | 13 | 18 | 23 => b == b'-',
                    _ => b.is_ascii_hexdigit(),
                })
        };
        ensure!(
            s.modpack.admins.iter().all(valid_uuid),
            "invalid modpack.admins UUID"
        );
        let mut host_admins = std::collections::HashSet::new();
        ensure!(
            s.master.host_admins.iter().all(|id| {
                valid_uuid(id)
                    && id != "00000000-0000-0000-0000-000000000000"
                    && host_admins.insert(id.to_ascii_lowercase())
            }),
            "master.host_admins requires distinct, non-nil account UUIDs"
        );
        if let Some(db) = &s.database {
            ensure!(
                !db.host.trim().is_empty()
                    && db.port != 0
                    && !db.name.trim().is_empty()
                    && !db.username.trim().is_empty()
                    && !db.password.is_empty(),
                "incomplete database settings"
            );
        }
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
    fn qq_imap_is_optional_and_accepts_the_five_mailbox_fields() {
        let config = example();
        assert!(Settings::parse(&config).unwrap().imap.is_none());
        let input = config
            + r#"
[imap]
host = "imap.qq.com"
port = 993
username = "12345@qq.com"
password = "test"
folder = "INBOX"
"#;
        let mut imap = Settings::parse(&input).unwrap().imap.unwrap();
        imap.validate().unwrap();
        assert_eq!(imap.mailbox(), "12345@qq.com/INBOX");
        assert_eq!(imap.connection_timeout_millis, 10_000);
        assert_eq!(imap.timeout_millis, 10_000);
        assert_eq!(imap.poll_interval().as_secs(), 5);
        imap.port = 143;
        assert!(imap.validate().is_err());
        imap.port = 993;
        imap.host = "other.example".into();
        assert!(imap.validate().is_err());
        imap.host = "imap.qq.com".into();
        imap.password.clear();
        assert!(imap.validate().is_err());
    }

    #[test]
    fn qq_imap_timing_is_configurable_and_requires_positive_values() {
        let config = example()
            + r#"
[imap]
host = "imap.qq.com"
port = 993
username = "12345@qq.com"
password = "test"
folder = "INBOX"
connectionTimeoutMillis = 1234
timeoutMillis = 5678
pollIntervalSeconds = 2
"#;
        let imap = Settings::parse(&config).unwrap().imap.unwrap();
        imap.validate().unwrap();
        assert_eq!(imap.connection_timeout_millis, 1234);
        assert_eq!(imap.timeout_millis, 5678);
        assert_eq!(imap.poll_interval().as_secs(), 2);
        for value in ["1234", "5678", "2"] {
            let field = format!(" = {value}\n");
            let invalid = config.replace(&field, " = 0\n");
            let imap = Settings::parse(&invalid).unwrap().imap.unwrap();
            assert!(imap.validate().is_err());
            assert!(Settings::parse(&config.replace(&field, " = -1\n")).is_err());
        }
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
    fn legacy_config_and_node_validation() {
        let config = example();
        let legacy = format!(
            "{}[gateway]\npublic_host = 'local'\nport = 15567\n[auth]{}",
            config
                .split("public_url =")
                .next()
                .unwrap()
                .split_once("[database]")
                .unwrap()
                .1,
            config.split_once("[auth]").unwrap().1
        );
        let s = Settings::parse(&format!("[database]{legacy}")).unwrap();
        assert!(s.gateway.nodes.is_empty() && s.master.acceleration.is_none());
        assert_eq!(s.peak_hours, [18, 19, 20, 21, 22, 23]);
        let node = config
            .split_once("[[gateway.nodes]]")
            .unwrap()
            .1
            .split_once("[auth]")
            .unwrap()
            .0;
        assert!(Settings::parse(&format!("{config}\n[[gateway.nodes]]{node}")).is_err());
        assert!(Settings::parse(&config.replace("id = 1", "id = 0")).is_err());
        assert!(Settings::parse(&config.replace("22, 23", "22, 24")).is_err());
        assert!(Settings::parse(&config.replace("provinces = []", "provinces = ['']")).is_err());
    }

    #[test]
    fn host_admins_are_optional_and_independent_of_modpack_admins() {
        let config = example();
        let old = config.replace("host_admins = []", "");
        assert!(Settings::parse(&old).unwrap().master.host_admins.is_empty());
        let admin = "12345678-9abc-7def-8123-456789abcdef";
        let with_admins = |value: &str| {
            Settings::parse(&config.replace("host_admins = []", &format!("host_admins = {value}")))
        };
        let settings = with_admins(&format!("['{admin}']")).unwrap();
        assert_eq!(settings.master.host_admins, [admin]);
        assert!(settings.modpack.admins.is_empty());
        for invalid in [
            "['invalid']",
            "['123456789abc7def8123456789abcdef']",
            "['00000000-0000-0000-0000-000000000000']",
            "['12345678-9abc-7def-8123-456789abcdef','12345678-9ABC-7DEF-8123-456789ABCDEF']",
            "[1]",
        ] {
            assert!(with_admins(invalid).is_err());
        }
    }

    #[test]
    fn modpack_settings_default_independently() {
        let config = example();
        let base = config.replace(
            "[modpack]\ndata_dir = './modpack'\nmin_free_mib = 10240\n",
            "",
        );
        for suffix in [
            "",
            "[modpack]",
            "[modpack]\ndata_dir='/srv/packs'",
            "[modpack]\nmin_free_mib=0",
        ] {
            let settings = Settings::parse(&format!("{base}{suffix}")).unwrap();
            assert_eq!(
                settings.modpack.data_dir,
                Path::new(if suffix.contains("data_dir") {
                    "/srv/packs"
                } else {
                    "./modpack"
                })
            );
            assert_eq!(
                settings.modpack.min_free_bytes().unwrap(),
                if suffix.contains("min_free") {
                    0
                } else {
                    10 * 1024 * 1024 * 1024
                }
            );
        }
        let admin = "12345678-9abc-7def-8123-456789abcdef";
        let settings = Settings::parse(&format!("{base}[modpack]\nadmins=['{admin}']")).unwrap();
        assert_eq!(settings.modpack.admins, [admin]);
        for field in [
            "admins=['invalid']",
            "data_dir=''",
            "min_free_mib=9223372036854775807",
            "unknown=0",
        ] {
            assert!(Settings::parse(&format!("{base}[modpack]\n{field}")).is_err());
        }
    }

    #[test]
    fn gateway_can_omit_database_but_partial_credentials_are_invalid() {
        let config = example();
        let mut gateway = config.clone();
        gateway.replace_range(
            gateway.find("[database]").unwrap()..gateway.find("[master]").unwrap(),
            "",
        );
        gateway.truncate(gateway.find("password_key =").unwrap());
        let settings = Settings::parse(&gateway).unwrap();
        assert!(settings.jwt.is_none() && settings.ticket.is_none());
        assert!(settings.database.is_none());
        assert_eq!(
            settings.master_url(),
            Settings::parse(&config).unwrap().master_url()
        );
        assert!(Settings::parse(&config.replace("a@b:#%", "")).is_err());
    }

    #[test]
    fn raw_password_and_paths() {
        assert!(config_path(["--secrets".into(), "extra.toml".into()].into_iter()).is_err());
        assert_eq!(
            Settings::parse(&example())
                .unwrap()
                .database
                .unwrap()
                .password,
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

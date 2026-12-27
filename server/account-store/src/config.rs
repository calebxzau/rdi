use crate::{SplitRoles, required};
use anyhow::{Context, Result, ensure};
use mongodb::options::{ClientOptions, Credential, ServerAddress};
use serde::Deserialize;
use sqlx::postgres::PgConnectOptions;
use std::{env, fs, path::Path};

// Never derive Debug or include raw configuration values in diagnostics.
pub(crate) struct Settings {
    pub pg: PgConnectOptions,
    pub database: String,
    pub mongo: Option<ClientOptions>,
    pub split_roles: Option<SplitRoles>,
    pub password_key: String,
    pub create_owner: bool,
    pub from_file: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    mongodb: Mongo,
    postgres: Postgres,
    account: Account,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mongo {
    host: String,
    port: u16,
    name: String,
    username: String,
    password: String,
    auth_source: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Postgres {
    host: String,
    port: u16,
    name: String,
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    password_key: String,
    legacy_role: Option<String>,
    dm_role: Option<String>,
    owner_role: Option<String>,
    #[serde(default)]
    create_owner_if_missing: bool,
}

impl Settings {
    pub async fn load(explicit: Option<&Path>) -> Result<Self> {
        let default_path = env::current_exe()?.with_file_name("migration.toml");
        let path = explicit.unwrap_or(&default_path);
        // Never silently fall back to another database after a config error.
        if explicit.is_none()
            && !path.try_exists()?
            && env::var_os("ACCOUNT_DATABASE_URL").is_some()
        {
            return Self::from_env().await;
        }
        let input = fs::read_to_string(path).with_context(|| {
            format!(
                "无法读取配置文件 {}，请将 migration.toml 放到程序旁或指定 --config 路径",
                path.display()
            )
        })?;
        println!("配置文件 {}", path.display());
        Self::parse(&input)
    }

    fn parse(input: &str) -> Result<Self> {
        let input = input.trim_start_matches('\u{feff}');
        // A TOML parser diagnostic can include the source line and its password.
        let FileConfig {
            mongodb: m,
            postgres: p,
            account: a,
        } = toml::from_str(input).map_err(|error: toml::de::Error| {
            let offset = error.span().map_or(0, |span| span.start.min(input.len()));
            let line = 1 + input.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
            anyhow::anyhow!("migration.toml 第{line}行附近有误，请检查字段名、必填项、引号和端口")
        })?;
        for (section, host, port, name) in [
            ("mongodb", &m.host, m.port, &m.name),
            ("postgres", &p.host, p.port, &p.name),
        ] {
            ensure!(
                !host.trim().is_empty()
                    && !host.contains(['@', '/', '\\'])
                    && !host.contains(char::is_whitespace),
                "[{section}] host 只填写主机名或IP"
            );
            ensure!(port != 0, "[{section}] port 不能为0");
            ensure!(
                !name.trim().is_empty()
                    && !name.contains(char::is_control)
                    && !name.contains(['/', '@']),
                "[{section}] name 只填写数据库名"
            );
        }
        ensure!(!p.username.trim().is_empty(), "缺少 postgres.username");
        ensure!(!a.password_key.is_empty(), "缺少 account.password_key");
        ensure!(
            m.username.is_empty() == m.password.is_empty(),
            "mongodb.username 和 password 须同时填写或同时留空"
        );
        let mut mongo = ClientOptions::default();
        mongo.hosts = vec![ServerAddress::Tcp {
            host: m.host,
            port: Some(m.port),
        }];
        mongo.default_database = Some(m.name);
        if !m.username.is_empty() {
            ensure!(
                !m.username.trim().is_empty() && !m.auth_source.trim().is_empty(),
                "请核对 mongodb.username 和 auth_source"
            );
            mongo.credential = Some(
                Credential::builder()
                    .username(m.username)
                    .password(m.password)
                    .source(m.auth_source)
                    .build(),
            );
        }
        let pg = PgConnectOptions::new_without_pgpass()
            .host(&p.host)
            .port(p.port)
            .database(&p.name)
            .username(&p.username)
            .password(&p.password);
        let split_roles = match (a.legacy_role, a.dm_role) {
            (None, None) => None,
            (Some(legacy), Some(dm)) => SplitRoles::resolve(&p.username, legacy, dm, a.owner_role)?,
            _ => anyhow::bail!("legacy_role 和 dm_role 请同时填写或同时省略"),
        };
        Ok(Self {
            pg,
            database: p.name,
            mongo: Some(mongo),
            split_roles,
            password_key: a.password_key,
            create_owner: a.create_owner_if_missing,
            from_file: true,
        })
    }

    async fn from_env() -> Result<Self> {
        let mongo = if env::var("ACCOUNT_EMPTY_SOURCE").as_deref() == Ok("yes") {
            ensure!(
                env::var_os("ACCOUNT_MONGO_URI").is_none(),
                "unset ACCOUNT_MONGO_URI for empty initialization"
            );
            None
        } else {
            let options = ClientOptions::parse(required("ACCOUNT_MONGO_URI")?)
                .await
                .map_err(|_| anyhow::anyhow!("invalid MongoDB configuration"))?;
            ensure!(
                options.default_database.is_some(),
                "set database name in ACCOUNT_MONGO_URI"
            );
            Some(options)
        };
        let pg: PgConnectOptions = required("ACCOUNT_DATABASE_URL")?
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid PostgreSQL configuration"))?;
        Ok(Self {
            split_roles: SplitRoles::load(pg.get_username())?,
            pg,
            database: required("ACCOUNT_DATABASE_NAME")?,
            mongo,
            password_key: required("ACCOUNT_PASSWORD_KEY")?,
            create_owner: false,
            from_file: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../migration.example.toml");

    #[test]
    fn shared_login_accepts_template_and_existing_files() -> Result<()> {
        let config = Settings::parse(SAMPLE)?;
        assert!(config.from_file && config.split_roles.is_none());
        assert_eq!(config.pg.get_database(), Some("rdi"));
        assert_eq!(config.pg.get_username(), "rdi");
        let mongo = config.mongo.unwrap();
        assert_eq!(mongo.default_database.as_deref(), Some("rdi5"));
        assert!(mongo.credential.is_none());
        for owner in ["rdi", "rdi_account_owner"] {
            let existing = format!(
                "{SAMPLE}\nlegacy_role = 'rdi'\ndm_role = 'rdi'\nowner_role = '{owner}'\ncreate_owner_if_missing = true"
            );
            assert!(Settings::parse(&existing)?.split_roles.is_none());
        }
        Ok(())
    }

    #[test]
    fn split_roles_keep_optional_owner_and_reject_ambiguous_names() -> Result<()> {
        let split = format!("{SAMPLE}\nlegacy_role = 'legacy'\ndm_role = 'rdi_dm'");
        let config = Settings::parse(&split)?;
        assert_eq!(
            config.split_roles.unwrap().all(),
            ["legacy", "rdi_dm", "rdi_account_owner"]
        );
        assert!(!config.create_owner);
        for owner in ["legacy", "rdi_dm", "invalid-role", ""] {
            assert!(Settings::parse(&format!("{split}\nowner_role = '{owner}'")).is_err());
        }
        assert!(Settings::parse(&split.replace("'legacy'", "'rdi_dm'")).is_err());
        Ok(())
    }

    #[test]
    fn preserves_literal_passwords_and_windows_bom() -> Result<()> {
        let special = r#" hello@#/?:%\测试 "#;
        let input = SAMPLE
            .replace("username = ''", "username = 'reader'")
            .replace("password = ''", &format!("password = '{special}'"))
            .replace("__rdi__", special);
        let config = Settings::parse(&format!("\u{feff}{}", input.replace('\n', "\r\n")))?;
        assert_eq!(config.password_key, special);
        let credential = config.mongo.unwrap().credential.unwrap();
        assert_eq!(credential.password.as_deref(), Some(special));
        assert_eq!(credential.username.as_deref(), Some("reader"));
        assert_eq!(credential.source.as_deref(), Some("admin"));
        Ok(())
    }

    #[test]
    fn malformed_settings_do_not_echo_passwords() {
        for input in [
            SAMPLE.replace("username = ''", "username = 'reader'"),
            SAMPLE.replace("password = ''", "password = 'private"),
            SAMPLE.replace("port = 5432", "port = 0"),
            SAMPLE.replace("auth_source", "auth_soucre"),
            format!("{SAMPLE}\nlegacy_role = 'rdi'"),
            format!("{SAMPLE}\ndm_role = 'rdi'"),
            SAMPLE.replace("__rdi__", ""),
        ] {
            let err = Settings::parse(&input).err().unwrap();
            assert!(!format!("{err:?}").contains("private"));
        }
    }
}

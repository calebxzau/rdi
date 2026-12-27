use crate::tickets::TicketKeys;
use anyhow::{Context, Result, bail};
use sqlx::postgres::PgConnectOptions;
use std::{collections::HashSet, net::SocketAddr, path::PathBuf, sync::Arc};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldCheckpointLimits {
    pub max_upload_bytes: u64,
    pub max_world_bytes: u64,
    pub max_journal_bytes: u64,
    pub max_file_bytes: u64,
    pub max_metadata_bytes: u64,
    pub max_world_entries: usize,
    pub max_path_bytes: usize,
    pub max_path_depth: usize,
}

impl Default for WorldCheckpointLimits {
    fn default() -> Self {
        Self {
            max_upload_bytes: 512 * 1024 * 1024,
            max_world_bytes: 8192 * 1024 * 1024,
            max_journal_bytes: 1024 * 1024 * 1024,
            max_file_bytes: 64 * 1024 * 1024,
            max_metadata_bytes: 16 * 1024 * 1024,
            max_world_entries: 100_000,
            max_path_bytes: 1024,
            max_path_depth: 64,
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub http_listen: SocketAddr,
    pub data_dir: PathBuf,
    pub modpack: dm_config::Modpack,
    pub max_upload_bytes: u64,
    pub sync_chunk_max_total: usize,
    pub database: Option<PgConnectOptions>,
    pub tls: Option<(PathBuf, PathBuf)>,
    pub world_checkpoint: WorldCheckpointLimits,
    pub public_host: Option<String>,
    pub tunnel_port: u16,
    pub routing: std::sync::Arc<crate::routing::Routing>,
    pub ticket_keys: TicketKeys,
    /// The shared secret dm-gateway presents on `/gateway/*`.
    pub gateway_token: Option<String>,
    pub max_hosts_per_player: usize,
    pub host_admins: Arc<HashSet<Uuid>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http_listen: "0.0.0.0:15566".parse().unwrap(),
            data_dir: PathBuf::from("./data"),
            modpack: Default::default(),
            max_upload_bytes: 512 * 1024 * 1024,
            sync_chunk_max_total: 256,
            database: None,
            tls: None,
            world_checkpoint: WorldCheckpointLimits::default(),
            public_host: None,
            tunnel_port: 25566,
            routing: Default::default(),
            ticket_keys: TicketKeys::default(),
            gateway_token: None,
            max_hosts_per_player: 5,
            host_admins: Default::default(),
        }
    }
}

impl Config {
    pub fn from_settings(settings: dm_config::Settings) -> Result<Self> {
        let master = settings.master;
        let routing = crate::routing::Routing::new(
            master.public_url,
            master.acceleration,
            settings.peak_hours,
            settings.gateway.nodes,
        )?;
        let db = settings
            .database
            .context("missing database configuration")?;
        let mut keys = TicketKeys::default();
        for key in settings.auth.ticket_public_keys {
            keys.add_base64(&key)?;
        }
        let mib = |value: u64| {
            value
                .checked_mul(1024 * 1024)
                .filter(|n| *n > 0)
                .context("invalid MiB limit")
        };
        let max_upload_bytes = mib(master.max_upload_mib.unwrap_or(512).min(512))?;
        let sync_chunk_max_total = master.max_sync_chunks.unwrap_or(256);
        let max_hosts_per_player = master.max_hosts_per_player.unwrap_or(5);
        if sync_chunk_max_total == 0 || max_hosts_per_player == 0 {
            bail!("host and sync chunk limits must be positive");
        }
        Ok(Self {
            http_listen: ([0, 0, 0, 0], master.port).into(),
            data_dir: master.data_dir,
            modpack: settings.modpack,
            max_upload_bytes,
            sync_chunk_max_total,
            max_hosts_per_player,
            host_admins: Arc::new(
                master
                    .host_admins
                    .iter()
                    .map(|id| Uuid::parse_str(id))
                    .collect::<Result<_, _>>()?,
            ),
            world_checkpoint: WorldCheckpointLimits {
                max_upload_bytes,
                max_world_bytes: mib(master.max_world_mib.unwrap_or(8192).min(8192))?,
                max_journal_bytes: mib(master.max_journal_mib.unwrap_or(1024))?,
                ..Default::default()
            },
            database: Some(
                PgConnectOptions::new()
                    .host(&db.host)
                    .port(db.port)
                    .username(&db.username)
                    .password(&db.password)
                    .database(&db.name),
            ),
            tls: settings.tls.map(|t| (t.cert, t.key)),
            public_host: Some(settings.gateway.public_host),
            tunnel_port: settings.gateway.port,
            routing: routing.into(),
            ticket_keys: keys,
            gateway_token: Some(settings.auth.gateway_token),
        })
    }
}

pub const MAX_MEMBERS_PER_HOST: i64 = 20;

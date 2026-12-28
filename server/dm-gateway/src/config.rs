use anyhow::{Result, ensure};
use std::net::SocketAddr;

pub struct ServeConfig {
    pub tunnel_listen: SocketAddr,
    pub master_url: String,
    pub master_token: String,
    pub ticket_keys: std::sync::Arc<dm_config::tickets::TicketKeys>,
}

pub fn parse_args() -> Result<Option<ServeConfig>> {
    let mut args = std::env::args().skip(1).peekable();
    args.next_if(|a| a == "serve");
    let Some(path) = dm_config::config_path(args)? else {
        return Ok(None);
    };
    let settings = dm_config::Settings::load(&path)?;
    let url = settings.master_url();
    let parsed = reqwest::Url::parse(&url)?;
    ensure!(
        matches!(parsed.scheme(), "http" | "https")
            && parsed.host().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "invalid gateway.master_url"
    );
    let mut keys = dm_config::tickets::TicketKeys::default();
    for key in &settings.auth.ticket_public_keys {
        keys.add_base64(key)?;
    }
    Ok(Some(ServeConfig {
        ticket_keys: std::sync::Arc::new(keys),
        tunnel_listen: ([0, 0, 0, 0], settings.gateway.port).into(),
        master_url: url.trim_end_matches('/').to_owned(),
        master_token: settings.auth.gateway_token,
    }))
}

pub fn print_usage() {
    println!("dm-gateway [--config PATH] (default config.toml)");
}

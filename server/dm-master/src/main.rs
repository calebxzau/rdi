use std::path::PathBuf;

use anyhow::{Context, Result};
use dm_master::{
    config::Config,
    http::{AppState, router},
};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

const LOG_FILES_KEPT: usize = 14;

#[tokio::main]
async fn main() -> Result<()> {
    let _log_guard = init_logging()?;
    let Some(config) = Config::parse_args()? else {
        Config::usage();
        return Ok(());
    };
    let listen = config.http_listen;
    let cert = std::env::var_os("DM_TLS_CERT").filter(|p| !p.is_empty());
    let key = std::env::var_os("DM_TLS_KEY").filter(|p| !p.is_empty());
    let tls = match (cert, key) {
        (None, None) => None,
        (Some(cert), Some(key)) => {
            rustls::crypto::ring::default_provider()
                .install_default()
                .map_err(|_| anyhow::anyhow!("TLS provider already configured"))?;
            Some(
                axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key)
                    .await
                    .context("load DM_TLS_CERT and DM_TLS_KEY")?,
            )
        }
        _ => anyhow::bail!("DM_TLS_CERT and DM_TLS_KEY must be configured together"),
    };
    let app = router(AppState::new(config).await?);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    if let Some(tls) = tls {
        let handle = axum_server::Handle::new();
        let signal = handle.clone();
        tokio::spawn(async move {
            shutdown().await;
            signal.graceful_shutdown(None);
        });
        tracing::info!(%listen, "dm-master listening on HTTPS");
        axum_server::from_tcp_rustls(listener.into_std()?, tls)?
            .handle(handle)
            .serve(app.into_make_service())
            .await?;
    } else {
        tracing::info!(%listen, "dm-master listening on HTTP");
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown())
            .await?;
    }
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

/// Logs to the console and to a daily file under `DM_LOG_DIR` (default `logs`); keep the guard until exit.
fn init_logging() -> Result<WorkerGuard> {
    let dir = std::env::var_os("DM_LOG_DIR").map_or_else(|| PathBuf::from("logs"), PathBuf::from);
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("dm-master")
        .filename_suffix("log")
        .max_log_files(LOG_FILES_KEPT)
        .build(&dir)
        .with_context(|| format!("failed to open log directory {}", dir.display()))?;
    let (file, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer())
        .with(fmt::layer().with_ansi(false).with_writer(file))
        .init();
    Ok(guard)
}

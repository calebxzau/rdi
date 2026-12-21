use std::path::PathBuf;

use anyhow::{Context, Result};
use dm_master::{
    config::Config,
    http::{AppState, gateway_router, router},
};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

const LOG_FILES_KEPT: usize = 14;

#[tokio::main]
async fn main() -> Result<()> {
    let _log_guard = init_logging()?;
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|a| a == "migrate").is_some() {
        anyhow::ensure!(args.next().is_none(), "migrate uses DM_MIGRATION_URL only");
        let url = std::env::var("DM_MIGRATION_URL")
            .context("set DM_MIGRATION_URL for this command only")?;
        return dm_master::db::PgHostRepo::migrate(&url).await;
    }
    let Some(path) = dm_config::config_path(args)? else {
        println!(
            "dm-master [--config PATH] (default config.toml) or dm-master migrate (DM_MIGRATION_URL)"
        );
        return Ok(());
    };
    let mut config = Config::from_settings(dm_config::Settings::load(&path)?)?;
    let listen = config.http_listen;
    let tls = match config.tls.take() {
        None => None,
        Some((cert, key)) => {
            rustls::crypto::ring::default_provider()
                .install_default()
                .map_err(|_| anyhow::anyhow!("TLS provider already configured"))?;
            Some(
                axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key)
                    .await
                    .context("load tls.cert and tls.key")?,
            )
        }
    };
    let state = AppState::new(config).await?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    if let Some(tls) = tls {
        let local = tokio::net::TcpListener::bind(dm_config::LOCAL_GATEWAY)
            .await
            .context("bind local gateway HTTP on 127.0.0.1:15568")?;
        let handle = axum_server::Handle::new();
        let signal = handle.clone();
        tokio::spawn(async move {
            shutdown().await;
            signal.graceful_shutdown(None);
        });
        let internal =
            axum::serve(local, gateway_router(state.clone())).with_graceful_shutdown(shutdown());
        tracing::info!(%listen, gateway_http = %dm_config::LOCAL_GATEWAY, "dm-master listening on HTTPS and local gateway HTTP");
        let public = axum_server::from_tcp_rustls(listener.into_std()?, tls)?
            .handle(handle)
            .serve(router(state).into_make_service_with_connect_info::<std::net::SocketAddr>());
        tokio::try_join!(public, async { internal.await })?;
    } else {
        tracing::info!(%listen, "dm-master listening on HTTP");
        axum::serve(
            listener,
            router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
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

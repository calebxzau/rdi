use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result};
use dm_master::{
    config::Config,
    http::{AppState, gateway_router, router},
};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

const LOG_FILES_KEPT: usize = 14;

const DRAIN_LIMIT: Duration = Duration::from_secs(30);

fn main() -> Result<()> {
    let _log_guard = init_logging()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run());
    // A blocked filesystem operation must not hold service shutdown indefinitely.
    runtime.shutdown_timeout(Duration::from_millis(500));
    result
}

async fn run() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|a| a == "migrate").is_some() {
        anyhow::ensure!(args.next().is_none(), "migrate uses DM_MIGRATION_URL only");
        let url = std::env::var("DM_MIGRATION_URL")
            .context("set DM_MIGRATION_URL for this command only")?;
        return dm_master::db::PgHostRepo::migrate(&url).await;
    }
    let maintenance = args.next_if(|a| matches!(a.as_str(), "modpack-backup" | "modpack-verify"));
    let mut args: Vec<_> = args.collect();
    let secrets = if let Some(pos) = args.iter().position(|a| a == "--secrets") {
        anyhow::ensure!(pos + 1 < args.len(), "--secrets requires a path");
        args.remove(pos);
        Some(PathBuf::from(args.remove(pos)))
    } else {
        None
    };
    let Some(path) = dm_config::config_path(args.into_iter())? else {
        println!(
            "dm-master [--config PATH] [--secrets PATH] (default config.toml) or dm-master migrate (DM_MIGRATION_URL) or dm-master <modpack-backup|modpack-verify> [--config PATH]"
        );
        return Ok(());
    };
    let config = tokio::task::spawn_blocking(move || {
        Config::from_settings(dm_config::Settings::load(&path)?)
    })
    .await??;
    if let Some(command) = maintenance {
        return modpack_maintenance(config, &command).await;
    }
    let listen = config.http_listen;
    let tls = match &config.tls {
        None => None,
        Some((cert, key)) => {
            #[allow(deprecated)] // This crate intentionally uses the ring provider.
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
    let mut state = AppState::new(config).await?;
    if let Some(path) = secrets {
        state.enable_accounts(&path).await?;
    }
    let listener = tokio::net::TcpListener::bind(listen).await?;
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let shutdown = async {
        #[cfg(unix)]
        tokio::select! {
            _ = term.recv() => Ok(()),
            result = tokio::signal::ctrl_c() => result,
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    };
    let (stop, mut closing) = tokio::sync::watch::channel(false);
    let handle = axum_server::Handle::new();
    let public_handle = handle.clone();
    let draining = state.clone();
    let serve = async move {
        let stopped = async move {
            let _ = closing.changed().await;
        };
        let app =
            router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
        if let Some(tls) = tls {
            let local = tokio::net::TcpListener::bind(dm_config::LOCAL_GATEWAY)
                .await
                .context("bind local gateway HTTP on 127.0.0.1:15568")?;
            let internal =
                axum::serve(local, gateway_router(state)).with_graceful_shutdown(stopped);
            tracing::info!(%listen, gateway_http = %dm_config::LOCAL_GATEWAY, "dm-master listening on HTTPS and local gateway HTTP");
            let public = axum_server::from_tcp_rustls(listener.into_std()?, tls)?
                .handle(public_handle)
                .serve(app);
            tokio::try_join!(public, async { internal.await })?;
        } else {
            tracing::info!(%listen, "dm-master listening on HTTP");
            axum::serve(listener, app)
                .with_graceful_shutdown(stopped)
                .await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::pin!(serve);
    tokio::select! {
        result = &mut serve => return result,
        result = shutdown => result?,
    }
    tracing::info!("stopping DM listeners and draining uploads");
    stop.send_replace(true);
    handle.graceful_shutdown(Some(DRAIN_LIMIT));
    let drain = async {
        serve.await?;
        draining.drain_uploads().await;
        Ok(())
    };
    match tokio::time::timeout(DRAIN_LIMIT, drain).await {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!("shutdown timed out; pending journals will be reconciled on restart");
            Ok(())
        }
    }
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
    // IMAP transport tracing contains raw messages and authentication commands.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"))
        .add_directive("async_imap=off".parse()?);
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer())
        .with(fmt::layer().with_ansi(false).with_writer(file))
        .init();
    Ok(guard)
}

/// Local operator commands deliberately bypass the player API and never start GC.
async fn modpack_maintenance(config: Config, command: &str) -> Result<()> {
    use dm_master::modpack::storage::{BlobStore, coordinate_backup};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let db = config.database.context("missing database configuration")?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(db)
        .await?;
    let root = &config.modpack.data_dir;
    anyhow::ensure!(
        root.join("blobs").is_dir() && root.join("trash").is_dir(),
        "missing Modpack V2 snapshot directories"
    );
    sqlx::query("SELECT 1 FROM modpack_blob LIMIT 1")
        .execute(&pool)
        .await?;
    if command == "modpack-backup" {
        // A running server owns the directory lock. Synchronize by database, so a
        // disconnected backup process cannot leave the server permanently paused.
        coordinate_backup(&pool, Duration::from_secs(120), async {
            let mut out = tokio::io::stdout();
            out.write_all(b"MODPACK_SNAPSHOT_READY\n").await?;
            out.flush().await?;
            let reply = tokio::io::BufReader::new(tokio::io::stdin())
                .lines()
                .next_line()
                .await?;
            anyhow::ensure!(reply.as_deref() == Some("DONE"), "modpack backup aborted");
            Ok(())
        })
        .await?;
    } else {
        let store = BlobStore::open(pool, &config.modpack)?;
        let damage = store.verify_recovery().await?;
        for entry in &damage {
            eprintln!(
                "{} {:?} {}",
                hex::encode(entry.sha1),
                entry.revisions,
                entry.reason
            );
        }
        anyhow::ensure!(damage.is_empty(), "{} damaged modpack blobs", damage.len());
        println!("MODPACK_RECOVERY_OK");
    }
    Ok(())
}

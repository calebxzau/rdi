use super::session::{Handler, Session, read_packet, write_packet};
use super::wire::{
    CHUNK_PAYLOAD_SIZE, Codec, HANDSHAKE_TIMEOUT, MAX_FRAME_LEN, PROTOCOL_VERSION, Packet,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, Weak};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};

const FEATURES: &[&str] = &[
    "lifecycle.v1",
    "game.v1",
    "window.v1",
    "screenshot.v1",
    "dm.v1",
    "dm.session.v1",
    "dm.ticket.v1",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hello {
    instance_id: String,
    pid: u32,
    mc_version: String,
    loader: String,
    core_version: String,
    features: Vec<String>,
}

struct Expected {
    mc: String,
    loader: String,
    pid: watch::Sender<Option<u32>>,
    connected: Option<oneshot::Sender<Session>>,
    handler: Option<Handler>,
}

enum Entry {
    Expected(Expected),
    Bound(Session),
}

type Registry = Mutex<HashMap<String, Entry>>;

struct Server {
    port: u16,
    registry: Arc<Registry>,
    accept_task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accept_task.abort();
        for entry in self
            .registry
            .lock()
            .unwrap()
            .drain()
            .map(|(_, entry)| entry)
        {
            if let Entry::Bound(session) = entry {
                session.close();
            }
        }
    }
}

#[derive(Clone)]
pub struct IpcServer(Arc<Server>);

impl IpcServer {
    pub async fn bind() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let registry = Arc::new(Registry::default());
        let accept_task = tokio::spawn(accept(listener, Arc::downgrade(&registry)));
        Ok(Self(Arc::new(Server {
            port,
            registry,
            accept_task,
        })))
    }

    pub fn port(&self) -> u16 {
        self.0.port
    }

    pub fn expect(&self, id: &str, mc: &str, loader: &str) -> Result<oneshot::Receiver<Session>> {
        self.register(id, mc, loader, None)
    }

    pub fn expect_with_handler<F, Fut>(
        &self,
        id: &str,
        mc: &str,
        loader: &str,
        handler: F,
    ) -> Result<oneshot::Receiver<Session>>
    where
        F: Fn(String, Codec, Vec<u8>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(Codec, Vec<u8>)>> + Send + 'static,
    {
        self.register(
            id,
            mc,
            loader,
            Some(Arc::new(move |method, codec, body| {
                Box::pin(handler(method, codec, body))
            })),
        )
    }

    fn register(
        &self,
        id: &str,
        mc: &str,
        loader: &str,
        handler: Option<Handler>,
    ) -> Result<oneshot::Receiver<Session>> {
        let mut registry = self.0.registry.lock().unwrap();
        ensure!(
            !id.is_empty() && !registry.contains_key(id),
            "invalid or duplicate IPC session"
        );
        let (connected, receiver) = oneshot::channel();
        registry.insert(
            id.to_owned(),
            Entry::Expected(Expected {
                mc: mc.to_owned(),
                loader: loader.to_owned(),
                pid: watch::channel(None).0,
                connected: Some(connected),
                handler,
            }),
        );
        Ok(receiver)
    }

    pub fn set_pid(&self, id: &str, pid: u32) {
        if let Some(Entry::Expected(expected)) = self.0.registry.lock().unwrap().get(id) {
            expected.pid.send_if_modified(|current| {
                if current.is_some() {
                    return false;
                }
                *current = Some(pid);
                true
            });
        }
    }

    pub fn forget(&self, id: &str) {
        if let Some(Entry::Bound(session)) = self.0.registry.lock().unwrap().remove(id) {
            session.close();
        }
    }
}

async fn accept(listener: TcpListener, registry: Weak<Registry>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                tracing::warn!(%error, "IPC accept failed");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let registry = registry.clone();
        tokio::spawn(async move {
            match timeout_at(deadline, handshake(stream, registry)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "IPC handshake failed"),
                Err(_) => tracing::warn!("IPC handshake timed out"),
            }
        });
    }
}

async fn handshake(mut stream: TcpStream, registry: Weak<Registry>) -> Result<()> {
    stream.set_nodelay(true)?;
    let Packet::Hello { version, json } = read_packet(&mut stream).await? else {
        anyhow::bail!("expected IPC Hello");
    };
    ensure!(
        version == PROTOCOL_VERSION,
        "unsupported IPC version {version}"
    );
    let hello: Hello = serde_json::from_str(&json)?;
    ensure!(
        hello.pid != 0 && !hello.core_version.is_empty(),
        "invalid IPC Hello"
    );
    let registry = registry.upgrade().context("IPC server closed")?;
    let (mut pid, has_handler) = {
        let registry = registry.lock().unwrap();
        let Some(Entry::Expected(expected)) = registry.get(&hello.instance_id) else {
            anyhow::bail!("unknown or already bound IPC instance");
        };
        ensure!(
            hello.mc_version == expected.mc && hello.loader == expected.loader,
            "IPC game mismatch"
        );
        (expected.pid.subscribe(), expected.handler.is_some())
    };
    let registered = *pid.wait_for(Option::is_some).await?;
    ensure!(registered == Some(hello.pid), "IPC PID mismatch");
    let features: Vec<_> = FEATURES
        .iter()
        .copied()
        .filter(|feature| !matches!(*feature, "dm.session.v1" | "dm.ticket.v1") || (has_handler && hello.features.iter().any(|f| f == "dm.v1")))
        .filter(|feature| *feature != "dm.ticket.v1" || hello.features.iter().any(|f| f == "dm.session.v1"))
        .filter(|feature| hello.features.iter().any(|offered| offered == feature))
        .collect();
    ensure!(features.contains(&"lifecycle.v1"), "missing IPC lifecycle support");
    let reply = Packet::Hello {
        version: PROTOCOL_VERSION,
        json: serde_json::json!({
            "launcherVersion": env!("CARGO_PKG_VERSION"),
            "maxFrameLen": MAX_FRAME_LEN,
            "chunkPayloadSize": CHUNK_PAYLOAD_SIZE,
            "features": features,
        })
        .to_string(),
    };
    // Reserve the registration before writing the acknowledgement. A stale
    // handshake must never claim a replacement registration with the same ID.
    let connected = {
        let mut registry = registry.lock().unwrap();
        let Some(Entry::Expected(expected)) = registry.get_mut(&hello.instance_id) else {
            anyhow::bail!("IPC registration expired");
        };
        ensure!(
            expected.pid.subscribe().same_channel(&pid),
            "IPC registration expired"
        );
        let connected = expected
            .connected
            .take()
            .context("IPC instance already bound")?;
        ensure!(!connected.is_closed(), "IPC registration expired");
        connected
    };
    write_packet(&mut stream, &reply).await?;
    let mut registry = registry.lock().unwrap();
    let Some(Entry::Expected(expected)) = registry.get(&hello.instance_id) else {
        anyhow::bail!("IPC registration expired");
    };
    ensure!(
        expected.pid.subscribe().same_channel(&pid),
        "IPC registration expired"
    );
    let session = Session::start(stream, features, expected.handler.clone());
    if connected.send(session.clone()).is_err() {
        session.close();
        anyhow::bail!("IPC session no longer expected");
    }
    registry.insert(hello.instance_id, Entry::Bound(session));
    Ok(())
}

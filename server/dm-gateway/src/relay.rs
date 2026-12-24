use anyhow::{Context, Result};
use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Instant,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
};
use uuid::Uuid;

/// Identifies one guest relay in the traffic log.
#[derive(Debug, Clone, Copy)]
pub struct RelayLabel {
    pub host: Uuid,
    pub session: Uuid,
    pub connection: u64,
}

/// Relays a guest stream to the host data stream; returns (guest to host, host to guest) bytes.
pub async fn relay(
    guest: TcpStream,
    host: TcpStream,
    handshake: Vec<u8>,
    label: RelayLabel,
) -> Result<(u64, u64)> {
    rdi_proxy_rs::configure_socket(&guest).context("configure guest stream")?;
    rdi_proxy_rs::configure_socket(&host).context("configure host stream")?;
    let traffic = TrafficLog::new(label);
    let guest = Counted::new(guest, traffic.to_guest.clone());
    let mut host = Counted::new(host, traffic.to_host.clone());
    host.write_all(&handshake)
        .await
        .context("forward guest handshake")?;
    rdi_proxy_rs::relay_half_closed(guest, host)
        .await
        .context("relay TCP streams")?;
    Ok(traffic.bytes())
}

/// Logs the bytes relayed so far when the relay ends, including on error or cancellation.
struct TrafficLog {
    label: RelayLabel,
    started: Instant,
    to_host: Arc<AtomicU64>,
    to_guest: Arc<AtomicU64>,
}

impl TrafficLog {
    fn new(label: RelayLabel) -> Self {
        Self {
            label,
            started: Instant::now(),
            to_host: Arc::new(AtomicU64::new(0)),
            to_guest: Arc::new(AtomicU64::new(0)),
        }
    }

    fn bytes(&self) -> (u64, u64) {
        (
            self.to_host.load(Ordering::Relaxed),
            self.to_guest.load(Ordering::Relaxed),
        )
    }
}

impl Drop for TrafficLog {
    fn drop(&mut self) {
        let (to_host, to_guest) = self.bytes();
        tracing::info!(
            host = %self.label.host,
            session = %self.label.session,
            connection = self.label.connection,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            to_host,
            to_guest,
            "guest relay traffic"
        );
    }
}

/// Count forwarded bytes, including partial writes, without counting discarded input.
struct Counted<S> {
    inner: S,
    written: Arc<AtomicU64>,
}

impl<S> Counted<S> {
    fn new(inner: S, written: Arc<AtomicU64>) -> Self {
        Self { inner, written }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(count)) = result {
            this.written.fetch_add(count as u64, Ordering::Relaxed);
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::{Duration, timeout},
    };

    fn label() -> RelayLabel {
        RelayLabel {
            host: Uuid::now_v7(),
            session: Uuid::now_v7(),
            connection: 1,
        }
    }

    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (client, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
        (client.unwrap(), accepted.unwrap().0)
    }

    #[tokio::test]
    async fn relay_counts_both_directions() {
        let (mut guest_end, guest) = pair().await;
        let (host, mut host_end) = pair().await;
        let task = tokio::spawn(relay(guest, host, b"head".to_vec(), label()));

        guest_end.write_all(b"hello").await.unwrap();
        let mut received = [0u8; 9];
        host_end.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"headhello");
        host_end.write_all(b"world!!").await.unwrap();
        let mut reply = [0u8; 7];
        guest_end.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"world!!");

        guest_end.shutdown().await.unwrap();
        host_end.shutdown().await.unwrap();
        assert_eq!(task.await.unwrap().unwrap(), (9, 7));
    }

    #[tokio::test]
    async fn guest_half_close_still_receives_the_host_tail() {
        let (mut guest_end, guest) = pair().await;
        let (host, mut host_end) = pair().await;
        let task = tokio::spawn(relay(guest, host, b"head".to_vec(), label()));
        guest_end.write_all(b"hello").await.unwrap();
        guest_end.shutdown().await.unwrap();
        let mut request = Vec::new();
        timeout(Duration::from_secs(2), host_end.read_to_end(&mut request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request, b"headhello");
        host_end.write_all(b"reason").await.unwrap();
        host_end.shutdown().await.unwrap();
        let mut reply = Vec::new();
        guest_end.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"reason");
        assert_eq!(task.await.unwrap().unwrap(), (9, 6));
    }

    #[tokio::test]
    async fn host_disconnect_reaches_guest_and_late_input_is_not_counted() {
        let (mut guest_end, guest) = pair().await;
        let (host, mut host_end) = pair().await;
        let task = tokio::spawn(relay(guest, host, b"head".to_vec(), label()));
        let mut header = [0; 4];
        host_end.read_exact(&mut header).await.unwrap();
        assert_eq!(&header, b"head");
        host_end.write_all(b"missing mod").await.unwrap();
        host_end.shutdown().await.unwrap();
        let mut reason = Vec::new();
        timeout(Duration::from_secs(2), guest_end.read_to_end(&mut reason))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reason, b"missing mod");
        guest_end.write_all(b"late packet").await.unwrap();
        guest_end.shutdown().await.unwrap();
        assert_eq!(task.await.unwrap().unwrap(), (4, 11));
    }
}

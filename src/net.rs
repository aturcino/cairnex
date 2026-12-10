//! Accepting connections, with or without TLS, for both listeners.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::tls::{Proto, TlsStore};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// A TCP connection, TLS-wrapped when TLS is on.
pub enum Conn {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::server::TlsStream<TcpStream>>),
}

/// Who is on the other end; read by the gRPC handlers.
#[derive(Clone, Copy, Debug)]
pub struct PeerInfo(pub Option<SocketAddr>);

impl tonic::transport::server::Connected for Conn {
    type ConnectInfo = PeerInfo;

    fn connect_info(&self) -> PeerInfo {
        let tcp = match self {
            Conn::Plain(s) => s,
            Conn::Tls(s) => s.get_ref().0,
        };
        PeerInfo(tcp.peer_addr().ok())
    }
}

impl PeerInfo {
    pub fn ip(&self) -> Option<std::net::IpAddr> {
        self.0.map(|a| a.ip())
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, ChanListener>>
    for PeerInfo
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, ChanListener>) -> Self {
        PeerInfo(Some(*stream.remote_addr()))
    }
}

macro_rules! delegate {
    ($self:ident, $s:ident => $call:expr) => {
        match $self.get_mut() {
            Conn::Plain($s) => $call,
            Conn::Tls($s) => $call,
        }
    };
}

impl AsyncRead for Conn {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        delegate!(self, s => Pin::new(s).poll_read(cx, buf))
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        delegate!(self, s => Pin::new(s).poll_write(cx, buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        delegate!(self, s => Pin::new(s).poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        delegate!(self, s => Pin::new(s).poll_shutdown(cx))
    }
}

/// Accept connections in the background and hand over ready ones. TLS
/// handshakes run in their own tasks so a slow client cannot stall accepting.
/// The task ends when the receiver is dropped.
pub fn accept_loop(
    listener: TcpListener,
    tls: Option<Arc<TlsStore>>,
    proto: Proto,
) -> mpsc::Receiver<(Conn, SocketAddr)> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        loop {
            let (tcp, peer) = tokio::select! {
                r = listener.accept() => match r {
                    Ok(x) => x,
                    Err(_) => {
                        // e.g. out of file descriptors: back off, keep serving.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
                _ = tx.closed() => return,
            };
            let _ = tcp.set_nodelay(true);
            let Some(store) = &tls else {
                if tx.send((Conn::Plain(tcp), peer)).await.is_err() {
                    return;
                }
                continue;
            };
            let acceptor = store.acceptor(proto);
            let tx = tx.clone();
            tokio::spawn(async move {
                if let Ok(Ok(stream)) =
                    tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await
                {
                    let _ = tx.send((Conn::Tls(Box::new(stream)), peer)).await;
                }
            });
        }
    });
    rx
}

/// Adapts the accepted-connection channel to axum's listener trait.
pub struct ChanListener {
    pub rx: mpsc::Receiver<(Conn, SocketAddr)>,
    pub local: SocketAddr,
}

impl axum::serve::Listener for ChanListener {
    type Io = Conn;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Conn, SocketAddr) {
        match self.rx.recv().await {
            Some(c) => c,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }
}

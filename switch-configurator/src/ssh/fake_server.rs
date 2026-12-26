//! A scripted SSH server on loopback, so tests can stall any part of a session.

use async_trait::async_trait;
use russh::server::{Auth, Config, Handler, Msg, Session};
use russh::{Channel, ChannelId, CryptoVec};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy)]
pub(crate) struct Script {
    /// What the server answers to anything typed.
    pub reply: &'static str,
    /// The window it grants the client: 0 lets nothing be sent, 1 exactly
    /// one byte (russh never replenishes either).
    pub window: u32,
}

impl Default for Script {
    fn default() -> Self {
        Self { reply: "\r\nSW1# ", window: 2 * 1024 * 1024 }
    }
}

pub(crate) struct FakeServer {
    pub port: u16,
    /// Set once the server's connection to the client has ended.
    pub closed: Arc<AtomicBool>,
}

struct Peer {
    reply: &'static str,
}

#[async_trait]
impl Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(&mut self, _channel: Channel<Msg>, _session: &mut Session) -> Result<bool, Self::Error> {
        Ok(true)
    }

    /// Accepts the forward and then never carries any data over it.
    async fn channel_open_direct_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        _host: &str,
        _port: u32,
        _originator: &str,
        _originator_port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn data(&mut self, channel: ChannelId, _data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        if !self.reply.is_empty() {
            session.data(channel, CryptoVec::from_slice(self.reply.as_bytes()));
        }
        Ok(())
    }
}

impl FakeServer {
    pub async fn spawn(script: Script) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let closed = Arc::new(AtomicBool::new(false));
        let config = Arc::new(Config {
            keys: vec![russh_keys::key::KeyPair::generate_ed25519().unwrap()],
            window_size: script.window,
            ..Config::default()
        });
        let flag = closed.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            if let Ok(session) = russh::server::run_stream(config, stream, Peer { reply: script.reply }).await {
                // However it ends, the connection is over.
                let _ = session.await;
            }
            flag.store(true, Ordering::SeqCst);
        });
        Self { port, closed }
    }
}

/// A TCP relay to `port` that can stop reading from the client, as a switch
/// does when it stops taking bytes off the wire.
pub(crate) async fn relay(port: u16) -> (u16, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_port = listener.local_addr().unwrap().port();
    let stalled = Arc::new(AtomicBool::new(false));
    let flag = stalled.clone();
    tokio::spawn(async move {
        let (client, _) = listener.accept().await.unwrap();
        let server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut client_rx, mut client_tx) = client.into_split();
        let (mut server_rx, mut server_tx) = server.into_split();
        tokio::spawn(async move {
            // Ends when either side closes, which is all this relay needs.
            let _ = tokio::io::copy(&mut server_rx, &mut client_tx).await;
        });
        let mut buf = [0u8; 4096];
        loop {
            if flag.load(Ordering::SeqCst) {
                // Keeps the socket open without reading it.
                std::future::pending::<()>().await;
            }
            match tokio::time::timeout(std::time::Duration::from_millis(20), client_rx.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => break,
                Ok(Ok(n)) => {
                    if server_tx.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                Err(_) => {}
            }
        }
    });
    (relay_port, stalled)
}

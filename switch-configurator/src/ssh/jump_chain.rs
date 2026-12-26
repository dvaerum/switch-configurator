use anyhow::{Context, Result};
use std::future::Future;
use std::time::Duration;
use tokio::io::DuplexStream;
use tokio::net::TcpStream;
use tracing::info;
use crate::models::{JumpHost, ResolvedJumpHost};
use crate::ssh::jump_host::JumpHostSession;
use crate::ssh::jump_host_parser::resolve_jump_host;

/// Manages a chain of jump host connections
pub struct JumpHostChain {
    sessions: Vec<JumpHostSession>,
    /// The only real socket in the chain: shutting it down ends every hop.
    socket: std::net::TcpStream,
}

impl JumpHostChain {
    /// Log in to each jump host through the one before it, and return the
    /// stream from the last one to the target.
    ///
    /// `timeout` bounds each hop on its own.
    pub async fn establish(
        jump_hosts: &[JumpHost],
        target_host: &str,
        target_port: u16,
        target_username: &str,
        timeout: Duration,
    ) -> Result<(Self, DuplexStream)> {
        let hops: Vec<ResolvedJumpHost> = jump_hosts
            .iter()
            .enumerate()
            .map(|(idx, jump_host)| {
                resolve_jump_host(jump_host, target_username)
                    .with_context(|| format!("Failed to resolve jump host #{}", idx + 1))
            })
            .collect::<Result<_>>()?;
        let names: Vec<String> = hops
            .iter()
            .enumerate()
            .map(|(idx, hop)| format!("jump host #{} ({}:{})", idx + 1, hop.hostname, hop.port))
            .collect();
        let first = hops.first().context("Jump host chain is empty")?;

        info!(
            "Establishing jump host chain: {} hops to {}:{}",
            hops.len(),
            target_host,
            target_port
        );

        let (session, socket) = bounded_step(timeout, &names[0], async {
            let stream = TcpStream::connect((&first.hostname[..], first.port)).await?.into_std()?;
            let socket = stream.try_clone()?;
            let session = JumpHostSession::connect(first.clone(), TcpStream::from_std(stream)?).await?;
            Ok((session, socket))
        })
        .await?;
        let mut sessions = vec![session];

        for (idx, hop) in hops.iter().enumerate().skip(1) {
            let what = format!("{} through {}", names[idx], names[idx - 1]);
            let previous = &mut sessions[idx - 1];
            let session = bounded_step(timeout, &what, async {
                let stream = previous.open_forward(&hop.hostname, hop.port).await?;
                JumpHostSession::connect(hop.clone(), stream).await
            })
            .await?;
            sessions.push(session);
        }

        let last = hops.len() - 1;
        let what = format!("{}:{} through {}", target_host, target_port, names[last]);
        let stream = bounded_step(timeout, &what, sessions[last].open_forward(target_host, target_port)).await?;

        Ok((Self { sessions, socket }, stream))
    }

    /// A second handle on the socket to the first hop.
    pub fn socket(&self) -> std::io::Result<std::net::TcpStream> {
        self.socket.try_clone()
    }

    /// Get number of hops in the chain
    pub fn hop_count(&self) -> usize {
        self.sessions.len()
    }

    /// Disconnect all jump host sessions, the farthest first
    pub async fn disconnect(self) {
        info!("Disconnecting jump host chain ({} hops)", self.sessions.len());
        for session in self.sessions.into_iter().rev() {
            session.disconnect().await;
        }
    }
}

/// One step of the chain, failing with an error that names what it was
/// connecting to.
async fn bounded_step<T>(limit: Duration, what: &str, step: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, step)
        .await
        .map_err(|_| anyhow::anyhow!("Connecting to {} timed out after {:?}", what, limit))?
        // One message, so that a log of the outermost error still names the hop.
        .map_err(|e| anyhow::anyhow!("Failed to connect to {}: {:#}", what, e))
}

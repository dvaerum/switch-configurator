use anyhow::{Context, Result};
use russh::client;
use russh_keys::key;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tracing::{debug, info, warn};
use crate::models::ResolvedJumpHost;
use crate::ssh::IO_TIMEOUT;

/// How long a forward may take to deliver what the next hop sent last.
const FORWARD_DRAIN: std::time::Duration = std::time::Duration::from_secs(1);

pub struct JumpHostSession {
    session: Arc<tokio::sync::Mutex<russh::client::Handle<Handler>>>,
    info: ResolvedJumpHost,
    /// Task carrying the forward to the next hop. It holds `session`, so it has
    /// to be aborted for the session to close.
    forwarder: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for JumpHostSession {
    fn drop(&mut self) {
        if let Some(task) = &self.forwarder {
            task.abort();
        }
    }
}

struct Handler;

#[async_trait::async_trait]
impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &key::PublicKey,
    ) -> Result<bool, Self::Error> {
        // TODO: Implement proper host key verification
        Ok(true)
    }
}

impl JumpHostSession {
    /// Log in to a jump host over `stream`: a TCP connection for the first hop,
    /// the previous hop's forward for the others.
    /// Authentication priority: SSH key -> Password
    pub async fn connect<S>(resolved: ResolvedJumpHost, stream: S) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        info!(
            "Connecting to jump host {}@{}:{}",
            resolved.username, resolved.hostname, resolved.port
        );

        // Configure with legacy algorithms for compatibility
        let mut config = russh::client::Config::default();
        config.preferred.kex = std::borrow::Cow::Borrowed(&[
            russh::kex::CURVE25519,
            russh::kex::DH_G14_SHA256,
            russh::kex::DH_G14_SHA1,  // Legacy algorithm for older hosts
            russh::kex::DH_G16_SHA512,
        ]);
        // Include legacy ssh-rsa for older hosts that don't support modern algorithms
        config.preferred.key = std::borrow::Cow::Borrowed(&[
            russh_keys::key::ED25519,
            russh_keys::key::ECDSA_SHA2_NISTP256,
            russh_keys::key::ECDSA_SHA2_NISTP521,
            russh_keys::key::RSA_SHA2_256,
            russh_keys::key::RSA_SHA2_512,
            russh_keys::key::SSH_RSA,  // Legacy ssh-rsa
        ]);
        let handler = Handler;

        let mut session = russh::client::connect_stream(
            Arc::new(config),
            stream,
            handler,
        )
        .await
        .with_context(|| {
            format!(
                "Failed to establish connection to jump host {}:{}",
                resolved.hostname, resolved.port
            )
        })?;

        // Try authentication methods in priority order
        let authenticated = Self::authenticate(&mut session, &resolved).await?;

        if !authenticated {
            anyhow::bail!(
                "All authentication methods failed for jump host {}@{}:{}",
                resolved.username,
                resolved.hostname,
                resolved.port
            );
        }

        info!(
            "Successfully authenticated to jump host {}@{}:{}",
            resolved.username, resolved.hostname, resolved.port
        );

        Ok(Self {
            session: Arc::new(tokio::sync::Mutex::new(session)),
            info: resolved,
            forwarder: None,
        })
    }

    /// Try authentication methods in priority order
    /// Priority: 1. SSH key (if provided), 2. Password (if provided)
    async fn authenticate(
        session: &mut russh::client::Handle<Handler>,
        resolved: &ResolvedJumpHost,
    ) -> Result<bool> {
        let mut attempted_methods = Vec::new();

        // Priority 1: SSH Key Authentication
        if let Some(key_path) = &resolved.ssh_key_path {
            debug!("Attempting SSH key authentication with: {}", key_path);
            attempted_methods.push("ssh-key");

            match Self::try_key_auth(session, &resolved.username, key_path).await {
                Ok(true) => {
                    info!("SSH key authentication succeeded");
                    return Ok(true);
                }
                Ok(false) => {
                    debug!("SSH key authentication rejected");
                }
                Err(e) => {
                    warn!("SSH key authentication error: {}", e);
                }
            }
        }

        // Priority 2: Password Authentication
        if let Some(password) = &resolved.password {
            debug!("Attempting password authentication");
            attempted_methods.push("password");

            match Self::try_password_auth(session, &resolved.username, password).await {
                Ok(true) => {
                    info!("Password authentication succeeded");
                    return Ok(true);
                }
                Ok(false) => {
                    debug!("Password authentication rejected");
                }
                Err(e) => {
                    warn!("Password authentication error: {}", e);
                }
            }
        }

        // No authentication method succeeded
        if attempted_methods.is_empty() {
            anyhow::bail!(
                "No authentication credentials provided for jump host {}@{}:{}",
                resolved.username,
                resolved.hostname,
                resolved.port
            );
        }

        Ok(false)
    }

    /// Attempt SSH key authentication
    async fn try_key_auth(
        session: &mut russh::client::Handle<Handler>,
        username: &str,
        key_path: &str,
    ) -> Result<bool> {
        // Expand ~ to home directory
        let expanded_path = crate::ssh::expand_tilde(key_path);
        let key_pair = russh_keys::load_secret_key(expanded_path.as_ref(), None)
            .with_context(|| format!("Failed to load SSH key: {}", key_path))?;

        session
            .authenticate_publickey(username, Arc::new(key_pair))
            .await
            .context("SSH key authentication failed")
    }

    /// Attempt password authentication
    async fn try_password_auth(
        session: &mut russh::client::Handle<Handler>,
        username: &str,
        password: &str,
    ) -> Result<bool> {
        session
            .authenticate_password(username, password)
            .await
            .context("Password authentication failed")
    }

    /// Open a forward through this jump host to `target_host:target_port`, as
    /// the stream the next SSH session runs over.
    pub async fn open_forward(&mut self, target_host: &str, target_port: u16) -> Result<DuplexStream> {
        let via = format!(
            "{}:{} through jump host {}:{}",
            target_host, target_port, self.info.hostname, self.info.port
        );
        let mut channel = self
            .session
            .lock()
            .await
            .channel_open_direct_tcpip(target_host, target_port as u32, "127.0.0.1", 0)
            .await
            .with_context(|| format!("Opening a connection to {} failed", via))?;

        // Not `Channel::into_stream`: its writer spins while the window is
        // exhausted and cannot be stopped from outside, a task can.
        let (near, mut far) = tokio::io::duplex(64 * 1024);
        self.forwarder = Some(tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            loop {
                tokio::select! {
                    read = far.read(&mut buf) => match read {
                        Ok(0) => break,
                        Ok(n) => {
                            let what = format!("SSH write to {}", via);
                            if let Err(e) = crate::ssh::bounded(IO_TIMEOUT, &what, channel.data(&buf[..n])).await {
                                warn!("{:#}", e);
                                break;
                            }
                        }
                        Err(e) => {
                            warn!("Forward to {} failed: {}", via, e);
                            break;
                        }
                    },
                    msg = channel.wait() => match msg {
                        Some(russh::ChannelMsg::Data { data }) => {
                            if let Err(e) = far.write_all(&data).await {
                                debug!("Forward to {} closed: {}", via, e);
                                break;
                            }
                        }
                        Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close) | None => break,
                        _ => {}
                    },
                }
            }
            if let Err(e) = channel.close().await {
                debug!("Forward to {} was already gone: {}", via, e);
            }
        }));

        Ok(near)
    }

    /// Say goodbye, after giving the forward time to carry the next hop's own.
    pub async fn disconnect(mut self) {
        let name = format!("{}:{}", self.info.hostname, self.info.port);
        if let Some(mut task) = self.forwarder.take() {
            if tokio::time::timeout(FORWARD_DRAIN, &mut task).await.is_err() {
                task.abort();
            }
        }
        let session = self.session.lock().await;
        let goodbye = session.disconnect(russh::Disconnect::ByApplication, "", "");
        if let Err(e) = crate::ssh::bounded(IO_TIMEOUT, &format!("SSH disconnect from jump host {}", name), goodbye).await {
            warn!("{:#}", e);
        }
    }

    /// Get jump host info for logging
    pub fn info(&self) -> &ResolvedJumpHost {
        &self.info
    }
}

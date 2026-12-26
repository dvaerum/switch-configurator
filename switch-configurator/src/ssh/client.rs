use anyhow::{Context, Result};
use russh::client;
use russh_keys::key;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, trace, warn};
use crate::models::{Credentials, JumpHost};
use crate::ssh::jump_chain::JumpHostChain;

/// Matches `Settings::ssh_timeout_secs`' default.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

pub struct SshClient {
    session: Option<russh::client::Handle<Handler>>,
    shell_channel: Option<russh::Channel<russh::client::Msg>>,
    host: String,
    port: u16,
    debug_mode: bool,
    dry_run: bool,
    jump_chain: Option<JumpHostChain>,
    /// The jump chain's forward to the switch, waiting to be logged in over.
    tunnel: Option<tokio::io::DuplexStream>,
    /// Upper bound for connect + authenticate, for each hop of a jump chain on
    /// its own; russh has no timeout of its
    /// own, so an unreachable or silent host would otherwise wait for the OS
    /// TCP timeout (minutes) per attempt.
    connect_timeout: Duration,
    /// Masks SNMP secrets in command/wire logs (see `crate::redact`).
    redactor: crate::redact::CommandRedactor,
    /// Bound on one send and on the disconnect.
    write_timeout: Duration,
    timed_out: bool,
    /// The connection's socket, kept to cut a session russh can no longer
    /// close because its writer is blocked.
    socket: Option<std::net::TcpStream>,
}

/// `channel.data` waits for the switch's window and for russh's writer, both
/// without limit.
async fn send_bounded(
    channel: &russh::Channel<russh::client::Msg>,
    bytes: &[u8],
    limit: Duration,
    host: &str,
    port: u16,
) -> Result<()> {
    super::bounded(limit, &format!("SSH write to {}:{}", host, port), channel.data(bytes)).await
}

struct Handler;

#[async_trait::async_trait]
impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &key::PublicKey,
    ) -> Result<bool, Self::Error> {
        // In production, implement proper host key verification
        Ok(true)
    }
}

impl SshClient {
    pub fn new(host: String, port: u16) -> Self {
        Self {
            session: None,
            shell_channel: None,
            host,
            port,
            debug_mode: false,
            dry_run: false,
            jump_chain: None,
            tunnel: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            redactor: crate::redact::CommandRedactor::new(),
            write_timeout: super::IO_TIMEOUT,
            timed_out: false,
            socket: None,
        }
    }

    /// Bound how long connect + auth may take, per hop.
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    #[cfg(test)]
    pub(crate) fn set_write_timeout(&mut self, timeout: Duration) {
        self.write_timeout = timeout;
    }

    /// A send or prompt wait gave up: the session's state is unknown.
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }

    /// Enable debug mode (prompts before each command)
    pub fn with_debug_mode(mut self, enabled: bool) -> Self {
        self.debug_mode = enabled;
        self
    }

    /// Enable dry-run mode (shows commands without executing)
    pub fn with_dry_run(mut self, enabled: bool) -> Self {
        self.dry_run = enabled;
        self
    }

    /// Connect to the switch using password authentication
    pub async fn connect_with_password(&mut self, username: &str, password: &str) -> Result<()> {
        // Configure with legacy algorithms for network equipment compatibility
        let mut config = russh::client::Config::default();
        config.preferred.kex = std::borrow::Cow::Borrowed(&[
            russh::kex::CURVE25519,
            russh::kex::DH_G14_SHA256,
            russh::kex::DH_G14_SHA1,  // Legacy algorithm for older switches
            russh::kex::DH_G16_SHA512,
        ]);
        // Include legacy ssh-rsa for older network equipment that doesn't support modern algorithms
        config.preferred.key = std::borrow::Cow::Borrowed(&[
            russh_keys::key::ED25519,
            russh_keys::key::ECDSA_SHA2_NISTP256,
            russh_keys::key::ECDSA_SHA2_NISTP521,
            russh_keys::key::RSA_SHA2_256,
            russh_keys::key::RSA_SHA2_512,
            russh_keys::key::SSH_RSA,  // Legacy ssh-rsa for older switches
        ]);
        let handler = Handler;

        let mut session = self.open_transport(config, handler).await?;

        let auth_res = session
            .authenticate_password(username, password)
            .await
            .context("Failed to authenticate with password")?;

        if !auth_res {
            anyhow::bail!("Authentication failed");
        }

        self.session = Some(session);
        debug!("SSH connection established to {}:{}", self.host, self.port);

        // Open interactive shell with PTY for switches that don't support exec mode
        self.open_shell().await?;

        Ok(())
    }

    /// Connect to the switch using key-based authentication
    pub async fn connect_with_key(&mut self, username: &str, key_path: &str) -> Result<()> {
        // Configure with legacy algorithms for network equipment compatibility
        let mut config = russh::client::Config::default();
        config.preferred.kex = std::borrow::Cow::Borrowed(&[
            russh::kex::CURVE25519,
            russh::kex::DH_G14_SHA256,
            russh::kex::DH_G14_SHA1,  // Legacy algorithm for older switches
            russh::kex::DH_G16_SHA512,
        ]);
        // Include legacy ssh-rsa for older network equipment that doesn't support modern algorithms
        config.preferred.key = std::borrow::Cow::Borrowed(&[
            russh_keys::key::ED25519,
            russh_keys::key::ECDSA_SHA2_NISTP256,
            russh_keys::key::ECDSA_SHA2_NISTP521,
            russh_keys::key::RSA_SHA2_256,
            russh_keys::key::RSA_SHA2_512,
            russh_keys::key::SSH_RSA,  // Legacy ssh-rsa for older switches
        ]);
        let handler = Handler;

        // Expand ~ to home directory
        let expanded_path = crate::ssh::expand_tilde(key_path);
        let key_pair = russh_keys::load_secret_key(expanded_path.as_ref(), None)
            .context("Failed to load SSH key")?;

        let mut session = self.open_transport(config, handler).await?;

        let auth_res = session
            .authenticate_publickey(username, Arc::new(key_pair))
            .await
            .context("Failed to authenticate with key")?;

        if !auth_res {
            anyhow::bail!("Key authentication failed");
        }

        self.session = Some(session);
        debug!("SSH connection established to {}:{}", self.host, self.port);

        // Open interactive shell with PTY for switches that don't support exec mode
        self.open_shell().await?;

        Ok(())
    }

    /// `russh::client::connect`, keeping a second handle on the socket. Behind
    /// jump hosts it runs over the chain's forward instead.
    async fn open_transport(
        &mut self,
        config: russh::client::Config,
        handler: Handler,
    ) -> Result<russh::client::Handle<Handler>> {
        let failed = format!("Failed to establish SSH connection to {}:{}", self.host, self.port);
        if let Some(tunnel) = self.tunnel.take() {
            return russh::client::connect_stream(Arc::new(config), tunnel, handler)
                .await
                .map_err(|e| anyhow::anyhow!("{}: {}", failed, e));
        }
        let stream = tokio::net::TcpStream::connect((&self.host[..], self.port))
            .await
            .context(failed.clone())?
            .into_std()?;
        self.socket = Some(stream.try_clone()?);
        russh::client::connect_stream(Arc::new(config), tokio::net::TcpStream::from_std(stream)?, handler)
            .await
            .map_err(|e| anyhow::anyhow!("{}: {}", failed, e))
    }

    /// Open interactive shell with PTY (required for switches like Aruba that don't support exec mode)
    async fn open_shell(&mut self) -> Result<()> {
        let session = self
            .session
            .as_mut()
            .context("Not connected")?;

        let mut channel = session
            .channel_open_session()
            .await
            .context("Failed to open shell channel")?;

        // Request PTY
        channel
            .request_pty(
                false,
                "vt100",  // Terminal type
                80,       // Width (columns)
                24,       // Height (rows)
                0,        // Pixel width (unused)
                0,        // Pixel height (unused)
                &[],      // Terminal modes
            )
            .await
            .context("Failed to request PTY")?;

        // Request shell
        channel
            .request_shell(false)
            .await
            .context("Failed to request shell")?;

        debug!("Interactive shell opened with PTY");

        // Wait for initial prompt
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.clear_buffer(&mut channel).await?;

        self.shell_channel = Some(channel);
        Ok(())
    }

    /// Clear any buffered data from the channel
    async fn clear_buffer(&self, channel: &mut russh::Channel<russh::client::Msg>) -> Result<()> {
        // Try to read any pending data with a short timeout
        loop {
            tokio::select! {
                msg = channel.wait() => {
                    match msg {
                        Some(russh::ChannelMsg::Data { .. }) => continue,
                        _ => break,
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => break,
            }
        }
        Ok(())
    }

    /// Wait for switch prompt (adapted from SerialClient logic).
    ///
    /// Uses a confirmation wait to avoid false-positive prompt detection.
    /// After detecting what looks like a prompt, waits briefly to confirm
    /// no more data is coming (which would indicate the match was inside
    /// command output, not the actual prompt).
    pub(crate) async fn wait_for_prompt(&mut self, timeout_secs: u64) -> Result<String> {
        let channel = self
            .shell_channel
            .as_mut()
            .context("Shell not opened")?;

        let mut output = Vec::new();
        let timeout = Duration::from_secs(timeout_secs);
        let start = tokio::time::Instant::now();
        let mut last_data_time = tokio::time::Instant::now();
        let mut prompt_detected_at: Option<tokio::time::Instant> = None;

        // Pre-compile regexes outside the loop
        let ansi_regex = regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap();
        // Prompt: hostname with at least 2 chars, optional (context), then # or >
        let prompt_regex = regex::Regex::new(r"^[\w-]{2,}\s*(\([^\)]+\))?\s*[>#]\s*$").unwrap();
        let interactive_regex = regex::Regex::new(
            r"(Username|username|Password|password|Enable password):\s*$"
        ).unwrap();
        let press_key_regex = regex::Regex::new(r"Press any key to continue\s*$").unwrap();
        let more_regex = regex::Regex::new(r"--\s*MORE\s*--").unwrap();

        // SSH is faster than serial, so a shorter confirmation delay is fine
        let prompt_confirm_delay = Duration::from_millis(200);
        let idle_settle_time = Duration::from_millis(300);

        loop {
            if start.elapsed() > timeout {
                let text = String::from_utf8_lossy(&output);
                let clean = ansi_regex.replace_all(&text, "");
                warn!(
                    "Timeout waiting for prompt after {}s. Output length: {} bytes. Last received (clean): {:?}",
                    timeout_secs,
                    output.len(),
                    &clean[clean.len().saturating_sub(200)..]
                );
                self.timed_out = true;
                anyhow::bail!("Timeout waiting for prompt from {}:{}", self.host, self.port);
            }

            // Check if a previously detected prompt has been confirmed
            if let Some(detected_at) = prompt_detected_at {
                if last_data_time <= detected_at && detected_at.elapsed() >= prompt_confirm_delay {
                    let text = String::from_utf8_lossy(&output);
                    trace!("Prompt confirmed after {}ms settle time", prompt_confirm_delay.as_millis());
                    return Ok(text.to_string());
                }
            }

            tokio::select! {
                msg = channel.wait() => {
                    match msg {
                        Some(russh::ChannelMsg::Data { data }) => {
                            output.extend_from_slice(&data);
                            last_data_time = tokio::time::Instant::now();

                            // New data arrived - any previous prompt detection was a false positive
                            if prompt_detected_at.is_some() {
                                trace!("New data arrived after prompt detection - was a false positive, continuing to read");
                                prompt_detected_at = None;
                            }

                            let text = String::from_utf8_lossy(&output);
                            trace!("Received {} bytes (total: {}), last 100 chars: {:?}", data.len(), output.len(), self.redactor.peek_text(&text[text.len().saturating_sub(100)..]));

                            let clean = ansi_regex.replace_all(&text, "");

                            // Handle special prompts that need immediate action
                            if press_key_regex.is_match(&clean) {
                                debug!("Detected 'Press any key to continue' prompt, sending ENTER");
                                if let Err(e) = send_bounded(channel, b"\r", self.write_timeout, &self.host, self.port).await {
                                    self.timed_out = true;
                                    return Err(e);
                                }
                                output.clear();
                                last_data_time = tokio::time::Instant::now();
                                prompt_detected_at = None;
                                continue;
                            }

                            if more_regex.is_match(&clean) {
                                debug!("Detected '-- MORE --' paging prompt, sending SPACE");
                                if let Err(e) = send_bounded(channel, b" ", self.write_timeout, &self.host, self.port).await {
                                    self.timed_out = true;
                                    return Err(e);
                                }
                                // Remove the answered pager prompt so the stale
                                // marker can't re-match forever (page content kept).
                                crate::ssh::strip_pager_prompt(&mut output);
                                last_data_time = tokio::time::Instant::now();
                                prompt_detected_at = None;
                                continue;
                            }

                            // Check for interactive prompts (return immediately)
                            if interactive_regex.is_match(&clean) {
                                trace!("Interactive prompt detected (Username/Password)!");
                                return Ok(text.to_string());
                            }

                            // Check last non-empty line for a command prompt
                            let last_nonempty_line = clean.lines()
                                .rev()
                                .find(|line| !line.trim().is_empty())
                                .unwrap_or("")
                                .trim();

                            let has_prompt = prompt_regex.is_match(last_nonempty_line);

                            // Also check last 3 lines for Cisco log message case
                            let has_prompt_in_recent = if !has_prompt {
                                clean.lines().rev().take(3).any(|line| {
                                    prompt_regex.is_match(line.trim())
                                })
                            } else {
                                false
                            };

                            // Also check end of last line for prompt (handles command
                            // echo + prompt on same line, e.g. "no pageSwitch# ")
                            let has_prompt_at_end = if !has_prompt && !has_prompt_in_recent {
                                let end_prompt_regex = &*crate::ssh::END_PROMPT_REGEX;
                                end_prompt_regex.is_match(last_nonempty_line)
                            } else {
                                false
                            };

                            if has_prompt || has_prompt_in_recent || has_prompt_at_end {
                                trace!(
                                    "Potential prompt detected: {:?} (starting {}ms confirmation wait)",
                                    self.redactor.peek_text(last_nonempty_line),
                                    prompt_confirm_delay.as_millis()
                                );
                                prompt_detected_at = Some(tokio::time::Instant::now());
                            }
                        }
                        Some(russh::ChannelMsg::Eof) | None => {
                            anyhow::bail!("Channel closed while waiting for prompt");
                        }
                        _ => {}
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    // Check for confirmation timeout
                    if let Some(detected_at) = prompt_detected_at {
                        if last_data_time <= detected_at && detected_at.elapsed() >= prompt_confirm_delay {
                            let text = String::from_utf8_lossy(&output);
                            trace!("Prompt confirmed via idle check after {}ms", prompt_confirm_delay.as_millis());
                            return Ok(text.to_string());
                        }
                    }

                    // Idle-settle path
                    if prompt_detected_at.is_none()
                        && last_data_time.elapsed() > idle_settle_time
                        && !output.is_empty()
                    {
                        let text = String::from_utf8_lossy(&output);
                        let clean = ansi_regex.replace_all(&text, "");

                        let last_nonempty_line = clean.lines()
                            .rev()
                            .find(|line| !line.trim().is_empty())
                            .unwrap_or("")
                            .trim();

                        let end_prompt_regex = &*crate::ssh::END_PROMPT_REGEX;
                        if prompt_regex.is_match(last_nonempty_line)
                            || interactive_regex.is_match(&clean)
                            || end_prompt_regex.is_match(last_nonempty_line)
                            || clean.lines().rev().take(3).any(|l| prompt_regex.is_match(l.trim()))
                        {
                            trace!("Prompt detected in idle-settle path: {:?}", self.redactor.peek_text(last_nonempty_line));
                            return Ok(text.to_string());
                        }
                    }
                }
            }
        }
    }

    /// Execute a command and return the output
    pub async fn execute_command(&mut self, command: &str) -> Result<String> {
        // Advances the redactor's block state; later logs for this command
        // (and its echoed output) go through `peek_text`.
        let shown = self.redactor.redact(command);
        info!("📝 Command: {}", shown);

        // Debug mode: prompt for confirmation
        if self.debug_mode {
            print!("   Execute this command? [Y/n/q]: ");
            io::stdout().flush()?;

            let mut input = String::new();
            io::stdin().read_line(&mut input)?;
            let response = input.trim().to_lowercase();

            match response.as_str() {
                "q" | "quit" | "exit" => {
                    anyhow::bail!("User aborted execution");
                }
                "n" | "no" => {
                    info!("   ⏭️  Skipped by user");
                    return Ok(String::new());
                }
                _ => {
                    // "y", "yes", or empty (default yes)
                }
            }
        }

        // Dry-run mode: skip execution (except for read-only commands and session settings)
        let is_readonly = command.trim().starts_with("show ");
        let is_session_setting = command.trim() == "no page"
            || command.trim() == "terminal length 0"
            || command.trim() == "terminal pager 0"
            || command.trim() == "end"  // FortiSwitch: exit config mode
            // FortiSwitch pagination control (see `connect()` in fortiswitch.rs):
            // must still run in dry-run mode, or `show` commands issued right
            // after skip straight into an unanswered "--More--" pager prompt
            // and hang until the read times out. Confirmed on real hardware.
            || command.trim() == "config system console"
            || command.trim() == "set output standard";

        if self.dry_run && !is_readonly && !is_session_setting {
            info!("   🔍 [DRY-RUN] Would execute (skipped)");
            return Ok(String::new());
        }

        // In dry-run mode, allow 'show' commands and session settings to execute
        if self.dry_run && (is_readonly || is_session_setting) {
            if is_readonly {
                info!("   🔍 [DRY-RUN] Executing read-only command");
            } else {
                info!("   🔍 [DRY-RUN] Executing session setting");
            }
        }

        // Use interactive shell channel instead of exec mode
        let channel = self
            .shell_channel
            .as_mut()
            .context("Shell channel not opened")?;

        // Send command with newline
        let cmd_with_newline = format!("{}\r", command);
        if let Err(e) = send_bounded(channel, cmd_with_newline.as_bytes(), self.write_timeout, &self.host, self.port).await {
            self.timed_out = true;
            return Err(e);
        }

        // Wait for prompt and get output
        let timeout = if is_readonly || is_session_setting { 60 } else { 120 };
        let output = self.wait_for_prompt(timeout).await?;

        // Remove command echo and prompt from output
        let clean_output = self.clean_command_output(&output, command);

        if !clean_output.is_empty() {
            debug!("Command output: {} bytes", clean_output.len());
        }

        Ok(clean_output)
    }

    /// Clean command output by removing echo and prompt
    fn clean_command_output(&self, output: &str, command: &str) -> String {
        // Remove ANSI escape sequences
        let clean = regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]")
            .unwrap()
            .replace_all(output, "");

        let mut lines: Vec<&str> = clean.lines().collect();

        // Remove command echo (first line usually contains the command)
        if !lines.is_empty() {
            let first_line = lines[0].trim();
            if first_line.contains(command) || first_line.is_empty() {
                lines.remove(0);
            }
        }

        // Remove prompt from last line
        if !lines.is_empty() {
            let last_idx = lines.len() - 1;
            let last_line = lines[last_idx].trim();
            let prompt_regex = regex::Regex::new(r"[\w-]+(\([^\)]+\))?[>#]\s*$").unwrap();
            if prompt_regex.is_match(last_line) {
                lines.remove(last_idx);
            }
        }

        lines.join("\n")
    }

    /// Execute multiple commands in sequence
    pub async fn execute_commands(&mut self, commands: &[String]) -> Result<Vec<String>> {
        let mut results = Vec::new();

        for command in commands {
            let output = self.execute_command(command).await?;
            results.push(output);
        }

        Ok(results)
    }

    /// Connect with credentials (auto-detects jump host usage)
    pub async fn connect_with_credentials(&mut self, creds: &Credentials) -> Result<()> {
        let result = match creds.jump_hosts.as_deref() {
            Some(jump_hosts) if !jump_hosts.is_empty() => {
                self.connect_via_jump_chain(creds, jump_hosts).await
            }
            _ => self.connect_target_bounded(creds).await,
        };
        match &result {
            Ok(()) => self.timed_out = false,
            Err(_) => {
                // A timeout cancels midway: drop the half-open session.
                self.session = None;
                self.shell_channel = None;
                self.socket = None;
                self.tunnel = None;
            }
        }
        result
    }

    /// Log in to the switch itself, within the connect timeout.
    async fn connect_target_bounded(&mut self, creds: &Credentials) -> Result<()> {
        let limit = self.connect_timeout;
        let (host, port) = (self.host.clone(), self.port);
        tokio::time::timeout(limit, self.connect_target(creds))
            .await
            .map_err(|_| anyhow::anyhow!("SSH connection to {}:{} timed out after {}s", host, port, limit.as_secs()))?
    }

    async fn connect_target(&mut self, creds: &Credentials) -> Result<()> {
        if let Some(password) = &creds.password {
            self.connect_with_password(&creds.username, password).await
        } else if let Some(key_path) = &creds.ssh_key_path {
            self.connect_with_key(&creds.username, key_path).await
        } else {
            anyhow::bail!("No authentication method provided")
        }
    }

    /// Connect with credentials and retry logic
    ///
    /// # Arguments
    /// * `creds` - SSH credentials
    /// * `max_retries` - Maximum number of connection attempts (minimum 1)
    /// * `retry_delay_secs` - Delay in seconds between retry attempts
    ///
    /// # Returns
    /// * `Ok(())` - If connection succeeds
    /// * `Err(...)` - If all retry attempts fail
    pub async fn connect_with_retry(
        &mut self,
        creds: &Credentials,
        max_retries: u32,
        retry_delay_secs: u64,
    ) -> Result<()> {
        // Ensure at least 1 attempt
        let max_attempts = max_retries.max(1);
        let mut last_error = None;

        for attempt in 1..=max_attempts {
            debug!(
                "SSH connection attempt {}/{} to {}",
                attempt, max_attempts, self.host
            );

            match self.connect_with_credentials(creds).await {
                Ok(()) => {
                    if attempt > 1 {
                        info!(
                            "SSH connection succeeded on attempt {}/{} to {}",
                            attempt, max_attempts, self.host
                        );
                    }
                    return Ok(());
                }
                Err(e) => {
                    last_error = Some(e);
                    if attempt < max_attempts {
                        warn!(
                            "SSH connection attempt {}/{} failed to {}: {}, retrying in {}s",
                            attempt,
                            max_attempts,
                            self.host,
                            last_error.as_ref().unwrap(),
                            retry_delay_secs
                        );
                        tokio::time::sleep(Duration::from_secs(retry_delay_secs)).await;
                    }
                }
            }
        }

        // All retries exhausted
        Err(anyhow::anyhow!(
            "SSH connection failed after {} attempts to {}: {}",
            max_attempts,
            self.host,
            last_error.unwrap()
        ))
    }

    /// Validate jump host configuration
    fn validate_jump_hosts(&self, jump_hosts: &[JumpHost]) -> Result<()> {
        if jump_hosts.is_empty() {
            anyhow::bail!("jump_hosts array is empty");
        }

        for (idx, jump_host) in jump_hosts.iter().enumerate() {
            let hop_num = idx + 1;

            // Validate that each hop has at least one authentication method
            let has_auth = jump_host.ssh_key_path.is_some() || jump_host.password.is_some();

            if !has_auth {
                warn!(
                    "Jump host #{} ({}) has no ssh_key_path or password; logging in to it will fail",
                    hop_num, jump_host.host
                );
            }

            // Validate host is not empty
            if jump_host.host.trim().is_empty() {
                anyhow::bail!("Jump host #{} has empty host field", hop_num);
            }
        }

        Ok(())
    }

    /// Connect to target through jump host chain
    async fn connect_via_jump_chain(
        &mut self,
        creds: &Credentials,
        jump_hosts: &[JumpHost],
    ) -> Result<()> {
        self.validate_jump_hosts(jump_hosts)?;

        info!(
            "Connecting to {}:{} via {}-hop jump chain",
            self.host,
            self.port,
            jump_hosts.len()
        );

        let (chain, tunnel) = JumpHostChain::establish(
            jump_hosts,
            &self.host,
            self.port,
            &creds.username,
            self.connect_timeout,
        )
        .await?;
        self.socket = Some(chain.socket()?);
        self.tunnel = Some(tunnel);

        self.connect_target_bounded(creds).await.map_err(|e| {
            anyhow::anyhow!(
                "Failed to connect to {}:{} through {} jump host(s): {:#}",
                self.host,
                self.port,
                chain.hop_count(),
                e
            )
        })?;

        info!("Successfully connected to {} via jump host chain", self.host);
        // Keep jump chain alive
        self.jump_chain = Some(chain);
        Ok(())
    }

    /// Disconnect from the switch (including jump host chain)
    pub async fn disconnect(&mut self) -> Result<()> {
        let mut target = Ok(());
        // Disconnect target
        if let Some(mut session) = self.session.take() {
            self.shell_channel = None;
            target = super::bounded(
                self.write_timeout,
                &format!("SSH disconnect from {}:{}", self.host, self.port),
                session.disconnect(russh::Disconnect::ByApplication, "", ""),
            )
            .await;
            match &target {
                Ok(()) => {
                    debug!("Target SSH connection closed");
                    // Behind a jump host the goodbye has to be on its way
                    // before the chain is taken down.
                    if self.jump_chain.is_some()
                        && tokio::time::timeout(Duration::from_secs(1), &mut session).await.is_err()
                    {
                        debug!("Target SSH session did not end in time");
                    }
                }
                Err(e) => warn!("{:#}", e),
            }
        }
        if let Some(socket) = self.socket.take() {
            // The disconnect is only queued; after a timeout russh may never
            // get to it.
            if self.timed_out || target.is_err() {
                if let Err(e) = socket.shutdown(std::net::Shutdown::Both) {
                    debug!("Could not shut down the socket to {}:{}: {}", self.host, self.port, e);
                }
            }
        }

        // Disconnect jump chain
        if let Some(chain) = self.jump_chain.take() {
            chain.disconnect().await;
        }

        target
    }
}

impl Drop for SshClient {
    fn drop(&mut self) {
        if self.session.is_some() {
            warn!("SshClient dropped without explicit disconnect");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ConnectionType, JumpHost};

    #[test]
    fn test_validate_jump_hosts_empty_array() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts: Vec<JumpHost> = vec![];

        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty"));
    }

    #[test]
    fn test_validate_jump_hosts_empty_host() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts = vec![JumpHost {
            host: "".to_string(),
            username: None,
            port: None,
            ssh_key_path: Some("/key".to_string()),
            password: None,
        }];

        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty host"));
    }

    #[test]
    fn test_validate_jump_hosts_whitespace_only() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts = vec![JumpHost {
            host: "   ".to_string(),
            username: None,
            port: None,
            ssh_key_path: Some("/key".to_string()),
            password: None,
        }];

        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_jump_hosts_valid_with_key() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts = vec![JumpHost {
            host: "bastion.com".to_string(),
            username: Some("user".to_string()),
            port: None,
            ssh_key_path: Some("/path/to/key".to_string()),
            password: None,
        }];

        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_jump_hosts_valid_with_password() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts = vec![JumpHost {
            host: "bastion.com".to_string(),
            username: Some("user".to_string()),
            port: None,
            ssh_key_path: None,
            password: Some("password".to_string()),
        }];

        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_jump_hosts_no_auth_warns() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts = vec![JumpHost {
            host: "bastion.com".to_string(),
            username: Some("user".to_string()),
            port: None,
            ssh_key_path: None,
            password: None,
        }];

        // Should succeed but log a warning
        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_jump_hosts_multi_hop() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        let jump_hosts = vec![
            JumpHost {
                host: "jump1.com".to_string(),
                username: None,
                port: None,
                ssh_key_path: Some("/key1".to_string()),
                password: None,
            },
            JumpHost {
                host: "jump2.com".to_string(),
                username: None,
                port: None,
                ssh_key_path: None,
                password: Some("pass2".to_string()),
            },
            JumpHost {
                host: "jump3.com".to_string(),
                username: None,
                port: None,
                ssh_key_path: Some("/key3".to_string()),
                password: None,
            },
        ];

        let result = client.validate_jump_hosts(&jump_hosts);
        assert!(result.is_ok());
    }

    #[test]
    fn test_ssh_client_new() {
        let client = SshClient::new("192.168.1.1".to_string(), 22);
        assert_eq!(client.host, "192.168.1.1");
        assert_eq!(client.port, 22);
        assert!(!client.debug_mode);
        assert!(!client.dry_run);
        assert!(client.session.is_none());
        assert!(client.jump_chain.is_none());
    }

    #[test]
    fn test_ssh_client_with_debug_mode() {
        let client = SshClient::new("192.168.1.1".to_string(), 22)
            .with_debug_mode(true);
        assert!(client.debug_mode);
    }

    #[test]
    fn test_ssh_client_with_dry_run() {
        let client = SshClient::new("192.168.1.1".to_string(), 22)
            .with_dry_run(true);
        assert!(client.dry_run);
    }

    #[test]
    fn test_session_setting_classification() {
        // Mirrors the exact classification used in execute_command()'s
        // dry-run gate. "config system console" / "set output standard" must
        // run even in dry-run mode: skipping them (as used to happen) means
        // FortiSwitch's pager is never disabled, so a subsequent "show"
        // command hangs on an unanswered "--More--" prompt. Confirmed on
        // real hardware (108F-POE, over serial — same code path SSH shares).
        fn is_session_setting(cmd: &str) -> bool {
            cmd.trim() == "no page"
                || cmd.trim() == "terminal length 0"
                || cmd.trim() == "terminal pager 0"
                || cmd.trim() == "end"
                || cmd.trim() == "config system console"
                || cmd.trim() == "set output standard"
        }

        assert!(is_session_setting("no page"));
        assert!(is_session_setting("terminal length 0"));
        assert!(is_session_setting("terminal pager 0"));
        assert!(is_session_setting("end"));
        assert!(is_session_setting("config system console"));
        assert!(is_session_setting("set output standard"));

        assert!(!is_session_setting("configure terminal"));
        assert!(!is_session_setting("vlan 42"));
    }

    // Tests for connect_with_retry behavior
    // Note: These tests verify the retry logic by checking that the function
    // correctly propagates errors and implements the retry loop.
    // Since we can't mock the actual SSH connection in unit tests,
    // we test the error handling paths.

    #[tokio::test]
    async fn test_connect_with_retry_unreachable_host() {
        // Test that connect_with_retry correctly fails after max retries
        // when connecting to an unreachable host
        let mut client = SshClient::new("192.0.2.1".to_string(), 22); // TEST-NET-1, never reachable
        let creds = Credentials {
            username: "admin".to_string(),
            password: Some("password".to_string()),
            connection_type: ConnectionType::Ssh,
            port: 22,
            serial_device: None,
            baud_rate: 9600,
            ssh_key_path: None,
            jump_hosts: None,
                enable_secret: None,
        };

        // Should fail after retries (using small number for test speed)
        let result = client.connect_with_retry(&creds, 1, 1).await;
        assert!(result.is_err());
        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("192.0.2.1"));
    }

    #[tokio::test]
    async fn test_connect_with_retry_multiple_attempts() {
        // Test that connect_with_retry attempts multiple times
        // Using an unreachable IP with very short delay between retries
        let mut client = SshClient::new("192.0.2.1".to_string(), 22);
        let creds = Credentials {
            username: "admin".to_string(),
            password: Some("password".to_string()),
            connection_type: ConnectionType::Ssh,
            port: 22,
            serial_device: None,
            baud_rate: 9600,
            ssh_key_path: None,
            jump_hosts: None,
                enable_secret: None,
        };

        let result = client.connect_with_retry(&creds, 3, 1).await;

        // Timing is not asserted: the OS TCP timeout can make the retries faster.
        assert!(result.is_err());

        // Verify error message mentions all failed attempts
        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("192.0.2.1"));
        assert!(error_msg.contains("3 attempts"));
    }

    #[tokio::test]
    async fn test_connect_with_retry_zero_retries() {
        // Test behavior with max_retries = 0 (should still attempt once due to .max(1))
        let mut client = SshClient::new("192.0.2.1".to_string(), 22);
        let creds = Credentials {
            username: "admin".to_string(),
            password: Some("password".to_string()),
            connection_type: ConnectionType::Ssh,
            port: 22,
            serial_device: None,
            baud_rate: 9600,
            ssh_key_path: None,
            jump_hosts: None,
                enable_secret: None,
        };

        // With max_retries = 0, it should still attempt once (enforced by .max(1))
        let result = client.connect_with_retry(&creds, 0, 1).await;
        assert!(result.is_err());
        let error_msg = result.unwrap_err().to_string();
        // Should have made 1 attempt
        assert!(error_msg.contains("1 attempts"));
    }

    #[tokio::test]
    async fn test_connect_times_out_when_server_never_speaks() {
        // Accepts TCP (kernel backlog) but never sends an SSH banner: without
        // a connect timeout this hangs until the caller gives up.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = SshClient::new("127.0.0.1".to_string(), port)
            .with_connect_timeout(Duration::from_secs(1));
        let creds = Credentials {
            username: "admin".to_string(),
            password: Some("password".to_string()),
            connection_type: ConnectionType::Ssh,
            port,
            serial_device: None,
            baud_rate: 9600,
            ssh_key_path: None,
            jump_hosts: None,
            enable_secret: None,
        };

        let started = std::time::Instant::now();
        let err = client.connect_with_credentials(&creds).await.unwrap_err().to_string();

        assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
        assert!(err.contains("timed out"), "unexpected error: {err}");
        drop(listener);
    }

    // ---- every SSH I/O await is bounded ----

    use crate::ssh::fake_server::{relay, FakeServer, Script};
    use std::sync::atomic::Ordering;

    fn creds(port: u16) -> Credentials {
        Credentials {
            username: "admin".to_string(),
            password: Some("password".to_string()),
            connection_type: ConnectionType::Ssh,
            port,
            serial_device: None,
            baud_rate: 9600,
            ssh_key_path: None,
            jump_hosts: None,
            enable_secret: None,
        }
    }

    async fn connected(port: u16) -> SshClient {
        let mut client = SshClient::new("127.0.0.1".to_string(), port);
        client.connect_with_credentials(&creds(port)).await.expect("fake server accepts");
        client.set_write_timeout(Duration::from_millis(300));
        client
    }

    /// Fails the test instead of hanging it when an await is unbounded.
    async fn must_finish<T>(op: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(8), op).await.expect("SSH I/O is unbounded")
    }

    async fn eventually(what: &str, check: impl Fn() -> bool) {
        for _ in 0..100 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never happened: {what}");
    }

    #[tokio::test]
    async fn command_send_the_switch_never_takes_fails_with_a_timeout() {
        let server = FakeServer::spawn(Script { window: 0, ..Script::default() }).await;
        let mut client = connected(server.port).await;

        let err = must_finish(client.execute_command("show version")).await.unwrap_err().to_string();

        assert!(err.contains("write") && err.contains("timed out") && err.contains("127.0.0.1"), "{err}");
        assert!(client.timed_out());
    }

    #[tokio::test]
    async fn pager_reply_the_switch_never_takes_fails_with_a_timeout() {
        for reply in ["port1\r\n-- MORE --", "banner\r\nPress any key to continue"] {
            // The one byte of window is used up by the command itself.
            let server = FakeServer::spawn(Script { reply, window: 1, ..Script::default() }).await;
            let mut client = connected(server.port).await;

            let err = must_finish(client.execute_command("")).await.unwrap_err().to_string();

            assert!(err.contains("write") && err.contains("timed out"), "{reply}: {err}");
            assert!(client.timed_out());
        }
    }

    #[tokio::test]
    async fn a_missing_prompt_marks_the_session_as_timed_out_until_reconnected() {
        let server = FakeServer::spawn(Script { reply: "", ..Script::default() }).await;
        let mut client = connected(server.port).await;
        assert!(!client.timed_out());

        let err = must_finish(client.wait_for_prompt(1)).await.unwrap_err().to_string();

        assert!(err.contains("Timeout waiting for prompt") && err.contains("127.0.0.1"), "{err}");
        assert!(client.timed_out());
    }

    #[tokio::test]
    async fn disconnect_on_a_stalled_connection_is_bounded_and_closes_it() {
        let server = FakeServer::spawn(Script { window: u32::MAX, ..Script::default() }).await;
        let (port, stalled) = relay(server.port).await;
        let mut client = connected(port).await;
        // Long enough for russh to have filled the socket and blocked.
        client.set_write_timeout(Duration::from_secs(3));
        stalled.store(true, Ordering::SeqCst);
        // Far more than the socket buffers hold, so russh's writer blocks and
        // its queue fills up.
        let huge = "x".repeat(16 * 1024 * 1024);
        let err = must_finish(client.execute_command(&huge)).await.unwrap_err().to_string();
        assert!(err.contains("timed out"), "{}", &err[..err.len().min(200)]);

        let mut socket = client.socket.as_ref().unwrap().try_clone().unwrap();
        let err = must_finish(client.disconnect()).await.unwrap_err().to_string();

        let write = std::io::Write::write(&mut socket, b"x").map_err(|e| e.kind());
        assert_eq!(write, Err(std::io::ErrorKind::BrokenPipe), "the socket is cut");

        assert!(err.contains("disconnect") && err.contains("timed out") && err.contains("127.0.0.1"), "{err}");
    }

    fn via_jump(target_port: u16, jump_port: u16) -> Credentials {
        Credentials {
            jump_hosts: Some(vec![JumpHost {
                host: "127.0.0.1".to_string(),
                username: Some("jump".to_string()),
                port: Some(jump_port),
                ssh_key_path: None,
                password: Some("password".to_string()),
            }]),
            ..creds(target_port)
        }
    }

    #[tokio::test]
    async fn a_connect_timeout_through_a_jump_host_closes_it_and_keeps_the_target_address() {
        let jump = FakeServer::spawn(Script::default()).await;
        let mut client = SshClient::new("192.0.2.7".to_string(), 22).with_connect_timeout(Duration::from_secs(2));

        let err = must_finish(client.connect_with_credentials(&via_jump(22, jump.port))).await.unwrap_err().to_string();

        assert!(err.contains("192.0.2.7:22") && err.contains("timed out"), "{err}");
        assert_eq!((client.host.as_str(), client.port), ("192.0.2.7", 22), "a retry must dial the switch");
        eventually("jump host session closed", || jump.closed.load(Ordering::SeqCst)).await;
    }

    #[tokio::test]
    async fn disconnecting_the_chain_closes_a_jump_session_that_never_carried_a_connection() {
        let jump = FakeServer::spawn(Script::default()).await;
        let creds = via_jump(22, jump.port);
        let (chain, _tunnel) = JumpHostChain::establish(creds.jump_hosts.as_ref().unwrap(), "192.0.2.7", 22, "admin", Duration::from_secs(5))
            .await
            .unwrap();

        must_finish(chain.disconnect()).await;

        eventually("jump host session closed", || jump.closed.load(Ordering::SeqCst)).await;
    }

    // ---- hop N is reached through hop N-1's forward ----

    use crate::ssh::fake_server::WRONG_PASSWORD;

    fn hop(host: &str, port: u16, password: &str) -> JumpHost {
        JumpHost {
            host: host.to_string(),
            username: Some("jump".to_string()),
            port: Some(port),
            ssh_key_path: None,
            password: Some(password.to_string()),
        }
    }

    /// `hop1` on loopback, then `hop2.invalid`, then `switch.invalid`: neither
    /// of the latter two resolves, so only the forwards reach them.
    struct Chain {
        first: FakeServer,
        second: FakeServer,
        switch: FakeServer,
        creds: Credentials,
    }

    async fn two_hops(script: Script) -> Chain {
        let switch = FakeServer::spawn(script).await;
        let second = FakeServer::jump(script, vec![("switch.invalid:22", switch.port)]).await;
        let first = FakeServer::jump(script, vec![("hop2.invalid:2222", second.port)]).await;
        let creds = Credentials {
            jump_hosts: Some(vec![
                hop("127.0.0.1", first.port, "password"),
                hop("hop2.invalid", 2222, "password"),
            ]),
            ..creds(22)
        };
        Chain { first, second, switch, creds }
    }

    async fn all_closed(servers: &[&FakeServer]) {
        for (idx, server) in servers.iter().enumerate() {
            eventually(&format!("session {idx} closed"), || server.closed.load(Ordering::SeqCst)).await;
        }
    }

    fn switch_client() -> SshClient {
        SshClient::new("switch.invalid".to_string(), 22).with_connect_timeout(Duration::from_secs(5))
    }

    async fn connect_error(client: &mut SshClient, creds: &Credentials) -> String {
        must_finish(client.connect_with_credentials(creds)).await.unwrap_err().to_string()
    }

    #[tokio::test]
    async fn each_hop_is_reached_through_the_one_before_and_all_close_on_disconnect() {
        let chain = two_hops(Script { reply: "\r\nuptime 5 days\r\nSW1# ", ..Script::default() }).await;
        let mut client = switch_client();

        must_finish(client.connect_with_credentials(&chain.creds)).await.unwrap();
        let reply = must_finish(client.execute_command("show version")).await.unwrap();

        assert!(reply.contains("uptime 5 days"), "{reply:?}");
        assert_eq!(*chain.first.forwards.lock().unwrap(), ["hop2.invalid:2222"]);
        assert_eq!(*chain.second.forwards.lock().unwrap(), ["switch.invalid:22"]);
        assert_eq!((client.host.as_str(), client.port), ("switch.invalid", 22));
        assert!(!chain.first.closed.load(Ordering::SeqCst));

        must_finish(client.disconnect()).await.unwrap();

        all_closed(&[&chain.switch, &chain.second, &chain.first]).await;
    }

    #[tokio::test]
    async fn a_rejected_login_on_a_later_hop_names_it_and_closes_the_earlier_ones() {
        let mut chain = two_hops(Script::default()).await;
        chain.creds.jump_hosts.as_mut().unwrap()[1].password = Some(WRONG_PASSWORD.to_string());

        let err = connect_error(&mut switch_client(), &chain.creds).await;

        assert!(err.contains("jump host #2") && err.contains("hop2.invalid:2222"), "{err}");
        all_closed(&[&chain.second, &chain.first]).await;
    }

    #[tokio::test]
    async fn a_rejected_login_on_the_switch_names_it_and_closes_every_hop() {
        let mut chain = two_hops(Script::default()).await;
        chain.creds.password = Some(WRONG_PASSWORD.to_string());

        let err = connect_error(&mut switch_client(), &chain.creds).await;

        assert!(err.contains("switch.invalid:22") && !err.contains("127.0.0.1:22"), "{err}");
        all_closed(&[&chain.switch, &chain.second, &chain.first]).await;
    }

    #[tokio::test]
    async fn a_refused_forward_names_both_ends() {
        // A port nothing listens on.
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let first = FakeServer::jump(Script::default(), vec![("hop2.invalid:22", unused)]).await;
        let creds = Credentials {
            jump_hosts: Some(vec![hop("127.0.0.1", first.port, "password"), hop("hop2.invalid", 22, "password")]),
            ..creds(22)
        };

        let err = connect_error(&mut switch_client(), &creds).await;

        assert!(err.contains("jump host #2 (hop2.invalid:22)"), "{err}");
        assert!(err.contains(&format!("jump host #1 (127.0.0.1:{})", first.port)), "{err}");
        all_closed(&[&first]).await;
    }

    #[tokio::test]
    async fn a_silent_later_hop_times_out_naming_it_and_closes_the_earlier_one() {
        let first = FakeServer::spawn(Script::default()).await;
        let creds = Credentials {
            jump_hosts: Some(vec![hop("127.0.0.1", first.port, "password"), hop("hop2.invalid", 22, "password")]),
            ..creds(22)
        };
        let mut client = switch_client().with_connect_timeout(Duration::from_secs(1));

        let err = connect_error(&mut client, &creds).await;

        assert!(err.contains("jump host #2 (hop2.invalid:22)") && err.contains("timed out after 1s"), "{err}");
        all_closed(&[&first]).await;
    }

    #[tokio::test]
    async fn the_connect_timeout_applies_to_each_hop_on_its_own() {
        // Three logins of 900 ms each: more than 2 s together.
        let chain = two_hops(Script { auth_delay: Duration::from_millis(900), ..Script::default() }).await;
        let mut client = switch_client().with_connect_timeout(Duration::from_secs(2));

        must_finish(client.connect_with_credentials(&chain.creds)).await.unwrap();
        must_finish(client.disconnect()).await.unwrap();
    }

    #[tokio::test]
    async fn a_stalled_first_hop_is_cut_on_disconnect() {
        let switch = FakeServer::spawn(Script::default()).await;
        let jump = FakeServer::jump(Script { window: u32::MAX, ..Script::default() }, vec![("switch.invalid:22", switch.port)]).await;
        let (port, stalled) = relay(jump.port).await;
        let creds = Credentials { jump_hosts: Some(vec![hop("127.0.0.1", port, "password")]), ..creds(22) };
        let mut client = switch_client();
        must_finish(client.connect_with_credentials(&creds)).await.unwrap();
        client.set_write_timeout(Duration::from_secs(2));
        stalled.store(true, Ordering::SeqCst);
        let huge = "x".repeat(16 * 1024 * 1024);
        must_finish(client.execute_command(&huge)).await.unwrap_err();
        let mut socket = client.socket.as_ref().expect("the first hop's socket").try_clone().unwrap();

        // Whether the queued goodbyes fail is beside the point.
        let _ = must_finish(client.disconnect()).await;

        let write = std::io::Write::write(&mut socket, b"x").map_err(|e| e.kind());
        assert_eq!(write, Err(std::io::ErrorKind::BrokenPipe), "the socket is cut");
    }

}

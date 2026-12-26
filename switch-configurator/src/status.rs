use crate::api::API_ENDPOINTS;
use crate::config::AppConfig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, OwnedSemaphorePermit, RwLock, Semaphore};
use tokio::task::JoinHandle;
use tracing::warn;

/// Maximum number of errors to track
const MAX_ERRORS: usize = 50;

/// A console turn held this long is reported (log and `/metrics`), unless the
/// switch sets `settings.turn_warn_after_secs`. Nothing is cancelled or released.
pub const TURN_WARN_AFTER: Duration = Duration::from_secs(10 * 60);

struct HeldTurn {
    since: tokio::time::Instant,
    warn_after: Duration,
}

impl HeldTurn {
    fn starting_now() -> Self {
        Self { since: tokio::time::Instant::now(), warn_after: TURN_WARN_AFTER }
    }
}

/// Service-wide status tracking
#[derive(Clone)]
pub struct StatusTracker {
    inner: Arc<RwLock<StatusTrackerInner>>,
    /// The live configuration, for the per-switch settings.
    config: Option<Arc<RwLock<AppConfig>>>,
}

/// RAII guard returned by `StatusTracker::try_acquire_configuring`. Clears
/// the switch's busy flag when dropped — via a spawned cleanup task, since
/// `Drop` can't `.await` the tracker's lock directly — so every exit path
/// (normal return, early return/`?`, or a panic unwinding through this
/// guard) releases it. See `try_acquire_configuring`'s doc comment for why
/// this replaces manual set/clear call pairs.
pub struct ConfiguringGuard {
    tracker: StatusTracker,
    switch_id: String,
    /// The switch's exclusive turn. Must outlive the busy-flag clear below,
    /// otherwise the next queued holder could set its flag and then have it
    /// wiped by this guard's cleanup.
    permit: Option<OwnedSemaphorePermit>,
    /// Set by `release()` to skip the spawn-on-drop path when the caller
    /// already released explicitly (avoids a redundant spawned task).
    released: bool,
    /// Warns if the turn is still held after the switch's threshold.
    watch: JoinHandle<()>,
}

impl ConfiguringGuard {
    /// Release the busy flag now, synchronously, instead of waiting for
    /// `Drop` to spawn a cleanup task. Prefer this when the caller is
    /// already in an `async` context and wants the flag cleared before
    /// doing anything else (e.g. before recording success/failure status
    /// that itself checks busy state).
    pub async fn release(mut self) {
        self.watch.abort();
        self.tracker.clear_currently_configuring(&self.switch_id).await;
        self.released = true;
        drop(self.permit.take());
    }
}

impl Drop for ConfiguringGuard {
    fn drop(&mut self) {
        self.watch.abort();
        if self.released {
            return;
        }
        let tracker = self.tracker.clone();
        let switch_id = std::mem::take(&mut self.switch_id);
        let permit = self.permit.take();
        tokio::spawn(async move {
            tracker.clear_currently_configuring(&switch_id).await;
            drop(permit);
        });
    }
}

struct StatusTrackerInner {
    start_time: Instant,
    config_metadata: Option<ConfigMetadata>,
    switch_status: std::collections::HashMap<String, SwitchStatus>,
    recent_errors: VecDeque<ErrorRecord>,
    config_validation_issues: Vec<String>,
    last_config_error: Option<ConfigLoadError>,
    /// Set of switch IDs currently being configured (allows parallel applies to different switches)
    currently_configuring: HashMap<String, HeldTurn>,
    /// Set of switch IDs with pending config reload (file watcher queue, max 1 per switch)
    pending_config_reload: HashSet<String>,
    /// Per-switch FIFO turnstile: the switch's serial line / session can
    /// serve exactly one operation at a time, and tokio's semaphore hands
    /// out permits to waiters in arrival order.
    gates: HashMap<String, SwitchGate>,
}

#[derive(Clone)]
struct SwitchGate {
    turn: Arc<Semaphore>,
    waiting: Arc<AtomicUsize>,
    /// Signalled when the switch is removed from the configuration.
    removed: Arc<watch::Sender<()>>,
}

impl SwitchGate {
    fn new() -> Self {
        Self {
            turn: Arc::new(Semaphore::new(1)),
            waiting: Arc::new(AtomicUsize::new(0)),
            removed: Arc::new(watch::Sender::new(())),
        }
    }
}

/// Counts a queued waiter for as long as it is alive. Decrements in `Drop`
/// so a waiter cancelled mid-wait (client disconnect, timeout) still leaves
/// the count correct.
struct WaitingToken(Arc<AtomicUsize>);

impl WaitingToken {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter.clone())
    }
}

impl Drop for WaitingToken {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A request's place in line, taken when the request is accepted: removing the
/// switch after that cancels it, also if the switch is added again.
pub struct QueueTicket {
    switch_id: String,
    removed: watch::Receiver<()>,
}

impl QueueTicket {
    pub fn is_cancelled(&self) -> bool {
        self.removed.has_changed().unwrap_or(true)
    }
}

/// Why a queued operation did not get its turn.
#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("Gave up after waiting {}s for the switch's turn", .0.as_secs())]
    TimedOut(Duration),
    #[error("switch removed from config")]
    Removed,
}

/// Metadata about the loaded configuration
#[derive(Debug, Clone, Serialize)]
pub struct ConfigMetadata {
    pub config_file: PathBuf,
    pub config_folders: Vec<PathBuf>,
    pub last_loaded: DateTime<Utc>,
    pub switches_count: usize,
}

/// Status information for a single switch
#[derive(Debug, Clone, Serialize)]
pub struct SwitchStatus {
    pub id: String,
    pub hostname: String,
    pub model: String,
    pub management_ip: String,
    pub connection_type: String,
    pub last_applied: Option<DateTime<Utc>>,
    pub last_result: Option<String>,
    pub apply_count: u64,
    pub success_count: u64,
    pub failure_count: u64,
    /// Warnings from the most recent configuration cycle (e.g., model mismatch)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Record of an error that occurred
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorRecord {
    pub timestamp: DateTime<Utc>,
    pub error_type: String,
    pub message: String,
    pub switch_hostname: Option<String>,
    pub operation: String,
}

/// Complete service status information
#[derive(Debug, Serialize)]
pub struct ServiceStatus {
    pub service: String,
    pub version: String,
    pub status: String,
    pub uptime_seconds: u64,
    /// List of switch IDs currently being configured (empty when idle)
    pub currently_configuring: Vec<String>,
    /// List of switch IDs with pending config reload from file watcher (queued, waiting)
    pub pending_config_reload: Vec<String>,
    /// Operations waiting their turn per switch (only switches with a queue)
    pub queued_operations: HashMap<String, usize>,
    pub configuration: ConfigurationStatus,
    pub api: ApiInfo,
    pub switches: Vec<SwitchStatus>,
    pub recent_errors: Vec<ErrorRecord>,
    pub runtime: RuntimeInfo,
}

#[derive(Debug, Serialize)]
pub struct ConfigurationStatus {
    pub loaded: bool,
    pub config_file: Option<PathBuf>,
    pub config_folders: Vec<PathBuf>,
    pub last_loaded: Option<DateTime<Utc>>,
    pub switches_count: usize,
    pub validation_issues: Vec<String>,
    pub last_error: Option<ConfigLoadError>,
}

/// Structured information about a configuration load error
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigLoadError {
    pub timestamp: DateTime<Utc>,
    pub error_type: String,
    pub message: String,
    pub affected_switch: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ApiInfo {
    pub port: u16,
    pub endpoints: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RuntimeInfo {
    pub mode: String,
}

impl StatusTracker {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(StatusTrackerInner {
                start_time: Instant::now(),
                config_metadata: None,
                switch_status: std::collections::HashMap::new(),
                recent_errors: VecDeque::with_capacity(MAX_ERRORS),
                config_validation_issues: Vec::new(),
                last_config_error: None,
                currently_configuring: HashMap::new(),
                pending_config_reload: HashSet::new(),
                gates: HashMap::new(),
            })),
            config: None,
        }
    }

    pub fn with_config(mut self, config: Arc<RwLock<AppConfig>>) -> Self {
        self.config = Some(config);
        self
    }

    async fn turn_warn_after(&self, switch_id: &str) -> Duration {
        let Some(config) = &self.config else { return TURN_WARN_AFTER };
        config
            .read()
            .await
            .switches
            .iter()
            .find(|s| s.id == switch_id)
            .map_or(TURN_WARN_AFTER, |s| Duration::from_secs(s.settings.turn_warn_after_secs))
    }

    fn guard(&self, switch_id: String, permit: OwnedSemaphorePermit) -> ConfiguringGuard {
        ConfiguringGuard {
            watch: tokio::spawn(self.clone().watch_turn(switch_id.clone())),
            tracker: self.clone(),
            switch_id,
            permit: Some(permit),
            released: false,
        }
    }

    // Runs as its own task so that taking a turn never waits for the config lock.
    async fn watch_turn(self, switch_id: String) {
        let warn_after = self.turn_warn_after(&switch_id).await;
        let since = match self.inner.write().await.currently_configuring.get_mut(&switch_id) {
            Some(turn) => {
                turn.warn_after = warn_after;
                turn.since
            }
            None => return,
        };
        tokio::time::sleep_until(since + warn_after).await;
        warn!(
            "Switch '{}': console turn still held after {}s; nothing is cancelled",
            switch_id,
            warn_after.as_secs()
        );
    }

    /// Turns held longer than their switch's threshold, with how long so far.
    pub async fn overdue_turns(&self) -> Vec<(String, Duration)> {
        let inner = self.inner.read().await;
        inner
            .currently_configuring
            .iter()
            .filter(|(_, turn)| turn.since.elapsed() >= turn.warn_after)
            .map(|(id, turn)| (id.clone(), turn.since.elapsed()))
            .collect()
    }

    /// Mark a switch as currently being configured
    pub async fn set_currently_configuring(&self, switch_id: String) {
        let mut inner = self.inner.write().await;
        inner.currently_configuring.insert(switch_id, HeldTurn::starting_now());
    }

    /// Clear the currently configuring status for a specific switch
    pub async fn clear_currently_configuring(&self, switch_id: &str) {
        let mut inner = self.inner.write().await;
        let Some(turn) = inner.currently_configuring.remove(switch_id) else { return };
        let held = turn.since.elapsed();
        if held >= turn.warn_after {
            warn!("Switch '{}': console turn released after {}s", switch_id, held.as_secs());
        }
    }

    /// Atomically check-and-mark a switch as busy, in a single write-lock
    /// acquisition. Returns `None` if the switch was already busy (matching
    /// `is_switch_busy`'s definition: currently configuring OR a pending
    /// reload queued); returns `Some(guard)` if this call marked it busy.
    ///
    /// This exists because the separate `is_switch_busy().await` check
    /// followed by a later `set_currently_configuring().await` call (the
    /// pattern every operational endpoint used before this) is a
    /// check-then-act race: two concurrent requests can both observe "not
    /// busy" before either sets the flag, both proceed to open a second,
    /// concurrent session on the same exclusive serial device, and one of
    /// them can hang indefinitely on an I/O call with no timeout of its own
    /// (`write_all`/`flush`/`clear_buffer` in `SerialClient` have none —
    /// only the read side, in `wait_for_prompt`, is bounded). A hung task
    /// never reaches its own cleanup code, so the busy flag it set stays
    /// stuck until the whole service is restarted — confirmed as the real
    /// cause of a live incident on IT-02876-sw1 (currently_configuring
    /// stuck for hours, no corresponding "finished processing request" log
    /// line ever appeared for the hung request).
    ///
    /// The returned `ConfiguringGuard` clears the flag on drop (via a
    /// spawned cleanup task, since `Drop` can't `.await`), so *every* exit
    /// path — normal return, early return, and a Rust panic unwinding
    /// through the guard — releases it. This replaces manual
    /// `set_currently_configuring`/`clear_currently_configuring` call pairs,
    /// which require every call site to also handle every panic path by
    /// hand (nothing in Rust does that automatically without an RAII type).
    pub async fn try_acquire_configuring(&self, switch_id: String) -> Option<ConfiguringGuard> {
        let mut inner = self.inner.write().await;
        if inner.currently_configuring.contains_key(&switch_id) || inner.pending_config_reload.contains(&switch_id) {
            return None;
        }
        let gate = inner.gates.entry(switch_id.clone()).or_insert_with(SwitchGate::new);
        let permit = gate.turn.clone().try_acquire_owned().ok()?;
        inner.currently_configuring.insert(switch_id.clone(), HeldTurn::starting_now());
        drop(inner);
        Some(self.guard(switch_id, permit))
    }

    /// Like `try_acquire_configuring`, but instead of failing when the
    /// switch is busy, wait in a first-come-first-served line for up to
    /// `max_wait`. Returns `None` only if the wait timed out.
    ///
    /// A switch handles one console session at a time and each takes
    /// ~10-14s over serial, so callers that were rejected with `409` used
    /// to retry on their own timers — with no ordering, an unlucky caller
    /// could lose every race indefinitely. Callers that must not wait
    /// (e.g. the background refresher) keep using `try_acquire_configuring`.
    /// A pending config reload is deliberately not a reason to refuse here:
    /// the waiter just takes its turn.
    pub async fn acquire_configuring_queued(&self, switch_id: String, max_wait: Duration) -> Option<ConfiguringGuard> {
        let gate = {
            let mut inner = self.inner.write().await;
            inner.gates.entry(switch_id.clone()).or_insert_with(SwitchGate::new).clone()
        };
        let permit = {
            let _waiting = WaitingToken::new(&gate.waiting);
            tokio::time::timeout(max_wait, gate.turn.clone().acquire_owned())
                .await
                .ok()?
                .expect("switch gate semaphore is never closed")
        };
        self.inner.write().await.currently_configuring.insert(switch_id.clone(), HeldTurn::starting_now());
        Some(self.guard(switch_id, permit))
    }

    pub async fn queue_ticket(&self, switch_id: &str) -> QueueTicket {
        let mut inner = self.inner.write().await;
        let gate = inner.gates.entry(switch_id.to_string()).or_insert_with(SwitchGate::new);
        QueueTicket { switch_id: switch_id.to_string(), removed: gate.removed.subscribe() }
    }

    /// `acquire_configuring_queued` that ends as soon as the switch is removed.
    pub async fn acquire_with_ticket(&self, ticket: &QueueTicket, max_wait: Duration) -> Result<ConfiguringGuard, QueueError> {
        let mut removed = ticket.removed.clone();
        let guard = tokio::select! {
            biased;
            _ = removed.changed() => return Err(QueueError::Removed),
            guard = self.acquire_configuring_queued(ticket.switch_id.clone(), max_wait) => guard,
        };
        // Removal can coincide with the turn becoming free.
        match guard {
            Some(guard) if ticket.is_cancelled() => {
                guard.release().await;
                Err(QueueError::Removed)
            }
            Some(guard) => Ok(guard),
            None => Err(QueueError::TimedOut(max_wait)),
        }
    }

    /// Number of operations currently waiting their turn for a switch.
    pub async fn queued_count(&self, switch_id: &str) -> usize {
        let inner = self.inner.read().await;
        inner.gates.get(switch_id).map_or(0, |g| g.waiting.load(Ordering::SeqCst))
    }

    /// Check if a specific switch is currently being configured
    pub async fn is_currently_configuring(&self, switch_id: &str) -> bool {
        let inner = self.inner.read().await;
        inner.currently_configuring.contains_key(switch_id)
    }

    /// Queue a pending config reload for a switch (replaces any existing pending reload)
    pub async fn queue_pending_reload(&self, switch_id: String) {
        let mut inner = self.inner.write().await;
        inner.pending_config_reload.insert(switch_id);
    }

    /// Take (remove and return true) a pending reload for a switch if one exists
    pub async fn take_pending_reload(&self, switch_id: &str) -> bool {
        let mut inner = self.inner.write().await;
        inner.pending_config_reload.remove(switch_id)
    }

    /// Check if a switch has a pending config reload queued
    pub async fn has_pending_reload(&self, switch_id: &str) -> bool {
        let inner = self.inner.read().await;
        inner.pending_config_reload.contains(switch_id)
    }

    /// Check if a switch is busy (either being configured or has pending reload)
    pub async fn is_switch_busy(&self, switch_id: &str) -> bool {
        let inner = self.inner.read().await;
        inner.currently_configuring.contains_key(switch_id) || inner.pending_config_reload.contains(switch_id)
    }

    /// Update configuration metadata
    pub async fn set_config_metadata(&self, metadata: ConfigMetadata) {
        let mut inner = self.inner.write().await;
        inner.config_metadata = Some(metadata);
    }

    /// Get the configuration paths (config file and folders)
    pub async fn get_config_paths(&self) -> Option<(PathBuf, Vec<PathBuf>)> {
        let inner = self.inner.read().await;
        inner.config_metadata.as_ref().map(|m| (m.config_file.clone(), m.config_folders.clone()))
    }

    /// Initialize switch status from configuration
    pub async fn initialize_switches(&self, switches: &[crate::models::SwitchConfig]) {
        let mut inner = self.inner.write().await;
        for switch in switches {
            // These unwraps are safe because configuration validation ensures these fields exist
            let hostname = switch.hostname.as_ref().expect("hostname validated");
            let model = switch.model.as_ref().expect("model validated");
            let management_ip = switch.management_ip.as_ref().expect("management_ip validated");
            let credentials = switch.credentials.as_ref().expect("credentials validated");

            inner.switch_status.insert(
                switch.id.clone(),
                SwitchStatus {
                    id: switch.id.clone(),
                    hostname: hostname.clone(),
                    model: format!("{:?}", model),
                    management_ip: management_ip.clone(),
                    connection_type: format!("{:?}", credentials.connection_type),
                    last_applied: None,
                    last_result: None,
                    apply_count: 0,
                    success_count: 0,
                    failure_count: 0,
                    warnings: Vec::new(),
                },
            );
        }
    }

    /// Forgets switches not in `listed`: their status entry goes and whatever
    /// waits for their turn is cancelled. Turns and busy flags stay: they belong
    /// to operations still running.
    pub async fn retain_switches(&self, listed: &HashSet<String>) {
        let mut inner = self.inner.write().await;
        inner.switch_status.retain(|id, _| listed.contains(id));
        for (_, gate) in inner.gates.iter().filter(|(id, _)| !listed.contains(*id)) {
            gate.removed.send_replace(());
        }
        inner.pending_config_reload.retain(|id| {
            let keep = listed.contains(id);
            if !keep {
                tracing::warn!("Switch '{}': queued config reload cancelled: {}", id, QueueError::Removed);
            }
            keep
        });
    }

    /// Record a successful configuration application
    pub async fn record_apply_success(&self, switch_id: &str) {
        let mut inner = self.inner.write().await;
        if let Some(status) = inner.switch_status.get_mut(switch_id) {
            status.last_applied = Some(Utc::now());
            status.last_result = Some("success".to_string());
            status.apply_count += 1;
            status.success_count += 1;
        }
    }

    /// Record a failed configuration application
    pub async fn record_apply_failure(&self, switch_id: &str, error: &str) {
        let mut inner = self.inner.write().await;
        if let Some(status) = inner.switch_status.get_mut(switch_id) {
            status.last_applied = Some(Utc::now());
            status.last_result = Some(format!("failed: {}", error));
            status.apply_count += 1;
            status.failure_count += 1;
        }
    }

    /// Record warnings from a configuration cycle (replaces previous warnings)
    pub async fn record_warnings(&self, switch_id: &str, warnings: Vec<String>) {
        let mut inner = self.inner.write().await;
        if let Some(status) = inner.switch_status.get_mut(switch_id) {
            status.warnings = warnings;
        }
    }

    /// Record an error
    pub async fn record_error(
        &self,
        error_type: String,
        message: String,
        switch_hostname: Option<String>,
        operation: String,
    ) {
        let mut inner = self.inner.write().await;
        let error_record = ErrorRecord {
            timestamp: Utc::now(),
            error_type,
            message,
            switch_hostname,
            operation,
        };

        inner.recent_errors.push_back(error_record);

        // Keep only the most recent MAX_ERRORS
        if inner.recent_errors.len() > MAX_ERRORS {
            inner.recent_errors.pop_front();
        }
    }

    /// Set configuration validation issues
    pub async fn set_validation_issues(&self, issues: Vec<String>) {
        let mut inner = self.inner.write().await;
        inner.config_validation_issues = issues;
    }

    /// Clear configuration validation issues
    pub async fn clear_validation_issues(&self) {
        let mut inner = self.inner.write().await;
        inner.config_validation_issues.clear();
        inner.last_config_error = None;
    }

    /// Set the last configuration load error
    pub async fn set_last_config_error(
        &self,
        error_type: String,
        message: String,
        affected_switch: Option<String>,
    ) {
        let mut inner = self.inner.write().await;
        inner.last_config_error = Some(ConfigLoadError {
            timestamp: Utc::now(),
            error_type,
            message,
            affected_switch,
        });
    }

    /// Get complete service status
    pub async fn get_status(&self, api_port: u16) -> ServiceStatus {
        let inner = self.inner.read().await;
        let uptime = inner.start_time.elapsed();

        let config_status = if let Some(ref metadata) = inner.config_metadata {
            ConfigurationStatus {
                loaded: true,
                config_file: Some(metadata.config_file.clone()),
                config_folders: metadata.config_folders.clone(),
                last_loaded: Some(metadata.last_loaded),
                switches_count: metadata.switches_count,
                validation_issues: inner.config_validation_issues.clone(),
                last_error: inner.last_config_error.clone(),
            }
        } else {
            ConfigurationStatus {
                loaded: false,
                config_file: None,
                config_folders: Vec::new(),
                last_loaded: None,
                switches_count: 0,
                validation_issues: inner.config_validation_issues.clone(),
                last_error: inner.last_config_error.clone(),
            }
        };

        let overall_status = if inner.config_validation_issues.is_empty() {
            "healthy"
        } else {
            "degraded"
        };

        ServiceStatus {
            service: "switch-configurator".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            status: overall_status.to_string(),
            uptime_seconds: uptime.as_secs(),
            currently_configuring: inner.currently_configuring.keys().cloned().collect(),
            pending_config_reload: inner.pending_config_reload.iter().cloned().collect(),
            queued_operations: inner
                .gates
                .iter()
                .map(|(id, gate)| (id.clone(), gate.waiting.load(Ordering::SeqCst)))
                .filter(|(_, n)| *n > 0)
                .collect(),
            configuration: config_status,
            api: ApiInfo {
                port: api_port,
                endpoints: API_ENDPOINTS.iter().map(|s| s.to_string()).collect(),
            },
            switches: inner.switch_status.values().cloned().collect(),
            recent_errors: inner.recent_errors.iter().cloned().collect(),
            runtime: RuntimeInfo {
                mode: "service".to_string(),
            },
        }
    }
}

impl Default for StatusTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_try_acquire_configuring_succeeds_when_free() {
        let tracker = StatusTracker::new();
        let guard = tracker.try_acquire_configuring("sw1".to_string()).await;
        assert!(guard.is_some());
        assert!(tracker.is_currently_configuring("sw1").await);
    }

    #[tokio::test]
    async fn test_try_acquire_configuring_fails_when_already_configuring() {
        let tracker = StatusTracker::new();
        let _guard1 = tracker.try_acquire_configuring("sw1".to_string()).await;
        let guard2 = tracker.try_acquire_configuring("sw1".to_string()).await;
        assert!(guard2.is_none(), "second acquire must fail while the first guard is still held");
    }

    #[tokio::test]
    async fn test_try_acquire_configuring_fails_when_pending_reload_queued() {
        let tracker = StatusTracker::new();
        tracker.queue_pending_reload("sw1".to_string()).await;
        let guard = tracker.try_acquire_configuring("sw1".to_string()).await;
        assert!(guard.is_none(), "must not acquire while a pending reload is queued");
    }

    #[tokio::test]
    async fn test_try_acquire_configuring_independent_per_switch() {
        let tracker = StatusTracker::new();
        let _guard1 = tracker.try_acquire_configuring("sw1".to_string()).await;
        let guard2 = tracker.try_acquire_configuring("sw2".to_string()).await;
        assert!(guard2.is_some(), "a different switch id must not be blocked");
    }

    #[tokio::test]
    async fn test_guard_release_clears_flag_immediately() {
        let tracker = StatusTracker::new();
        let guard = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        guard.release().await;
        assert!(!tracker.is_currently_configuring("sw1").await);
    }

    #[tokio::test]
    async fn test_guard_drop_clears_flag_eventually() {
        let tracker = StatusTracker::new();
        {
            let _guard = tracker.try_acquire_configuring("sw1".to_string()).await;
            assert!(tracker.is_currently_configuring("sw1").await);
            // _guard drops here, spawning a cleanup task.
        }
        // Drop's cleanup runs in a spawned task, not synchronously on scope
        // exit -- poll briefly instead of asserting immediately.
        for _ in 0..50 {
            if !tracker.is_currently_configuring("sw1").await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("guard drop never cleared the busy flag within 500ms");
    }

    #[tokio::test]
    async fn test_reacquire_after_release_succeeds() {
        let tracker = StatusTracker::new();
        let guard = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        guard.release().await;
        let guard2 = tracker.try_acquire_configuring("sw1".to_string()).await;
        assert!(guard2.is_some(), "must be able to re-acquire after release");
    }

    /// Regression test for the actual race this guard closes: with the old
    /// separate is_switch_busy()-then-set_currently_configuring() pattern,
    /// two concurrent callers could both observe "not busy" and both
    /// proceed. try_acquire_configuring folds the check and the set into
    /// one write-lock acquisition, so exactly one of any number of
    /// concurrent callers can ever succeed for the same switch id.
    #[tokio::test]
    async fn test_concurrent_acquire_only_one_winner() {
        let tracker = StatusTracker::new();
        let mut handles = Vec::new();
        for _ in 0..20 {
            let tracker = tracker.clone();
            handles.push(tokio::spawn(async move {
                tracker.try_acquire_configuring("sw1".to_string()).await.is_some()
            }));
        }
        let mut successes = 0;
        for h in handles {
            if h.await.unwrap() {
                successes += 1;
            }
        }
        assert_eq!(successes, 1, "exactly one concurrent acquire should have won");
    }

    #[tokio::test]
    async fn test_queued_acquire_waits_for_holder_then_succeeds() {
        let tracker = StatusTracker::new();
        let first = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        let t2 = tracker.clone();
        let waiter = tokio::spawn(async move {
            t2.acquire_configuring_queued("sw1".to_string(), std::time::Duration::from_secs(5)).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "waiter must block while the first guard is held");
        first.release().await;
        let second = waiter.await.unwrap();
        assert!(second.is_some(), "waiter must get the switch once the holder releases");
        assert!(tracker.is_currently_configuring("sw1").await);
    }

    #[tokio::test]
    async fn test_queued_acquire_times_out_while_held() {
        let tracker = StatusTracker::new();
        let _held = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        let got = tracker
            .acquire_configuring_queued("sw1".to_string(), std::time::Duration::from_millis(50))
            .await;
        assert!(got.is_none());
        assert_eq!(tracker.queued_count("sw1").await, 0, "a timed-out waiter must leave the queue");
    }

    #[tokio::test]
    async fn test_queued_acquire_is_first_come_first_served() {
        let tracker = StatusTracker::new();
        let held = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut handles = Vec::new();
        for i in 0..4 {
            let t = tracker.clone();
            let order = order.clone();
            handles.push(tokio::spawn(async move {
                let g = t
                    .acquire_configuring_queued("sw1".to_string(), std::time::Duration::from_secs(5))
                    .await
                    .unwrap();
                order.lock().unwrap().push(i);
                g.release().await;
            }));
            // Make arrival order deterministic.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(tracker.queued_count("sw1").await, 4);
        held.release().await;
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
    }

    /// The previous holder's Drop cleanup runs in a spawned task; it must
    /// not clear the busy flag the *next* holder has just set.
    #[tokio::test]
    async fn test_dropped_guard_cleanup_does_not_clear_next_holders_flag() {
        for _ in 0..50 {
            let tracker = StatusTracker::new();
            let first = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
            let t2 = tracker.clone();
            let waiter = tokio::spawn(async move {
                t2.acquire_configuring_queued("sw1".to_string(), std::time::Duration::from_secs(5)).await
            });
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            drop(first);
            let second = waiter.await.unwrap().unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert!(
                tracker.is_currently_configuring("sw1").await,
                "next holder's flag was wiped by the previous guard's cleanup"
            );
            second.release().await;
        }
    }

    #[tokio::test]
    async fn test_queued_acquire_independent_per_switch() {
        let tracker = StatusTracker::new();
        let _held = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        let other = tracker
            .acquire_configuring_queued("sw2".to_string(), std::time::Duration::from_millis(50))
            .await;
        assert!(other.is_some());
    }

    #[derive(Clone, Default)]
    struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Logs {
        fn capture() -> (Self, tracing::subscriber::DefaultGuard) {
            let logs = Self::default();
            let writer = logs.clone();
            let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
            (logs, tracing::subscriber::set_default(subscriber))
        }

        fn lines_with(&self, needle: &str) -> Vec<String> {
            let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
            text.lines().filter(|l| l.contains(needle)).map(String::from).collect()
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[tokio::test(start_paused = true)]
    async fn test_turn_held_too_long_warns_once_and_is_not_released() {
        let (logs, _default) = Logs::capture();
        let tracker = StatusTracker::new();
        let _held = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();

        tokio::time::sleep(TURN_WARN_AFTER - SECOND).await;
        assert!(logs.lines_with("WARN").is_empty(), "too early");
        assert!(tracker.overdue_turns().await.is_empty());

        tokio::time::sleep(TURN_WARN_AFTER * 3).await;
        assert_eq!(logs.lines_with("WARN").len(), 1, "{:?}", logs.lines_with("WARN"));
        assert_eq!(logs.lines_with("still held")[0].matches("sw1").count(), 1);
        assert_eq!(tracker.overdue_turns().await, vec![("sw1".to_string(), TURN_WARN_AFTER * 4 - SECOND)]);
        assert!(tracker.is_currently_configuring("sw1").await);
        assert!(tracker.try_acquire_configuring("sw1".to_string()).await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn test_long_turn_logs_its_duration_when_released_or_dropped() {
        let (logs, _default) = Logs::capture();
        let tracker = StatusTracker::new();

        let released = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        tokio::time::sleep(TURN_WARN_AFTER + SECOND * 30).await;
        released.release().await;

        let dropped = tracker.acquire_configuring_queued("sw2".to_string(), SECOND).await.unwrap();
        tokio::time::sleep(TURN_WARN_AFTER + SECOND * 5).await;
        drop(dropped);
        tokio::time::sleep(SECOND).await;

        let lines = logs.lines_with("released after");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("sw1") && lines[0].contains("630s"), "{lines:?}");
        assert!(lines[1].contains("sw2") && lines[1].contains("605s"), "{lines:?}");
        assert!(tracker.overdue_turns().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn test_turn_duration_starts_when_taken_not_when_queued() {
        let (logs, _default) = Logs::capture();
        let tracker = StatusTracker::new();
        let first = tracker.try_acquire_configuring("sw1".to_string()).await.unwrap();
        let t2 = tracker.clone();
        let waiter = tokio::spawn(async move {
            let _second = t2.acquire_configuring_queued("sw1".to_string(), TURN_WARN_AFTER * 2).await.unwrap();
            tokio::time::sleep(TURN_WARN_AFTER - SECOND).await;
        });
        tokio::time::sleep(TURN_WARN_AFTER - SECOND).await;
        first.release().await;
        waiter.await.unwrap();
        tokio::time::sleep(TURN_WARN_AFTER * 2).await;

        assert!(logs.lines_with("WARN").is_empty(), "{:?}", logs.lines_with("WARN"));
    }
}

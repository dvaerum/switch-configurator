pub mod errors;

use crate::models::{SwitchConfig, SwitchModel};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Application configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub switches: Vec<SwitchConfig>,
}

/// Configuration file with optional merge priority (for YAML parsing)
/// The merge_priority is extracted and used in ConfigWithMetadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfigFile {
    /// Optional merge priority (0 = highest, 9999 = lowest)
    /// Defaults: 50 for main config, 100 for folder configs
    #[serde(default)]
    pub merge_priority: Option<u16>,

    /// The actual configuration
    #[serde(flatten)]
    pub config: AppConfig,
}

/// Configuration source type (main config or folder config)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSourceType {
    MainConfig,
    FolderConfig,
}

impl ConfigSourceType {
    /// Get the default priority for this source type
    pub fn default_priority(&self) -> u16 {
        match self {
            ConfigSourceType::MainConfig => 50,
            ConfigSourceType::FolderConfig => 100,
        }
    }
}

/// Configuration with metadata for multi-config merging
#[derive(Debug, Clone)]
pub struct ConfigWithMetadata {
    /// The parsed configuration
    pub config: AppConfig,

    /// Merge priority (0 = highest, 9999 = lowest)
    /// Lower number = higher priority
    pub merge_priority: u16,

    /// Source file path for debugging/error messages
    pub source_file: PathBuf,

    /// Is this from main config or folder config?
    pub source_type: ConfigSourceType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_timeout")]
    pub ssh_timeout_secs: u64,
    #[serde(default = "default_retry")]
    pub max_retries: u32,
    /// When true, ports not in config will be reset to default state (disabled, VLAN 1)
    #[serde(default = "default_false")]
    pub enforce_port_config: bool,
    /// UDP port of the switch's SNMP agent (the service's own SNMP reads).
    #[serde(default = "default_snmp_port")]
    pub snmp_port: u16,
    /// Warn (log and `/metrics`) when this switch's console turn is held longer.
    #[serde(default = "default_turn_warn_after")]
    pub turn_warn_after_secs: u64,
}

fn default_turn_warn_after() -> u64 {
    crate::status::TURN_WARN_AFTER.as_secs()
}

fn default_snmp_port() -> u16 {
    161
}

fn default_timeout() -> u64 {
    30
}

fn default_retry() -> u32 {
    3
}

fn default_false() -> bool {
    false
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ssh_timeout_secs: default_timeout(),
            max_retries: default_retry(),
            snmp_port: default_snmp_port(),
            turn_warn_after_secs: default_turn_warn_after(),
            enforce_port_config: default_false(),
        }
    }
}

impl AppConfig {
    /// Load configuration from a YAML file (legacy single-file mode)
    /// Returns the config with only valid switches, plus any validation failures.
    pub fn load(path: &Path) -> Result<(Self, Vec<SwitchValidationFailure>)> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {:?}", path))?;

        // Check for deprecated field names in raw YAML before parsing
        check_deprecated_fields(&content, path);

        let config: AppConfig = {
            let deserializer = serde_yaml::Deserializer::from_str(&content);
            serde_path_to_error::deserialize(deserializer)
                .map_err(|err| {
                    let field_path = err.path().to_string();
                    let error_msg = err.into_inner().to_string();
                    let enhanced_msg = errors::enhance_parse_error(&field_path, &error_msg);
                    anyhow!(
                        "Failed to parse config file: {:?}\n\
                         Field path: {}\n\
                         Error: {}",
                        path,
                        field_path,
                        enhanced_msg
                    )
                })?
        };

        let result = validate_all_switches(config.switches);

        Ok((AppConfig { switches: result.valid }, result.failures))
    }

    /// Load configuration with metadata from a YAML file
    ///
    /// When used for multi-config merging, VLAN reference validation is skipped
    /// and performed after merging to allow splitting VLANs and ports into separate files.
    pub fn load_with_metadata(path: &Path, source_type: ConfigSourceType) -> Result<ConfigWithMetadata> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {:?}", path))?;

        // Check for deprecated field names
        check_deprecated_fields(&content, path);

        // Parse as AppConfigFile to extract merge_priority
        let config_file: AppConfigFile = {
            let deserializer = serde_yaml::Deserializer::from_str(&content);
            serde_path_to_error::deserialize(deserializer)
                .map_err(|err| {
                    let field_path = err.path().to_string();
                    let error_msg = err.into_inner().to_string();
                    let enhanced_msg = errors::enhance_parse_error(&field_path, &error_msg);
                    anyhow!(
                        "Failed to parse config file: {:?}\n\
                         Field path: {}\n\
                         Error: {}",
                        path,
                        field_path,
                        enhanced_msg
                    )
                })?
        };

        let mut config = config_file.config;

        // Expand port ranges for all switches
        for switch in &mut config.switches {
            expand_port_ranges(switch)?;
        }

        // Validate all switch configurations (but NOT required fields or VLAN references yet)
        // Required field and VLAN reference validation is deferred to after merging in multi-config mode
        for switch in &mut config.switches {
            validator::Validate::validate(switch)
                .with_context(|| format!("Invalid configuration for switch id: {}", switch.id))?;
        }

        // Determine merge priority
        let merge_priority = config_file.merge_priority.unwrap_or_else(|| source_type.default_priority());

        // Validate priority based on source type
        if source_type == ConfigSourceType::FolderConfig && merge_priority < 11 {
            return Err(anyhow!(
                "Folder config {:?} has priority {} but folder configs must use priority 11-9999 (0-10 reserved for main config)",
                path,
                merge_priority
            ));
        }

        Ok(ConfigWithMetadata {
            config,
            merge_priority,
            source_file: path.to_path_buf(),
            source_type,
        })
    }

    /// Load and merge multiple configuration sources
    ///
    /// # Arguments
    /// * `main_config_path` - Path to the main configuration file
    /// * `folder_paths` - Paths to folders containing additional YAML files
    ///
    /// # Returns
    /// Merged configuration with all sources combined according to priority
    pub fn load_multi(main_config_path: &Path, folder_paths: &[PathBuf]) -> Result<(Self, Vec<SwitchValidationFailure>)> {
        use tracing::info;

        let mut configs: Vec<ConfigWithMetadata> = Vec::new();

        // Load main config
        info!("Loading main config from: {:?}", main_config_path);
        let main_config = Self::load_with_metadata(main_config_path, ConfigSourceType::MainConfig)?;
        info!("Main config priority: {}", main_config.merge_priority);
        configs.push(main_config);

        // Load folder configs
        for folder_path in folder_paths {
            info!("Scanning folder for configs: {:?}", folder_path);
            let folder_configs = scan_config_folder(folder_path)?;
            info!("Found {} config files in folder", folder_configs.len());
            configs.extend(folder_configs);
        }

        // Sort configs by priority (lower number = higher priority = processed first)
        configs.sort_by_key(|c| c.merge_priority);

        info!("Loaded {} total config sources", configs.len());
        for config in &configs {
            info!(
                "  - {:?} (priority: {}, source: {:?})",
                config.source_file.file_name().unwrap_or_default(),
                config.merge_priority,
                config.source_type
            );
        }

        // Merge all configs according to priority
        merge_configs(configs)
    }

    /// VLAN ids already declared for `switch_id` by every config source
    /// EXCEPT `excluding_file` — the main config, plus every other folder
    /// overlay. Lets `validate_overlay_config` check a saved overlay's port
    /// references against VLANs it legitimately relies on but doesn't own
    /// itself (e.g. an overlay that declares no VLANs and references the
    /// main config's), without needing to skip the check altogether.
    ///
    /// Re-reads from disk on every call rather than relying on a cached
    /// index: it's only used at save time (not a hot path), and reading
    /// fresh means it can never be stale relative to a file another request
    /// just wrote. A source file that fails to parse is skipped rather than
    /// failing the whole lookup — an unrelated broken file elsewhere must
    /// not block saving a valid overlay for a different switch.
    pub fn known_external_vlan_ids(
        main_config_path: &Path,
        folder_paths: &[PathBuf],
        switch_id: &str,
        excluding_file: &Path,
    ) -> std::collections::HashSet<u16> {
        let mut ids = std::collections::HashSet::new();

        let mut collect_from = |config: &AppConfig| {
            for switch in &config.switches {
                if switch.id == switch_id {
                    ids.extend(switch.vlans.iter().map(|v| v.id));
                }
            }
        };

        if main_config_path != excluding_file {
            if let Ok(c) = Self::load_with_metadata(main_config_path, ConfigSourceType::MainConfig) {
                collect_from(&c.config);
            }
        }

        for folder in folder_paths {
            if let Ok(folder_configs) = scan_config_folder(folder) {
                for c in folder_configs {
                    if c.source_file != excluding_file {
                        collect_from(&c.config);
                    }
                }
            }
        }

        ids
    }

    /// Save configuration to a YAML file
    #[allow(dead_code)]
    pub fn save(&self, path: &Path) -> Result<()> {
        let content = serde_yaml::to_string(self)
            .context("Failed to serialize configuration")?;

        std::fs::write(path, content)
            .with_context(|| format!("Failed to write config file: {:?}", path))?;

        Ok(())
    }
}

/// A switch that failed validation during config load
#[derive(Debug, Clone, Serialize)]
pub struct SwitchValidationFailure {
    pub switch_id: String,
    pub hostname: Option<String>,
    pub error: String,
    pub config_sources: Vec<String>,

    /// The merged-but-unvalidated switch — the merge itself doesn't fail on
    /// e.g. an ambiguous VLAN name (both colliding VLAN ids end up as
    /// ordinary rows here); only the later validation step does. Kept so a
    /// structured editor can offer the same rename/renumber/remove controls
    /// a valid switch gets, instead of raw-text editing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<crate::models::SwitchConfig>,

    /// Which source file each VLAN id came from, keyed by id. Lets an editor
    /// flag "this id/name is also used by <file>" instead of discovering a
    /// collision only after saving.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub vlan_sources: std::collections::HashMap<u16, std::path::PathBuf>,

    /// Same idea as `vlan_sources`, keyed by port id.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub port_sources: std::collections::HashMap<String, std::path::PathBuf>,
}

/// Result of validating all switches — valid configs + failures
pub struct ValidationResult {
    pub valid: Vec<crate::models::SwitchConfig>,
    pub failures: Vec<SwitchValidationFailure>,
}

/// Validate all switches, returning valid ones and collecting failures.
/// Invalid switches are skipped (not included in valid list).
pub fn validate_all_switches(switches: Vec<crate::models::SwitchConfig>) -> ValidationResult {
    let mut valid = Vec::new();
    let mut failures = Vec::new();

    for mut switch in switches {
        match validate_switch_config(&mut switch) {
            Ok(()) => valid.push(switch),
            Err(e) => {
                tracing::warn!(
                    "Switch '{}' ({}) failed validation and will be skipped: {}",
                    switch.id,
                    switch.hostname.as_deref().unwrap_or("unknown"),
                    e
                );
                failures.push(SwitchValidationFailure {
                    switch_id: switch.id.clone(),
                    hostname: switch.hostname.clone(),
                    error: e.to_string(),
                    config_sources: vec![],
                    preview: Some(switch.clone()),
                    vlan_sources: std::collections::HashMap::new(),
                    port_sources: std::collections::HashMap::new(),
                });
            }
        }
    }

    ValidationResult { valid, failures }
}

/// Thread-safe configuration store
/// SSE event types for real-time status updates
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", content = "data")]
pub enum SseEvent {
    #[serde(rename = "status")]
    Status { switch_id: String, state: String },
    #[serde(rename = "config-reload")]
    ConfigReload { switches_affected: Vec<String> },
    #[serde(rename = "warning")]
    Warning { switch_id: String, message: String },
    /// PoE reset progress for a specific port. `stage` is one of
    /// connecting / disabling / waiting / enabling / done / failed.
    /// For the `waiting` stage `detail` carries the seconds remaining;
    /// for `failed` it carries the error message.
    #[serde(rename = "poe-reset")]
    PoeReset {
        switch_id: String,
        port_id: String,
        stage: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// `in-progress`, `completed` or `failed`; filled in from `stage` by
        /// `ConfigStore::emit_event` when the emitter leaves it out.
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    /// Persistent PoE on/off progress for a specific port (distinct from
    /// `PoeReset`'s disable-wait-enable cycle: this leaves the port in the
    /// requested state rather than always ending powered-on). `stage` is one
    /// of connecting / setting / done / failed; `action` is "on" or "off".
    #[serde(rename = "poe-set")]
    PoeSet {
        switch_id: String,
        port_id: String,
        action: String,
        stage: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// `in-progress`, `completed` or `failed`; filled in from `stage` by
        /// `ConfigStore::emit_event` when the emitter leaves it out.
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    /// A port's link changed, as reported by a trap from the switch (`source` is `trap`).
    #[serde(rename = "link-change")]
    LinkChange {
        switch_id: String,
        port_id: String,
        /// `up` or `down`.
        state: String,
        source: String,
    },
    /// The outcome of a whole batch (`POST /switches/{id}/poe`), sent after
    /// every port's own terminal event. `status` is `failed` when any port failed.
    #[serde(rename = "poe-batch")]
    PoeBatch {
        switch_id: String,
        action: String,
        status: String,
        completed: Vec<String>,
        failed: Vec<PoeBatchFailure>,
    },
}

/// One port of a batch that did not end up as asked.
#[derive(Debug, Clone, Serialize)]
pub struct PoeBatchFailure {
    pub port_id: String,
    pub detail: String,
}

/// A cached mac-table (or similar read-only diagnostic) result for one
/// switch, plus when it was fetched. Used to serve repeated polling (e.g.
/// a dashboard refreshing every few seconds) without re-opening a session
/// on the switch's exclusive serial device for every single request.
#[derive(Debug, Clone)]
pub struct CachedMacTable {
    pub entries: Vec<crate::models::MacTableEntry>,
    pub raw_output: String,
    pub fetched_at: chrono::DateTime<chrono::Utc>,
    /// Fresh UUID generated at write time (every live fetch, never on a
    /// cache hit). See docs/decisions/0001-cached-api-response-contract.md
    /// -- two responses sharing this id are guaranteed to be the same
    /// underlying snapshot; a different id means a refresh happened, even
    /// if the payload content is byte-identical to the previous fetch.
    pub generation_id: uuid::Uuid,
}

/// Cached live port status for one switch; same contract as `CachedMacTable`
/// (see docs/decisions/0001-cached-api-response-contract.md).
#[derive(Debug, Clone)]
pub struct CachedPortStatus {
    pub entries: Vec<crate::models::PortStatusEntry>,
    pub raw_output: String,
    pub fetched_at: chrono::DateTime<chrono::Utc>,
    pub generation_id: uuid::Uuid,
}

/// Shared configuration store with status tracking
#[derive(Clone)]
pub struct ConfigStore {
    pub config: Arc<RwLock<AppConfig>>,
    pub status: crate::status::StatusTracker,
    pub api_port: u16,
    pub events: Arc<tokio::sync::broadcast::Sender<SseEvent>>,
    pub validation_failures: Arc<RwLock<Vec<SwitchValidationFailure>>>,
    /// Per-switch mac-table cache, keyed by switch id. See
    /// `handlers::get_mac_table`'s doc comment for the caching policy
    /// (default max-age, `?fresh=true` bypass).
    pub mac_table_cache: Arc<RwLock<std::collections::HashMap<String, CachedMacTable>>>,
    /// Per-switch port-status cache, same policy as `mac_table_cache`.
    pub port_status_cache: Arc<RwLock<std::collections::HashMap<String, CachedPortStatus>>>,
    /// Per-switch PoE unit totals (budget, consumption), refreshed over SNMP with the port status.
    pub poe_unit_cache: Arc<RwLock<std::collections::HashMap<String, CachedPoeUnit>>>,
    /// Link traps received per (switch id, port number), since the service started.
    pub link_traps: Arc<std::sync::Mutex<std::collections::HashMap<(String, String), LinkTraps>>>,
    /// Where `link_traps` is saved after every trap, when the service has a state file.
    link_traps_file: Arc<std::sync::OnceLock<PathBuf>>,
    /// Open vendor sessions kept between operations (see `session_pool`).
    pub session_pool: crate::session_pool::SessionPool,
    /// The latest PoE operation per (switch id, port number), kept in memory
    /// only: it is what `GET /switches/{id}/poe` reports as `last_operation`.
    pub poe_operations: Arc<std::sync::Mutex<std::collections::HashMap<(String, String), PoeOperation>>>,
    /// Which switches may still get state written for them; `None` (no reload or delete yet) means all.
    switch_set: Arc<std::sync::RwLock<Option<SwitchSet>>>,
    /// Serialises `forget_removed_switches`, so an older config cannot win over a newer one.
    forget_lock: Arc<tokio::sync::Mutex<()>>,
}

struct SwitchSet {
    /// In the running config.
    configured: std::collections::HashSet<String>,
    /// `configured` plus the switches that are listed but failed validation.
    listed: std::collections::HashSet<String>,
}

/// How often a port's link went down and up according to traps, and the latest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkTraps {
    /// The port as the switch names it in the trap (`port9`).
    pub port_id: String,
    pub down: u64,
    pub up: u64,
    /// `up` or `down`.
    pub last_state: String,
    pub last_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize, Deserialize)]
struct SavedLinkTraps {
    switch: String,
    port: String,
    #[serde(flatten)]
    traps: LinkTraps,
}

/// Writes next to `file` and renames over it, so a crash never leaves half a file.
fn save_link_traps(
    file: &Path,
    traps: &std::collections::HashMap<(String, String), LinkTraps>,
) -> Result<()> {
    let mut saved: Vec<SavedLinkTraps> = traps
        .iter()
        .map(|((switch, port), t)| SavedLinkTraps { switch: switch.clone(), port: port.clone(), traps: t.clone() })
        .collect();
    saved.sort_by(|a, b| (&a.switch, &a.port).cmp(&(&b.switch, &b.port)));
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&saved)?)?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// A switch's PoE unit totals as last read.
#[derive(Debug, Clone)]
pub struct CachedPoeUnit {
    pub unit: crate::models::PoeUnit,
}

/// `in-progress` until a stage says otherwise. `done` is the legacy
/// single-port terminal stage; `completed` is the batch one.
fn poe_status_for_stage(stage: &str) -> &'static str {
    match stage {
        "done" | "completed" => "completed",
        "failed" => "failed",
        _ => "in-progress",
    }
}

/// What the latest PoE operation on a port is doing or did.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PoeOperation {
    /// "on", "off" or "reset".
    pub action: String,
    /// "in-progress", "completed" or "failed".
    pub status: String,
    /// The reason, for a failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub at: chrono::DateTime<chrono::Utc>,
}

impl ConfigStore {
    pub fn new(config: AppConfig, api_port: u16) -> Self {
        let config = Arc::new(RwLock::new(config));
        let status = crate::status::StatusTracker::new().with_config(config.clone());
        // A 64-port reset sends ~600 events in one burst; a listener that falls behind
        // silently loses the oldest, so the buffer has to hold a whole batch.
        let (tx, _) = tokio::sync::broadcast::channel(2048);
        Self {
            config,
            status,
            api_port,
            events: Arc::new(tx),
            validation_failures: Arc::new(RwLock::new(Vec::new())),
            mac_table_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            port_status_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            poe_unit_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            link_traps: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            link_traps_file: Arc::new(std::sync::OnceLock::new()),
            session_pool: crate::session_pool::SessionPool::with_vendor_sessions(),
            poe_operations: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            switch_set: Arc::new(std::sync::RwLock::new(None)),
            forget_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Call after `config` changed. A switch that is not configured loses what
    /// can be read from it again (caches, kept console session). One that is not
    /// listed at all is removed: it also loses its status entry and PoE
    /// operations, and whatever waits for its turn is cancelled. A listed switch
    /// that only fails validation keeps those.
    /// `link_traps` is history and is never dropped (`/metrics` hides it).
    pub async fn forget_removed_switches(&self) {
        let _one_at_a_time = self.forget_lock.lock().await;
        let configured: std::collections::HashSet<String> =
            self.config.read().await.switches.iter().map(|s| s.id.clone()).collect();
        let mut listed = configured.clone();
        listed.extend(self.validation_failures.read().await.iter().map(|f| f.switch_id.clone()));
        // Set before pruning: a late write-back either sees it or is pruned below.
        *self.switch_set.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(SwitchSet { configured: configured.clone(), listed: listed.clone() });

        self.mac_table_cache.write().await.retain(|id, _| configured.contains(id));
        self.port_status_cache.write().await.retain(|id, _| configured.contains(id));
        self.poe_unit_cache.write().await.retain(|id, _| configured.contains(id));
        self.poe_operations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(id, _), _| listed.contains(id));
        self.status.retain_switches(&listed).await;
        self.session_pool.retain(configured).await;
    }

    fn is_configured(&self, switch_id: &str) -> bool {
        let set = self.switch_set.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        set.as_ref().is_none_or(|set| set.configured.contains(switch_id))
    }

    fn is_listed(&self, switch_id: &str) -> bool {
        let set = self.switch_set.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        set.as_ref().is_none_or(|set| set.listed.contains(switch_id))
    }

    /// The switch and its ticket for the queue, taken together so that a
    /// removal right after cannot be missed.
    pub async fn find_for_queue(&self, switch_id: &str) -> Option<(SwitchConfig, crate::status::QueueTicket)> {
        let config = self.config.read().await;
        let switch = config.switches.iter().find(|s| s.id == switch_id)?.clone();
        let ticket = self.status.queue_ticket(switch_id).await;
        Some((switch, ticket))
    }

    pub async fn cache_mac_table(&self, switch_id: &str, table: CachedMacTable) {
        let mut cache = self.mac_table_cache.write().await;
        if self.is_configured(switch_id) {
            cache.insert(switch_id.to_string(), table);
        }
    }

    pub async fn cache_port_status(&self, switch_id: &str, status: CachedPortStatus) {
        let mut cache = self.port_status_cache.write().await;
        if self.is_configured(switch_id) {
            cache.insert(switch_id.to_string(), status);
        }
    }

    pub async fn cache_poe_unit(&self, switch_id: &str, unit: CachedPoeUnit) {
        let mut cache = self.poe_unit_cache.write().await;
        if self.is_configured(switch_id) {
            cache.insert(switch_id.to_string(), unit);
        }
    }

    pub fn emit_event(&self, mut event: SseEvent) {
        if let SseEvent::PoeSet { stage, status, .. } | SseEvent::PoeReset { stage, status, .. } = &mut event {
            status.get_or_insert_with(|| poe_status_for_stage(stage).to_string());
        }
        self.record_poe_operation(&event);
        // No receiver is the normal case when nobody watches the event stream.
        let _ = self.events.send(event);
    }

    /// Counts one link trap for the port (`up` or `down`).
    pub fn record_link_trap(&self, switch_id: &str, port: &str, state: &str) {
        let number = port.strip_prefix("port").unwrap_or(port).to_string();
        let mut traps = self.link_traps.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = traps.entry((switch_id.to_string(), number)).or_insert_with(|| LinkTraps {
            port_id: port.to_string(),
            down: 0,
            up: 0,
            last_state: state.to_string(),
            last_at: chrono::Utc::now(),
        });
        if state == "down" {
            entry.down += 1;
        } else {
            entry.up += 1;
        }
        entry.last_state = state.to_string();
        entry.last_at = chrono::Utc::now();
        if let Some(file) = self.link_traps_file.get() {
            // Counting must go on when the disk does not cooperate, so a failed save is only logged.
            if let Err(e) = save_link_traps(file, &traps) {
                tracing::warn!("Could not save the link-trap counts to {}: {:#}", file.display(), e);
            }
        }
    }

    /// Loads the saved link-trap counts from `file` (none yet is fine; a file
    /// that cannot be read or parsed is an error) and saves to it from now on.
    pub fn persist_link_traps_to(&self, file: PathBuf) -> Result<()> {
        match std::fs::read_to_string(&file) {
            Ok(text) => {
                let saved: Vec<SavedLinkTraps> =
                    serde_json::from_str(&text).with_context(|| format!("{} is not valid link-trap state", file.display()))?;
                let mut traps = self.link_traps.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                for s in saved {
                    traps.insert((s.switch, s.port), s.traps);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
        }
        self.link_traps_file
            .set(file)
            .map_err(|_| anyhow!("the link-trap state file is already set"))
    }

    /// Keeps `poe_operations` in step with the PoE events, which every PoE
    /// operation already emits at each stage.
    fn record_poe_operation(&self, event: &SseEvent) {
        let (switch_id, port_id, action, status, detail) = match event {
            SseEvent::PoeSet { switch_id, port_id, action, status: Some(status), detail, .. } => {
                (switch_id, port_id, action.as_str(), status, detail)
            }
            SseEvent::PoeReset { switch_id, port_id, status: Some(status), detail, .. } => {
                (switch_id, port_id, "reset", status, detail)
            }
            _ => return,
        };
        let operation = PoeOperation {
            action: action.to_string(),
            status: status.clone(),
            // Other stages put progress (a countdown) in `detail`, which is not a reason.
            detail: if status == "failed" { detail.clone() } else { None },
            at: chrono::Utc::now(),
        };
        let port = port_id.strip_prefix("port").unwrap_or(port_id).to_string();
        // A poisoned lock only means another thread panicked mid-update; the map is still usable.
        let mut operations = self.poe_operations.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.is_listed(switch_id) {
            operations.insert((switch_id.clone(), port), operation);
        }
    }
}

/// Legacy type alias for backward compatibility
pub type LegacyConfigStore = Arc<RwLock<AppConfig>>;

pub fn create_store(config: AppConfig) -> LegacyConfigStore {
    Arc::new(RwLock::new(config))
}

/// Runtime execution mode configuration
#[derive(Debug, Clone)]
#[derive(Default)]
pub struct RuntimeConfig {
    /// Debug mode: prompt before executing each command
    pub debug: bool,
    /// Dry-run mode: show what would be done without executing
    pub dry_run: bool,
    /// One-off mode: run once and exit (vs service mode)
    pub one_off: bool,
    /// Target specific switch hostname (None = all switches)
    pub target_switch: Option<String>,
}


/// Scan a folder for YAML configuration files and load them with metadata
///
/// Files are loaded in alphabetical order by filename.
/// Only files with .yaml or .yml extensions are loaded.
fn scan_config_folder(folder_path: &Path) -> Result<Vec<ConfigWithMetadata>> {
    use tracing::{info, warn};

    if !folder_path.exists() {
        return Err(anyhow!("Config folder does not exist: {:?}", folder_path));
    }

    if !folder_path.is_dir() {
        return Err(anyhow!("Config folder path is not a directory: {:?}", folder_path));
    }

    let mut configs = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(folder_path)
        .with_context(|| format!("Failed to read config folder: {:?}", folder_path))?
        .filter_map(|entry| entry.ok())
        // `Path::is_file` follows symlinks (NixOS config folders are made of
        // them); a dangling link is not a file and is skipped.
        .filter(|entry| entry.path().is_file())
        .filter(|entry| {
            let path = entry.path();
            path.extension().map(|ext| ext == "yaml" || ext == "yml").unwrap_or(false)
        })
        .collect();

    // Sort alphabetically by filename
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        info!("  Loading folder config: {:?}", path.file_name().unwrap_or_default());

        match AppConfig::load_with_metadata(&path, ConfigSourceType::FolderConfig) {
            Ok(config) => {
                info!("    Priority: {}", config.merge_priority);
                configs.push(config);
            }
            Err(e) => {
                warn!("  Failed to load config file {:?}: {}", path, e);
                return Err(e.context(format!("Failed to load folder config: {:?}", path)));
            }
        }
    }

    Ok(configs)
}

/// Merge conflict information
#[derive(Debug, Clone)]
pub struct MergeConflict {
    pub switch_id: String,
    pub component_type: String,
    pub component_id: String,
    pub conflicting_sources: Vec<(PathBuf, u16)>, // (source_file, priority)
    pub description: String,
}

/// Merge multiple configurations according to priority
///
/// # Merge Strategy:
/// - Lower priority number = higher priority (0 is highest)
/// - Configs are processed in priority order (highest priority first)
/// - Component replacement strategy (not field-level merging):
///   - VLANs: Replace entire VLAN by id
///   - Ports: Replace entire port (after expanding ranges)
///   - Port Mirrors: Replace entire mirror by session_id
///   - SNMP: Sub-component lists (communities, trap_receivers, enabled_traps) are replaced
///   - Validation/Settings/Credentials: Replace entire object
///
/// # Conflict Detection:
/// - Identity fields (hostname, management_ip, model) must match across all configs for same switch
/// - Multiple definitions of same component with same priority = conflict
fn merge_configs(configs: Vec<ConfigWithMetadata>) -> Result<(AppConfig, Vec<SwitchValidationFailure>)> {
    use std::collections::HashMap;
    use tracing::info;

    if configs.is_empty() {
        return Err(anyhow!("No configurations to merge"));
    }

    // Group configs by switch ID and track sources for better error messages
    let mut switches_by_id: HashMap<String, Vec<ConfigWithMetadata>> = HashMap::new();
    let mut merge_trackers: HashMap<String, errors::SwitchMergeTracker> = HashMap::new();

    for config in &configs {
        for switch in &config.config.switches {
            // Track source for this switch
            let tracker = merge_trackers
                .entry(switch.id.clone())
                .or_insert_with(|| errors::SwitchMergeTracker::new(switch.id.clone()));
            tracker.add_source(
                config.source_file.clone(),
                config.merge_priority,
                switch,
            );

            // Group config for merging
            switches_by_id
                .entry(switch.id.clone())
                .or_default()
                .push(ConfigWithMetadata {
                    config: AppConfig {
                        switches: vec![switch.clone()],
                    },
                    merge_priority: config.merge_priority,
                    source_file: config.source_file.clone(),
                    source_type: config.source_type,
                });
        }
    }

    info!("Merging {} unique switches", switches_by_id.len());

    let mut merged_switches = Vec::new();
    let mut all_conflicts = Vec::new();
    let mut vlan_source_maps: HashMap<String, HashMap<u16, std::path::PathBuf>> = HashMap::new();
    let mut port_source_maps: HashMap<String, HashMap<String, std::path::PathBuf>> = HashMap::new();

    for (switch_id, switch_configs) in switches_by_id {
        info!("Merging switch: {}", switch_id);

        // Validate identity fields first
        match validate_switch_identity(&switch_id, &switch_configs) {
            Ok(conflicts) => {
                if !conflicts.is_empty() {
                    all_conflicts.extend(conflicts);
                    continue; // Skip this switch, will report conflicts at the end
                }
            }
            Err(e) => {
                return Err(e.context(format!("Failed to validate identity for switch {}", switch_id)));
            }
        }

        // Merge this switch's configs
        match merge_single_switch(switch_id.clone(), switch_configs) {
            Ok((merged_switch, vlan_sources, port_sources)) => {
                vlan_source_maps.insert(switch_id.clone(), vlan_sources);
                port_source_maps.insert(switch_id.clone(), port_sources);
                merged_switches.push(merged_switch);
            }
            Err(e) => {
                return Err(e.context(format!("Failed to merge switch {}", switch_id)));
            }
        }
    }

    // A switch whose sources disagree on its identity is skipped and reported
    // like any other validation failure; the other switches keep running.
    // (Failing the whole load here once took every healthy switch down because
    // one stale overlay carried an old management_ip.)
    let mut failures: Vec<SwitchValidationFailure> = Vec::new();
    let mut conflicted_ids: Vec<String> = all_conflicts.iter().map(|c| c.switch_id.clone()).collect();
    conflicted_ids.sort();
    conflicted_ids.dedup();
    for switch_id in conflicted_ids {
        let mut error_msg = String::new();
        let mut sources: Vec<String> = Vec::new();
        for conflict in all_conflicts.iter().filter(|c| c.switch_id == switch_id) {
            error_msg.push_str(&format!(
                "merge conflict in {}.{}: {}\n  Conflicting sources:\n",
                conflict.component_type, conflict.component_id, conflict.description
            ));
            for (source, priority) in &conflict.conflicting_sources {
                error_msg.push_str(&format!(
                    "    - {:?} (priority: {})\n",
                    source.file_name().unwrap_or_default(),
                    priority
                ));
                sources.push(source.to_string_lossy().to_string());
            }
        }
        sources.sort();
        sources.dedup();
        tracing::warn!("Switch '{}' skipped: {}", switch_id, error_msg.trim_end());
        failures.push(SwitchValidationFailure {
            switch_id: switch_id.clone(),
            hostname: None,
            error: error_msg.trim_end().to_string(),
            config_sources: sources,
            preview: None,
            vlan_sources: Default::default(),
            port_sources: Default::default(),
        });
    }

    // Post-merge validation: validate each switch individually, skip invalid ones
    let mut valid_switches = Vec::new();

    for mut switch in merged_switches {
        // Check required fields first
        let missing_fields = get_missing_required_fields(&switch);
        if !missing_fields.is_empty() {
            let tracker = merge_trackers.get(&switch.id);
            let error = if let Some(tracker) = tracker {
                tracker.to_validation_error(missing_fields.clone())
            } else {
                errors::SwitchValidationError {
                    switch_id: switch.id.clone(),
                    missing_fields,
                    contributing_sources: vec![],
                }
            };
            let sources: Vec<String> = merge_trackers.get(&switch.id)
                .map(|t| t.source_files().into_iter().map(|p| p.to_string_lossy().to_string()).collect())
                .unwrap_or_default();
            tracing::warn!("Switch '{}' failed post-merge validation: {}", switch.id, error.format_log_message());
            failures.push(SwitchValidationFailure {
                switch_id: switch.id.clone(),
                hostname: switch.hostname.clone(),
                error: error.format_log_message(),
                config_sources: sources,
                preview: Some(switch.clone()),
                vlan_sources: vlan_source_maps.get(&switch.id).cloned().unwrap_or_default(),
                port_sources: port_source_maps.get(&switch.id).cloned().unwrap_or_default(),
            });
            continue;
        }

        // The merged config is what runs, so SNMP secret references are read
        // (and vendor limits checked) here, as `validate_switch_config` does
        // for a single file.
        let snmp_result = crate::secrets::resolve_snmp_secrets(&mut switch, &crate::secrets::SecretContext::from_env())
            .and_then(|_| crate::allowed_hosts::check_vendor_support(&switch));
        if let Err(e) = snmp_result {
            let sources: Vec<String> = merge_trackers.get(&switch.id)
                .map(|t| t.source_files().into_iter().map(|p| p.to_string_lossy().to_string()).collect())
                .unwrap_or_default();
            tracing::warn!("Switch '{}' failed SNMP validation and will be skipped: {:#}", switch.id, e);
            failures.push(SwitchValidationFailure {
                switch_id: switch.id.clone(),
                hostname: switch.hostname.clone(),
                error: format!("{:#}", e),
                config_sources: sources,
                preview: Some(switch.clone()),
                vlan_sources: vlan_source_maps.get(&switch.id).cloned().unwrap_or_default(),
                port_sources: port_source_maps.get(&switch.id).cloned().unwrap_or_default(),
            });
            continue;
        }

        // Resolve VLAN name references against the merged VLAN list, then
        // validate VLAN references and other checks.
        let vlan_result = resolve_vlan_names(&mut switch, false)
            .and_then(|_| validate_vlan_references(&mut switch));
        let has_vlans_result = validate_has_vlans(&switch);

        if let Err(e) = vlan_result {
            let sources: Vec<String> = merge_trackers.get(&switch.id)
                .map(|t| t.source_files().into_iter().map(|p| p.to_string_lossy().to_string()).collect())
                .unwrap_or_default();

            // If this is a name collision, name each id's source file — the
            // plain "VLAN 10 and VLAN 99" message gives no way to know which
            // file to actually go fix.
            let error_message = match find_ambiguous_vlan_name(&switch.vlans) {
                Some((name, id1, id2)) => {
                    let vlan_sources = vlan_source_maps.get(&switch.id);
                    let file_for = |id: u16| -> String {
                        vlan_sources
                            .and_then(|m| m.get(&id))
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "an unknown file".to_string())
                    };
                    format!(
                        "Switch '{}': VLAN name '{}' is ambiguous — VLAN {} (from {}) and VLAN {} (from {}). \
                         VLAN names referenced by ports must be unique.",
                        switch.hostname.as_ref().unwrap_or(&switch.id),
                        name, id1, file_for(id1), id2, file_for(id2)
                    )
                }
                None => e.to_string(),
            };

            tracing::warn!("Switch '{}' failed VLAN validation: {}", switch.id, error_message);
            failures.push(SwitchValidationFailure {
                switch_id: switch.id.clone(),
                hostname: switch.hostname.clone(),
                error: error_message,
                config_sources: sources,
                preview: Some(switch.clone()),
                vlan_sources: vlan_source_maps.get(&switch.id).cloned().unwrap_or_default(),
                port_sources: port_source_maps.get(&switch.id).cloned().unwrap_or_default(),
            });
            continue;
        }

        if let Err(e) = has_vlans_result {
            let sources: Vec<String> = merge_trackers.get(&switch.id)
                .map(|t| t.source_files().into_iter().map(|p| p.to_string_lossy().to_string()).collect())
                .unwrap_or_default();
            tracing::warn!("Switch '{}' has no VLANs: {}", switch.id, e);
            failures.push(SwitchValidationFailure {
                switch_id: switch.id.clone(),
                hostname: switch.hostname.clone(),
                error: e.to_string(),
                config_sources: sources,
                preview: Some(switch.clone()),
                vlan_sources: vlan_source_maps.get(&switch.id).cloned().unwrap_or_default(),
                port_sources: port_source_maps.get(&switch.id).cloned().unwrap_or_default(),
            });
            continue;
        }

        valid_switches.push(switch);
    }

    Ok((AppConfig { switches: valid_switches }, failures))
}

/// Get list of missing required fields for a switch
fn get_missing_required_fields(switch: &SwitchConfig) -> Vec<String> {
    let mut missing = Vec::new();
    if switch.hostname.is_none() {
        missing.push("hostname".to_string());
    }
    if switch.model.is_none() {
        missing.push("model".to_string());
    }
    if switch.management_ip.is_none() {
        missing.push("management_ip".to_string());
    }
    if switch.credentials.is_none() {
        missing.push("credentials".to_string());
    }
    missing
}

/// Validate that identity fields match across all configs for a switch
/// Only validates if a field is present in multiple configs
/// Fields only need to be in ONE config (typically the main config)
fn validate_switch_identity(
    switch_id: &str,
    configs: &[ConfigWithMetadata],
) -> Result<Vec<MergeConflict>> {
    let mut conflicts = Vec::new();

    if configs.is_empty() {
        return Ok(conflicts);
    }

    // Find the first config with each identity field (for reference)
    let mut ref_hostname: Option<(&String, &PathBuf, u16)> = None;
    let mut ref_ip: Option<(&String, &PathBuf, u16)> = None;
    let mut ref_model: Option<(&SwitchModel, &PathBuf, u16)> = None;

    for config in configs {
        let switch = &config.config.switches[0];

        if let Some(hostname) = &switch.hostname {
            if ref_hostname.is_none() {
                ref_hostname = Some((hostname, &config.source_file, config.merge_priority));
            }
        }

        if let Some(ip) = &switch.management_ip {
            if ref_ip.is_none() {
                ref_ip = Some((ip, &config.source_file, config.merge_priority));
            }
        }

        if let Some(model) = &switch.model {
            if ref_model.is_none() {
                ref_model = Some((model, &config.source_file, config.merge_priority));
            }
        }
    }

    // Check all configs for conflicts (only if field exists in multiple places)
    for config in configs {
        let switch = &config.config.switches[0];

        // Check hostname conflicts
        if let Some(hostname) = &switch.hostname {
            if let Some((ref_host, ref_source, ref_priority)) = ref_hostname {
                if hostname != ref_host {
                    conflicts.push(MergeConflict {
                        switch_id: switch_id.to_string(),
                        component_type: "identity".to_string(),
                        component_id: "hostname".to_string(),
                        conflicting_sources: vec![
                            (ref_source.clone(), ref_priority),
                            (config.source_file.clone(), config.merge_priority),
                        ],
                        description: format!(
                            "Hostname mismatch: '{}' vs '{}'",
                            ref_host, hostname
                        ),
                    });
                }
            }
        }

        // Check management_ip conflicts
        if let Some(ip) = &switch.management_ip {
            if let Some((ref_ip_val, ref_source, ref_priority)) = ref_ip {
                if ip != ref_ip_val {
                    conflicts.push(MergeConflict {
                        switch_id: switch_id.to_string(),
                        component_type: "identity".to_string(),
                        component_id: "management_ip".to_string(),
                        conflicting_sources: vec![
                            (ref_source.clone(), ref_priority),
                            (config.source_file.clone(), config.merge_priority),
                        ],
                        description: format!(
                            "Management IP mismatch: '{}' vs '{}'",
                            ref_ip_val, ip
                        ),
                    });
                }
            }
        }

        // Check model conflicts
        if let Some(model) = &switch.model {
            if let Some((ref_model_val, ref_source, ref_priority)) = ref_model {
                if model != ref_model_val {
                    conflicts.push(MergeConflict {
                        switch_id: switch_id.to_string(),
                        component_type: "identity".to_string(),
                        component_id: "model".to_string(),
                        conflicting_sources: vec![
                            (ref_source.clone(), ref_priority),
                            (config.source_file.clone(), config.merge_priority),
                        ],
                        description: format!(
                            "Model mismatch: '{:?}' vs '{:?}'",
                            ref_model_val, model
                        ),
                    });
                }
            }
        }
    }

    Ok(conflicts)
}

/// A merged switch with the file each of its VLAN ids and ports came from.
type MergedSwitch = (
    SwitchConfig,
    std::collections::HashMap<u16, std::path::PathBuf>,
    std::collections::HashMap<String, std::path::PathBuf>,
);

/// Merge all configs for a single switch
/// Merge one switch's configs. Also returns which source file each VLAN id
/// came from, so a name collision across files can name both — the map is
/// otherwise thrown away by the time validation runs.
fn merge_single_switch(
    switch_id: String,
    mut configs: Vec<ConfigWithMetadata>,
) -> Result<MergedSwitch> {
    use std::collections::BTreeMap;

    // Sort by priority (lower number = higher priority)
    configs.sort_by_key(|c| c.merge_priority);

    // Initialize merged config with the switch ID
    let mut merged = SwitchConfig {
        id: switch_id.clone(),
        hostname: None,
        model: None,
        management_ip: None,
        credentials: None,
        vlans: Vec::new(),
        ports: Vec::new(),
        port_mirrors: Vec::new(),
        snmp: None,
        validation: None,
        vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        settings: crate::config::Settings::default(),
    };

    // Merge identity fields (take first non-None value, respecting priority)
    for config in &configs {
        let switch = &config.config.switches[0];

        if merged.hostname.is_none() && switch.hostname.is_some() {
            merged.hostname = switch.hostname.clone();
        }
        if merged.model.is_none() && switch.model.is_some() {
            merged.model = switch.model.clone();
        }
        if merged.management_ip.is_none() && switch.management_ip.is_some() {
            merged.management_ip = switch.management_ip.clone();
        }
        if merged.credentials.is_none() && switch.credentials.is_some() {
            merged.credentials = switch.credentials.clone();
        }
        if merged.management_vlan.is_none() && switch.management_vlan.is_some() {
            merged.management_vlan = switch.management_vlan;
        }
    }

    // Merge VLANs using BTreeMap for priority tracking
    let mut vlans_by_id: BTreeMap<u16, (crate::models::Vlan, u16)> = BTreeMap::new();
    let mut vlan_sources: std::collections::HashMap<u16, std::path::PathBuf> = std::collections::HashMap::new();

    for config in &configs {
        let switch = &config.config.switches[0];
        for vlan in &switch.vlans {
            vlan_sources.entry(vlan.id).or_insert_with(|| config.source_file.clone());
            vlans_by_id
                .entry(vlan.id)
                .or_insert((vlan.clone(), config.merge_priority));
        }
    }
    merged.vlans = vlans_by_id.into_values().map(|(vlan, _)| vlan).collect();

    // Merge Ports
    let mut ports_by_id: BTreeMap<String, (crate::models::Port, u16)> = BTreeMap::new();
    let mut port_sources: std::collections::HashMap<String, std::path::PathBuf> = std::collections::HashMap::new();

    for config in &configs {
        let switch = &config.config.switches[0];
        for port in &switch.ports {
            port_sources.entry(port.port_id.clone()).or_insert_with(|| config.source_file.clone());
            ports_by_id
                .entry(port.port_id.clone())
                .or_insert((port.clone(), config.merge_priority));
        }
    }
    merged.ports = ports_by_id.into_values().map(|(port, _)| port).collect();

    // Merge Port Mirrors
    let mut mirrors_by_id: BTreeMap<String, (crate::models::PortMirror, u16)> = BTreeMap::new();

    for config in &configs {
        let switch = &config.config.switches[0];
        for mirror in &switch.port_mirrors {
            mirrors_by_id
                .entry(mirror.session_id.clone())
                .or_insert((mirror.clone(), config.merge_priority));
        }
    }
    merged.port_mirrors = mirrors_by_id.into_values().map(|(mirror, _)| mirror).collect();

    // Merge SNMP (sub-component replacement)
    merged.snmp = merge_snmp_configs(&configs)?;

    // Merge Validation (replace entire object, highest priority wins)
    for config in &configs {
        let switch = &config.config.switches[0];
        if switch.validation.is_some() {
            merged.validation = switch.validation.clone();
            break; // Highest priority wins
        }
    }

    // Merge Settings (replace entire object, highest priority wins)
    // Settings always has a value (uses Default), so take from highest priority
    if let Some(config) = configs.first() {
        merged.settings = config.config.switches[0].settings.clone();
    }

    // Credentials already merged above as optional field

    Ok((merged, vlan_sources, port_sources))
}

/// Merge SNMP configurations with sub-component list replacement
fn merge_snmp_configs(configs: &[ConfigWithMetadata]) -> Result<Option<crate::models::SnmpConfig>> {
    let mut merged_snmp: Option<crate::models::SnmpConfig> = None;
    let mut communities_priority: Option<u16> = None;
    let mut trap_receivers_priority: Option<u16> = None;
    let mut enabled_traps_priority: Option<u16> = None;
    let mut reads_priority: Option<u16> = None;

    for config in configs {
        let switch = &config.config.switches[0];

        if let Some(ref snmp) = switch.snmp {
            // Initialize merged_snmp if not yet created
            if merged_snmp.is_none() {
                merged_snmp = Some(crate::models::SnmpConfig {
                    communities: Vec::new(),
                    trap_receivers: Vec::new(),
                    enabled_traps: Vec::new(), reads: None,
                });
            }

            let merged = merged_snmp.as_mut().unwrap();

            // Merge communities list (replace if higher priority)
            if !snmp.communities.is_empty()
                && (communities_priority.is_none() || config.merge_priority < communities_priority.unwrap()) {
                    merged.communities = snmp.communities.clone();
                    communities_priority = Some(config.merge_priority);
                }

            // Merge trap_receivers list (replace if higher priority)
            if !snmp.trap_receivers.is_empty()
                && (trap_receivers_priority.is_none() || config.merge_priority < trap_receivers_priority.unwrap()) {
                    merged.trap_receivers = snmp.trap_receivers.clone();
                    trap_receivers_priority = Some(config.merge_priority);
                }

            // Merge enabled_traps list (replace if higher priority)
            if !snmp.enabled_traps.is_empty()
                && (enabled_traps_priority.is_none() || config.merge_priority < enabled_traps_priority.unwrap()) {
                    merged.enabled_traps = snmp.enabled_traps.clone();
                    enabled_traps_priority = Some(config.merge_priority);
                }

            // Merge the service's own read community block (replace if higher priority)
            if snmp.reads.is_some()
                && (reads_priority.is_none() || config.merge_priority < reads_priority.unwrap())
            {
                merged.reads = snmp.reads.clone();
                reads_priority = Some(config.merge_priority);
            }
        }
    }

    Ok(merged_snmp)
}

/// Expand port ranges in a switch configuration
/// Supports:
/// - Ranges: "1-5" expands to ["1", "2", "3", "4", "5"]
/// - Lists: "1,3,5" expands to ["1", "3", "5"]
/// - Mixed: "1-5,7,10-12" expands to ["1", "2", "3", "4", "5", "7", "10", "11", "12"]
/// - Vendor-specific: "GigabitEthernet1/0/1-5" expands correctly for Cisco
fn expand_port_ranges(switch: &mut SwitchConfig) -> Result<()> {
    let original_port_count = switch.ports.len();
    let mut expanded_ports = Vec::new();

    for port in &switch.ports {
        let port_ids = parse_port_id(&port.port_id)?;

        if port_ids.len() > 1 {
            tracing::debug!(
                "Expanding port_id '{}' to {} ports: {:?}",
                port.port_id,
                port_ids.len(),
                port_ids
            );
        }

        for port_id in port_ids {
            let mut new_port = port.clone();
            new_port.port_id = port_id;
            expanded_ports.push(new_port);
        }
    }

    // Also expand port ranges in port_mirrors
    let mut expanded_mirrors = Vec::new();
    for mirror in &switch.port_mirrors {
        let mut new_mirror = mirror.clone();

        // Expand source ports
        let mut expanded_sources = Vec::new();
        for source_port in &mirror.source_ports {
            expanded_sources.extend(parse_port_id(source_port)?);
        }
        new_mirror.source_ports = expanded_sources;

        // Expand destination port
        let dest_ports = parse_port_id(&mirror.destination_port)?;
        if dest_ports.len() > 1 {
            return Err(anyhow!(
                "Mirror session '{}': destination_port must be a single port, got: {}",
                mirror.session_id,
                mirror.destination_port
            ));
        }
        new_mirror.destination_port = dest_ports[0].clone();

        expanded_mirrors.push(new_mirror);
    }

    let expanded_port_count = expanded_ports.len();
    switch.ports = expanded_ports;
    switch.port_mirrors = expanded_mirrors;

    if expanded_port_count != original_port_count {
        tracing::info!(
            "Port expansion for switch '{}': {} config entries expanded to {} individual ports",
            switch.hostname.as_ref().unwrap_or(&switch.id),
            original_port_count,
            expanded_port_count
        );
    }

    Ok(())
}

/// Validate that all required identity fields are present (for single-file mode)
/// Check for deprecated field names in raw YAML content and log warnings.
/// IEEE 802.1Q migration: mode → inferred, allowed_vlans → tagged_vlans
fn check_deprecated_fields(content: &str, source: &Path) {
    use tracing::warn;

    if regex::Regex::new(r"(?m)^\s+mode:\s*(access|trunk)")
        .map(|re| re.is_match(content))
        .unwrap_or(false)
    {
        warn!(
            "Deprecated field 'mode' found in {:?}. \
             Port mode is now inferred from tagged_vlans (IEEE 802.1Q). \
             Remove 'mode:' lines from your config.",
            source.file_name().unwrap_or_default()
        );
    }

    if content.contains("allowed_vlans:") {
        warn!(
            "Deprecated field 'allowed_vlans' found in {:?}. \
             Use 'tagged_vlans' instead (IEEE 802.1Q standard).",
            source.file_name().unwrap_or_default()
        );
    }
}

fn validate_required_fields(switch: &SwitchConfig) -> Result<()> {
    let missing_fields = get_missing_required_fields(switch);

    if !missing_fields.is_empty() {
        // For single-file mode, create a simple error without source tracking
        let error = errors::SwitchValidationError {
            switch_id: switch.id.clone(),
            missing_fields,
            contributing_sources: vec![], // No source tracking in single-file mode
        };
        return Err(anyhow!(error.format_log_message()));
    }

    Ok(())
}

/// Validate that switch has at least one VLAN defined after merge
fn validate_has_vlans(switch: &SwitchConfig) -> Result<()> {
    if switch.vlans.is_empty() {
        return Err(anyhow!(
            "Switch '{}' (id: {}) has no VLANs defined after merging all configuration sources. \
             At least one VLAN is required. Please ensure at least one config file provides VLANs for this switch.",
            switch.hostname.as_ref().unwrap_or(&switch.id),
            switch.id
        ));
    }
    Ok(())
}

/// Lenient validation: filters out invalid tagged VLANs with warnings.
/// Used during config load to be graceful about minor issues.
fn validate_vlan_references(switch: &mut SwitchConfig) -> Result<()> {
    validate_vlan_references_inner(switch, false)
}

fn validate_vlan_references_inner(switch: &mut SwitchConfig, strict: bool) -> Result<()> {
    use std::collections::HashSet;
    use tracing::{debug, error, warn};

    // Note: These unwraps are safe because validate_required_fields() is called first
    let hostname = switch.hostname.as_ref().expect("hostname validated");
    let model = switch.model.as_ref().expect("model validated");

    debug!("Validating VLAN references for switch: {}", hostname);

    // Validate VLAN name lengths and characters
    let max_name_len = model.max_vlan_name_length();
    for vlan in &switch.vlans {
        if vlan.name.len() > max_name_len {
            error!(
                "Switch '{}' VLAN {}: Name '{}' exceeds maximum length of {} characters (actual: {}). \
                The switch will truncate or reject this name, causing constant reconfiguration diffs.",
                hostname, vlan.id, vlan.name, max_name_len, vlan.name.len()
            );
            return Err(anyhow!(
                "VLAN {} name '{}' is {} characters, but switch model {:?} only supports up to {} characters",
                vlan.id, vlan.name, vlan.name.len(), model, max_name_len
            ));
        }

        // Note: Aruba switches accept most printable ASCII characters in VLAN names.
        // Hardware testing confirmed these work: @ # / & ' ; ! ( ) : ` and more.
        // The only restriction we enforce is the range pattern below.

        // Check for number-hyphen-number patterns (e.g., "8-10") which Aruba interprets as ranges
        static RANGE_PATTERN: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"\d+-\d+").unwrap());
        if RANGE_PATTERN.is_match(&vlan.name) {
            error!(
                "Switch '{}' VLAN {}: Name '{}' contains a number range pattern (e.g., '8-10') \
                which Aruba switches interpret as a port/VLAN range. Use underscores or spaces instead.",
                hostname, vlan.id, vlan.name
            );
            return Err(anyhow!(
                "VLAN {} name '{}' contains a number range pattern (e.g., '8-10'). \
                Aruba switches interpret this as a range. Use 'Access 8_10 port sw' or 'Access 8 10 port sw' instead.",
                vlan.id, vlan.name
            ));
        }
    }

    // Collect all defined VLAN IDs plus implicit VLANs for the switch model
    // (e.g., VLAN 1 always exists on Aruba/Cisco/FortiSwitch and cannot be removed)
    let mut defined_vlans: HashSet<u16> = switch.vlans.iter().map(|v| v.id).collect();
    for &implicit_vlan in &model.implicit_vlans() {
        defined_vlans.insert(implicit_vlan);
    }
    debug!("Defined VLANs (incl. implicit): {:?}", defined_vlans);

    let mut has_errors = false;

    // Check each port's VLAN references and speed_duplex compatibility
    for port in &mut switch.ports {
        debug!("Checking port {}: vlan={}, tagged_vlans={:?}, speed_duplex={:?}",
               port.port_id, port.vlan, port.tagged_vlans, port.speed_duplex);

        // Check native/untagged VLAN
        if !defined_vlans.contains(&port.vlan) {
            let msg = format!(
                "Port {} references non-existent VLAN {} as native/untagged VLAN",
                port.port_id, port.vlan
            );
            error!("{}", msg);
            has_errors = true;
        }

        // Check speed_duplex compatibility with switch model
        if !model.supports_speed(port.speed_duplex) {
            let msg = format!(
                "Port {} has unsupported speed_duplex setting {:?} for switch model {:?}. Supported speeds: {:?}",
                port.port_id, port.speed_duplex, model, model.supported_speeds()
            );
            error!("{}", msg);
            has_errors = true;
        }

        // Check tagged VLANs — strict mode rejects, lenient mode filters
        for &vlan_id in &port.tagged_vlans {
            if !defined_vlans.contains(&vlan_id) {
                if strict {
                    error!(
                        "Port {} has tagged VLAN {} which is not defined. Add VLAN {} to the vlans list first.",
                        port.port_id, vlan_id, vlan_id
                    );
                    has_errors = true;
                } else {
                    warn!(
                        "Switch '{}' Port {}: Filtering out non-existent VLAN {} from tagged_vlans. \
                        This VLAN is not defined in the switch configuration and would cause the switch \
                        to reject the configuration.",
                        hostname, port.port_id, vlan_id
                    );
                }
            }
        }

        if !strict {
            // Lenient mode: filter out invalid tagged VLANs
            let valid_vlans: Vec<u16> = port.tagged_vlans.iter()
                .filter(|&&v| defined_vlans.contains(&v))
                .copied()
                .collect();
            port.tagged_vlans = valid_vlans;
        }
    }

    // Check port mirror source ports exist in port list and destination ports are not in port list
    let defined_port_ids: HashSet<String> = switch.ports.iter().map(|p| p.port_id.clone()).collect();

    for mirror in &switch.port_mirrors {
        for source_port in &mirror.source_ports {
            if !defined_port_ids.contains(source_port) {
                warn!(
                    "Port mirror session {} references undefined source port {}",
                    mirror.session_id, source_port
                );
            }
        }

        // Mirror destination ports are special-purpose: they get auto-configured with
        // baseline settings (VLAN 1, enabled, access mode) and must NOT appear in the
        // regular ports list.
        if defined_port_ids.contains(&mirror.destination_port) {
            error!(
                "Port mirror session {} destination port {} is also defined in the ports list. \
                 Mirror destination ports are special-purpose and must not be configured as regular ports.",
                mirror.session_id, mirror.destination_port
            );
            has_errors = true;
        }
    }

    if has_errors {
        return Err(anyhow!(
            "Configuration validation failed for switch '{}': Port/VLAN/mirror reference errors (see logs above)",
            switch.hostname.as_ref().unwrap_or(&switch.id)
        ));
    }

    Ok(())
}

/// Resolve VLAN name references on ports into numeric VLAN IDs.
///
/// Ports may reference their untagged (`vlan`) and tagged (`tagged_vlans`) VLANs
/// either by numeric id or by name. Names are captured at deserialization time
/// into `Port::vlan_name` / `Port::tagged_vlan_refs` and resolved here against
/// the switch's (already merged) `vlans` list.
///
/// Behavior (see design decisions):
/// - Matching is **case-sensitive** and exact.
/// - Duplicate VLAN names in the switch's `vlans` list are a hard error
///   (ambiguous), even if never referenced.
/// - An unknown **untagged** VLAN name is always a hard error.
/// - An unknown **tagged** VLAN name is a hard error in `strict` mode, or a
///   drop-with-warning in lenient mode (mirrors numeric tagged-VLAN handling).
///
/// After this runs, all `vlan_name` / `tagged_vlan_refs` fields are cleared and
/// downstream code only ever sees numeric ids.
/// Find the first VLAN name that's defined under two different ids, if any.
/// Returns `(name, first_id_seen, colliding_id)`. Pulled out of
/// `resolve_vlan_names` so a caller with cross-file context (the multi-source
/// merge path) can re-run the same check to attribute each id to its source
/// file in the failure message, without duplicating the detection logic.
fn find_ambiguous_vlan_name(vlans: &[crate::models::Vlan]) -> Option<(String, u16, u16)> {
    use std::collections::HashMap;

    let mut name_to_id: HashMap<&str, u16> = HashMap::new();
    for vlan in vlans {
        if let Some(existing_id) = name_to_id.insert(vlan.name.as_str(), vlan.id) {
            if existing_id != vlan.id {
                return Some((vlan.name.clone(), existing_id, vlan.id));
            }
        }
    }
    None
}

pub fn resolve_vlan_names(switch: &mut SwitchConfig, strict: bool) -> Result<()> {
    use std::collections::HashMap;
    use tracing::warn;

    if let Some((name, existing_id, id)) = find_ambiguous_vlan_name(&switch.vlans) {
        anyhow::bail!(
            "Switch '{}': VLAN name '{}' is ambiguous — it is defined for both VLAN {} and VLAN {}. \
             VLAN names referenced by ports must be unique.",
            switch.hostname.as_ref().unwrap_or(&switch.id),
            name,
            existing_id,
            id
        );
    }

    // Build a case-sensitive name -> id map for port reference resolution below.
    let name_to_id: HashMap<&str, u16> = switch.vlans.iter().map(|v| (v.name.as_str(), v.id)).collect();

    let hostname_owned = switch.hostname.clone().unwrap_or_else(|| switch.id.clone());

    for port in &mut switch.ports {
        // Resolve the untagged VLAN name, if any.
        if let Some(name) = port.vlan_name.take() {
            match name_to_id.get(name.as_str()) {
                Some(&id) => port.vlan = id,
                None => {
                    anyhow::bail!(
                        "Switch '{}' port {}: untagged VLAN name '{}' does not match any defined VLAN.",
                        hostname_owned, port.port_id, name
                    );
                }
            }
        }

        // Resolve tagged VLAN references (ids and names), preserving order.
        if !port.tagged_vlan_refs.is_empty() {
            let refs = std::mem::take(&mut port.tagged_vlan_refs);
            let mut resolved: Vec<u16> = Vec::with_capacity(refs.len());
            for r in refs {
                let id = match r {
                    crate::models::VlanRef::Id(id) => Some(id),
                    crate::models::VlanRef::Name(name) => match name_to_id.get(name.as_str()) {
                        Some(&id) => Some(id),
                        None => {
                            if strict {
                                anyhow::bail!(
                                    "Switch '{}' port {}: tagged VLAN name '{}' does not match any defined VLAN.",
                                    hostname_owned, port.port_id, name
                                );
                            } else {
                                warn!(
                                    "Switch '{}' port {}: tagged VLAN name '{}' does not match any defined VLAN. Dropping it.",
                                    hostname_owned, port.port_id, name
                                );
                                None
                            }
                        }
                    },
                };
                if let Some(id) = id {
                    if !resolved.contains(&id) {
                        resolved.push(id);
                    }
                }
            }
            port.tagged_vlans = resolved;
        }
    }

    Ok(())
}

/// Validate a single switch configuration.
///
/// This is the shared validation function used by both YAML loading and API endpoints.
/// It performs all validation steps in the correct order:
/// 1. Expand port ranges (converts "1-5" to individual ports)
/// 2. Validate required fields are present (hostname, model, management_ip, credentials)
/// 3. Run structural validation (field types, ranges, etc.)
/// 4. Validate VLAN references (ports reference valid VLANs, speed_duplex compatibility)
///
/// # Arguments
/// * `switch` - Mutable reference to the switch config (modified by port expansion)
///
/// # Returns
/// * `Ok(())` if all validation passes
/// * `Err` with detailed error message if validation fails
pub fn validate_switch_config(switch: &mut SwitchConfig) -> Result<()> {
    // Step 1: Expand port ranges
    expand_port_ranges(switch)
        .with_context(|| format!("Port range expansion failed for switch '{}'", switch.id))?;

    // Step 2: Validate required fields are present
    validate_required_fields(switch)
        .with_context(|| format!("Required field validation failed for switch '{}'", switch.id))?;

    // Step 3: Run structural validation (from validator crate)
    validator::Validate::validate(switch).with_context(|| {
        format!(
            "Structural validation failed for switch '{}'",
            switch.hostname.as_ref().unwrap_or(&switch.id)
        )
    })?;

    // Step 3a: Read SNMP community strings given by reference (name_file /
    // name_credential) into the runtime config. Errors are switch-scoped and
    // never contain the value.
    crate::secrets::resolve_snmp_secrets(switch, &crate::secrets::SecretContext::from_env())?;
    crate::allowed_hosts::check_vendor_support(switch)?;

    // Step 3b: Resolve VLAN name references (ports may reference VLANs by name).
    // Must run after required-field/structural validation (so `vlans` is populated)
    // and before VLAN-reference validation (which checks numeric ids).
    // The resolver's error is already switch-scoped and actionable, so it is
    // propagated as-is (no extra context wrapper that would hide the detail).
    resolve_vlan_names(switch, false)?;

    // Step 4: Validate VLAN references and speed/duplex compatibility
    validate_vlan_references(switch).with_context(|| {
        format!(
            "VLAN reference validation failed for switch '{}'",
            switch.hostname.as_ref().unwrap_or(&switch.id)
        )
    })?;

    Ok(())
}

/// Validate a switch config for overlay saving. Skips identity field checks
/// (hostname, model, etc.) since overlays are partial. Runs:
/// - Port range expansion
/// - VLAN reference validation (ports must reference defined VLANs, this
///   overlay's own or `known_external_vlan_ids` — VLANs legitimately owned
///   by another source, e.g. the main config)
/// - VLAN ID range check
/// - Duplicate port/VLAN ID check
///
/// `known_external_vlan_ids` lets an overlay declare no VLANs of its own
/// and still reference ones owned elsewhere (a supported, common shape —
/// see `known_external_vlan_ids()` below) without disabling the reference
/// check altogether. Previously this check was skipped entirely whenever
/// the submitted overlay had zero VLANs, trusting "must come from
/// elsewhere" without verifying anywhere — which let a real save reach
/// disk with ports pointing at ids that existed nowhere at all.
pub fn validate_overlay_config(
    switch: &mut SwitchConfig,
    known_external_vlan_ids: &std::collections::HashSet<u16>,
) -> Result<()> {
    // Each community must name a source. Only checked, not resolved: an
    // overlay stores the reference, and the file/credential may not even be
    // readable where it is edited.
    crate::secrets::check_snmp_secret_sources(switch)?;
    crate::allowed_hosts::check_vendor_support(switch)?;

    // Expand port ranges (e.g., "1-5" → individual ports)
    expand_port_ranges(switch)
        .with_context(|| format!("Port range expansion failed for switch '{}'", switch.id))?;

    // Check for duplicate VLAN IDs
    let mut seen_vlans = std::collections::HashSet::new();
    for vlan in &switch.vlans {
        if !seen_vlans.insert(vlan.id) {
            anyhow::bail!("Duplicate VLAN ID {} in switch '{}'", vlan.id, switch.id);
        }
        if vlan.id < 1 || vlan.id > 4094 {
            anyhow::bail!("VLAN ID {} is out of range (1-4094) in switch '{}'", vlan.id, switch.id);
        }
    }

    // Check for duplicate port IDs
    let mut seen_ports = std::collections::HashSet::new();
    for port in &switch.ports {
        if !seen_ports.insert(port.port_id.clone()) {
            anyhow::bail!("Duplicate port ID '{}' in switch '{}'", port.port_id, switch.id);
        }
    }

    // Resolve VLAN name references before checking numeric references.
    // Overlays are strict: any unknown VLAN name is rejected.
    resolve_vlan_names(switch, true)
        .with_context(|| format!("VLAN name resolution failed for switch '{}'", switch.id))?;

    // Validate port VLAN references strictly — reject any invalid references.
    // A VLAN is valid if it's declared by this overlay, owned by another
    // known source (`known_external_vlan_ids`), or implicit on the model
    // (e.g. VLAN 1 on all current vendors; defaults to just VLAN 1 when no
    // model is set). Runs unconditionally — this overlay declaring zero
    // VLANs of its own is a legitimate shape (it may rely entirely on
    // externally-owned ones) but is not license to skip verifying anywhere.
    {
        let mut valid_vlans: std::collections::HashSet<u16> = switch.vlans.iter().map(|v| v.id).collect();
        valid_vlans.extend(known_external_vlan_ids);
        match &switch.model {
            Some(model) => {
                for &v in &model.implicit_vlans() {
                    valid_vlans.insert(v);
                }
            }
            None => {
                valid_vlans.insert(1);
            }
        }
        for port in &switch.ports {
            if !valid_vlans.contains(&port.vlan) {
                anyhow::bail!(
                    "Port {} references VLAN {} which is not defined. Add VLAN {} to the vlans list first.",
                    port.port_id, port.vlan, port.vlan
                );
            }
            for &tagged in &port.tagged_vlans {
                if !valid_vlans.contains(&tagged) {
                    anyhow::bail!(
                        "Port {} has tagged VLAN {} which is not defined. Add VLAN {} to the vlans list first.",
                        port.port_id, tagged, tagged
                    );
                }
            }
        }

        // Check mirror destination ports not in ports list. Unrelated to
        // VLAN presence — previously nested inside the (now removed) "vlans
        // non-empty" gate, which meant it was silently skipped too whenever
        // an overlay declared no VLANs of its own.
        let defined_port_ids: std::collections::HashSet<String> = switch.ports.iter().map(|p| p.port_id.clone()).collect();
        for mirror in &switch.port_mirrors {
            if defined_port_ids.contains(&mirror.destination_port) {
                anyhow::bail!(
                    "Mirror session {} destination port {} is also in the ports list. \
                     Mirror destination ports are special-purpose and must not be configured as regular ports.",
                    mirror.session_id, mirror.destination_port
                );
            }
        }
    }

    Ok(())
}

/// Parse a port ID string that may contain ranges and/or comma-separated values
/// Examples:
/// - "1" → ["1"]
/// - "1-5" → ["1", "2", "3", "4", "5"]
/// - "1,3,5" → ["1", "3", "5"]
/// - "1-3,7,10-12" → ["1", "2", "3", "7", "10", "11", "12"]
/// - "GigabitEthernet1/0/1-5" → ["GigabitEthernet1/0/1", "GigabitEthernet1/0/2", ...]
/// - "port1-5" → ["port1", "port2", "port3", "port4", "port5"]
fn parse_port_id(port_id: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();

    // Split by comma first
    for segment in port_id.split(',') {
        let segment = segment.trim();

        // Check if this segment contains a range
        if segment.contains('-') {
            // Try to parse as a range
            let parts: Vec<&str> = segment.splitn(2, '-').collect();
            if parts.len() != 2 {
                return Err(anyhow!("Invalid port range format: {}", segment));
            }

            let start_str = parts[0].trim();
            let end_str = parts[1].trim();

            // Extract prefix and numeric parts
            let (prefix, start_num) = extract_number_suffix(start_str)?;
            let (end_prefix, end_num) = extract_number_suffix(end_str)?;

            // For ranges like "1-5", start has no prefix
            // For ranges like "GigabitEthernet1/0/1-5", end may have no prefix
            // So we use the start prefix for all if end has no prefix
            let final_prefix = if end_prefix.is_empty() && !prefix.is_empty() {
                prefix
            } else if !end_prefix.is_empty() && prefix != end_prefix {
                return Err(anyhow!(
                    "Port range prefix mismatch: '{}' vs '{}'",
                    prefix,
                    end_prefix
                ));
            } else {
                prefix
            };

            // Generate range
            if start_num > end_num {
                return Err(anyhow!(
                    "Invalid port range: start ({}) > end ({})",
                    start_num,
                    end_num
                ));
            }

            for num in start_num..=end_num {
                if final_prefix.is_empty() {
                    result.push(num.to_string());
                } else {
                    result.push(format!("{}{}", final_prefix, num));
                }
            }
        } else {
            // Not a range, just add as-is
            result.push(segment.to_string());
        }
    }

    Ok(result)
}

/// Extract the non-numeric prefix and numeric suffix from a string
/// Examples:
/// - "1" → ("", 1)
/// - "port5" → ("port", 5)
/// - "GigabitEthernet1/0/5" → ("GigabitEthernet1/0/", 5)
fn extract_number_suffix(s: &str) -> Result<(&str, u32)> {
    // Find the last contiguous sequence of digits
    let mut digit_start = s.len();

    for (i, c) in s.char_indices().rev() {
        if c.is_ascii_digit() {
            digit_start = i;
        } else {
            break;
        }
    }

    if digit_start == s.len() {
        return Err(anyhow!("No numeric suffix found in port ID: {}", s));
    }

    let prefix = &s[..digit_start];
    let number_str = &s[digit_start..];

    let number = number_str
        .parse::<u32>()
        .with_context(|| format!("Failed to parse number from: {}", number_str))?;

    Ok((prefix, number))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ========== link-trap persistence ==========

    fn empty_store() -> ConfigStore {
        ConfigStore::new(AppConfig { switches: vec![] }, 0)
    }

    #[test]
    fn link_trap_counts_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("link-traps.json");
        let before = empty_store();
        before.persist_link_traps_to(file.clone()).unwrap();
        before.record_link_trap("sw1", "port9", "down");
        before.record_link_trap("sw1", "port9", "up");
        before.record_link_trap("sw1", "port9", "down");

        let after = empty_store();
        after.persist_link_traps_to(file).unwrap();
        let traps = after.link_traps.lock().unwrap();
        let port9 = &traps[&("sw1".to_string(), "9".to_string())];
        assert_eq!((port9.down, port9.up, port9.last_state.as_str()), (2, 1, "down"));
        assert_eq!(port9.port_id, "port9");
    }

    #[test]
    fn a_missing_link_trap_file_starts_from_zero_and_a_broken_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = empty_store();
        store.persist_link_traps_to(dir.path().join("none.json")).unwrap();
        assert!(store.link_traps.lock().unwrap().is_empty());

        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "{not json").unwrap();
        assert!(empty_store().persist_link_traps_to(broken).is_err(), "a corrupt file must be reported, not hidden");
    }

    #[test]
    fn link_traps_keep_counting_when_the_file_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = empty_store();
        let file = dir.path().join("link-traps.json");
        store.persist_link_traps_to(file.clone()).unwrap();
        // A directory in place of the file makes every save fail.
        std::fs::create_dir(&file).unwrap();
        store.record_link_trap("sw1", "port1", "up");
        assert_eq!(store.link_traps.lock().unwrap().len(), 1);
    }

    // ========== resolve_vlan_names tests ==========

    fn vlan(id: u16, name: &str) -> crate::models::Vlan {
        crate::models::Vlan {
            id,
            name: name.to_string(),
            description: None,
            ip_config: Default::default(),
        }
    }

    fn port_named(port_id: &str, vlan_name: Option<&str>, vlan: u16, tagged_names: &[&str]) -> crate::models::Port {
        crate::models::Port {
            port_id: port_id.to_string(),
            mode: crate::models::PortMode::Access,
            vlan,
            tagged_vlans: vec![],
            description: None,
            enabled: true,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: crate::models::SpeedDuplex::Auto,
            vlan_name: vlan_name.map(String::from),
            tagged_vlan_refs: tagged_names
                .iter()
                .map(|s| crate::models::VlanRef::Name(s.to_string()))
                .collect(),
        }
    }

    fn switch_with(vlans: Vec<crate::models::Vlan>, ports: Vec<crate::models::Port>) -> SwitchConfig {
        SwitchConfig {
            id: "test-switch".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(crate::models::SwitchModel::Aruba2930F),
            management_ip: Some("10.0.0.1".to_string()),
            credentials: None,
            vlans,
            ports,
            port_mirrors: vec![],
            snmp: None,
            management_vlan: None,
            validation: None,
            vendor_specific: Default::default(),
            settings: Default::default(),
        }
    }

    #[test]
    fn test_resolve_untagged_name() {
        let mut sw = switch_with(
            vec![vlan(1020, "APC-Zone1")],
            vec![port_named("15", Some("APC-Zone1"), 1, &[])],
        );
        resolve_vlan_names(&mut sw, false).unwrap();
        assert_eq!(sw.ports[0].vlan, 1020);
        assert_eq!(sw.ports[0].vlan_name, None);
    }

    #[test]
    fn test_resolve_unknown_untagged_name_is_error() {
        let mut sw = switch_with(
            vec![vlan(1020, "APC-Zone1")],
            vec![port_named("15", Some("Zone-99"), 1, &[])],
        );
        let err = resolve_vlan_names(&mut sw, false).unwrap_err().to_string();
        assert!(err.contains("Zone-99"), "error should name the bad vlan: {}", err);
        assert!(err.contains("untagged"), "error should mention untagged: {}", err);
    }

    #[test]
    fn test_resolve_tagged_names() {
        let mut sw = switch_with(
            vec![vlan(10, "Users"), vlan(20, "Voice"), vlan(30, "Guest")],
            vec![port_named("15", None, 10, &["Voice", "Guest"])],
        );
        resolve_vlan_names(&mut sw, false).unwrap();
        assert_eq!(sw.ports[0].tagged_vlans, vec![20, 30]);
        assert!(sw.ports[0].tagged_vlan_refs.is_empty());
    }

    #[test]
    fn test_resolve_unknown_tagged_name_lenient_drops() {
        let mut sw = switch_with(
            vec![vlan(20, "Voice")],
            vec![port_named("15", None, 1, &["Voice", "Nope"])],
        );
        resolve_vlan_names(&mut sw, false).unwrap();
        assert_eq!(sw.ports[0].tagged_vlans, vec![20], "unknown tagged name dropped in lenient mode");
    }

    #[test]
    fn test_resolve_unknown_tagged_name_strict_errors() {
        let mut sw = switch_with(
            vec![vlan(20, "Voice")],
            vec![port_named("15", None, 1, &["Voice", "Nope"])],
        );
        let err = resolve_vlan_names(&mut sw, true).unwrap_err().to_string();
        assert!(err.contains("Nope"), "strict mode should error on unknown tagged name: {}", err);
    }

    #[test]
    fn test_resolve_duplicate_vlan_names_is_error() {
        let mut sw = switch_with(
            vec![vlan(10, "Users"), vlan(20, "Users")],
            vec![port_named("15", None, 10, &[])],
        );
        let err = resolve_vlan_names(&mut sw, false).unwrap_err().to_string();
        assert!(err.contains("ambiguous"), "duplicate names should be ambiguous error: {}", err);
        assert!(err.contains("Users"));
    }

    #[test]
    fn test_find_ambiguous_vlan_name_detects_collision() {
        let vlans = vec![vlan(10, "Users"), vlan(20, "Servers"), vlan(99, "Users")];
        let found = find_ambiguous_vlan_name(&vlans);
        assert_eq!(found, Some(("Users".to_string(), 10, 99)));
    }

    #[test]
    fn test_find_ambiguous_vlan_name_none_when_unique() {
        let vlans = vec![vlan(10, "Users"), vlan(20, "Servers")];
        assert_eq!(find_ambiguous_vlan_name(&vlans), None);
    }

    #[test]
    fn test_resolve_case_sensitive_mismatch_is_error() {
        let mut sw = switch_with(
            vec![vlan(1020, "APC-Zone1")],
            vec![port_named("15", Some("apc-zone1"), 1, &[])],
        );
        assert!(resolve_vlan_names(&mut sw, false).is_err(), "name match is case-sensitive");
    }

    #[test]
    fn test_resolve_numeric_only_is_noop() {
        let mut sw = switch_with(
            vec![vlan(10, "Users"), vlan(20, "Voice")],
            vec![{
                let mut p = port_named("15", None, 10, &[]);
                p.tagged_vlans = vec![20];
                p
            }],
        );
        resolve_vlan_names(&mut sw, false).unwrap();
        assert_eq!(sw.ports[0].vlan, 10);
        assert_eq!(sw.ports[0].tagged_vlans, vec![20]);
    }

    #[test]
    fn test_resolve_tagged_name_dedups_against_existing_id() {
        // Mixed list [20, "Voice"] where "Voice" is also id 20 → deduplicated.
        let mut sw = switch_with(
            vec![vlan(20, "Voice")],
            vec![{
                let mut p = port_named("15", None, 1, &[]);
                p.tagged_vlan_refs = vec![
                    crate::models::VlanRef::Id(20),
                    crate::models::VlanRef::Name("Voice".to_string()),
                ];
                p
            }],
        );
        resolve_vlan_names(&mut sw, false).unwrap();
        assert_eq!(sw.ports[0].tagged_vlans, vec![20], "should not duplicate id 20");
    }

    #[test]
    fn test_parse_port_id_single() {
        assert_eq!(parse_port_id("1").unwrap(), vec!["1"]);
        assert_eq!(parse_port_id("23").unwrap(), vec!["23"]);
    }

    #[test]
    fn test_parse_port_id_range() {
        assert_eq!(
            parse_port_id("1-5").unwrap(),
            vec!["1", "2", "3", "4", "5"]
        );
        assert_eq!(parse_port_id("10-12").unwrap(), vec!["10", "11", "12"]);
    }

    #[test]
    fn test_parse_port_id_list() {
        assert_eq!(parse_port_id("1,3,5").unwrap(), vec!["1", "3", "5"]);
        assert_eq!(
            parse_port_id("1, 3, 5").unwrap(),
            vec!["1", "3", "5"]
        );
    }

    #[test]
    fn test_parse_port_id_mixed() {
        assert_eq!(
            parse_port_id("1-3,7,10-12").unwrap(),
            vec!["1", "2", "3", "7", "10", "11", "12"]
        );
    }

    #[test]
    fn test_parse_port_id_with_prefix() {
        assert_eq!(
            parse_port_id("port1-5").unwrap(),
            vec!["port1", "port2", "port3", "port4", "port5"]
        );
    }

    #[test]
    fn test_parse_port_id_cisco_style() {
        assert_eq!(
            parse_port_id("GigabitEthernet1/0/1-3").unwrap(),
            vec![
                "GigabitEthernet1/0/1",
                "GigabitEthernet1/0/2",
                "GigabitEthernet1/0/3"
            ]
        );
    }

    #[test]
    fn test_parse_port_id_cisco_list() {
        assert_eq!(
            parse_port_id("GigabitEthernet1/0/1,GigabitEthernet1/0/5").unwrap(),
            vec!["GigabitEthernet1/0/1", "GigabitEthernet1/0/5"]
        );
    }

    #[test]
    fn test_extract_number_suffix() {
        assert_eq!(extract_number_suffix("1").unwrap(), ("", 1));
        assert_eq!(extract_number_suffix("23").unwrap(), ("", 23));
        assert_eq!(extract_number_suffix("port5").unwrap(), ("port", 5));
        assert_eq!(
            extract_number_suffix("GigabitEthernet1/0/5").unwrap(),
            ("GigabitEthernet1/0/", 5)
        );
    }

    #[test]
    fn test_parse_port_id_invalid_range() {
        assert!(parse_port_id("5-1").is_err()); // start > end
        assert!(parse_port_id("port1-interface5").is_err()); // prefix mismatch
    }

    #[test]
    fn test_settings_default() {
        let settings = Settings::default();
        assert_eq!(settings.ssh_timeout_secs, 30);
        assert_eq!(settings.turn_warn_after_secs, 600);
        let parsed: Settings = serde_yaml::from_str("{}").unwrap();
        assert_eq!(parsed.turn_warn_after_secs, 600);
        let parsed: Settings = serde_yaml::from_str("turn_warn_after_secs: 120").unwrap();
        assert_eq!(parsed.turn_warn_after_secs, 120);
        assert_eq!(settings.max_retries, 3);
        assert!(!settings.enforce_port_config);
    }

    #[test]
    fn test_runtime_config_default() {
        let runtime_config = RuntimeConfig::default();
        assert!(!runtime_config.debug);
        assert!(!runtime_config.dry_run);
        assert!(!runtime_config.one_off);
        assert_eq!(runtime_config.target_switch, None);
    }

    #[test]
    fn test_port_expansion_in_switch_config() {
        use crate::models::{PortMode, SwitchConfig};

        let yaml = r#"
id: test-switch-01
hostname: test-switch
model: Aruba2930F
vendor: Aruba
management_ip: 192.168.1.1
credentials:
  username: admin
  password: password
  connection_type: ssh
  port: 22
vlans:
  - id: 10
    name: vlan10
ports:
  - port_id: "1-5"
    mode: access
    vlan: 10
    enabled: true
port_mirrors: []
"#;

        let mut config: SwitchConfig = serde_yaml::from_str(yaml).unwrap();
        expand_port_ranges(&mut config).unwrap();

        // Should expand to 5 individual ports
        assert_eq!(config.ports.len(), 5);
        assert_eq!(config.ports[0].port_id, "1");
        assert_eq!(config.ports[1].port_id, "2");
        assert_eq!(config.ports[2].port_id, "3");
        assert_eq!(config.ports[3].port_id, "4");
        assert_eq!(config.ports[4].port_id, "5");

        // All ports should have the same configuration
        for port in &config.ports {
            assert_eq!(port.mode, PortMode::Access);
            assert_eq!(port.vlan, 10);
            assert!(port.enabled);
        }
    }

    #[test]
    fn test_port_expansion_mixed_ranges() {
        use crate::models::{PortMode, SwitchConfig};

        let yaml = r#"
id: test-switch-02
hostname: test-switch
model: Aruba2930F
vendor: Aruba
management_ip: 192.168.1.1
credentials:
  username: admin
  password: password
  connection_type: ssh
  port: 22
vlans:
  - id: 10
    name: vlan10
  - id: 20
    name: vlan20
ports:
  - port_id: "1-3"
    mode: access
    vlan: 10
    enabled: true
  - port_id: "5,7,9"
    mode: access
    vlan: 20
    enabled: true
  - port_id: "24"
    mode: trunk
    vlan: 1
    tagged_vlans: [10, 20]
    enabled: true
port_mirrors: []
"#;

        let mut config: SwitchConfig = serde_yaml::from_str(yaml).unwrap();
        expand_port_ranges(&mut config).unwrap();

        // Should have 7 ports total: 3 (1-3) + 3 (5,7,9) + 1 (24)
        assert_eq!(config.ports.len(), 7);

        // Check specific ports
        assert!(config.ports.iter().any(|p| p.port_id == "1" && p.vlan == 10));
        assert!(config.ports.iter().any(|p| p.port_id == "2" && p.vlan == 10));
        assert!(config.ports.iter().any(|p| p.port_id == "3" && p.vlan == 10));
        assert!(config.ports.iter().any(|p| p.port_id == "5" && p.vlan == 20));
        assert!(config.ports.iter().any(|p| p.port_id == "7" && p.vlan == 20));
        assert!(config.ports.iter().any(|p| p.port_id == "9" && p.vlan == 20));
        assert!(config.ports.iter().any(|p| p.port_id == "24" && p.mode == PortMode::Trunk));
    }

    #[test]
    fn test_port_mirror_source_expansion() {
        use crate::models::SwitchConfig;

        let yaml = r#"
id: test-sw-01
hostname: test-switch
model: Aruba2930F
vendor: Aruba
management_ip: 192.168.1.1
credentials:
  username: admin
  password: password
  connection_type: ssh
  port: 22
vlans: []
ports: []
port_mirrors:
  - session_id: "1"
    source_ports: ["1-3", "5"]
    destination_port: "10"
    direction: both
"#;

        let mut config: SwitchConfig = serde_yaml::from_str(yaml).unwrap();
        expand_port_ranges(&mut config).unwrap();

        assert_eq!(config.port_mirrors.len(), 1);
        assert_eq!(config.port_mirrors[0].source_ports.len(), 4);
        assert!(config.port_mirrors[0].source_ports.contains(&"1".to_string()));
        assert!(config.port_mirrors[0].source_ports.contains(&"2".to_string()));
        assert!(config.port_mirrors[0].source_ports.contains(&"3".to_string()));
        assert!(config.port_mirrors[0].source_ports.contains(&"5".to_string()));
        assert_eq!(config.port_mirrors[0].destination_port, "10");
    }

    #[test]
    fn test_app_config_loading_from_yaml() {
        let yaml = r#"
switches:
  - id: sw-01
    hostname: switch1
    model: Aruba2930F
    vendor: Aruba
    management_ip: 192.168.1.1
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: vlan10
    ports:
      - port_id: "1"
        mode: access
        vlan: 10
        enabled: true
    port_mirrors: []
    settings:
      ssh_timeout_secs: 60
      max_retries: 5
      enforce_port_config: true
  - id: sw-02
    hostname: switch2
    model: CiscoCatalyst9300_24P_UPOE
    vendor: Cisco
    management_ip: 192.168.1.2
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 20
        name: vlan20
    ports:
      - port_id: "GigabitEthernet1/0/1"
        mode: access
        vlan: 20
        enabled: true
    port_mirrors: []
    settings:
      ssh_timeout_secs: 60
      max_retries: 5
      enforce_port_config: true
"#;

        let config: AppConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.switches.len(), 2);
        assert_eq!(config.switches[0].hostname, Some("switch1".to_string()));
        assert_eq!(config.switches[1].hostname, Some("switch2".to_string()));
        // Settings are now per-switch
        assert_eq!(config.switches[0].settings.ssh_timeout_secs, 60);
        assert_eq!(config.switches[0].settings.max_retries, 5);
        assert!(config.switches[0].settings.enforce_port_config);
    }

    #[test]
    fn test_vlan_ip_config_deserialization() {
        use crate::models::{Vlan, VlanIpConfig};

        // Test DHCP
        let yaml = r#"
id: 10
name: management
ip_config: dhcp
"#;
        let vlan: Vlan = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(vlan.ip_config, VlanIpConfig::Dhcp));

        // Test None
        let yaml = r#"
id: 20
name: user
ip_config: none
"#;
        let vlan: Vlan = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(vlan.ip_config, VlanIpConfig::None));

        // Test Static
        // Note: The serialization format is a map with address and netmask directly,
        // not nested under a "static" key
        let yaml = r#"
id: 30
name: server
ip_config:
  address: "192.168.1.1"
  netmask: "255.255.255.0"
"#;
        let vlan: Vlan = serde_yaml::from_str(yaml).unwrap();
        match vlan.ip_config {
            VlanIpConfig::Static { address, netmask } => {
                assert_eq!(address, "192.168.1.1");
                assert_eq!(netmask, "255.255.255.0");
            }
            _ => panic!("Expected static IP config"),
        }
    }

    #[test]
    fn test_serial_credentials_deserialization() {
        use crate::models::{Credentials, ConnectionType};

        let yaml = r#"
username: admin
password: password
connection_type: serial
serial_device: /dev/ttyUSB0
baud_rate: 9600
"#;
        let creds: Credentials = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(creds.connection_type, ConnectionType::Serial);
        assert_eq!(creds.serial_device, Some("/dev/ttyUSB0".to_string()));
        assert_eq!(creds.baud_rate, 9600);
    }

    #[test]
    fn test_enable_secret_deserialization_when_set() {
        use crate::models::Credentials;

        let yaml = r#"
username: admin
password: loginpass
enable_secret: enablepass
connection_type: serial
serial_device: /dev/ttyUSB0
"#;
        let creds: Credentials = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(creds.enable_secret, Some("enablepass".to_string()));
        assert_eq!(creds.password, Some("loginpass".to_string()));
    }

    #[test]
    fn test_enable_secret_deserialization_when_absent() {
        use crate::models::Credentials;

        let yaml = r#"
username: admin
password: loginpass
connection_type: serial
serial_device: /dev/ttyUSB0
"#;
        let creds: Credentials = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(creds.enable_secret, None);
        assert_eq!(creds.password, Some("loginpass".to_string()));
    }

    #[test]
    fn test_enable_secret_fallback_logic() {
        use crate::models::Credentials;

        // When enable_secret is set, it should be used
        let creds_with_secret = Credentials {
            username: "admin".to_string(),
            password: Some("loginpass".to_string()),
            ssh_key_path: None,
            port: 22,
            connection_type: crate::models::ConnectionType::Ssh,
            serial_device: None,
            baud_rate: 9600,
            enable_secret: Some("enablepass".to_string()),
            jump_hosts: None,
        };

        let secret = creds_with_secret.enable_secret.clone()
            .or_else(|| creds_with_secret.password.clone());
        assert_eq!(secret, Some("enablepass".to_string()));

        // When enable_secret is None, should fall back to password
        let creds_without_secret = Credentials {
            username: "admin".to_string(),
            password: Some("loginpass".to_string()),
            ssh_key_path: None,
            port: 22,
            connection_type: crate::models::ConnectionType::Ssh,
            serial_device: None,
            baud_rate: 9600,
            enable_secret: None,
            jump_hosts: None,
        };

        let secret = creds_without_secret.enable_secret.clone()
            .or_else(|| creds_without_secret.password.clone());
        assert_eq!(secret, Some("loginpass".to_string()));
    }

    #[test]
    fn test_enable_secret_not_serialized() {
        use crate::models::Credentials;

        let creds = Credentials {
            username: "admin".to_string(),
            password: Some("loginpass".to_string()),
            ssh_key_path: None,
            port: 22,
            connection_type: crate::models::ConnectionType::Ssh,
            serial_device: None,
            baud_rate: 9600,
            enable_secret: Some("supersecret".to_string()),
            jump_hosts: None,
        };

        let json = serde_json::to_string(&creds).unwrap();
        assert!(!json.contains("supersecret"), "enable_secret should not appear in serialized output");
        assert!(!json.contains("enable_secret"), "enable_secret field should be skip_serialized");
        // password should also not appear (skip_serializing)
        assert!(!json.contains("loginpass"), "password should not appear in serialized output");
    }

    #[test]
    fn test_full_config_with_enable_secret() {
        let yaml = r#"
switches:
  - id: test-switch
    hostname: test-switch
    model: Aruba2930F
    management_ip: 192.168.1.1
    credentials:
      username: admin
      password: admin
      enable_secret: secretpass
      connection_type: serial
      serial_device: /dev/ttyUSB0
      baud_rate: 115200
    vlans: []
    ports: []
"#;
        let config: crate::config::AppConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.switches.len(), 1);
        let creds = config.switches[0].credentials.as_ref().unwrap();
        assert_eq!(creds.enable_secret, Some("secretpass".to_string()));
        assert_eq!(creds.password, Some("admin".to_string()));
        assert_eq!(creds.username, "admin");
    }

    #[test]
    fn test_validate_vlan_references_valid_config() {
        use crate::models::{Port, PortMode, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 20,
                    name: "users".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Access,
                    vlan: 10,
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
                Port {
                    port_id: "2".to_string(),
                    mode: PortMode::Trunk,
                    vlan: 10,
                    tagged_vlans: vec![10, 20],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Should not return an error
        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_vlan_references_invalid_native_vlan() {
        use crate::models::{Port, PortMode, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Access,
                    vlan: 999, // Non-existent VLAN!
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Should return an error because native VLAN doesn't exist
        let result = validate_vlan_references(&mut switch);
        assert!(result.is_err());
        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("test-switch"));
        assert!(error_msg.contains("reference errors"));
    }

    #[test]
    fn test_validate_vlan_references_invalid_allowed_vlan() {
        use crate::models::{Port, PortMode, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 20,
                    name: "users".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "2".to_string(),
                    mode: PortMode::Trunk,
                    vlan: 10,
                    tagged_vlans: vec![10, 20, 2099], // 2099 doesn't exist!
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Should succeed and filter out invalid VLAN
        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());

        // Verify that VLAN 2099 was filtered out from tagged_vlans
        let port2 = switch.ports.iter().find(|p| p.port_id == "2").unwrap();
        assert_eq!(port2.tagged_vlans, vec![10, 20],
            "Invalid VLAN 2099 should be filtered out, leaving only valid VLANs 10 and 20");
    }

    #[test]
    fn test_validate_vlan_references_port_mirror_invalid_ports() {
        use crate::models::{Port, PortMode, PortMirror, MirrorDirection, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Access,
                    vlan: 10,
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![
                PortMirror {
                    session_id: "1".to_string(),
                    source_ports: vec!["1".to_string(), "99".to_string()], // Port 99 doesn't exist
                    destination_port: "88".to_string(), // Port 88 doesn't exist
                    direction: MirrorDirection::Both,
                },
            ],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Should succeed but generate warnings about undefined ports
        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_vlan_references_multiple_issues() {
        use crate::models::{Port, PortMode, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Access,
                    vlan: 500, // Invalid native VLAN
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
                Port {
                    port_id: "2".to_string(),
                    mode: PortMode::Trunk,
                    vlan: 600, // Invalid native VLAN
                    tagged_vlans: vec![10, 700, 800], // 700 and 800 invalid
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Should error because multiple ports have invalid native VLANs
        // Note: tagged_vlans will be filtered, but native VLAN errors still cause failure
        let result = validate_vlan_references(&mut switch);
        assert!(result.is_err());

        // Even though validation failed, tagged_vlans should have been filtered
        let port2 = switch.ports.iter().find(|p| p.port_id == "2").unwrap();
        assert_eq!(port2.tagged_vlans, vec![10],
            "Invalid VLANs 700 and 800 should be filtered out, leaving only valid VLAN 10");
    }

    #[test]
    fn test_validate_vlan_filtering_complete_workflow() {
        use crate::models::{Port, PortMode, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        // Create a config with mixed valid/invalid VLANs in tagged_vlans
        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 20,
                    name: "users".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 30,
                    name: "guest".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Trunk,
                    vlan: 10,
                    // Mix of valid (10, 20, 30) and invalid (999, 888, 777) VLANs
                    tagged_vlans: vec![10, 999, 20, 888, 30, 777],
                    description: Some("Trunk with mixed VLANs".to_string()),
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Before validation: port has 6 VLANs (3 valid, 3 invalid)
        assert_eq!(switch.ports[0].tagged_vlans.len(), 6);

        // Run validation
        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());

        // After validation: port should only have 3 valid VLANs
        assert_eq!(switch.ports[0].tagged_vlans.len(), 3);
        assert_eq!(switch.ports[0].tagged_vlans, vec![10, 20, 30],
            "Only valid VLANs should remain; 999, 888, and 777 should be filtered out");

        // Verify native VLAN is unchanged
        assert_eq!(switch.ports[0].vlan, 10);
    }

    #[test]
    fn test_vlan_filtering_integration() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a complete config with mixed valid/invalid VLANs
        let yaml = r#"
switches:
  - id: filter-test-01
    hostname: filter-test
    model: Aruba2930F
    management_ip: "192.168.1.100"
    credentials:
      username: admin
      password: admin
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: vlan10
      - id: 20
        name: vlan20
      - id: 30
        name: vlan30
    ports:
      - port_id: "5"
        mode: trunk
        vlan: 10
        tagged_vlans: [10, 100, 20, 200, 30, 999]
        enabled: true
settings:
  enforce_port_config: false
"#;

        let mut file = NamedTempFile::new().unwrap();
        file.write_all(yaml.as_bytes()).unwrap();
        file.flush().unwrap();

        // Load the configuration - this should trigger validation and filtering
        let (config, _failures) = AppConfig::load(file.path()).unwrap();

        // Verify the switch loaded
        assert_eq!(config.switches.len(), 1);
        assert_eq!(config.switches[0].hostname, Some("filter-test".to_string()));

        // Verify the port configuration
        let port = &config.switches[0].ports[0];
        assert_eq!(port.port_id, "5");

        // CRITICAL: Verify that invalid VLANs (100, 200, 999) were filtered out
        // and only valid VLANs (10, 20, 30) remain
        assert_eq!(port.tagged_vlans.len(), 3,
            "Should have 3 valid VLANs after filtering out 100, 200, and 999");
        assert_eq!(port.tagged_vlans, vec![10, 20, 30],
            "Only valid VLANs should remain after filtering");

        // Verify native VLAN is unchanged
        assert_eq!(port.vlan, 10);
    }

    #[test]
    fn test_appconfig_load_with_validation() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a temporary config file with invalid VLAN reference
        let yaml = r#"
switches:
  - id: test-switch-03
    hostname: test-switch
    model: Aruba2930F
    management_ip: "192.168.1.1"
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: management
    ports:
      - port_id: "1"
        mode: access
        vlan: 999
        enabled: true
    port_mirrors: []
settings:
  enforce_port_config: false
"#;

        let mut temp_file = NamedTempFile::new().unwrap();
        temp_file.write_all(yaml.as_bytes()).unwrap();
        temp_file.flush().unwrap();

        // Should load but with validation failures (graceful mode)
        let result = AppConfig::load(temp_file.path());
        assert!(result.is_ok(), "Load should succeed in graceful mode");
        let (_config, failures) = result.unwrap();
        assert!(!failures.is_empty(), "Should have validation failures");
    }

    #[test]
    fn test_appconfig_load_valid_config() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a temporary config file with valid VLAN references
        let yaml = r#"
switches:
  - id: test-switch-04
    hostname: test-switch
    model: Aruba2930F
    management_ip: "192.168.1.1"
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: management
      - id: 20
        name: users
    ports:
      - port_id: "1"
        mode: access
        vlan: 10
        enabled: true
      - port_id: "2"
        mode: trunk
        vlan: 10
        tagged_vlans: [10, 20]
        enabled: true
    port_mirrors: []
settings:
  enforce_port_config: false
"#;

        let mut temp_file = NamedTempFile::new().unwrap();
        temp_file.write_all(yaml.as_bytes()).unwrap();
        temp_file.flush().unwrap();

        // Should load successfully
        let result = AppConfig::load(temp_file.path());
        assert!(result.is_ok());
        let (config, failures) = result.unwrap();
        assert!(failures.is_empty(), "Valid config should have no failures");
        assert_eq!(config.switches.len(), 1);
        assert_eq!(config.switches[0].hostname, Some("test-switch".to_string()));
        assert_eq!(config.switches[0].vlans.len(), 2);
        assert_eq!(config.switches[0].ports.len(), 2);
    }

    #[test]
    fn test_vlan_name_length_validation_aruba_rejects_long_names() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        // Aruba limit is 32 chars - this name is 36 chars (real-world example)
        let long_name = "vlan used to access 8/10 port switch";
        assert_eq!(long_name.len(), 36);

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2540_48G_4SFP),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 2097,
                name: long_name.to_string(),
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("36 characters"));
        assert!(err_msg.contains("32 characters"));
        assert!(err_msg.contains("VLAN 2097"));
    }

    #[test]
    fn test_vlan_name_length_validation_aruba_accepts_32_char_names() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        // Exactly 32 characters - should be accepted
        let valid_name = "12345678901234567890123456789012";
        assert_eq!(valid_name.len(), 32);

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 100,
                name: valid_name.to_string(),
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());
    }

    #[test]
    fn test_vlan_name_length_validation_fortiswitch_allows_longer_names() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        // FortiSwitch allows up to 63 chars - this 49 char name should be OK
        let long_name = "This is a fairly long VLAN name for FortiSwitch12";
        assert_eq!(long_name.len(), 49);

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("forti-switch".to_string()),
            model: Some(SwitchModel::Fortiswitch124F_FPOE),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 100,
                name: long_name.to_string(),
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());
    }

    #[test]
    fn test_vlan_name_length_validation_fortiswitch_rejects_over_63() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        // 64 characters - exceeds FortiSwitch's 63 char limit
        let too_long_name = "1234567890123456789012345678901234567890123456789012345678901234";
        assert_eq!(too_long_name.len(), 64);

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("forti-switch".to_string()),
            model: Some(SwitchModel::Fortiswitch124F_FPOE),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 100,
                name: too_long_name.to_string(),
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("64 characters"));
        assert!(err_msg.contains("63 characters"));
    }

    #[test]
    fn test_switch_model_max_vlan_name_length() {
        use crate::models::SwitchModel;

        // Aruba models: 32 char limit
        assert_eq!(SwitchModel::Aruba2530_24G_POE.max_vlan_name_length(), 32);
        assert_eq!(SwitchModel::Aruba2530_8G_POE.max_vlan_name_length(), 32);
        assert_eq!(SwitchModel::Aruba2530_48G_2SFP.max_vlan_name_length(), 32);
        assert_eq!(SwitchModel::Aruba2540_24G.max_vlan_name_length(), 32);
        assert_eq!(SwitchModel::Aruba2540_48G_4SFP.max_vlan_name_length(), 32);
        assert_eq!(SwitchModel::Aruba2930F.max_vlan_name_length(), 32);

        // Cisco: 32 char limit
        assert_eq!(SwitchModel::CiscoCatalyst9300_24P_UPOE.max_vlan_name_length(), 32);

        // FortiSwitch: 63 char limit
        assert_eq!(SwitchModel::Fortiswitch124F_FPOE.max_vlan_name_length(), 63);
    }

    // Note: test_vlan_name_character_validation_rejects_slash and
    // test_vlan_name_character_validation_rejects_multiple_special_chars were removed.
    // Hardware testing on Aruba HP-2530-8G-PoE+ confirmed that these characters are
    // actually accepted by the switch: @ # / & ' ; ! ( ) : ` and more.
    // The only restriction we enforce is the range pattern (e.g., "8-10").

    #[test]
    fn test_vlan_name_special_characters_accepted() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, Port, PortMode, ConnectionType, Credentials};

        // VLAN name with special characters - hardware testing confirmed these work
        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2540_48G_4SFP),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 100,
                name: "Test@VLAN#1/2&3".to_string(),  // Characters verified on hardware
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![Port {
                port_id: "1".to_string(),
                description: None,
                enabled: true,
                mode: PortMode::Access,
                vlan: 100,
                tagged_vlans: vec![],
                poe_enabled: false,
                speed_duplex: crate::models::SpeedDuplex::Auto,
                mac_notify: false,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            }],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok(), "VLAN names with special characters should be accepted");
    }

    #[test]
    fn test_vlan_name_character_validation_accepts_valid_names() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, Port, PortMode, ConnectionType, Credentials};

        // Valid VLAN names with allowed characters
        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2540_48G_4SFP),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "management".to_string(),  // Simple alphanumeric
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 20,
                    name: "user-vlan".to_string(),  // With hyphen
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 30,
                    name: "prod_network".to_string(),  // With underscore
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 40,
                    name: "VLAN 40 Guest".to_string(),  // With spaces
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
                Vlan {
                    id: 50,
                    name: "DMZ.external".to_string(),  // With period
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![Port {
                port_id: "1".to_string(),
                description: None,
                enabled: true,
                mode: PortMode::Access,
                vlan: 10,
                tagged_vlans: vec![],
                poe_enabled: false,
                speed_duplex: crate::models::SpeedDuplex::Auto,
                mac_notify: false,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            }],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());
    }

    #[test]
    fn test_vlan_name_character_validation_allows_hyphens_underscores_periods_spaces() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, Port, PortMode, ConnectionType, Credentials};

        // Test all allowed special characters in one name
        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2540_48G_4SFP),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 100,
                name: "Net-work_2024.Q1 test".to_string(),  // All allowed special chars
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![Port {
                port_id: "1".to_string(),
                description: None,
                enabled: true,
                mode: PortMode::Access,
                vlan: 100,
                tagged_vlans: vec![],
                poe_enabled: false,
                speed_duplex: crate::models::SpeedDuplex::Auto,
                mac_notify: false,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            }],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok());
    }

    #[test]
    fn test_vlan_name_character_validation_rejects_number_range_pattern() {
        use crate::models::{SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        // VLAN name with "8-10" pattern which Aruba interprets as a range
        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2540_48G_4SFP),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan {
                id: 2097,
                name: "Access 8-10 port sw".to_string(),
                description: None,
                ip_config: crate::models::VlanIpConfig::None,
            }],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("number range pattern"));
        assert!(err_msg.contains("8-10"));
    }

    #[test]
    fn test_multi_switch_multi_vendor_loading() {
        let yaml = r#"
switches:
  - id: aruba-sw-01
    hostname: aruba-switch
    model: Aruba2930F
    vendor: Aruba
    management_ip: 10.0.0.1
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: mgmt
      - id: 20
        name: users
    ports: []
    port_mirrors: []
  - id: cisco-sw-01
    hostname: cisco-switch
    model: CiscoCatalyst9300_24P_UPOE
    vendor: Cisco
    management_ip: 10.0.0.2
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 100
        name: servers
    ports: []
    port_mirrors: []
  - id: forti-sw-01
    hostname: forti-switch
    model: Fortiswitch124F_FPOE
    vendor: FortiSwitch
    management_ip: 10.0.0.3
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 200
        name: iot
      - id: 201
        name: guest
      - id: 202
        name: cameras
    ports: []
    port_mirrors: []
"#;

        let config: AppConfig = serde_yaml::from_str(yaml).unwrap();

        // Verify 3 switches loaded
        assert_eq!(config.switches.len(), 3, "Should load 3 switches");

        // Verify correct models
        assert_eq!(config.switches[0].model, Some(crate::models::SwitchModel::Aruba2930F));
        assert_eq!(config.switches[1].model, Some(crate::models::SwitchModel::CiscoCatalyst9300_24P_UPOE));
        assert_eq!(config.switches[2].model, Some(crate::models::SwitchModel::Fortiswitch124F_FPOE));

        // Verify correct hostnames
        assert_eq!(config.switches[0].hostname, Some("aruba-switch".to_string()));
        assert_eq!(config.switches[1].hostname, Some("cisco-switch".to_string()));
        assert_eq!(config.switches[2].hostname, Some("forti-switch".to_string()));

        // Verify correct VLAN counts
        assert_eq!(config.switches[0].vlans.len(), 2, "Aruba switch should have 2 VLANs");
        assert_eq!(config.switches[1].vlans.len(), 1, "Cisco switch should have 1 VLAN");
        assert_eq!(config.switches[2].vlans.len(), 3, "FortiSwitch should have 3 VLANs");
    }

    #[test]
    fn test_mirror_dest_port_in_ports_list_is_rejected() {
        use crate::models::{Port, PortMode, PortMirror, MirrorDirection, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "test".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Access,
                    vlan: 10,
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
                Port {
                    port_id: "22".to_string(),
                    mode: PortMode::Access,
                    vlan: 10,
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![
                PortMirror {
                    session_id: "1".to_string(),
                    source_ports: vec!["1".to_string()],
                    destination_port: "22".to_string(), // Also in ports list — should fail
                    direction: MirrorDirection::Both,
                },
            ],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_err(), "Mirror dest port in ports list should be rejected");
        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("reference errors"), "Error should mention reference errors");
    }

    #[test]
    fn test_mirror_dest_port_not_in_ports_list_is_ok() {
        use crate::models::{Port, PortMode, PortMirror, MirrorDirection, SwitchConfig, SwitchModel, Vlan, ConnectionType, Credentials};

        let mut switch = SwitchConfig {
            id: "test-sw-01".to_string(),
            hostname: Some("test-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![
                Vlan {
                    id: 10,
                    name: "test".to_string(),
                    description: None,
                    ip_config: crate::models::VlanIpConfig::None,
                },
            ],
            ports: vec![
                Port {
                    port_id: "1".to_string(),
                    mode: PortMode::Access,
                    vlan: 10,
                    tagged_vlans: vec![],
                    description: None,
                    enabled: true,
                    poe_enabled: false,
                    mac_notify: false,
                    speed_duplex: crate::models::SpeedDuplex::Auto,
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                },
            ],
            port_mirrors: vec![
                PortMirror {
                    session_id: "1".to_string(),
                    source_ports: vec!["1".to_string()],
                    destination_port: "22".to_string(), // NOT in ports list — should be fine
                    direction: MirrorDirection::Both,
                },
            ],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_vlan_references(&mut switch);
        assert!(result.is_ok(), "Mirror dest port NOT in ports list should be accepted: {:?}", result.err());
    }

    // ============================================================================
    // Graceful per-switch validation tests
    // ============================================================================

    #[test]
    fn test_validate_all_switches_skips_invalid() {
        use crate::models::*;

        let valid_switch = SwitchConfig {
            id: "valid-sw".to_string(),
            hostname: Some("valid-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("pass".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan { id: 10, name: "test".to_string(), description: None, ip_config: VlanIpConfig::None }],
            ports: vec![Port {
                port_id: "1".to_string(), mode: PortMode::Access, vlan: 10,
                tagged_vlans: vec![], description: None, enabled: true,
                poe_enabled: false, mac_notify: false, speed_duplex: SpeedDuplex::Auto,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            }],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        // Invalid: port references non-existent VLAN 999
        let invalid_switch = SwitchConfig {
            id: "invalid-sw".to_string(),
            hostname: Some("invalid-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.2".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("pass".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan { id: 10, name: "test".to_string(), description: None, ip_config: VlanIpConfig::None }],
            ports: vec![Port {
                port_id: "1".to_string(), mode: PortMode::Access, vlan: 999, // References non-existent VLAN
                tagged_vlans: vec![], description: None, enabled: true,
                poe_enabled: false, mac_notify: false, speed_duplex: SpeedDuplex::Auto,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            }],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_all_switches(vec![valid_switch, invalid_switch]);

        assert_eq!(result.valid.len(), 1, "Only valid switch should be in result");
        assert_eq!(result.valid[0].id, "valid-sw");
        assert_eq!(result.failures.len(), 1, "Invalid switch should be in failures");
        assert_eq!(result.failures[0].switch_id, "invalid-sw");
        assert!(!result.failures[0].error.is_empty(), "Failure should have error message");
    }

    #[test]
    fn test_validate_all_switches_all_valid() {
        use crate::models::*;

        let switch = SwitchConfig {
            id: "sw-01".to_string(),
            hostname: Some("switch-1".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.1".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("pass".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Ssh,
                serial_device: None,
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![Vlan { id: 10, name: "test".to_string(), description: None, ip_config: VlanIpConfig::None }],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_all_switches(vec![switch]);

        assert_eq!(result.valid.len(), 1);
        assert_eq!(result.failures.len(), 0);
    }

    #[test]
    fn test_validate_all_switches_all_invalid() {
        use crate::models::*;

        // Missing hostname, model, management_ip, credentials
        let bad_switch = SwitchConfig {
            id: "bad-sw".to_string(),
            hostname: None,
            model: None,
            management_ip: None,
            credentials: None,
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: Settings::default(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        let result = validate_all_switches(vec![bad_switch]);

        assert_eq!(result.valid.len(), 0);
        assert_eq!(result.failures.len(), 1);
        assert_eq!(result.failures[0].switch_id, "bad-sw");
    }

    // ========== known_external_vlan_ids / validate_overlay_config tests ==========
    //
    // Regression coverage for a real production incident: an overlay
    // (Shadow-Switch-1.yaml on IT-90297) declares no VLANs of its own for
    // most ports — those ports reference VLAN ids owned by the main config.
    // That's a legitimate, supported shape. But `validate_overlay_config`
    // used to skip its port-reference check *entirely* whenever the
    // submitted overlay had zero VLANs, trusting "must all come from
    // elsewhere" without checking anywhere. When a user removed a set of
    // disputed duplicate VLAN rows via the structured editor (a reasonable
    // way to resolve a collision) without knowing the same ids were still
    // referenced by other ports, the save happened to end up with an empty
    // `vlans` list — and the empty-list skip let it through with 13 ports
    // now pointing at ids that exist nowhere at all, main config included.
    // `known_external_vlan_ids` closes that hole: it looks at what every
    // *other* config source actually declares for this switch, so the
    // check can run unconditionally instead of trusting blindly.

    #[test]
    fn test_known_external_vlan_ids_collects_other_sources_and_excludes_this_file() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let main_path = dir.path().join("main.yaml");
        let mut main_file = std::fs::File::create(&main_path).unwrap();
        write!(main_file, r#"
merge_priority: 10
switches:
  - id: sw-1
    hostname: sw-1
    model: Aruba2930F
    management_ip: "10.0.0.1"
    credentials:
      username: admin
      password: admin
    vlans:
      - id: 101
        name: philips-ap-z1
"#).unwrap();

        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();

        let other_overlay_path = folder.join("other-overlay.yaml");
        let mut other_overlay = std::fs::File::create(&other_overlay_path).unwrap();
        write!(other_overlay, r#"
merge_priority: 200
switches:
  - id: sw-1
    hostname: sw-1
    vlans:
      - id: 500
        name: from-other-overlay
"#).unwrap();

        let this_overlay_path = folder.join("this-overlay.yaml");
        let mut this_overlay = std::fs::File::create(&this_overlay_path).unwrap();
        write!(this_overlay, r#"
merge_priority: 200
switches:
  - id: sw-1
    hostname: sw-1
    vlans:
      - id: 999
        name: only-in-this-overlay
"#).unwrap();

        let known = AppConfig::known_external_vlan_ids(&main_path, std::slice::from_ref(&folder), "sw-1", &this_overlay_path);

        assert!(known.contains(&101), "should include the main config's own VLAN");
        assert!(known.contains(&500), "should include another overlay's VLAN");
        assert!(!known.contains(&999), "must not include the excluded file's own VLAN");
    }

    #[test]
    fn test_known_external_vlan_ids_ignores_other_switches() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let main_path = dir.path().join("main.yaml");
        let mut main_file = std::fs::File::create(&main_path).unwrap();
        write!(main_file, r#"
merge_priority: 10
switches:
  - id: unrelated-switch
    hostname: unrelated-switch
    model: Aruba2930F
    management_ip: "10.0.0.2"
    credentials:
      username: admin
      password: admin
    vlans:
      - id: 777
        name: not-for-sw-1
"#).unwrap();

        let known = AppConfig::known_external_vlan_ids(&main_path, &[], "sw-1", &dir.path().join("does-not-exist.yaml"));

        assert!(known.is_empty(), "a VLAN declared for a different switch id must not leak in");
    }

    fn port_numeric(port_id: &str, vlan: u16, tagged: &[u16]) -> crate::models::Port {
        crate::models::Port {
            port_id: port_id.to_string(),
            mode: crate::models::PortMode::Access,
            vlan,
            tagged_vlans: tagged.to_vec(),
            description: None,
            enabled: true,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: crate::models::SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }
    }

    #[test]
    fn test_validate_overlay_config_accepts_port_referencing_known_external_vlan() {
        // The legitimate shape: this overlay declares no VLANs of its own,
        // but its port references a VLAN owned by the main config. Must
        // still pass now that the check runs unconditionally.
        let mut switch = switch_with(vec![], vec![port_numeric("1", 101, &[])]);
        let mut known_external = std::collections::HashSet::new();
        known_external.insert(101u16);

        assert!(validate_overlay_config(&mut switch, &known_external).is_ok());
    }

    #[test]
    fn test_validate_overlay_config_rejects_port_referencing_truly_unknown_vlan() {
        // The bug this regresses: an overlay with zero VLANs of its own
        // whose port references an id that isn't declared ANYWHERE (not by
        // this overlay, not by any other source) must be rejected, not
        // silently accepted because "vlans is empty".
        let mut switch = switch_with(vec![], vec![port_numeric("1", 999, &[])]);
        let known_external = std::collections::HashSet::new();

        let result = validate_overlay_config(&mut switch, &known_external);
        assert!(result.is_err(), "a port referencing a truly undefined VLAN must be rejected");
        assert!(result.unwrap_err().to_string().contains("999"));
    }

    #[test]
    fn test_validate_overlay_config_rejects_tagged_vlan_referencing_truly_unknown_vlan() {
        let mut switch = switch_with(vec![], vec![port_numeric("1", 101, &[999])]);
        let mut known_external = std::collections::HashSet::new();
        known_external.insert(101u16);

        let result = validate_overlay_config(&mut switch, &known_external);
        assert!(result.is_err(), "a tagged VLAN referencing a truly undefined VLAN must be rejected");
    }

    #[test]
    fn test_validate_overlay_config_still_accepts_its_own_declared_vlans() {
        // Unchanged behavior: an overlay that declares its own VLAN and
        // references it needs no external help.
        let mut switch = switch_with(vec![vlan(10, "users")], vec![port_numeric("1", 10, &[])]);
        let known_external = std::collections::HashSet::new();

        assert!(validate_overlay_config(&mut switch, &known_external).is_ok());
    }

    // ---- SNMP community secret sources (name_file / name_credential) ----

    fn snmp_yaml(community_block: &str) -> String {
        format!(
            r#"
switches:
  - id: sw-snmp
    hostname: snmp-switch
    model: Aruba2930F
    management_ip: 192.0.2.1
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: vlan10
    ports: []
    snmp:
      communities:
{community_block}
"#
        )
    }

    #[test]
    fn load_resolves_a_name_file_community_into_the_runtime_config() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("snmp-ro");
        std::fs::write(&secret, "loaded-secret-10\n").unwrap();
        let config_path = dir.path().join("config.yaml");
        std::fs::write(
            &config_path,
            snmp_yaml(&format!("        - name_file: {}\n          access: operator", secret.display())),
        )
        .unwrap();

        let (config, failures) = AppConfig::load(&config_path).unwrap();

        assert!(failures.is_empty(), "unexpected failures: {:?}", failures.iter().map(|f| &f.error).collect::<Vec<_>>());
        let community = &config.switches[0].snmp.as_ref().unwrap().communities[0];
        assert_eq!(community.name, "loaded-secret-10");
        assert!(!serde_yaml::to_string(&config.switches[0]).unwrap().contains("loaded-secret-10"));
    }

    #[test]
    fn load_skips_a_switch_whose_secret_cannot_be_read_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.yaml");
        std::fs::write(
            &config_path,
            snmp_yaml("        - name_file: /nonexistent/snmp-ro\n          access: operator"),
        )
        .unwrap();

        let (config, failures) = AppConfig::load(&config_path).unwrap();

        assert!(config.switches.is_empty(), "a switch with an unreadable secret must not load");
        assert_eq!(failures.len(), 1);
        assert!(failures[0].error.contains("SNMP community #1"), "unhelpful error: {}", failures[0].error);
    }

    #[test]
    fn overlay_validation_requires_each_community_to_name_a_source() {
        let mut switch: SwitchConfig = serde_yaml::from_str(
            &snmp_yaml("        - access: operator").trim_start().replace("switches:\n  - ", "").replace("\n    ", "\n"),
        )
        .unwrap();
        let err = validate_overlay_config(&mut switch, &std::collections::HashSet::new()).unwrap_err().to_string();
        assert!(err.contains("no source"), "unhelpful error: {err}");
    }

    #[test]
    fn load_refuses_snmp_allowed_hosts_on_a_vendor_that_cannot_enforce_them() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.yaml");
        // snmp_yaml() is an Aruba2930F switch.
        std::fs::write(
            &config_path,
            snmp_yaml("        - name: public\n          access: operator\n          allowed_hosts: [auto]"),
        )
        .unwrap();

        let (config, failures) = AppConfig::load(&config_path).unwrap();

        assert!(config.switches.is_empty());
        assert_eq!(failures.len(), 1);
        assert!(failures[0].error.contains("allowed_hosts"), "unhelpful error: {}", failures[0].error);
    }

    // ---- snmp.reads across config files ----

    fn forti_switch_yaml(priority: u16, snmp_block: &str) -> String {
        format!(
            r#"
merge_priority: {priority}
switches:
  - id: sw-reads
    hostname: reads-switch
    model: Fortiswitch124F_FPOE
    management_ip: 192.0.2.1
    credentials:
      username: admin
      password: password
      connection_type: ssh
      port: 22
    vlans:
      - id: 10
        name: vlan10
    ports: []
{snmp_block}
"#
        )
    }

    #[test]
    fn load_resolves_a_name_file_reads_community_into_the_runtime_config() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("snmp-read");
        std::fs::write(&secret, "loaded-reads-secret\n").unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(
            &main,
            forti_switch_yaml(
                5,
                &format!("    snmp:\n      reads:\n        mode: auto\n        community:\n          name_file: {}", secret.display()),
            ),
        )
        .unwrap();

        for (how, (config, failures)) in [
            ("load", AppConfig::load(&main).unwrap()),
            ("load_multi", AppConfig::load_multi(&main, &[]).unwrap()),
        ] {
            assert!(failures.is_empty(), "{how}: {:?}", failures.iter().map(|f| &f.error).collect::<Vec<_>>());
            let reads = config.switches[0].snmp.as_ref().unwrap().reads.as_ref().unwrap();
            assert_eq!(reads.community.as_ref().unwrap().name, "loaded-reads-secret", "{how}");
        }
    }

    #[test]
    fn load_multi_skips_a_switch_whose_secret_cannot_be_read_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(
            &main,
            forti_switch_yaml(5, "    snmp:\n      communities:\n        - name_file: /nonexistent/snmp-ro\n          access: operator"),
        )
        .unwrap();

        let (config, failures) = AppConfig::load_multi(&main, &[]).unwrap();

        assert!(config.switches.is_empty(), "a switch with an unreadable secret must not load");
        assert_eq!(failures.len(), 1);
        assert!(failures[0].error.contains("SNMP community #1"), "unhelpful error: {}", failures[0].error);
    }

    #[test]
    fn load_multi_refuses_snmp_allowed_hosts_on_a_vendor_that_cannot_enforce_them() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(
            &main,
            forti_switch_yaml(5, "    snmp:\n      communities:\n        - name: public\n          access: operator\n          allowed_hosts: [auto]")
                .replace("Fortiswitch124F_FPOE", "Aruba2930F"),
        )
        .unwrap();

        let (config, failures) = AppConfig::load_multi(&main, &[]).unwrap();

        assert!(config.switches.is_empty());
        assert_eq!(failures.len(), 1);
        assert!(failures[0].error.contains("allowed_hosts"), "unhelpful error: {}", failures[0].error);
    }

    #[cfg(unix)]
    #[test]
    fn load_multi_reads_a_folder_config_that_is_a_symlink() {
        // NixOS builds config folders with symlinks into the store
        // (`pkgs.linkFarm`), so a symlinked file is the normal case there.
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let folder = dir.path().join("overlays");
        std::fs::create_dir(&real).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(&main, forti_switch_yaml(5, "")).unwrap();
        let target = real.join("other.yaml");
        std::fs::write(&target, forti_switch_yaml(50, "").replace("sw-reads", "sw-linked")).unwrap();
        std::os::unix::fs::symlink(&target, folder.join("other.yaml")).unwrap();
        // A dangling link must not break loading the folder.
        std::os::unix::fs::symlink(real.join("missing.yaml"), folder.join("dangling.yaml")).unwrap();

        let (config, failures) = AppConfig::load_multi(&main, &[folder]).unwrap();

        assert!(failures.is_empty(), "{:?}", failures.iter().map(|f| &f.error).collect::<Vec<_>>());
        let mut ids: Vec<_> = config.switches.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, vec!["sw-linked", "sw-reads"], "the symlinked file must be loaded");
    }

    #[test]
    fn load_multi_keeps_the_management_vlan_from_whichever_file_sets_it() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("overlays");
        std::fs::create_dir(&folder).unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(&main, forti_switch_yaml(5, "    management_vlan: 10")).unwrap();
        // A port-only overlay that says nothing about the management VLAN.
        std::fs::write(folder.join("ports.yaml"), "merge_priority: 50\nswitches:\n  - id: sw-reads\n    ports: []\n").unwrap();

        let (config, failures) = AppConfig::load_multi(&main, &[folder]).unwrap();

        assert!(failures.is_empty(), "{:?}", failures.iter().map(|f| &f.error).collect::<Vec<_>>());
        assert_eq!(config.switches[0].management_vlan, Some(10), "management_vlan was dropped by the merge");
    }

    #[test]
    fn load_multi_takes_the_management_vlan_of_the_highest_priority_file_that_sets_one() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("overlays");
        std::fs::create_dir(&folder).unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(&main, forti_switch_yaml(5, "    management_vlan: 10")).unwrap();
        std::fs::write(folder.join("low.yaml"), "merge_priority: 50\nswitches:\n  - id: sw-reads\n    management_vlan: 20\n").unwrap();

        let (config, _failures) = AppConfig::load_multi(&main, &[folder]).unwrap();

        assert_eq!(config.switches[0].management_vlan, Some(10), "lower priority number must win");
    }

    #[test]
    fn an_identity_conflict_skips_only_that_switch_and_says_why() {
        // A stale overlay with another management_ip must not take the whole
        // service (and every healthy switch) down with it.
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("overlays");
        std::fs::create_dir(&folder).unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(&main, forti_switch_yaml(5, "")).unwrap();
        std::fs::write(folder.join("ok.yaml"), forti_switch_yaml(50, "").replace("sw-reads", "sw-ok")).unwrap();
        std::fs::write(
            folder.join("stale.yaml"),
            "merge_priority: 60\nswitches:\n  - id: sw-reads\n    management_ip: 192.0.2.99\n",
        )
        .unwrap();

        let (config, failures) = AppConfig::load_multi(&main, &[folder]).expect("a conflict must not be fatal");

        let ids: Vec<&str> = config.switches.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["sw-ok"], "the healthy switch must still load");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].switch_id, "sw-reads");
        assert!(failures[0].error.contains("Management IP mismatch"), "{}", failures[0].error);
        assert!(failures[0].error.contains("stale.yaml"), "the conflicting file must be named: {}", failures[0].error);
    }

    #[test]
    fn snmp_reads_merges_across_files_and_the_higher_priority_file_wins() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("overlays");
        std::fs::create_dir(&folder).unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(
            &main,
            forti_switch_yaml(
                5,
                "    snmp:\n      communities:\n        - name: listed\n          access: operator\n      reads:\n        mode: off\n        community:\n          name: main-read",
            ),
        )
        .unwrap();
        // Lower priority number = higher priority: the main file's `reads` must win...
        std::fs::write(
            folder.join("low.yaml"),
            forti_switch_yaml(50, "    snmp:\n      reads:\n        mode: auto\n        community:\n          name: overlay-read"),
        )
        .unwrap();

        let (config, failures) = AppConfig::load_multi(&main, std::slice::from_ref(&folder)).unwrap();
        assert!(failures.is_empty(), "{:?}", failures.iter().map(|f| &f.error).collect::<Vec<_>>());
        let snmp = config.switches[0].snmp.as_ref().unwrap();
        assert_eq!(snmp.communities[0].name, "listed", "communities still come from the main file");
        let reads = snmp.reads.as_ref().expect("reads merged");
        assert_eq!(reads.mode, crate::models::SnmpReadsMode::Off);
        assert_eq!(reads.community.as_ref().unwrap().name, "main-read");

        // ...and when only an overlay sets it, the overlay supplies it.
        std::fs::write(&main, forti_switch_yaml(5, "    snmp:\n      communities:\n        - name: listed\n          access: operator")).unwrap();
        let (config, _) = AppConfig::load_multi(&main, &[folder]).unwrap();
        let reads = config.switches[0].snmp.as_ref().unwrap().reads.as_ref().expect("overlay supplies reads");
        assert_eq!(reads.mode, crate::models::SnmpReadsMode::Auto);
        assert_eq!(reads.community.as_ref().unwrap().name, "overlay-read");
    }
}

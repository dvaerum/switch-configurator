use crate::config::{AppConfig, ConfigStore};
use crate::status::StatusTracker;
use crate::vendors;
use anyhow::{Context, Result};
use notify::{Event, RecursiveMode, Watcher};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{error, info, warn};

pub async fn start(
    config_path: PathBuf,
    config_folders: Vec<PathBuf>,
    store: ConfigStore,
) -> Result<()> {
    info!("Starting file watcher for: {:?}", config_path);
    if !config_folders.is_empty() {
        info!("Also watching config folders: {:?}", config_folders);
    }

    let config_path = Arc::new(config_path);
    let config_folders = Arc::new(config_folders);

    // Create channel for file system events
    let (tx, mut rx) = tokio::sync::mpsc::channel(100);

    // Create file watcher
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        match res {
            Ok(event) => {
                if let Err(e) = tx.blocking_send(event) {
                    error!("Failed to send file watch event: {}", e);
                }
            }
            Err(e) => error!("File watch error: {}", e),
        }
    })?;

    // Watch the main config file directly
    watcher
        .watch(&config_path, RecursiveMode::NonRecursive)
        .context("Failed to watch main configuration file")?;
    info!("Watching main config file: {:?}", config_path);

    // Watch all config folders (non-recursively)
    for folder in config_folders.iter() {
        match watcher.watch(folder, RecursiveMode::NonRecursive) {
            Ok(_) => info!("Watching config folder: {:?}", folder),
            Err(e) => warn!("Failed to watch config folder {:?}: {}", folder, e),
        }
    }

    // Keep watcher alive
    let _watcher = Arc::new(Mutex::new(watcher));

    // Process events
    while let Some(event) = rx.recv().await {
        if should_reload_config(&event) {
            info!("Configuration file changed, reloading...");

            // Use load_multi if config_folders are specified, otherwise load single file
            let reload_result = if config_folders.is_empty() {
                AppConfig::load(&config_path)
            } else {
                AppConfig::load_multi(&config_path, &config_folders)
            };

            match reload_result {
                Ok((new_config, validation_failures)) => {
                    info!("Configuration reloaded successfully");

                    // Store validation failures for dashboard
                    if !validation_failures.is_empty() {
                        for f in &validation_failures {
                            warn!("Switch '{}' skipped: {}", f.switch_id, f.error);
                        }
                    }
                    *store.validation_failures.write().await = validation_failures;

                    // Clear any previous validation issues on success
                    store.status.clear_validation_issues().await;

                    // Update the store
                    let mut config_write = store.config.write().await;
                    *config_write = new_config.clone();
                    drop(config_write);

                    // Re-initialize switch status with new configuration
                    store.status.initialize_switches(&new_config.switches).await;
                    store.forget_removed_switches().await;

                    // Apply configuration to all switches (with conflict detection)
                    if let Err(e) = apply_all_configurations(&new_config, &store.status, &store.session_pool).await {
                        error!("Failed to apply configurations: {}", e);
                    }
                }
                Err(e) => {
                    let error_msg = e.to_string();
                    error!("Failed to reload configuration: {}", error_msg);

                    // Try to extract affected switch ID from error message
                    let affected_switch = extract_affected_switch(&error_msg);

                    // Determine error type
                    let error_type = if error_msg.contains("missing required fields") {
                        "MergeValidation"
                    } else if error_msg.contains("merge conflict") {
                        "MergeConflict"
                    } else if error_msg.contains("Failed to parse") {
                        "ParseError"
                    } else {
                        "ConfigLoad"
                    };

                    // Store error in status tracker for /api/status visibility
                    store.status.set_validation_issues(vec![error_msg.clone()]).await;

                    // Set structured error info
                    store.status.set_last_config_error(
                        error_type.to_string(),
                        error_msg.clone(),
                        affected_switch.clone(),
                    ).await;

                    // Also record as an error event
                    store.status.record_error(
                        "ConfigReload".to_string(),
                        error_msg,
                        affected_switch,
                        "config_reload".to_string(),
                    ).await;
                }
            }
        }
    }

    Ok(())
}

fn should_reload_config(event: &Event) -> bool {
    use notify::EventKind;

    matches!(
        event.kind,
        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
    )
}

// TODO: Add support for parallel switch configuration (apply to multiple switches simultaneously)
// Currently switches are configured sequentially to simplify conflict detection and error handling.
// Parallel configuration would improve performance when managing many switches.

async fn apply_all_configurations(
    config: &AppConfig,
    status: &StatusTracker,
    pool: &crate::session_pool::SessionPool,
) -> Result<()> {
    info!("Applying configuration to {} switches", config.switches.len());

    let mut success_count = 0;
    let mut failure_count = 0;

    // Taken up front: the switches after the one being applied are waiting too.
    let mut tickets = Vec::with_capacity(config.switches.len());
    for switch_config in &config.switches {
        tickets.push(status.queue_ticket(&switch_config.id).await);
    }

    for (switch_config, ticket) in config.switches.iter().zip(&tickets) {
        let switch_id = &switch_config.id;

        if ticket.is_cancelled() {
            warn!("Switch '{}' not configured: {}", switch_id, crate::status::QueueError::Removed);
            failure_count += 1;
            continue;
        }

        // Atomically check-and-mark busy (closes the check-then-act race
        // this used to have against a concurrent API request for the same
        // switch — see StatusTracker::try_acquire_configuring's doc
        // comment). Queue for later instead of skipping if already busy.
        let guard = match status.try_acquire_configuring(switch_id.clone()).await {
            Some(guard) => guard,
            None => {
                info!(
                    "Switch '{}' ({}) is busy, queuing for later",
                    switch_id, switch_config.hostname()
                );
                status.queue_pending_reload(switch_id.clone()).await;
                continue;
            }
        };

        // Apply configuration to this switch (handles pending reloads internally)
        match apply_switch_with_pending(switch_config, status, pool, guard).await {
            Ok(()) => success_count += 1,
            Err(_) => failure_count += 1,
        }
    }

    // Log summary (consistent with main startup flow)
    info!("");
    info!("========================================");
    info!("Configuration Summary");
    info!("========================================");
    info!("Successful: {}", success_count);
    info!("Failed: {}", failure_count);
    info!("========================================");

    if failure_count > 0 {
        info!("✗ Configuration reload completed with errors");
    } else {
        info!("✓ Configuration reload completed successfully");
    }

    Ok(())
}

/// Apply configuration to a switch, then check for and process any pending reload
async fn apply_switch_with_pending(
    switch_config: &crate::models::SwitchConfig,
    status: &StatusTracker,
    pool: &crate::session_pool::SessionPool,
    guard: crate::status::ConfiguringGuard,
) -> Result<()> {
    let switch_id = &switch_config.id;

    // Apply opens its own connection and the console is exclusive: free a
    // session kept open by an earlier lookup (we hold the switch's turn, so
    // nothing else can be using it).
    pool.close_idle(switch_id).await;

    info!("Configuring switch: {} ({})", switch_id, switch_config.hostname());

    let result = apply_single_switch(switch_config).await;

    match &result {
        Ok(warnings) => {
            // Always update warnings — clears stale warnings when issues resolve
            if !warnings.is_empty() {
                for w in warnings {
                    warn!("Switch {}: {}", switch_id, w);
                }
            }
            status.record_warnings(switch_id, warnings.clone()).await;
            status.record_apply_success(switch_id).await;
        }
        Err(e) => {
            error!(
                "Failed to configure switch '{}' ({}): {}",
                switch_id, switch_config.hostname(), e
            );
            status.record_apply_failure(switch_id, &e.to_string()).await;
        }
    }

    // Check if there's a pending reload queued while we were applying
    // If so, apply again immediately (the pending reload replaces any previous one)
    if status.take_pending_reload(switch_id).await {
        info!(
            "Processing pending config reload for switch '{}' ({})",
            switch_id, switch_config.hostname()
        );

        let pending_result = apply_single_switch(switch_config).await;

        match &pending_result {
            Ok(warnings) => {
                if !warnings.is_empty() {
                    for w in warnings {
                        warn!("Switch {}: {}", switch_id, w);
                    }
                }
                status.record_warnings(switch_id, warnings.clone()).await;
                status.record_apply_success(switch_id).await;
            }
            Err(e) => {
                error!(
                    "Failed to apply pending config for switch '{}' ({}): {}",
                    switch_id, switch_config.hostname(), e
                );
                status.record_apply_failure(switch_id, &e.to_string()).await;
            }
        }
    }

    // Release the busy flag now that we're done (rather than waiting for
    // the guard to drop at function end — same effect here, but explicit).
    guard.release().await;

    // Return result (map Ok(Vec<String>) to Ok(()))
    result.map(|_| ()).map_err(|e| anyhow::anyhow!("{}", e))
}

/// Apply configuration to a single switch. Returns warnings on success.
async fn apply_single_switch(switch_config: &crate::models::SwitchConfig) -> Result<Vec<String>> {
    let mut vendor = vendors::create_vendor_with_runtime(
        switch_config,
        &crate::config::RuntimeConfig::default(),
        switch_config.settings.enforce_port_config
    )
        .with_context(|| format!("Failed to create vendor for {}", switch_config.hostname()))?;

    // Connect
    if let Err(e) = vendor.connect().await {
        anyhow::bail!("Failed to connect: {}", e);
    }

    // Apply configuration
    match vendor.apply_configuration().await {
        Ok(results) => {
            info!(
                "Successfully applied configuration to {}: {:?}",
                switch_config.hostname(), results
            );

            // Save configuration
            if let Err(e) = vendor.save_configuration().await {
                warn!(
                    "Failed to save configuration on {}: {}",
                    switch_config.hostname(), e
                );
            }
        }
        Err(e) => {
            // Disconnect before returning error
            let _ = vendor.disconnect().await;
            anyhow::bail!("Failed to apply configuration: {}", e);
        }
    }

    // Collect warnings before disconnecting
    let warnings = vendor.get_warnings();

    // Disconnect
    if let Err(e) = vendor.disconnect().await {
        warn!(
            "Failed to disconnect from {}: {}",
            switch_config.hostname(), e
        );
    }

    Ok(warnings)
}

/// Extract affected switch ID from an error message
/// Looks for patterns like "Switch 'ID'" in the error text
fn extract_affected_switch(error_msg: &str) -> Option<String> {
    // Look for pattern: Switch 'ID' or switch 'ID'
    if let Some(start) = error_msg.find("Switch '").or_else(|| error_msg.find("switch '")) {
        let after_quote = start + 8; // Length of "Switch '"
        if let Some(end) = error_msg[after_quote..].find('\'') {
            return Some(error_msg[after_quote..after_quote + end].to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CachedMacTable, CachedPortStatus};
    use std::time::Duration;

    // The serial device does not exist, so the apply that follows a reload reaches no hardware.
    const ONLY_KEPT: &str = r#"
switches:
  - id: kept-sw
    hostname: kept-sw
    model: Aruba2540_24G
    management_ip: 192.0.2.1
    credentials:
      connection_type: serial
      username: admin
      serial_device: /dev/nonexistent-watcher-test
      baud_rate: 9600
    vlans: []
    ports: []
"#;

    #[tokio::test]
    async fn reload_drops_cache_entries_of_removed_switches() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        std::fs::write(&file, ONLY_KEPT).unwrap();
        let (config, _) = AppConfig::load(&file).unwrap();
        let store = ConfigStore::new(config, 0);
        for id in ["kept-sw", "gone-sw"] {
            store.mac_table_cache.write().await.insert(
                id.to_string(),
                CachedMacTable {
                    entries: vec![],
                    raw_output: String::new(),
                    fetched_at: chrono::Utc::now(),
                    generation_id: uuid::Uuid::new_v4(),
                },
            );
            store.port_status_cache.write().await.insert(
                id.to_string(),
                CachedPortStatus {
                    entries: vec![],
                    raw_output: String::new(),
                    fetched_at: chrono::Utc::now(),
                    generation_id: uuid::Uuid::new_v4(),
                },
            );
        }

        let task = tokio::spawn(start(file.clone(), vec![], store.clone()));
        let pruned = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                // Rewritten each round because the watch may not be in place yet.
                std::fs::write(&file, ONLY_KEPT).unwrap();
                tokio::time::sleep(Duration::from_millis(200)).await;
                if !store.mac_table_cache.read().await.contains_key("gone-sw")
                    && !store.port_status_cache.read().await.contains_key("gone-sw")
                {
                    break;
                }
            }
        })
        .await;
        task.abort();

        assert!(pruned.is_ok(), "the removed switch kept its cache entries");
        assert!(store.mac_table_cache.read().await.contains_key("kept-sw"));
        assert!(store.port_status_cache.read().await.contains_key("kept-sw"));
    }

    #[tokio::test]
    async fn a_switch_removed_while_the_one_before_it_is_applied_is_not_configured() {
        // Accepts the first switch's SSH connection and never speaks, so its apply stays in progress.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let switch = |id: &str| {
            ONLY_KEPT.replace("switches:\n", "").replace("kept-sw", id).replace("192.0.2.1", "127.0.0.1").replace(
                "      connection_type: serial\n      username: admin\n      serial_device: /dev/nonexistent-watcher-test\n      baud_rate: 9600\n",
                &format!("      username: admin\n      password: example\n      port: {port}\n"),
            )
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        std::fs::write(&file, format!("switches:{}{}", switch("first-sw"), switch("gone-sw"))).unwrap();
        let (config, _) = AppConfig::load(&file).unwrap();
        let store = ConfigStore::new(config.clone(), 0);
        let (applying, applied_to) = (config.clone(), store.clone());
        let apply = tokio::spawn(async move {
            apply_all_configurations(&applying, &applied_to.status, &applied_to.session_pool).await
        });
        let (connection, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await.unwrap().unwrap();

        store.config.write().await.switches.retain(|s| s.id != "gone-sw");
        store.forget_removed_switches().await;
        store.status.initialize_switches(&config.switches).await;
        drop((connection, listener));
        tokio::time::timeout(Duration::from_secs(60), apply).await.unwrap().unwrap().unwrap();

        let status = store.status.get_status(0).await;
        let gone = status.switches.iter().find(|s| s.id == "gone-sw").unwrap();
        assert_eq!(gone.apply_count, 0, "{:?}", gone.last_result);
    }
}

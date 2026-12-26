use crate::config::{AppConfig, ConfigStore};
use crate::status::QueueTicket;
use crate::vendors;
use anyhow::{Context, Result};
use notify::{Event, RecursiveMode, Watcher};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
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

                    apply_all_configurations(&store).await;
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

/// Queues one apply per switch. Each waits for its switch's turn on its own
/// task, so a busy switch holds up neither the others nor further file events.
async fn apply_all_configurations(store: &ConfigStore) -> Vec<JoinHandle<()>> {
    let ids: Vec<String> = store.config.read().await.switches.iter().map(|s| s.id.clone()).collect();
    info!("Applying configuration to {} switches", ids.len());

    let mut applies = Vec::new();
    for id in ids {
        let Some((_, ticket)) = store.find_for_queue(&id).await else { continue };
        // The waiting apply reads the configuration when its turn comes, so it covers this change too.
        if !store.status.add_waiting_reload(&ticket).await {
            info!("Switch '{}' already has a config reload waiting for its turn", id);
            continue;
        }
        applies.push(tokio::spawn(apply_when_free(store.clone(), ticket)));
    }
    applies
}

async fn apply_when_free(store: ConfigStore, ticket: QueueTicket) {
    let id = ticket.switch_id();
    // No time limit: giving up would lose the change.
    let guard = match store.status.acquire_with_ticket(&ticket, Duration::MAX).await {
        Ok(guard) => guard,
        Err(e) => {
            warn!("Switch '{}' not configured: {}", id, e);
            return;
        }
    };
    // Before the configuration is read: a change after this needs an apply of its own.
    store.status.remove_waiting_reload(id).await;

    let switch = store.config.read().await.switches.iter().find(|s| s.id == id).cloned();
    let Some(switch) = switch else {
        warn!("Switch '{}' not configured: its configuration no longer validates", id);
        return;
    };

    // Apply opens its own connection and the console is exclusive: free a
    // session kept open by an earlier lookup (we hold the switch's turn, so
    // nothing else can be using it).
    store.session_pool.close_idle(id).await;

    info!("Configuring switch: {} ({})", id, switch.hostname());

    match apply_single_switch(&switch).await {
        Ok(warnings) => {
            for w in &warnings {
                warn!("Switch {}: {}", id, w);
            }
            // Recorded even when empty: that clears stale warnings.
            store.status.record_warnings(id, warnings).await;
            store.status.record_apply_success(id).await;
            info!("Configuration reload completed for switch '{}'", id);
        }
        Err(e) => {
            error!("Failed to configure switch '{}' ({}): {}", id, switch.hostname(), e);
            store.status.record_apply_failure(id, &e.to_string()).await;
        }
    }

    guard.release().await;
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

    fn ssh_switch(id: &str, port: u16) -> String {
        ONLY_KEPT.replace("switches:\n", "").replace("kept-sw", id).replace("192.0.2.1", "127.0.0.1").replace(
            "      connection_type: serial\n      username: admin\n      serial_device: /dev/nonexistent-watcher-test\n      baud_rate: 9600\n",
            &format!("      username: admin\n      password: example\n      port: {port}\n"),
        )
    }

    /// Accepts and hangs up at once, counting the connections.
    async fn refusing_switch() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = connections.clone();
        tokio::spawn(async move {
            while let Ok((connection, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(connection);
            }
        });
        (port, connections)
    }

    async fn until(what: &str, mut condition: impl AsyncFnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(60), async {
            while !condition().await {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    async fn apply_count(store: &ConfigStore, id: &str) -> u64 {
        store.status.get_status(0).await.switches.iter().find(|s| s.id == id).map_or(0, |s| s.apply_count)
    }

    #[tokio::test]
    async fn yaml_edits_while_the_switch_is_busy_end_in_one_apply_of_the_latest() {
        let (old_port, old_connections) = refusing_switch().await;
        let (new_port, new_connections) = refusing_switch().await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        let yaml = |port| format!("switches:\n{}", ssh_switch("busy-sw", port));
        std::fs::write(&file, yaml(old_port)).unwrap();
        let (config, _) = AppConfig::load(&file).unwrap();
        let store = ConfigStore::new(config, 0);
        let held = store.status.try_acquire_configuring("busy-sw".to_string()).await.unwrap();
        let task = tokio::spawn(start(file.clone(), vec![], store.clone()));
        let loaded_port = async || store.config.read().await.switches[0].credentials.as_ref().unwrap().port;

        // Rewritten each round because the watch may not be in place yet.
        until("the first edit", async || {
            std::fs::write(&file, yaml(old_port)).unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            store.status.get_status(0).await.switches.len() == 1
        })
        .await;
        std::fs::write(&file, yaml(new_port)).unwrap();
        until("the last edit", async || loaded_port().await == new_port).await;
        held.release().await;

        until("the apply", async || apply_count(&store, "busy-sw").await > 0).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        task.abort();
        assert_eq!(apply_count(&store, "busy-sw").await, 1);
        assert_eq!(old_connections.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(new_connections.load(std::sync::atomic::Ordering::SeqCst) > 0);
        assert!(store.status.try_acquire_configuring("busy-sw".to_string()).await.is_some(), "still busy");
    }

    fn serial_switch(id: &str) -> String {
        ONLY_KEPT.replace("switches:\n", "").replace("kept-sw", id)
    }

    fn store_from(switches: &[String]) -> (ConfigStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        std::fs::write(&file, format!("switches:\n{}", switches.concat())).unwrap();
        let (config, _) = AppConfig::load(&file).unwrap();
        (ConfigStore::new(config, 0), dir)
    }

    async fn waiting(store: &ConfigStore) -> Vec<String> {
        store.status.get_status(0).await.pending_config_reload
    }

    async fn finish(applies: Vec<JoinHandle<()>>) {
        for apply in applies {
            tokio::time::timeout(Duration::from_secs(60), apply).await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn a_busy_switch_does_not_delay_the_others() {
        let (store, _dir) = store_from(&[serial_switch("busy-sw"), serial_switch("free-sw")]);
        store.status.initialize_switches(&store.config.read().await.switches).await;
        let held = store.status.try_acquire_configuring("busy-sw".to_string()).await.unwrap();

        let applies = apply_all_configurations(&store).await;
        until("the free switch", async || apply_count(&store, "free-sw").await == 1).await;
        assert_eq!(apply_count(&store, "busy-sw").await, 0);
        assert_eq!(waiting(&store).await, ["busy-sw"]);

        held.release().await;
        finish(applies).await;
        assert_eq!(apply_count(&store, "busy-sw").await, 1);
        assert!(waiting(&store).await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_apply_never_gives_up() {
        let (store, _dir) = store_from(&[serial_switch("busy-sw")]);
        store.status.initialize_switches(&store.config.read().await.switches).await;
        let held = store.status.try_acquire_configuring("busy-sw".to_string()).await.unwrap();

        let mut applies = apply_all_configurations(&store).await;
        tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
        assert!(!applies[0].is_finished());

        held.release().await;
        applies.pop().unwrap().await.unwrap();
        assert_eq!(apply_count(&store, "busy-sw").await, 1);
    }

    #[tokio::test]
    async fn removing_a_switch_cancels_its_waiting_apply_even_if_it_is_added_again() {
        let (store, _dir) = store_from(&[serial_switch("gone-sw")]);
        let switches = store.config.read().await.switches.clone();
        store.status.initialize_switches(&switches).await;
        let held = store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
        let first = apply_all_configurations(&store).await;

        store.config.write().await.switches.clear();
        store.forget_removed_switches().await;
        assert!(waiting(&store).await.is_empty());
        finish(first).await;

        store.config.write().await.switches = switches.clone();
        store.forget_removed_switches().await;
        store.status.initialize_switches(&switches).await;
        let again = apply_all_configurations(&store).await;
        assert_eq!(again.len(), 1);
        held.release().await;
        finish(again).await;
        assert_eq!(apply_count(&store, "gone-sw").await, 1);
    }

    #[tokio::test]
    async fn a_switch_that_fails_validation_keeps_its_waiting_apply() {
        let (store, _dir) = store_from(&[serial_switch("bad-sw")]);
        let switches = store.config.read().await.switches.clone();
        store.status.initialize_switches(&switches).await;
        let held = store.status.try_acquire_configuring("bad-sw".to_string()).await.unwrap();
        let applies = apply_all_configurations(&store).await;

        store.config.write().await.switches.clear();
        store.validation_failures.write().await.push(crate::config::SwitchValidationFailure {
            switch_id: "bad-sw".to_string(),
            hostname: None,
            error: "example".to_string(),
            config_sources: vec![],
            preview: None,
            vlan_sources: Default::default(),
            port_sources: Default::default(),
        });
        store.forget_removed_switches().await;
        assert_eq!(waiting(&store).await, ["bad-sw"]);

        // Fixed again before the turn comes: the same waiting apply covers it.
        store.config.write().await.switches = switches;
        assert!(apply_all_configurations(&store).await.is_empty());
        held.release().await;
        finish(applies).await;
        assert_eq!(apply_count(&store, "bad-sw").await, 1);
    }

    #[tokio::test]
    async fn reloads_during_an_apply_queue_one_more_and_never_run_beside_it() {
        // Keeps every connection open and silent, so an apply stays in progress until it is dropped.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (store, _dir) = store_from(&[ssh_switch("slow-sw", listener.local_addr().unwrap().port())]);
        store.status.initialize_switches(&store.config.read().await.switches).await;
        let accept = async || tokio::time::timeout(Duration::from_secs(60), listener.accept()).await.unwrap().unwrap().0;

        let first = apply_all_configurations(&store).await;
        let running = accept().await;
        let second = apply_all_configurations(&store).await;
        let third = apply_all_configurations(&store).await;
        assert_eq!((second.len(), third.len()), (1, 0));
        assert!(tokio::time::timeout(Duration::from_millis(500), listener.accept()).await.is_err(), "two applies at once");

        drop(running);
        let drain = tokio::spawn(async move { while listener.accept().await.is_ok() {} });
        finish(first).await;
        finish(second).await;
        drain.abort();
        assert_eq!(apply_count(&store, "slow-sw").await, 2);
    }
}

//! What a switch removed from the configuration leaves behind.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;

use super::handlers::{delete_switch_config, get_mac_table, reload_config, set_switch_config, DataSource, MacTableQuery};
use crate::config::{AppConfig, ConfigStore, SseEvent};
use crate::models::SwitchConfig;

/// Opens mock sessions that count their disconnects.
struct Opener {
    disconnects: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl crate::session_pool::SessionOpener for Opener {
    async fn open(
        &self,
        _config: &SwitchConfig,
    ) -> Result<Box<dyn crate::vendors::SwitchVendor>, crate::vendors::traits::VendorError> {
        let mut vendor = crate::vendors::tests::MockVendor::new();
        vendor.expect_supports_session_reuse().returning(|| true);
        vendor.expect_resume_session().returning(|| Ok(()));
        let disconnects = self.disconnects.clone();
        vendor.expect_disconnect().returning(move || {
            disconnects.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        vendor.expect_get_mac_table().returning(|| Ok((vec![], String::new())));
        Ok(Box::new(vendor))
    }
}

// The serial device does not exist, so the apply that follows a reload reaches no hardware.
fn switch_yaml(id: &str, valid: bool) -> String {
    let management_ip = if valid { "    management_ip: 192.0.2.1\n" } else { "" };
    format!(
        "  - id: {id}
    hostname: {id}
    model: Aruba2540_24G
{management_ip}    credentials:
      connection_type: serial
      username: admin
      serial_device: /dev/nonexistent-removed-switch-test
      baud_rate: 9600
    vlans: []
    ports: []
"
    )
}

fn yaml(switches: &[String]) -> String {
    format!("switches:\n{}", switches.concat())
}

struct Fixture {
    store: ConfigStore,
    disconnects: Arc<AtomicUsize>,
    file: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

/// A store running `kept-sw` and `gone-sw`.
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.yaml");
    std::fs::write(&file, yaml(&[switch_yaml("kept-sw", true), switch_yaml("gone-sw", true)])).unwrap();
    let (config, _) = AppConfig::load(&file).unwrap();
    let mut store = ConfigStore::new(config.clone(), 0);
    let disconnects = Arc::new(AtomicUsize::new(0));
    store.session_pool = crate::session_pool::SessionPool::new(
        Arc::new(Opener { disconnects: disconnects.clone() }),
        Duration::from_secs(30),
    );
    store.status.initialize_switches(&config.switches).await;
    store
        .status
        .set_config_metadata(crate::status::ConfigMetadata {
            config_file: file.clone(),
            config_folders: vec![],
            last_loaded: chrono::Utc::now(),
            switches_count: config.switches.len(),
        })
        .await;
    Fixture { store, disconnects, file, _dir: dir }
}

impl Fixture {
    async fn switch(&self, id: &str) -> SwitchConfig {
        self.store.config.read().await.switches.iter().find(|s| s.id == id).unwrap().clone()
    }

    /// Gives the switch one of everything the service remembers per switch.
    async fn populate(&self, id: &str) {
        let config = self.switch(id).await;
        self.store.session_pool.checkout(&config).await.unwrap().release().await;
        self.store.poe_unit_cache.write().await.insert(id.to_string(), poe_unit());
        self.store.record_link_trap(id, "port1", "down");
        emit_poe(&self.store, id);
        self.store.status.record_apply_success(id).await;
    }

    async fn reload(&self, switches: &[String]) {
        std::fs::write(&self.file, yaml(switches)).unwrap();
        let response = reload_config(State(self.store.clone())).await.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);
    }

    async fn metrics(&self) -> String {
        let response = super::metrics::get_metrics(State(self.store.clone())).await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn status_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.store.status.get_status(0).await.switches.into_iter().map(|s| s.id).collect();
        ids.sort();
        ids
    }

    fn has_operation(&self, id: &str) -> bool {
        self.store.poe_operations.lock().unwrap().keys().any(|(switch, _)| switch == id)
    }

    fn link_downs(&self, id: &str) -> Option<u64> {
        self.store.link_traps.lock().unwrap().get(&(id.to_string(), "1".to_string())).map(|t| t.down)
    }
}

fn poe_unit() -> crate::config::CachedPoeUnit {
    crate::config::CachedPoeUnit {
        unit: crate::models::PoeUnit {
            budget_watts: Some(100),
            consumption_watts: Some(1),
            threshold_percent: Some(80),
            status: None,
        },
    }
}

fn emit_poe(store: &ConfigStore, id: &str) {
    store.emit_event(SseEvent::PoeSet {
        switch_id: id.to_string(),
        port_id: "1".to_string(),
        action: "on".to_string(),
        stage: "done".to_string(),
        detail: None,
        status: None,
    });
}

fn both() -> [String; 2] {
    [switch_yaml("kept-sw", true), switch_yaml("gone-sw", true)]
}

fn kept_only() -> [String; 1] {
    [switch_yaml("kept-sw", true)]
}

#[tokio::test]
async fn a_removed_switch_loses_its_live_state_but_keeps_its_link_trap_counts() {
    let f = fixture().await;
    f.populate("gone-sw").await;
    f.populate("kept-sw").await;
    f.store.status.queue_pending_reload("gone-sw".to_string()).await;

    f.reload(&kept_only()).await;

    assert_eq!(f.status_ids().await, ["kept-sw"]);
    assert!(!f.has_operation("gone-sw") && f.has_operation("kept-sw"));
    assert!(!f.store.poe_unit_cache.read().await.contains_key("gone-sw"));
    assert!(f.store.poe_unit_cache.read().await.contains_key("kept-sw"));
    assert!(!f.store.status.has_pending_reload("gone-sw").await);
    assert!(f.disconnects.load(Ordering::SeqCst) >= 1, "the kept console session must be closed");
    let metrics = f.metrics().await;
    assert!(!metrics.contains("gone-sw"), "{metrics}");
    assert!(metrics.contains(r#"switch_port_link_traps_total{switch="kept-sw""#), "{metrics}");
    assert_eq!(f.link_downs("gone-sw"), Some(1));

    f.reload(&both()).await;
    f.store.record_link_trap("gone-sw", "port1", "down");

    let metrics = f.metrics().await;
    assert!(metrics.contains(r#"switch_port_link_traps_total{switch="gone-sw",port="port1",state="down"} 2"#), "{metrics}");
    f.store.cache_poe_unit("gone-sw", poe_unit()).await;
    assert!(f.store.poe_unit_cache.read().await.contains_key("gone-sw"), "a returned switch is cached again");
}

#[tokio::test]
async fn an_operation_that_outlives_its_switch_writes_nothing_back() {
    let f = fixture().await;
    // The test holds the switch's turn, so the lookup is in flight across the reload.
    let turn = f.store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
    let in_use = f.store.session_pool.checkout(&f.switch("gone-sw").await).await.unwrap();
    let store = f.store.clone();
    let lookup = tokio::spawn(async move {
        let query = MacTableQuery { source: DataSource::Auto, fresh: true, max_age_seconds: None };
        get_mac_table(State(store), Path("gone-sw".to_string()), Query(query), None).await.into_response().status()
    });
    while f.store.status.queued_count("gone-sw").await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    f.reload(&kept_only()).await;
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 0, "a session in use must not be closed under its operation");

    in_use.release().await;
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 1, "a released session of a removed switch is closed, not kept");
    turn.release().await;
    assert_eq!(lookup.await.unwrap(), axum::http::StatusCode::OK);
    emit_poe(&f.store, "gone-sw");
    f.store.status.record_apply_success("gone-sw").await;

    assert!(!f.store.mac_table_cache.read().await.contains_key("gone-sw"));
    assert!(!f.has_operation("gone-sw"));
    assert_eq!(f.status_ids().await, ["kept-sw"]);
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_switch_that_is_listed_but_invalid_keeps_what_cannot_be_read_again() {
    let f = fixture().await;
    f.populate("gone-sw").await;

    f.reload(&[switch_yaml("kept-sw", true), switch_yaml("gone-sw", false)]).await;

    assert_eq!(f.status_ids().await, ["gone-sw", "kept-sw"]);
    assert!(f.has_operation("gone-sw"));
    assert_eq!(f.link_downs("gone-sw"), Some(1));
    assert!(!f.store.poe_unit_cache.read().await.contains_key("gone-sw"));
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 1);
    assert!(!f.metrics().await.contains("gone-sw"));

    f.reload(&kept_only()).await;

    assert_eq!(f.status_ids().await, ["kept-sw"]);
    assert!(!f.has_operation("gone-sw"));
}

#[tokio::test]
async fn deleting_a_switch_removes_its_live_state() {
    let f = fixture().await;
    f.populate("gone-sw").await;

    let response = delete_switch_config(State(f.store.clone()), Path("gone-sw".to_string())).await.into_response();
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    assert_eq!(f.status_ids().await, ["kept-sw"]);
    assert!(!f.has_operation("gone-sw"));
    assert!(!f.store.poe_unit_cache.read().await.contains_key("gone-sw"));
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 1);
    assert!(!f.metrics().await.contains("gone-sw"));
    assert_eq!(f.link_downs("gone-sw"), Some(1));
}

#[tokio::test]
async fn a_deleted_switch_that_is_put_back_is_cached_again() {
    let f = fixture().await;
    let config = serde_json::to_value(f.switch("gone-sw").await).unwrap();
    let deleted = delete_switch_config(State(f.store.clone()), Path("gone-sw".to_string())).await.into_response();
    assert_eq!(deleted.status(), axum::http::StatusCode::OK);

    let request = serde_json::from_value(config).unwrap();
    let response = set_switch_config(State(f.store.clone()), Path("gone-sw".to_string()), axum::Json(request))
        .await
        .into_response();
    assert_eq!(response.status(), axum::http::StatusCode::CREATED);
    f.store.cache_poe_unit("gone-sw", poe_unit()).await;

    assert!(f.store.poe_unit_cache.read().await.contains_key("gone-sw"));
}

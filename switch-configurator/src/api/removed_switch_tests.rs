//! What a switch removed from the configuration leaves behind.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::Json;

use super::handlers::{
    apply_config, delete_switch_config, get_mac_table, get_port_status, poe_on, poe_reset, reload_config, set_switch_config,
    DataSource, MacTableQuery, PortStatusQuery,
};
use super::poe_batch::{poe_batch, PoeBatchRequest, CHUNK_PORTS};
use super::poe_power::get_poe_power;
use crate::config::{AppConfig, ConfigStore, SseEvent};
use crate::models::SwitchConfig;

/// Opens mock sessions that count their disconnects.
pub(super) struct Opener {
    pub(super) disconnects: Arc<AtomicUsize>,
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
        vendor.expect_execute_raw_commands().returning(|_| Ok(vec![]));
        Ok(Box::new(vendor))
    }
}

// The serial device does not exist, so the apply that follows a reload reaches no hardware.
fn switch_yaml(id: &str, valid: bool) -> String {
    let management_ip = if valid { "    management_ip: 192.0.2.1\n" } else { "" };
    format!(
        "  - id: {id}
    hostname: {id}
    model: Fortiswitch124F_FPOE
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
    let ticket = f.store.status.queue_ticket("gone-sw").await;
    f.store.status.add_waiting_reload(&ticket).await;

    f.reload(&kept_only()).await;

    assert_eq!(f.status_ids().await, ["kept-sw"]);
    assert!(!f.has_operation("gone-sw") && f.has_operation("kept-sw"));
    assert!(!f.store.poe_unit_cache.read().await.contains_key("gone-sw"));
    assert!(f.store.poe_unit_cache.read().await.contains_key("kept-sw"));
    assert!(!f.store.status.get_status(0).await.pending_config_reload.contains(&"gone-sw".to_string()));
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
    let turn = f.store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
    let in_use = f.store.session_pool.checkout(&f.switch("gone-sw").await).await.unwrap();

    f.reload(&kept_only()).await;
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 0, "a session in use must not be closed under its operation");

    in_use.release().await;
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 1, "a released session of a removed switch is closed, not kept");
    turn.release().await;
    f.store
        .cache_mac_table(
            "gone-sw",
            crate::config::CachedMacTable {
                entries: vec![],
                raw_output: String::new(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        )
        .await;
    emit_poe(&f.store, "gone-sw");
    f.store.status.record_apply_success("gone-sw").await;

    assert!(!f.store.mac_table_cache.read().await.contains_key("gone-sw"));
    assert!(!f.has_operation("gone-sw"));
    assert_eq!(f.status_ids().await, ["kept-sw"]);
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

const REMOVED: &str = "switch removed from config";

impl Fixture {
    /// Spawns a live mac-table lookup of `gone-sw`, which has to wait for the switch's turn.
    fn lookup(&self) -> tokio::task::JoinHandle<(u16, String)> {
        let store = self.store.clone();
        tokio::spawn(async move {
            let query = MacTableQuery { source: DataSource::Auto, fresh: true, max_age_seconds: None };
            answer(get_mac_table(State(store), Path("gone-sw".to_string()), Query(query), None).await).await
        })
    }

    async fn wait_until_queued(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.store.status.queued_count("gone-sw").await != count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the operations never queued");
    }
}

async fn answer(response: impl IntoResponse) -> (u16, String) {
    let response = response.into_response();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn finished(task: tokio::task::JoinHandle<(u16, String)>) -> (u16, String) {
    tokio::time::timeout(Duration::from_secs(5), task).await.expect("still waiting for the switch").unwrap()
}

fn assert_removed((status, body): (u16, String)) {
    assert_eq!(status, 404, "{body}");
    assert!(body.contains(REMOVED), "{body}");
}

fn batch(action: &str, ports: usize) -> Json<PoeBatchRequest> {
    Json(PoeBatchRequest { action: action.to_string(), ports: (1..=ports).map(|p| p.to_string()).collect() })
}

fn events(rx: &mut tokio::sync::broadcast::Receiver<SseEvent>) -> Vec<serde_json::Value> {
    std::iter::from_fn(|| rx.try_recv().ok()).map(|e| serde_json::to_value(e).unwrap()).collect()
}

#[tokio::test]
async fn operations_waiting_for_a_removed_switch_are_failed_at_once() {
    let f = fixture().await;
    let mut rx = f.store.events.subscribe();
    let turn = f.store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
    let id = || "gone-sw".to_string();
    let port = |p: &str| Path((id(), p.to_string()));

    let mac_table = f.lookup();
    let store = f.store.clone();
    let port_status = tokio::spawn(async move {
        let query = PortStatusQuery { source: DataSource::Console, fresh: true, max_age_seconds: None };
        answer(get_port_status(State(store), Path("gone-sw".to_string()), Query(query), None).await).await
    });
    let store = f.store.clone();
    let poe_power = tokio::spawn(async move { answer(get_poe_power(State(store), Path("gone-sw".to_string())).await).await });
    assert_eq!(apply_config(State(f.store.clone()), Path(id())).await.into_response().status(), 202);
    assert_eq!(poe_on(State(f.store.clone()), port("1")).await.into_response().status(), 202);
    assert_eq!(poe_reset(State(f.store.clone()), port("2")).await.into_response().status(), 202);
    let accepted = poe_batch(State(f.store.clone()), Path(id()), batch("off", 2)).await;
    assert_eq!(accepted.status(), 202);
    f.wait_until_queued(7).await;

    f.reload(&kept_only()).await;

    for task in [mac_table, port_status, poe_power] {
        assert_removed(finished(task).await);
    }
    f.wait_until_queued(0).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let events = events(&mut rx);
    let failed: Vec<(&str, &str)> = events
        .iter()
        .filter(|e| e["data"]["status"] == "failed" && e["data"]["detail"] == REMOVED)
        .map(|e| (e["event"].as_str().unwrap(), e["data"]["port_id"].as_str().unwrap()))
        .collect();
    for expected in [("poe-set", "1"), ("poe-reset", "2"), ("poe-set", "2")] {
        assert!(failed.contains(&expected), "{expected:?} missing in {events:?}");
    }
    assert_eq!(failed.len(), 4, "{events:?}");
    let summary = events.iter().find(|e| e["event"] == "poe-batch").expect("a batch summary");
    assert_eq!(summary["data"]["failed"].as_array().unwrap().len(), 2);

    let errors: Vec<String> = f
        .store
        .status
        .get_status(0)
        .await
        .recent_errors
        .into_iter()
        .filter(|e| e.message.contains(REMOVED))
        .map(|e| e.operation)
        .collect();
    for operation in ["apply_config", "poe_on", "poe_reset", "poe_off"] {
        assert!(errors.iter().any(|o| o == operation), "{operation} missing in {errors:?}");
    }
    assert_eq!(f.disconnects.load(Ordering::SeqCst), 0, "nothing may have opened a session");
    turn.release().await;
}

#[tokio::test]
async fn an_invalid_switch_keeps_its_waiting_operations_until_it_is_removed() {
    let f = fixture().await;
    let invalid = [switch_yaml("kept-sw", true), switch_yaml("gone-sw", false)];
    let turn = f.store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
    let waiting = f.lookup();
    f.wait_until_queued(1).await;

    f.reload(&invalid).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "a listed switch is not removed");
    turn.release().await;
    assert_eq!(finished(waiting).await.0, 200);

    f.reload(&both()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let turn = f.store.status.acquire_configuring_queued("gone-sw".to_string(), Duration::from_secs(30)).await.unwrap();
    let waiting = f.lookup();
    f.wait_until_queued(1).await;
    f.reload(&invalid).await;
    f.reload(&kept_only()).await;
    assert_removed(finished(waiting).await);
    turn.release().await;
}

#[tokio::test]
async fn re_adding_a_switch_does_not_revive_old_waiters_and_new_requests_work() {
    let f = fixture().await;
    let turn = f.store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
    let old = f.lookup();
    f.wait_until_queued(1).await;

    f.reload(&kept_only()).await;
    f.reload(&both()).await;

    assert_removed(finished(old).await);
    // The second reload's apply is in line first; its serial retries take a while.
    f.wait_until_queued(1).await;
    let new = f.lookup();
    f.wait_until_queued(2).await;
    assert!(!new.is_finished(), "the running operation still has the turn");
    turn.release().await;
    let new = tokio::time::timeout(Duration::from_secs(60), new).await.expect("still waiting for the switch");
    assert_eq!(new.unwrap().0, 200);
}

#[tokio::test]
async fn deleting_a_switch_fails_its_waiting_operations() {
    let f = fixture().await;
    let turn = f.store.status.try_acquire_configuring("gone-sw".to_string()).await.unwrap();
    let waiting = f.lookup();
    f.wait_until_queued(1).await;

    let deleted = delete_switch_config(State(f.store.clone()), Path("gone-sw".to_string())).await.into_response();
    assert_eq!(deleted.status(), 200);

    assert_removed(finished(waiting).await);
    assert!(f.store.status.is_currently_configuring("gone-sw").await, "the running operation is not touched");
    turn.release().await;
}

#[tokio::test]
async fn a_batch_finishes_its_running_chunk_and_fails_the_rest_even_if_the_switch_returns() {
    let f = fixture().await;
    let mut rx = f.store.events.subscribe();
    let accepted = poe_batch(State(f.store.clone()), Path("gone-sw".to_string()), batch("reset", CHUNK_PORTS + 1)).await;
    assert_eq!(accepted.status(), 202);
    // The first chunk has started once it holds the turn; a reset keeps it for seconds.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !f.store.status.is_currently_configuring("gone-sw").await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    f.reload(&kept_only()).await;
    f.reload(&both()).await;

    let summary = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let event = serde_json::to_value(rx.recv().await.unwrap()).unwrap();
            if event["event"] == "poe-batch" {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(summary["data"]["completed"].as_array().unwrap().len(), CHUNK_PORTS, "{summary}");
    let failed = summary["data"]["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{summary}");
    assert_eq!(failed[0]["detail"], REMOVED);
}

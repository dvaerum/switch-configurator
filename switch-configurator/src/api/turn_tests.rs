//! `GET /switches/{id}/config` and `POST /config/reload` wait for the switch's turn.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use super::handlers::{get_config, preview_diff, reload_config, reload_switch_config, PreviewDiffRequest};
use crate::config::{AppConfig, ConfigStore};

/// `GET /config` opens its own session, so an unreachable switch is enough.
fn serial_switch(id: &str) -> String {
    format!(
        "  - id: {id}
    hostname: {id}
    model: Aruba2540_24G
    management_ip: 192.0.2.1
    credentials:
      connection_type: serial
      username: admin
      serial_device: /dev/nonexistent-turn-test
      baud_rate: 9600
    vlans: []
    ports: []
"
    )
}

fn ssh_switch(id: &str, port: u16) -> String {
    format!(
        "  - id: {id}
    hostname: {id}
    model: Aruba2540_24G
    management_ip: 127.0.0.1
    credentials:
      username: admin
      password: example
      port: {port}
    vlans: []
    ports: []
"
    )
}

struct Fixture {
    store: ConfigStore,
    file: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(switch: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        std::fs::write(&file, format!("switches:\n{switch}")).unwrap();
        let (config, _) = AppConfig::load(&file).unwrap();
        let store = ConfigStore::new(config.clone(), 0);
        store.status.initialize_switches(&config.switches).await;
        store
            .status
            .set_config_metadata(crate::status::ConfigMetadata {
                config_file: file.clone(),
                config_folders: vec![],
                last_loaded: chrono::Utc::now(),
                switches_count: 1,
            })
            .await;
        Self { store, file, _dir: dir }
    }

    async fn hold(&self) -> crate::status::ConfiguringGuard {
        self.store.status.try_acquire_configuring("sw".to_string()).await.unwrap()
    }

    async fn is_free(&self) -> bool {
        self.store.status.try_acquire_configuring("sw".to_string()).await.is_some()
    }

    fn get_config(&self) -> tokio::task::JoinHandle<Response> {
        let store = self.store.clone();
        tokio::spawn(async move { get_config(State(store), Path("sw".to_string())).await.into_response() })
    }

    async fn reload(&self) -> Value {
        let response = reload_config(State(self.store.clone())).await.into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        body(response).await
    }

    async fn apply_count(&self) -> u64 {
        self.store.status.get_status(0).await.switches[0].apply_count
    }

    async fn settled(&self) {
        until(async || {
            let status = self.store.status.get_status(0).await;
            status.pending_config_reload.is_empty() && status.currently_configuring.is_empty()
        })
        .await;
    }
}

async fn body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn until(mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out");
}

async fn queued(store: &ConfigStore) {
    until(async || store.status.queued_count("sw").await == 1).await;
}

#[tokio::test]
async fn get_config_waits_its_turn_and_then_closes_the_session_kept_meanwhile() {
    let mut f = Fixture::new(&serial_switch("sw")).await;
    let disconnects = Arc::new(AtomicUsize::new(0));
    f.store.session_pool = crate::session_pool::SessionPool::new(
        Arc::new(super::removed_switch_tests::Opener { disconnects: disconnects.clone() }),
        Duration::from_secs(30),
    );
    let held = f.hold().await;
    let request = f.get_config();
    queued(&f.store).await;

    // Whoever holds the turn leaves a console session behind.
    let config = f.store.config.read().await.switches[0].clone();
    f.store.session_pool.checkout(&config).await.unwrap().release().await;
    assert_eq!(disconnects.load(Ordering::SeqCst), 0);
    held.release().await;

    let response = request.await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR, "the switch is unreachable");
    assert_eq!(disconnects.load(Ordering::SeqCst), 1);
    until(async || f.is_free().await).await;
}

#[tokio::test]
async fn get_config_holds_the_turn_while_its_session_is_open() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let f = Fixture::new(&ssh_switch("sw", listener.local_addr().unwrap().port())).await;
    let request = f.get_config();
    let (connection, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await.unwrap().unwrap();
    assert!(!f.is_free().await);
    let drain = tokio::spawn(async move { while listener.accept().await.is_ok() {} });
    drop(connection);
    request.await.unwrap();
    drain.abort();
    until(async || f.is_free().await).await;
}

#[tokio::test(start_paused = true)]
async fn get_config_gives_up_like_the_lookups_when_its_turn_never_comes() {
    let f = Fixture::new(&serial_switch("sw")).await;
    let _held = f.hold().await;
    let response = f.get_config().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()["retry-after"], "30");
    assert!(body(response).await["error"].as_str().unwrap().contains("stayed busy for 90s"));
}

#[tokio::test]
async fn get_config_of_a_switch_removed_while_waiting_is_not_found() {
    let f = Fixture::new(&serial_switch("sw")).await;
    let _held = f.hold().await;
    let request = f.get_config();
    queued(&f.store).await;
    f.store.config.write().await.switches.clear();
    f.store.forget_removed_switches().await;

    let response = request.await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(response).await["error"], "switch removed from config");
}

#[tokio::test]
async fn reloads_of_a_busy_switch_end_in_one_apply_of_the_latest_config() {
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let f = Fixture::new(&ssh_switch("sw", first.local_addr().unwrap().port())).await;
    let held = f.hold().await;

    let one = f.reload().await;
    let latest = ssh_switch("sw", second.local_addr().unwrap().port());
    std::fs::write(&f.file, format!("switches:\n{latest}")).unwrap();
    let two = f.reload().await;
    for response in [one, two] {
        assert_eq!(response["switches_configuring"], json!(["sw"]));
        assert_eq!(response["switches_skipped"], json!([]));
    }
    assert_eq!(f.store.status.get_status(0).await.pending_config_reload, ["sw"]);

    // Hangs up on whoever connects.
    let accept = tokio::spawn(async move { while second.accept().await.is_ok() {} });
    held.release().await;
    f.settled().await;
    accept.abort();
    assert_eq!(f.apply_count().await, 1);
    assert!(tokio::time::timeout(Duration::from_millis(200), first.accept()).await.is_err(), "the old config was applied");
    let last_result = f.store.status.get_status(0).await.switches[0].last_result.clone().unwrap();
    assert!(last_result.starts_with("failed: Failed to connect: "), "{last_result}");
    assert!(!f.store.status.get_status(0).await.recent_errors.is_empty());
}

#[tokio::test]
async fn a_reload_shares_the_apply_the_file_watcher_has_waiting() {
    let f = Fixture::new(&serial_switch("sw")).await;
    let held = f.hold().await;
    let watcher = crate::watcher::apply_all_configurations(&f.store).await;
    f.reload().await;
    held.release().await;
    for apply in watcher {
        apply.await.unwrap();
    }
    f.settled().await;
    assert_eq!(f.apply_count().await, 1);
}

/// Opens mock sessions, recording each open (and whether the turn was held) and disconnect.
#[derive(Clone)]
struct MockSwitch {
    status: crate::status::StatusTracker,
    readable: bool,
    opens_with_turn: Arc<std::sync::Mutex<Vec<bool>>>,
    disconnects: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl crate::session_pool::SessionOpener for MockSwitch {
    async fn open(
        &self,
        _config: &crate::models::SwitchConfig,
    ) -> Result<Box<dyn crate::vendors::SwitchVendor>, crate::vendors::traits::VendorError> {
        let held = self.status.is_currently_configuring("sw").await;
        self.opens_with_turn.lock().unwrap().push(held);
        let mut vendor = crate::vendors::tests::MockVendor::new();
        let readable = self.readable;
        vendor.expect_parse_current_state().returning(move || {
            if readable {
                Ok(Default::default())
            } else {
                Err(crate::vendors::traits::VendorError::CommandError("example".to_string()))
            }
        });
        vendor.expect_supports_session_reuse().returning(|| true);
        let disconnects = self.disconnects.clone();
        vendor.expect_disconnect().returning(move || {
            disconnects.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        Ok(Box::new(vendor))
    }
}

impl Fixture {
    /// A store whose switch `sw` answers through `MockSwitch`.
    async fn mocked(readable: bool) -> (Self, MockSwitch) {
        let mut f = Self::new(&serial_switch("sw")).await;
        let mock = MockSwitch {
            status: f.store.status.clone(),
            readable,
            opens_with_turn: Default::default(),
            disconnects: Default::default(),
        };
        f.store.session_pool = crate::session_pool::SessionPool::new(Arc::new(mock.clone()), Duration::from_secs(30));
        (f, mock)
    }

    fn preview(&self, current_state: Option<crate::models::SwitchState>) -> tokio::task::JoinHandle<Response> {
        let store = self.store.clone();
        tokio::spawn(async move {
            let request = axum::Json(PreviewDiffRequest { current_state });
            preview_diff(State(store), Path("sw".to_string()), request)
                .await
                .map(IntoResponse::into_response)
                .unwrap_or_else(IntoResponse::into_response)
        })
    }
}

#[tokio::test]
async fn preview_waits_its_turn_and_closes_the_kept_session_and_its_own() {
    let (f, mock) = Fixture::mocked(true).await;
    let held = f.hold().await;
    let request = f.preview(None);
    queued(&f.store).await;
    let config = f.store.config.read().await.switches[0].clone();
    f.store.session_pool.checkout(&config).await.unwrap().release().await;
    held.release().await;

    assert_eq!(request.await.unwrap().status(), StatusCode::OK);
    assert_eq!(mock.opens_with_turn.lock().unwrap().last(), Some(&true));
    assert_eq!(mock.disconnects.load(Ordering::SeqCst), 2);
    until(async || f.is_free().await).await;
}

#[tokio::test]
async fn preview_disconnects_when_the_state_cannot_be_read() {
    let (f, mock) = Fixture::mocked(false).await;
    let response = f.preview(None).await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body(response).await["error"].as_str().unwrap().starts_with("Failed to parse state"));
    assert_eq!(mock.disconnects.load(Ordering::SeqCst), 1);
    until(async || f.is_free().await).await;
}

#[tokio::test(start_paused = true)]
async fn preview_gives_up_like_get_config_when_its_turn_never_comes() {
    let (f, mock) = Fixture::mocked(true).await;
    let _held = f.hold().await;
    let response = f.preview(None).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()["retry-after"], "30");
    assert!(mock.opens_with_turn.lock().unwrap().is_empty());
}

#[tokio::test]
async fn preview_of_a_switch_removed_while_waiting_is_not_found() {
    let (f, mock) = Fixture::mocked(true).await;
    let _held = f.hold().await;
    let request = f.preview(None);
    queued(&f.store).await;
    f.store.config.write().await.switches.clear();
    f.store.forget_removed_switches().await;

    let response = request.await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(response).await["error"], "switch removed from config");
    assert!(mock.opens_with_turn.lock().unwrap().is_empty());
}

#[tokio::test]
async fn preview_with_a_current_state_does_not_wait_or_open_anything() {
    let (f, mock) = Fixture::mocked(true).await;
    let _held = f.hold().await;
    let response = tokio::time::timeout(Duration::from_secs(5), f.preview(Some(Default::default()))).await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(mock.opens_with_turn.lock().unwrap().is_empty());
}

impl Fixture {
    async fn reload_one(&self) -> (StatusCode, Value) {
        let response = reload_switch_config(State(self.store.clone()), Path("sw".to_string())).await.into_response();
        (response.status(), body(response).await)
    }

    fn write(&self, switches: &str) {
        std::fs::write(&self.file, format!("switches:{}{switches}", if switches.is_empty() { " []" } else { "\n" })).unwrap();
    }

    async fn configured(&self) -> usize {
        self.store.config.read().await.switches.len()
    }

    async fn pending(&self) -> Vec<String> {
        self.store.status.get_status(0).await.pending_config_reload
    }
}

#[tokio::test]
async fn single_reloads_of_a_busy_switch_share_one_apply_of_the_latest_config() {
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let f = Fixture::new(&ssh_switch("sw", first.local_addr().unwrap().port())).await;
    let held = f.hold().await;

    let (status, response) = f.reload_one().await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    f.write(&ssh_switch("sw", second.local_addr().unwrap().port()));
    assert_eq!(f.reload_one().await.0, StatusCode::ACCEPTED);
    f.reload().await;
    assert_eq!(f.pending().await, ["sw"]);

    let accept = tokio::spawn(async move { while second.accept().await.is_ok() {} });
    held.release().await;
    f.settled().await;
    accept.abort();
    assert_eq!(f.apply_count().await, 1);
    assert!(tokio::time::timeout(Duration::from_millis(200), first.accept()).await.is_err(), "the old config was applied");
}

impl Fixture {
    /// The switches the running configuration has, as the API shows them.
    async fn running(&self) -> Value {
        serde_json::to_value(&self.store.config.read().await.switches).unwrap()
    }

    async fn failed_validation(&self) -> Vec<String> {
        self.store.validation_failures.read().await.iter().map(|f| f.switch_id.clone()).collect()
    }
}

fn invalid(id: &str) -> String {
    serial_switch(id).replace("    management_ip: 192.0.2.1\n", "")
}

/// A refused single reload changes nothing; an apply already waiting still runs.
async fn refused_reload_leaves_the_switch_alone(files: &str, error: &str, failed: &[&str]) {
    let f = Fixture::new(&serial_switch("sw")).await;
    let held = f.hold().await;
    f.reload_one().await;
    let before = f.running().await;

    f.write(files);
    let (status, response) = f.reload_one().await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    assert!(response["error"].as_str().unwrap().contains(error), "{response}");
    assert_eq!(f.running().await, before);
    assert_eq!(f.pending().await, ["sw"]);
    assert_eq!(f.store.status.get_status(0).await.switches.len(), 1);
    assert_eq!(f.failed_validation().await, failed);

    held.release().await;
    f.settled().await;
    assert_eq!(f.apply_count().await, 1);

    f.write(&serial_switch("sw"));
    assert_eq!(f.reload_one().await.0, StatusCode::ACCEPTED);
    assert!(f.failed_validation().await.is_empty());
    f.settled().await;
    // A successful reload restarts the switch's counters.
    assert_eq!(f.apply_count().await, 1);
}

#[tokio::test]
async fn a_single_reload_of_a_switch_gone_from_the_files_changes_nothing() {
    refused_reload_leaves_the_switch_alone("", "not found", &[]).await;
}

#[tokio::test]
async fn a_single_reload_of_a_switch_that_fails_validation_changes_nothing_but_reports_it() {
    refused_reload_leaves_the_switch_alone(&invalid("sw"), "failed validation", &["sw"]).await;
}

#[tokio::test]
async fn a_single_reload_drops_the_failure_of_a_switch_that_left_the_files() {
    let f = Fixture::new(&serial_switch("sw")).await;
    f.write(&invalid("sw"));
    f.reload_one().await;
    f.write("");
    f.reload_one().await;
    assert!(f.failed_validation().await.is_empty());
    assert_eq!(f.configured().await, 1);
}

#[tokio::test]
async fn a_single_reload_leaves_the_other_switches_failures_alone() {
    let f = Fixture::new(&serial_switch("sw")).await;
    f.write(&(serial_switch("sw") + &invalid("other")));
    f.reload().await;
    f.settled().await;
    assert_eq!(f.failed_validation().await, ["other"]);

    // `other` is fixed on disk, but only `sw` is reloaded.
    f.write(&(serial_switch("sw") + &serial_switch("other")));
    assert_eq!(f.reload_one().await.0, StatusCode::ACCEPTED);
    assert_eq!(f.failed_validation().await, ["other"]);
    f.settled().await;
}

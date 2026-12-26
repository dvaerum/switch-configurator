//! `GET /switches/{id}/config` and `POST /config/reload` wait for the switch's turn.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use super::handlers::{get_config, reload_config};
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

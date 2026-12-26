use super::handlers::*;
use crate::config::{AppConfig, ConfigStore, Settings, SseEvent};
use crate::models::{
    ConnectionType, Credentials, Port, PortMode, SpeedDuplex, SwitchConfig, SwitchModel, Vlan,
    VlanIpConfig,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::IntoResponse,
};
use serde_json::Value;
use tower::ServiceExt; // for `oneshot` method

/// Unreachable test switches must fail fast instead of waiting out the
/// default 30s x 3 attempts of a real connection.
fn test_settings() -> Settings {
    Settings {
        ssh_timeout_secs: 1,
        max_retries: 1,
        ..Settings::default()
    }
}

async fn create_test_config_store_async() -> ConfigStore {
    let switch1 = SwitchConfig {
        id: "test-sw-01".to_string(),
        hostname: Some("test-switch-1".to_string()),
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
                name: "vlan10".to_string(),
                description: None,
                ip_config: VlanIpConfig::None,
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
        port_mirrors: vec![],
        snmp: None,
        validation: None,
        settings: test_settings(),
        vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
    };

    let switch2 = SwitchConfig {
        id: "test-sw-02".to_string(),
        hostname: Some("test-switch-2".to_string()),
        model: Some(SwitchModel::CiscoCatalyst9300_24P_UPOE),
        management_ip: Some("192.168.1.2".to_string()),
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
                id: 20,
                name: "vlan20".to_string(),
                description: None,
                ip_config: VlanIpConfig::Dhcp,
            },
        ],
        ports: vec![],
        port_mirrors: vec![],
        snmp: None,
        validation: None,
        settings: test_settings(),
        vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,

    };

    let app_config = AppConfig {
        switches: vec![switch1.clone(), switch2.clone()],
    };

    let store = ConfigStore::new(app_config, 4002);

    // Initialize the status tracker with the switches
    store.status.initialize_switches(&vec![switch1, switch2]).await;

    store
}

fn create_test_config_store() -> ConfigStore {
    // Synchronous version for tests that don't need status tracking
    let switch1 = SwitchConfig {
        id: "test-sw-01".to_string(),
        hostname: Some("test-switch-1".to_string()),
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
                name: "vlan10".to_string(),
                description: None,
                ip_config: VlanIpConfig::None,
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
        port_mirrors: vec![],
        snmp: None,
        validation: None,
        settings: test_settings(),
        vendor_specific: std::collections::HashMap::new(),
        management_vlan: None,

    };

    let switch2 = SwitchConfig {
        id: "test-sw-02".to_string(),
        hostname: Some("test-switch-2".to_string()),
        model: Some(SwitchModel::CiscoCatalyst9300_24P_UPOE),
        management_ip: Some("192.168.1.2".to_string()),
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
                id: 20,
                name: "vlan20".to_string(),
                description: None,
                ip_config: VlanIpConfig::Dhcp,
            },
        ],
        ports: vec![],
        port_mirrors: vec![],
        snmp: None,
        validation: None,
        settings: test_settings(),
        vendor_specific: std::collections::HashMap::new(),
        management_vlan: None,

    };

    let switch3 = SwitchConfig {
        id: "test-sw-03".to_string(),
        hostname: Some("test-switch-3".to_string()),
        model: Some(SwitchModel::Aruba2540_24G),
        management_ip: Some("192.168.1.3".to_string()),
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
        vlans: vec![],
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
                speed_duplex: SpeedDuplex::Auto,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            },
        ],
        port_mirrors: vec![],
        snmp: None,
        validation: None,
        settings: test_settings(),
        vendor_specific: std::collections::HashMap::new(),
        management_vlan: None,
    };

    let app_config = AppConfig {
        switches: vec![switch1, switch2, switch3],
    };

    ConfigStore::new(app_config, 4002)
}

#[tokio::test]
async fn test_health_endpoint() {
    let response = health().await.into_response();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(json["status"], "ok");
    assert_eq!(json["service"], "switch-configurator");
}

#[tokio::test]
async fn test_list_switches() {
    let store = create_test_config_store();
    let response = list_switches(axum::extract::State(store))
        .await
        .into_response();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(json["count"], 3);
    assert!(json["switches"].is_array());

    let switches = json["switches"].as_array().unwrap();
    assert_eq!(switches.len(), 3);

    // Check first switch - verify both id and hostname are present
    assert_eq!(switches[0]["id"], "test-sw-01");
    assert_eq!(switches[0]["hostname"], "test-switch-1");
    assert_eq!(switches[0]["management_ip"], "192.168.1.1");
    assert_eq!(switches[0]["vlans"], 1);
    assert_eq!(switches[0]["ports"], 1);

    // Check second switch - verify both id and hostname are present
    assert_eq!(switches[1]["id"], "test-sw-02");
    assert_eq!(switches[1]["hostname"], "test-switch-2");
    assert_eq!(switches[1]["management_ip"], "192.168.1.2");
    assert_eq!(switches[1]["vlans"], 1);
    assert_eq!(switches[1]["ports"], 0);
}

#[tokio::test]
async fn test_get_switch_config_not_found() {
    let store = create_test_config_store();
    let response = get_config(
        axum::extract::State(store),
        axum::extract::Path("nonexistent-switch".to_string()),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Verify error message specifically references "id" (not "hostname")
    let error_msg = json["error"].as_str().unwrap();
    assert!(error_msg.contains("not found"));
    assert!(error_msg.contains("id"));
    assert!(error_msg.contains("nonexistent-switch"));
}

#[tokio::test]
async fn test_get_config_by_valid_id_not_found() {
    // Test that we can lookup by valid ID (will fail to connect but that's expected)
    let store = create_test_config_store();
    let response = get_config(
        axum::extract::State(store),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    // Will return 500 because we can't actually connect to the switch
    // This is expected - we're just verifying the ID lookup works
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn test_apply_config_not_found() {
    let store = create_test_config_store();
    let response = apply_config(
        axum::extract::State(store),
        axum::extract::Path("nonexistent-id".to_string()),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Verify error message specifically references "id" (not "hostname")
    let error_msg = json["error"].as_str().unwrap();
    assert!(error_msg.contains("not found"));
    assert!(error_msg.contains("id"));
    assert!(error_msg.contains("nonexistent-id"));
}

#[tokio::test]
async fn test_apply_config_by_valid_id() {
    // Test that apply_config can lookup by valid ID
    let store = create_test_config_store();
    let response = apply_config(
        axum::extract::State(store),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    // Returns 202 Accepted because apply is always async
    // The actual connection happens in background task
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn test_apply_config_by_hostname_fails() {
    // BREAKING CHANGE TEST: Verify that using hostname (instead of ID) fails
    let store = create_test_config_store();
    let response = apply_config(
        axum::extract::State(store),
        axum::extract::Path("test-switch-1".to_string()), // This is a hostname, not an ID
    )
    .await
    .into_response();

    // Should return 404 because hostname is not the same as ID
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Verify error message references the hostname we passed
    let error_msg = json["error"].as_str().unwrap();
    assert!(error_msg.contains("test-switch-1"));
    assert!(error_msg.contains("not found"));
}

#[tokio::test]
async fn test_apply_config_returns_202_with_correct_response() {
    // Test that apply returns 202 Accepted with correct JSON structure
    let store = create_test_config_store();
    let response = apply_config(
        axum::extract::State(store),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Verify response structure
    assert_eq!(json["status"], "accepted");
    assert_eq!(json["switch_id"], "test-sw-01");
    assert!(json["message"].as_str().unwrap().contains("test-sw-01"));
    assert_eq!(json["poll_url"], "/api/status");
    assert!(json["hint"].as_str().is_some());
}

#[tokio::test]
async fn test_apply_config_while_busy_is_accepted_and_queued() {
    // An apply that arrives while the switch is busy is queued behind the
    // current operation (202), not rejected with 409.
    let store = create_test_config_store();
    let holder = store.status.try_acquire_configuring("test-sw-01".to_string()).await.unwrap();

    let response = apply_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    for _ in 0..50 {
        if store.status.queued_count("test-sw-01").await == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(store.status.queued_count("test-sw-01").await, 1);
    let status = store.status.get_status(4002).await;
    assert_eq!(status.queued_operations.get("test-sw-01"), Some(&1));
    drop(holder);
}

#[tokio::test]
async fn test_apply_config_no_conflict_different_switch() {
    // Test that applying to a different switch doesn't conflict
    let store = create_test_config_store();

    // Simulate that switch-01 is being configured
    store.status.set_currently_configuring("test-sw-01".to_string()).await;

    // Apply to switch-02 should succeed (return 202, not 409)
    let response = apply_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-02".to_string()),
    )
    .await
    .into_response();

    // Should be 202 Accepted, not 409 Conflict
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn test_get_config_conflict_when_apply_in_progress() {
    // Test that get_config returns 409 when apply is in progress for the same switch
    let store = create_test_config_store();

    // Simulate that the switch is being configured
    store.status.set_currently_configuring("test-sw-01".to_string()).await;

    let response = get_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::CONFLICT);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["error"].as_str().unwrap().contains("currently being configured"));
    assert_eq!(json["switch_id"], "test-sw-01");
}

#[tokio::test]
async fn test_get_config_no_conflict_different_switch() {
    // Test that get_config for a different switch doesn't conflict
    let store = create_test_config_store();

    // Simulate that switch-01 is being configured
    store.status.set_currently_configuring("test-sw-01".to_string()).await;

    // Get config for switch-02 should not return 409
    // (will return 500 because we can't connect, but that's expected)
    let response = get_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-02".to_string()),
    )
    .await
    .into_response();

    // Should NOT be 409 Conflict (will be 500 due to connection failure, which is fine)
    assert_ne!(response.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn test_apply_config_with_pending_reload_is_accepted() {
    // A pending file-watcher reload no longer blocks an apply: it queues.
    let store = create_test_config_store();
    store.status.queue_pending_reload("test-sw-01".to_string()).await;

    let response = apply_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn test_get_config_conflict_pending_reload() {
    // Test that get_config returns 409 when switch has a pending config reload queued
    let store = create_test_config_store();

    // Queue a pending reload for this switch
    store.status.queue_pending_reload("test-sw-01".to_string()).await;

    let response = get_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::CONFLICT);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["error"].as_str().unwrap().contains("pending config reload"));
    assert_eq!(json["switch_id"], "test-sw-01");
}

#[tokio::test]
async fn test_reload_config_no_config_paths() {
    // Test that reload_config returns 500 when config paths are not set
    let store = create_test_config_store();
    // Note: store doesn't have config_metadata set, so get_config_paths() returns None

    let response = reload_config(axum::extract::State(store))
        .await
        .into_response();

    // Should return 500 because config paths are not available
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["error"].as_str().unwrap().contains("Configuration metadata not available"));
}

#[tokio::test]
async fn test_reload_switch_config_no_config_paths() {
    // Test that reload_switch_config returns 500 when config paths are not set
    let store = create_test_config_store();
    // Note: store doesn't have config_metadata set, so get_config_paths() returns None

    let response = reload_switch_config(
        axum::extract::State(store),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["error"]
        .as_str()
        .unwrap()
        .contains("Configuration metadata not available"));
}

#[tokio::test]
async fn test_reload_switch_config_conflict_when_busy() {
    // Test that reload_switch_config returns 409 when switch is currently being configured
    use std::path::PathBuf;
    use crate::status::ConfigMetadata;
    use chrono::Utc;

    let store = create_test_config_store();

    // Set config metadata so the endpoint doesn't fail early
    store.status.set_config_metadata(ConfigMetadata {
        config_file: PathBuf::from("/nonexistent/config.yaml"),
        config_folders: vec![],
        last_loaded: Utc::now(),
        switches_count: 2,
    }).await;

    // Mark switch as being configured
    store.status.set_currently_configuring("test-sw-01".to_string()).await;

    let response = reload_switch_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    // Should return 409 CONFLICT before trying to reload YAML
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["error"]
        .as_str()
        .unwrap()
        .contains("is already being configured"));
    assert_eq!(json["switch_id"], "test-sw-01");

    // Clean up
    store.status.clear_currently_configuring("test-sw-01").await;
}

#[tokio::test]
async fn test_reload_switch_config_conflict_pending_reload() {
    // Test that reload_switch_config returns 409 when switch has pending reload
    use std::path::PathBuf;
    use crate::status::ConfigMetadata;
    use chrono::Utc;

    let store = create_test_config_store();

    // Set config metadata
    store.status.set_config_metadata(ConfigMetadata {
        config_file: PathBuf::from("/nonexistent/config.yaml"),
        config_folders: vec![],
        last_loaded: Utc::now(),
        switches_count: 2,
    }).await;

    // Queue pending reload for the switch
    store.status.queue_pending_reload("test-sw-01".to_string()).await;

    let response = reload_switch_config(
        axum::extract::State(store.clone()),
        axum::extract::Path("test-sw-01".to_string()),
    )
    .await
    .into_response();

    // Should return 409 CONFLICT before trying to reload YAML
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    assert!(json["error"]
        .as_str()
        .unwrap()
        .contains("has a pending config reload queued"));
    assert_eq!(json["switch_id"], "test-sw-01");
}

#[tokio::test]
async fn test_status_endpoint() {
    let store = create_test_config_store_async().await;
    let response = status(axum::extract::State(store))
        .await
        .into_response();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // Verify top-level fields
    assert_eq!(json["service"], "switch-configurator");
    assert!(json["version"].is_string());
    assert!(json["status"].is_string());
    assert!(json["uptime_seconds"].is_number());

    // Verify currently_configuring field exists and is empty array (no config in progress)
    assert!(json.get("currently_configuring").is_some());
    assert!(json["currently_configuring"].is_array());
    assert_eq!(json["currently_configuring"].as_array().unwrap().len(), 0);

    // Verify pending_config_reload field exists and is empty array (no pending reloads)
    assert!(json.get("pending_config_reload").is_some());
    assert!(json["pending_config_reload"].is_array());
    assert_eq!(json["pending_config_reload"].as_array().unwrap().len(), 0);

    // Verify configuration section
    assert!(json["configuration"].is_object());
    assert!(json["configuration"]["loaded"].is_boolean());
    assert!(json["configuration"]["switches_count"].is_number());

    // Verify API section
    assert!(json["api"].is_object());
    assert_eq!(json["api"]["port"], 4002);
    assert!(json["api"]["endpoints"].is_array());

    // Verify endpoints list uses :id (not :hostname)
    let endpoints = json["api"]["endpoints"].as_array().unwrap();
    let apply_endpoint = endpoints.iter()
        .find(|e| e.as_str().unwrap().contains("/switches/"))
        .unwrap()
        .as_str()
        .unwrap();
    assert!(apply_endpoint.contains(":id"), "Endpoint should use :id not :hostname");
    assert!(!apply_endpoint.contains(":hostname"), "Endpoint should not use :hostname");

    // Verify switches array exists and contains all switches
    assert!(json["switches"].is_array());
    let switches = json["switches"].as_array().unwrap();
    assert_eq!(switches.len(), 2, "Should have 2 switches");

    // Verify each switch has required status fields
    for switch in switches {
        assert!(switch["id"].is_string());
        assert!(switch["hostname"].is_string());
        assert!(switch["model"].is_string());
        assert!(switch["management_ip"].is_string());
        assert!(switch["connection_type"].is_string());
        assert!(switch["apply_count"].is_number());
        assert!(switch["success_count"].is_number());
        assert!(switch["failure_count"].is_number());
        // last_applied and last_result can be null initially
    }

    // Verify specific switch IDs are present
    let switch_ids: Vec<&str> = switches.iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(switch_ids.contains(&"test-sw-01"));
    assert!(switch_ids.contains(&"test-sw-02"));

    // Verify recent_errors array exists
    assert!(json["recent_errors"].is_array());

    // Verify runtime section
    assert!(json["runtime"].is_object());
    assert_eq!(json["runtime"]["mode"], "service");
}

#[tokio::test]
async fn test_status_endpoint_switch_details() {
    // Test that status includes detailed information for each switch
    let store = create_test_config_store_async().await;
    let response = status(axum::extract::State(store))
        .await
        .into_response();

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    let switches = json["switches"].as_array().unwrap();

    // Find test-sw-01 and verify its details
    let sw1 = switches.iter()
        .find(|s| s["id"] == "test-sw-01")
        .expect("Should find test-sw-01");

    assert_eq!(sw1["hostname"], "test-switch-1");
    assert_eq!(sw1["management_ip"], "192.168.1.1");
    assert_eq!(sw1["model"], "Aruba2930F");
    assert_eq!(sw1["connection_type"], "Ssh");

    // Find test-sw-02 and verify its details
    let sw2 = switches.iter()
        .find(|s| s["id"] == "test-sw-02")
        .expect("Should find test-sw-02");

    assert_eq!(sw2["hostname"], "test-switch-2");
    assert_eq!(sw2["management_ip"], "192.168.1.2");
    assert_eq!(sw2["model"], "CiscoCatalyst9300_24P_UPOE");
    assert_eq!(sw2["connection_type"], "Ssh");
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::api;

    #[tokio::test]
    async fn test_api_routes_health() {
        let store = create_test_config_store();

        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_api_routes_list_switches() {
        let store = create_test_config_store();

        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/switches")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(json["count"], 3);
    }

    #[tokio::test]
    async fn test_api_routes_get_config_by_id() {
        // Test that the route /switches/:id/config works with ID parameter
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/switches/test-sw-01/config")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Will return 500 because we can't connect, but route resolved correctly
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn test_api_routes_get_config_by_id_not_found() {
        // Test that the route /switches/:id/config returns 404 for invalid ID
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/switches/nonexistent-id/config")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Verify error message references "id"
        let error_msg = json["error"].as_str().unwrap();
        assert!(error_msg.contains("id"));
        assert!(error_msg.contains("nonexistent-id"));
    }

    #[tokio::test]
    async fn test_api_routes_apply_config_by_id() {
        // Test that the route /switches/{id}/apply works with ID parameter
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-02/apply")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Returns 202 Accepted because apply is always async
        // Actual connection happens in background task
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_api_routes_apply_config_by_id_not_found() {
        // Test that the route /switches/:id/apply returns 404 for invalid ID
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .method("POST")
            .uri("/switches/invalid-id/apply")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Verify error message references "id"
        let error_msg = json["error"].as_str().unwrap();
        assert!(error_msg.contains("id"));
        assert!(error_msg.contains("invalid-id"));
    }

    #[tokio::test]
    async fn test_api_routes_apply_config_by_hostname_fails() {
        // BREAKING CHANGE TEST: Verify that using hostname fails with full routing
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-switch-1/apply") // hostname, not ID
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should return 404 because hostname != ID
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_api_routes_status() {
        // Test that the route /api/status works correctly
        let store = create_test_config_store_async().await;
        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/api/status")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Verify the response structure
        assert_eq!(json["service"], "switch-configurator");
        assert!(json["currently_configuring"].is_array());
        assert_eq!(json["currently_configuring"].as_array().unwrap().len(), 0);
        assert!(json["switches"].is_array());

        // Verify all switches are included
        let switches = json["switches"].as_array().unwrap();
        assert_eq!(switches.len(), 2);

        // Verify endpoints use :id
        let endpoints = json["api"]["endpoints"].as_array().unwrap();
        let switch_endpoints: Vec<&str> = endpoints.iter()
            .filter_map(|e| e.as_str())
            .filter(|e| e.contains("/switches/"))
            .collect();

        for endpoint in switch_endpoints {
            assert!(endpoint.contains(":id"), "Endpoint '{}' should use :id", endpoint);
            assert!(!endpoint.contains(":hostname"), "Endpoint '{}' should not use :hostname", endpoint);
        }
    }

    // ========== Tests for new config API endpoints ==========

    #[tokio::test]
    async fn test_get_desired_config_success() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/switches/test-sw-01/desired-config")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(json["id"], "test-sw-01");
        assert_eq!(json["hostname"], "test-switch-1");
        assert!(json["vlans"].is_array());
        assert_eq!(json["vlans"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_get_desired_config_not_found() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .uri("/switches/nonexistent/desired-config")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_set_switch_config_create_new() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let new_switch = serde_json::json!({
            "id": "new-switch-01",
            "hostname": "new-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.100",
            "credentials": {
                "username": "admin",
                "password": "secret"
            },
            "vlans": [
                {"id": 100, "name": "test-vlan"}
            ],
            "ports": []
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/new-switch-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(new_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify switch was created
        let config = store.config.read().await;
        assert_eq!(config.switches.len(), 4);
        let new_sw = config.switches.iter().find(|s| s.id == "new-switch-01");
        assert!(new_sw.is_some());
        assert_eq!(new_sw.unwrap().hostname, Some("new-switch".to_string()));
    }

    #[tokio::test]
    async fn test_set_switch_config_replace_existing() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let updated_switch = serde_json::json!({
            "id": "test-sw-01",
            "hostname": "updated-hostname",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.1",
            "credentials": {
                "username": "admin",
                "password": "newpassword"
            },
            "vlans": [
                {"id": 200, "name": "new-vlan"}
            ],
            "ports": []
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(updated_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify switch was replaced
        let config = store.config.read().await;
        assert_eq!(config.switches.len(), 3); // Still 3 switches
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.hostname, Some("updated-hostname".to_string()));
        assert_eq!(sw.vlans.len(), 1);
        assert_eq!(sw.vlans[0].id, 200);
    }

    #[tokio::test]
    async fn test_set_switch_config_id_mismatch() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        let mismatched = serde_json::json!({
            "id": "different-id",
            "hostname": "test",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.1",
            "credentials": {"username": "admin", "password": "pass"}
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(mismatched.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert!(json["error"].as_str().unwrap().contains("mismatch"));
    }

    #[tokio::test]
    async fn test_set_switch_config_new_missing_required() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        // Missing hostname, model, management_ip, credentials
        let incomplete = serde_json::json!({
            "id": "new-incomplete",
            "vlans": []
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/new-incomplete/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(incomplete.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        let error = json["error"].as_str().unwrap();
        assert!(error.contains("hostname"));
        assert!(error.contains("model"));
        assert!(error.contains("management_ip"));
        assert!(error.contains("credentials"));
    }

    #[tokio::test]
    async fn test_patch_switch_config_update_hostname() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let patch = serde_json::json!({
            "id": "test-sw-01",
            "hostname": "patched-hostname"
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify hostname was updated but other fields preserved
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.hostname, Some("patched-hostname".to_string()));
        assert_eq!(sw.vlans.len(), 1); // Original VLAN preserved
        assert_eq!(sw.vlans[0].id, 10);
    }

    #[tokio::test]
    async fn test_patch_switch_config_add_vlan() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let patch = serde_json::json!({
            "id": "test-sw-01",
            "vlans": [
                {"id": 50, "name": "new-vlan-50"}
            ]
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify new VLAN was added and existing preserved
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.vlans.len(), 2);
        assert!(sw.vlans.iter().any(|v| v.id == 10)); // Original
        assert!(sw.vlans.iter().any(|v| v.id == 50)); // New
    }

    #[tokio::test]
    async fn test_patch_switch_config_update_existing_vlan() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let patch = serde_json::json!({
            "id": "test-sw-01",
            "vlans": [
                {"id": 10, "name": "updated-vlan10-name"}
            ]
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify VLAN was updated
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.vlans.len(), 1);
        assert_eq!(sw.vlans[0].id, 10);
        assert_eq!(sw.vlans[0].name, "updated-vlan10-name");
    }

    #[tokio::test]
    async fn test_patch_switch_config_not_found() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        let patch = serde_json::json!({
            "id": "nonexistent",
            "hostname": "test"
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/nonexistent/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_patch_switch_config_id_mismatch() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        let patch = serde_json::json!({
            "id": "different-id",
            "hostname": "test"
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_delete_switch_config_success() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // Verify we start with 3 switches
        {
            let config = store.config.read().await;
            assert_eq!(config.switches.len(), 3);
        }

        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/test-sw-01/desired-config")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify switch was deleted
        let config = store.config.read().await;
        assert_eq!(config.switches.len(), 2);
        assert!(config.switches.iter().all(|s| s.id != "test-sw-01"));
    }

    #[tokio::test]
    async fn test_delete_switch_config_not_found() {
        let store = create_test_config_store();
        let app = api::create_router(store);

        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/nonexistent/desired-config")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_delete_switch_config_prunes_mac_table_cache() {
        // A deleted switch's cached mac-table entry must not linger in
        // memory forever, unreachable but never cleaned up.
        let store = create_test_config_store();
        store.mac_table_cache.write().await.insert(
            "test-sw-01".to_string(),
            crate::config::CachedMacTable {
                entries: vec![],
                raw_output: "stale".to_string(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );

        let app = api::create_router(store.clone());
        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/test-sw-01/desired-config")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        assert!(!store.mac_table_cache.read().await.contains_key("test-sw-01"));
    }

    #[tokio::test]
    async fn test_patch_switch_config_add_port() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let patch = serde_json::json!({
            "id": "test-sw-01",
            "ports": [
                {"port_id": "2", "mode": "access", "vlan": 10, "enabled": true, "poe_enabled": false}
            ]
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify new port was added
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.ports.len(), 2);
        assert!(sw.ports.iter().any(|p| p.port_id == "1")); // Original
        assert!(sw.ports.iter().any(|p| p.port_id == "2")); // New
    }

    // ========== Tests for optional id in body ==========

    #[tokio::test]
    async fn test_put_without_id_in_body() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // No "id" field in body - should use URL parameter
        let new_switch = serde_json::json!({
            "hostname": "no-id-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.200",
            "credentials": {"username": "admin", "password": "secret"}
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/no-id-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(new_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify switch was created with URL id
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "no-id-test");
        assert!(sw.is_some());
        assert_eq!(sw.unwrap().hostname, Some("no-id-switch".to_string()));
    }

    #[tokio::test]
    async fn test_patch_without_id_in_body() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // No "id" field in body - should use URL parameter
        let patch = serde_json::json!({
            "hostname": "patched-without-id"
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify hostname was updated
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.hostname, Some("patched-without-id".to_string()));
    }

    #[tokio::test]
    async fn test_put_with_matching_id_in_body() {
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // "id" in body matches URL - should work
        let new_switch = serde_json::json!({
            "id": "matching-id-test",
            "hostname": "matching-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.201",
            "credentials": {"username": "admin", "password": "secret"}
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/matching-id-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(new_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    // ========== Validation Parity Tests ==========
    // These tests ensure API requests go through the same validation as file-based configs

    #[tokio::test]
    async fn test_put_port_range_expansion() {
        // Validation parity: Port ranges should be expanded just like file-based configs
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let new_switch = serde_json::json!({
            "hostname": "range-test-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.50",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "test-vlan"}],
            "ports": [
                {"port_id": "1-3", "mode": "access", "vlan": 100, "enabled": true}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/range-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(new_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify port range was expanded to 3 individual ports
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "range-test").unwrap();
        assert_eq!(sw.ports.len(), 3, "Port range '1-3' should expand to 3 ports");
        assert!(sw.ports.iter().any(|p| p.port_id == "1"));
        assert!(sw.ports.iter().any(|p| p.port_id == "2"));
        assert!(sw.ports.iter().any(|p| p.port_id == "3"));
    }

    #[tokio::test]
    async fn test_put_port_range_expansion_complex() {
        // Validation parity: Complex port ranges like "1-3,5,7-9" should work
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let new_switch = serde_json::json!({
            "hostname": "complex-range-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.51",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "test-vlan"}],
            "ports": [
                {"port_id": "1-3,5,7-9", "mode": "access", "vlan": 100, "enabled": true}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/complex-range-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(new_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify port range was expanded: 1,2,3,5,7,8,9 = 7 ports
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "complex-range-test").unwrap();
        assert_eq!(sw.ports.len(), 7, "Port range '1-3,5,7-9' should expand to 7 ports");

        let port_ids: Vec<&str> = sw.ports.iter().map(|p| p.port_id.as_str()).collect();
        assert!(port_ids.contains(&"1"));
        assert!(port_ids.contains(&"2"));
        assert!(port_ids.contains(&"3"));
        assert!(port_ids.contains(&"5"));
        assert!(port_ids.contains(&"7"));
        assert!(port_ids.contains(&"8"));
        assert!(port_ids.contains(&"9"));
        assert!(!port_ids.contains(&"4")); // 4 and 6 should not be included
        assert!(!port_ids.contains(&"6"));
    }

    #[tokio::test]
    async fn test_put_invalid_vlan_reference() {
        // Validation parity: Ports referencing non-existent VLANs should fail
        let store = create_test_config_store();
        let app = api::create_router(store);

        let invalid_switch = serde_json::json!({
            "hostname": "invalid-vlan-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.52",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "existing-vlan"}],
            "ports": [
                {"port_id": "1", "mode": "access", "vlan": 999, "enabled": true}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/invalid-vlan-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(invalid_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Should indicate validation failure related to VLAN
        assert!(json["error"].as_str().unwrap().contains("validation"));
        let details = json["details"].as_str().unwrap_or("");
        assert!(details.contains("999") || details.to_lowercase().contains("vlan"),
            "Error should mention the invalid VLAN reference, got: {}", details);
    }

    #[tokio::test]
    async fn test_put_trunk_vlan_filtering() {
        // Validation parity: Trunk ports with invalid tagged_vlans should be filtered (not rejected)
        // This matches the file-based config behavior which filters invalid VLANs and logs warnings
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let switch_with_invalid_vlans = serde_json::json!({
            "hostname": "trunk-filter-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.53",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "existing-vlan"}],
            "ports": [
                {"port_id": "1", "mode": "trunk", "vlan": 100, "tagged_vlans": [100, 200, 300], "enabled": true}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/trunk-filter-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(switch_with_invalid_vlans.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        // Should succeed - invalid VLANs are filtered out, not rejected
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify that invalid VLANs (200, 300) were filtered out
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "trunk-filter-test").unwrap();
        let port = &sw.ports[0];

        // Only VLAN 100 should remain (200 and 300 filtered out)
        assert_eq!(port.tagged_vlans.len(), 1, "Invalid VLANs should be filtered out");
        assert_eq!(port.tagged_vlans, vec![100], "Only valid VLAN 100 should remain");
    }

    #[tokio::test]
    async fn test_put_invalid_speed_duplex_for_model() {
        // Validation parity: Invalid speed/duplex for switch model should fail
        let store = create_test_config_store();
        let app = api::create_router(store);

        // Aruba2530_24G_POE doesn't support 10G
        let invalid_switch = serde_json::json!({
            "hostname": "invalid-speed-switch",
            "model": "Aruba2530_24G_POE",
            "management_ip": "192.168.1.54",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "test-vlan"}],
            "ports": [
                {"port_id": "1", "mode": "access", "vlan": 100, "enabled": true, "speed_duplex": "10g-full"}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/invalid-speed-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(invalid_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert!(json["error"].as_str().unwrap().contains("validation"));
        let details = json["details"].as_str().unwrap_or("");
        assert!(details.to_lowercase().contains("speed") || details.contains("10g"),
            "Error should mention speed/duplex issue, got: {}", details);
    }

    #[tokio::test]
    async fn test_put_valid_speed_duplex_for_model() {
        // Validation parity: Valid speed/duplex for switch model should succeed
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // Aruba2930F supports 10G on uplinks
        let valid_switch = serde_json::json!({
            "hostname": "valid-speed-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.55",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "test-vlan"}],
            "ports": [
                {"port_id": "1", "mode": "access", "vlan": 100, "enabled": true, "speed_duplex": "1000-full"}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/valid-speed-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(valid_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify the speed_duplex was preserved
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "valid-speed-test").unwrap();
        assert_eq!(sw.ports[0].speed_duplex, SpeedDuplex::ThousandFull);
    }

    #[tokio::test]
    async fn test_patch_port_range_expansion() {
        // Validation parity: PATCH should also expand port ranges
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let patch = serde_json::json!({
            "ports": [
                {"port_id": "5-8", "mode": "access", "vlan": 10, "enabled": true}
            ]
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Verify port range was expanded (original port 1 + new ports 5,6,7,8)
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.ports.len(), 5, "Should have original port 1 plus expanded ports 5-8");
        assert!(sw.ports.iter().any(|p| p.port_id == "1")); // Original
        assert!(sw.ports.iter().any(|p| p.port_id == "5"));
        assert!(sw.ports.iter().any(|p| p.port_id == "6"));
        assert!(sw.ports.iter().any(|p| p.port_id == "7"));
        assert!(sw.ports.iter().any(|p| p.port_id == "8"));
    }

    #[tokio::test]
    async fn test_patch_invalid_vlan_reference() {
        // Validation parity: PATCH with invalid VLAN reference should fail and rollback
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // Get original state
        let original_hostname = {
            let config = store.config.read().await;
            let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
            sw.hostname.clone()
        };

        let patch = serde_json::json!({
            "hostname": "should-not-persist",
            "ports": [
                {"port_id": "99", "mode": "access", "vlan": 9999, "enabled": true}
            ]
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Verify rollback - hostname should NOT have changed
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "test-sw-01").unwrap();
        assert_eq!(sw.hostname, original_hostname, "Hostname should be rolled back on validation failure");
    }

    #[tokio::test]
    async fn test_patch_invalid_speed_duplex() {
        // Validation parity: PATCH with invalid speed/duplex should fail
        let store = create_test_config_store();
        let app = api::create_router(store);

        // test-sw-01 is Aruba2930F which supports 10G, but let's test with test-sw-02 (Cisco)
        // Actually, let's just verify the validation runs
        let patch = serde_json::json!({
            "ports": [
                {"port_id": "1", "mode": "access", "vlan": 10, "enabled": true, "speed_duplex": "invalid-speed"}
            ]
        });

        let request = Request::builder()
            .method("PATCH")
            .uri("/switches/test-sw-01/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(patch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        // Should fail because "invalid-speed" is not a valid SpeedDuplex variant
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn test_put_mirror_source_port_range_expansion() {
        // Validation parity: Port mirrors should also expand source port ranges
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        let new_switch = serde_json::json!({
            "hostname": "mirror-range-switch",
            "model": "Aruba2930F",
            "management_ip": "192.168.1.60",
            "credentials": {"username": "admin", "password": "secret"},
            "vlans": [{"id": 100, "name": "test-vlan"}],
            "ports": [
                {"port_id": "1-5", "mode": "access", "vlan": 100, "enabled": true}
            ],
            "port_mirrors": [
                {"session_id": "1", "source_ports": ["1-3"], "destination_port": "10", "direction": "both"}
            ]
        });

        let request = Request::builder()
            .method("PUT")
            .uri("/switches/mirror-range-test/desired-config")
            .header("Content-Type", "application/json")
            .body(Body::from(new_switch.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        // Verify source ports were expanded
        let config = store.config.read().await;
        let sw = config.switches.iter().find(|s| s.id == "mirror-range-test").unwrap();
        assert_eq!(sw.port_mirrors.len(), 1);

        let mirror = &sw.port_mirrors[0];
        assert_eq!(mirror.source_ports.len(), 3, "Source ports '1-3' should expand to 3 ports");
        assert!(mirror.source_ports.contains(&"1".to_string()));
        assert!(mirror.source_ports.contains(&"2".to_string()));
        assert!(mirror.source_ports.contains(&"3".to_string()));
    }

    #[tokio::test]
    async fn test_reload_switch_config_success() {
        // Test that reload_switch_config returns 202 Accepted when config is valid
        use std::path::PathBuf;
        use crate::status::ConfigMetadata;
        use chrono::Utc;

        let store = create_test_config_store_async().await;

        // Set config metadata pointing to a real fixture file
        let config_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/multi-config/basic/main.yaml");

        store.status.set_config_metadata(ConfigMetadata {
            config_file: config_file.clone(),
            config_folders: vec![],
            last_loaded: Utc::now(),
            switches_count: 1,
        }).await;

        let app = api::create_router(store.clone());

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/reload")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should return 202 Accepted (async processing)
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Verify response structure
        assert_eq!(json["status"], "accepted");
        assert!(json["message"].as_str().unwrap().contains("reload and apply started"));
        assert_eq!(json["switch_id"], "test-sw-01");
        assert_eq!(json["poll_url"], "/api/status");
        assert!(json["hint"].as_str().unwrap().contains("Poll /api/status"));
    }

    #[tokio::test]
    async fn test_reload_switch_config_not_found() {
        // Test that reload_switch_config returns 404 for non-existent switch
        use std::path::PathBuf;
        use crate::status::ConfigMetadata;
        use chrono::Utc;

        let store = create_test_config_store_async().await;

        // Set config metadata pointing to a real fixture file
        let config_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/multi-config/basic/main.yaml");

        store.status.set_config_metadata(ConfigMetadata {
            config_file: config_file.clone(),
            config_folders: vec![],
            last_loaded: Utc::now(),
            switches_count: 1,
        }).await;

        let app = api::create_router(store.clone());

        let request = Request::builder()
            .method("POST")
            .uri("/switches/nonexistent-switch/reload")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should return 404 Not Found because switch doesn't exist in YAML
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert!(json["error"].as_str().unwrap().contains("not found"));
    }

    #[tokio::test]
    async fn test_reload_switch_config_via_router() {
        // Test the route integration for /switches/:id/reload
        use std::path::PathBuf;
        use crate::status::ConfigMetadata;
        use chrono::Utc;

        let store = create_test_config_store_async().await;

        // Set config metadata pointing to a real fixture file
        let config_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/multi-config/basic/main.yaml");

        store.status.set_config_metadata(ConfigMetadata {
            config_file,
            config_folders: vec![],
            last_loaded: Utc::now(),
            switches_count: 1,
        }).await;

        let app = api::create_router(store);

        // Test with the switch ID from the fixture file
        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/reload")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should return 202 Accepted
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_global_reload_config_success() {
        // Test that POST /config/reload returns 202 Accepted when config is valid
        use std::path::PathBuf;
        use crate::status::ConfigMetadata;
        use chrono::Utc;

        let store = create_test_config_store_async().await;

        // Set config metadata pointing to a real fixture file
        let config_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/multi-config/basic/main.yaml");

        store.status.set_config_metadata(ConfigMetadata {
            config_file: config_file.clone(),
            config_folders: vec![],
            last_loaded: Utc::now(),
            switches_count: 1,
        }).await;

        let app = api::create_router(store.clone());

        let request = Request::builder()
            .method("POST")
            .uri("/config/reload")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should return 202 Accepted (async processing)
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Verify response structure
        assert_eq!(json["status"], "accepted");
        assert!(json["message"].as_str().unwrap().contains("reload started"));
        assert!(json["switches_configuring"].is_array());
        assert!(json["switches_skipped"].is_array());
        assert_eq!(json["poll_url"], "/api/status");
        assert!(json["hint"].as_str().unwrap().contains("Poll /api/status"));
    }

    #[tokio::test]
    async fn test_global_reload_config_skips_busy_switches() {
        // Test that /config/reload skips switches that are already being configured
        use std::path::PathBuf;
        use crate::status::ConfigMetadata;
        use chrono::Utc;

        let store = create_test_config_store_async().await;

        // Set config metadata pointing to a real fixture file
        let config_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/multi-config/basic/main.yaml");

        store.status.set_config_metadata(ConfigMetadata {
            config_file: config_file.clone(),
            config_folders: vec![],
            last_loaded: Utc::now(),
            switches_count: 1,
        }).await;

        // Mark the switch as busy (being configured)
        store.status.set_currently_configuring("test-sw-01".to_string()).await;

        let app = api::create_router(store.clone());

        let request = Request::builder()
            .method("POST")
            .uri("/config/reload")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should still return 202 Accepted (the reload proceeds, just skips busy switches)
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        // Verify that the busy switch is in the skipped list
        let skipped = json["switches_skipped"].as_array().unwrap();
        assert!(skipped.iter().any(|s| s.as_str() == Some("test-sw-01")));

        // Clean up
        store.status.clear_currently_configuring("test-sw-01").await;
    }

    #[tokio::test]
    async fn test_global_reload_config_via_router() {
        // Test the route integration for POST /config/reload
        use std::path::PathBuf;
        use crate::status::ConfigMetadata;
        use chrono::Utc;

        let store = create_test_config_store_async().await;

        // Set config metadata pointing to a real fixture file
        let config_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/multi-config/basic/main.yaml");

        store.status.set_config_metadata(ConfigMetadata {
            config_file,
            config_folders: vec![],
            last_loaded: Utc::now(),
            switches_count: 1,
        }).await;

        let app = api::create_router(store);

        let request = Request::builder()
            .method("POST")
            .uri("/config/reload")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        // Should return 202 Accepted
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_unix_socket_health_endpoint() {
        let store = create_test_config_store();
        let app = crate::api::create_router(store);

        let socket_dir = tempfile::tempdir().unwrap();
        let socket_path = socket_dir.path().join("test-api.sock");

        let uds = tokio::net::UnixListener::bind(&socket_path).unwrap();
        tokio::spawn(async move {
            crate::api::server::serve_unix_socket(uds, app).await;
        });

        // Give server a moment to start accepting
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Connect via unix socket using hyper
        let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
        let io = hyper_util::rt::TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
        tokio::spawn(async move { let _ = conn.await; });

        let req = hyper::Request::builder()
            .uri("/health")
            .header("host", "localhost")
            .body(http_body_util::Empty::<hyper::body::Bytes>::new())
            .unwrap();

        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), 200, "Health endpoint should return 200 over unix socket");
    }

    #[tokio::test]
    async fn test_preview_diff_with_current_state() {
        let store = create_test_config_store();
        let app = crate::api::create_router(store);

        // Provide a current_state that differs from the desired config
        // The desired config has VLAN 10, port 1 on VLAN 10
        // We'll provide a current state with VLAN 10 but port 1 on VLAN 1
        let body = serde_json::json!({
            "current_state": {
                "vlans": [
                    {"id": 10, "name": "vlan10", "ip_config": "none"}
                ],
                "ports": [
                    {
                        "port_id": "1",
                        "mode": "access",
                        "vlan": 1,
                        "tagged_vlans": [],
                        "enabled": true,
                        "poe_enabled": false,
                        "mac_notify": false,
                        "speed_duplex": "auto"
                    }
                ],
                "port_mirrors": [],
                "warnings": []
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/preview-diff")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK,
                   "preview-diff should return 200 with current_state provided");

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(json["switch_id"], "test-sw-01");
        assert!(json["has_changes"].as_bool().unwrap(), "Should detect changes");
        assert!(json["diff"].is_object(), "Should include diff object");
        assert!(json["commands"].is_object(), "Should include commands object");
    }

    #[tokio::test]
    async fn test_sse_events_endpoint() {
        use crate::config::SseEvent;

        let store = create_test_config_store();
        let events_tx = store.events.clone();
        let app = crate::api::create_router(store);

        // Start SSE server on a unix socket so we can test the streaming response
        let socket_dir = tempfile::tempdir().unwrap();
        let socket_path = socket_dir.path().join("sse-test.sock");
        let uds = tokio::net::UnixListener::bind(&socket_path).unwrap();
        tokio::spawn(async move {
            crate::api::server::serve_unix_socket(uds, app).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Connect and send SSE request
        let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
        let io = hyper_util::rt::TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
        tokio::spawn(async move { let _ = conn.await; });

        let req = hyper::Request::builder()
            .uri("/api/events")
            .header("host", "localhost")
            .header("accept", "text/event-stream")
            .body(http_body_util::Empty::<hyper::body::Bytes>::new())
            .unwrap();

        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), 200, "SSE endpoint should return 200");

        // Emit an event after a short delay
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            events_tx.send(SseEvent::Status {
                switch_id: "sw-01".to_string(),
                state: "configuring".to_string(),
            }).unwrap();
        });

        // Read the first frame from the SSE stream with a timeout
        use http_body_util::BodyExt;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            resp.into_body().frame(),
        ).await;

        assert!(result.is_ok(), "Should receive SSE frame within timeout");
        let frame = result.unwrap();
        assert!(frame.is_some(), "Should have at least one frame");
        let data = frame.unwrap().unwrap().into_data().unwrap();
        let text = String::from_utf8_lossy(&data);
        assert!(text.contains("event: status") || text.contains("sw-01"),
                "SSE frame should contain status event data, got: {}", text);
    }

    #[tokio::test]
    async fn test_save_overlay_creates_file() {
        let store = create_test_config_store();

        // Set config metadata with a temp config folder
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "test-overlay.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 99, "name": "new-vlan"}]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED,
                   "save-overlay should return 201");

        // Verify file was created
        let file_path = config_dir.path().join("test-overlay.yaml");
        assert!(file_path.exists(), "Overlay file should be created");

        let content = std::fs::read_to_string(&file_path).unwrap();
        assert!(content.contains("merge_priority: 200"), "File should contain priority");
        assert!(content.contains("new-vlan"), "File should contain the VLAN config");
    }

    #[tokio::test]
    async fn saved_overlay_does_not_write_the_deprecated_port_mode() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;
        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "ports.yaml",
            "merge_priority": 100,
            "config": {"switches": [{
                "id": "test-sw-01",
                "vlans": [{"id": 99, "name": "v99"}],
                "ports": [{"port_id": "3", "vlan": 99, "tagged_vlans": [], "description": "x", "enabled": true}]
            }]}
        });
        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::CREATED);

        let content = std::fs::read_to_string(config_dir.path().join("ports.yaml")).unwrap();
        assert!(content.contains("port_id"), "the port itself must still be written: {content}");
        assert!(
            !content.lines().any(|l| l.trim_start().starts_with("mode:")),
            "a file the tool writes must not contain the field it warns is deprecated:\n{content}"
        );
    }

    #[tokio::test]
    async fn saved_overlay_does_not_repeat_the_identity_the_switch_already_has() {
        // The UI posts a full copy of the switch. Identity copied into a file
        // goes stale and conflicts as soon as the base file changes it.
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;
        let existing = store.config.read().await.switches[0].clone();
        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "copy.yaml",
            "merge_priority": 100,
            "config": {"switches": [{
                "id": existing.id,
                "hostname": existing.hostname,
                "model": existing.model,
                "management_ip": existing.management_ip,
                "credentials": existing.credentials,
                "vlans": [{"id": 99, "name": "v99"}]
            }]}
        });
        let request = Request::builder()
            .method("POST")
            .uri(format!("/switches/{}/save-overlay", existing.id))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::CREATED);

        let content = std::fs::read_to_string(config_dir.path().join("copy.yaml")).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_str(&content).unwrap();
        let sw = &yaml["switches"][0];
        for field in ["hostname", "model", "management_ip", "credentials"] {
            assert!(sw[field].is_null(), "{field} was copied into the overlay:\n{content}");
        }
        assert_eq!(sw["vlans"][0]["id"], 99, "the overlay's own content must stay");
    }

    #[tokio::test]
    async fn saved_overlay_keeps_identity_for_a_switch_that_exists_nowhere_else() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;
        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "new.yaml",
            "merge_priority": 100,
            "config": {"switches": [{"id": "brand-new", "hostname": "brand-new", "management_ip": "192.0.2.77",
                                      "vlans": [{"id": 5, "name": "v5"}]}]}
        });
        let request = Request::builder()
            .method("POST")
            .uri("/switches/brand-new/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let status = app.oneshot(request).await.unwrap().status();
        assert_eq!(status, StatusCode::CREATED);

        let content = std::fs::read_to_string(config_dir.path().join("new.yaml")).unwrap();
        assert!(content.contains("192.0.2.77"), "a switch defined only by this overlay needs its identity:\n{content}");
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_path_traversal() {
        let store = create_test_config_store();

        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "../etc/passwd",
            "merge_priority": 200,
            "config": { "switches": [{"id": "test-sw-01"}] }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "Path traversal should be rejected");
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_invalid_vlan_reference() {
        let store = create_test_config_store();

        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        // Port references VLAN 999 which is not in the vlans list
        let body = serde_json::json!({
            "filename": "bad-overlay.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 10, "name": "test"}],
                    "ports": [{
                        "port_id": "1",
                        "vlan": 999,
                        "tagged_vlans": [],
                        "enabled": true
                    }]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "Save with invalid VLAN reference should be rejected");

        // File should NOT have been created
        let file_path = config_dir.path().join("bad-overlay.yaml");
        assert!(!file_path.exists(), "Invalid config should not be written to disk");
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_invalid_tagged_vlan_reference() {
        let store = create_test_config_store();

        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        // Port has tagged VLAN 3 which doesn't exist in vlans list
        let body = serde_json::json!({
            "filename": "bad-tagged.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 1, "name": "default"}, {"id": 10, "name": "mgmt"}],
                    "ports": [{
                        "port_id": "7",
                        "vlan": 1,
                        "tagged_vlans": [3],
                        "enabled": true
                    }]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "Save with invalid tagged VLAN reference should be rejected");

        let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        let error_msg = json["error"].as_str().unwrap();
        assert!(error_msg.contains("VLAN") || error_msg.contains("validation"),
                "Error should mention VLAN validation. Got: {}", error_msg);
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_duplicate_vlan_ids() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "dup-vlan.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [
                        {"id": 10, "name": "first"},
                        {"id": 10, "name": "duplicate"}
                    ]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "Duplicate VLAN IDs should be rejected");
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_vlan_out_of_range() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "bad-vlan-range.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 5000, "name": "out-of-range"}]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "VLAN ID out of range should be rejected");
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_duplicate_port_ids() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "dup-port.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 10, "name": "test"}],
                    "ports": [
                        {"port_id": "1", "vlan": 10, "enabled": true},
                        {"port_id": "1", "vlan": 10, "enabled": false}
                    ]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "Duplicate port IDs should be rejected");
    }

    #[tokio::test]
    async fn test_save_overlay_expands_port_ranges() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        // Port range "1-3" should be expanded and saved
        let body = serde_json::json!({
            "filename": "range-test.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 10, "name": "test"}],
                    "ports": [
                        {"port_id": "1-3", "vlan": 10, "enabled": true}
                    ]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED,
                   "Port range should be accepted and expanded");

        // Verify the file was created
        let file_path = config_dir.path().join("range-test.yaml");
        assert!(file_path.exists(), "File should be created");
    }

    #[tokio::test]
    async fn test_save_overlay_rejects_mirror_dest_in_ports() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        // Port 22 is both in ports list AND mirror destination — should be rejected
        let body = serde_json::json!({
            "filename": "mirror-conflict.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 10, "name": "test"}],
                    "ports": [
                        {"port_id": "1", "vlan": 10, "enabled": true},
                        {"port_id": "22", "vlan": 10, "enabled": true}
                    ],
                    "port_mirrors": [
                        {"session_id": "1", "source_ports": ["1"], "destination_port": "22", "direction": "both"}
                    ]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST,
                   "Mirror dest port in ports list should be rejected");
    }

    #[tokio::test]
    async fn test_save_overlay_allows_vlan_1_implicitly() {
        // VLAN 1 is the default VLAN on all switches and cannot be removed.
        // Ports referencing VLAN 1 should be valid even if VLAN 1 is not
        // explicitly defined in the vlans list.
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        // VLAN 1 not in vlans list, but port references it — should be allowed
        let body = serde_json::json!({
            "filename": "vlan1-implicit.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [{"id": 10, "name": "test"}],
                    "ports": [{
                        "port_id": "1",
                        "vlan": 1,
                        "tagged_vlans": [],
                        "enabled": true
                    }]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED,
                   "Port referencing VLAN 1 should be allowed even without VLAN 1 in vlans list");
    }

    #[tokio::test]
    async fn test_save_overlay_writes_vlan_name_instead_of_id_when_named() {
        // A port's untagged/tagged VLAN ids should be written back out using the
        // switch's own VLAN name when one exists, not the bare numeric id — this
        // is what the web UI now relies on to save VLAN-by-name.
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "named-vlan.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [
                        {"id": 10, "name": "users"},
                        {"id": 20, "name": "servers"}
                    ],
                    "ports": [{
                        "port_id": "1",
                        "vlan": 10,
                        "tagged_vlans": [20],
                        "enabled": true
                    }]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED, "save-overlay should return 201");

        let content = std::fs::read_to_string(config_dir.path().join("named-vlan.yaml")).unwrap();
        assert!(
            content.contains("vlan: users"),
            "untagged VLAN should be written by name, got:\n{}", content
        );
        assert!(
            content.contains("- servers") || content.contains("[servers]"),
            "tagged VLAN should be written by name, got:\n{}", content
        );
        assert!(
            !content.contains("vlan: 10") && !content.contains("- 20"),
            "numeric VLAN ids should not appear when a name is available, got:\n{}", content
        );
    }

    #[tokio::test]
    async fn test_save_overlay_writes_numeric_id_when_vlan_unnamed() {
        // A port referencing a VLAN id that has no name on this switch (e.g. the
        // implicit default VLAN 1) must still be written as a numeric id — there
        // is nothing to name it with.
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let body = serde_json::json!({
            "filename": "unnamed-vlan.yaml",
            "merge_priority": 200,
            "config": {
                "switches": [{
                    "id": "test-sw-01",
                    "vlans": [],
                    "ports": [{
                        "port_id": "1",
                        "vlan": 1,
                        "tagged_vlans": [],
                        "enabled": true
                    }]
                }]
            }
        });

        let request = Request::builder()
            .method("POST")
            .uri("/switches/test-sw-01/save-overlay")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        let content = std::fs::read_to_string(config_dir.path().join("unnamed-vlan.yaml")).unwrap();
        assert!(content.contains("vlan: 1"), "unnamed VLAN should stay numeric, got:\n{}", content);
    }

    #[tokio::test]
    async fn test_config_sources_returns_files() {
        let store = create_test_config_store();

        // Set config metadata
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/etc/main.yaml"),
            config_folders: vec![std::path::PathBuf::from("/etc/switch-configurator")],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("GET")
            .uri("/switches/test-sw-01/config-sources")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(json["switch_id"], "test-sw-01");
        assert!(json["sources"].is_array(), "Should include sources array");
        // At minimum, the main config should be listed
        let sources = json["sources"].as_array().unwrap();
        assert!(!sources.is_empty(), "Should have at least one source");
        assert!(sources[0]["file"].is_string(), "Source should have a file path");
        assert!(sources[0]["priority"].is_number(), "Source should have a priority");
    }

    #[tokio::test]
    async fn test_config_sources_excludes_files_for_other_switches() {
        // Regression: config_sources used to list every .yaml/.yml file in
        // every config folder regardless of whether it actually declared
        // this switch — a folder holding overlays for multiple switches
        // would leak unrelated files into this switch's source list (and,
        // once Config Sources gained a Delete action, would have let one
        // switch's page delete a file that belongs to a different switch).
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        std::fs::write(
            config_dir.path().join("test-sw-01-overlay.yaml"),
            "switches:\n  - id: test-sw-01\n",
        ).unwrap();
        std::fs::write(
            config_dir.path().join("other-switch-overlay.yaml"),
            "switches:\n  - id: some-other-switch\n",
        ).unwrap();

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("GET")
            .uri("/switches/test-sw-01/config-sources")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let sources = json["sources"].as_array().unwrap();

        let files: Vec<&str> = sources.iter().map(|s| s["file"].as_str().unwrap()).collect();
        assert!(
            files.iter().any(|f| f.contains("test-sw-01-overlay.yaml")),
            "should list the file that declares this switch: {:?}", files
        );
        assert!(
            !files.iter().any(|f| f.contains("other-switch-overlay.yaml")),
            "must not list a file that declares a different switch: {:?}", files
        );
    }

    #[tokio::test]
    async fn test_preview_diff_switch_not_found() {
        let store = create_test_config_store();
        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("POST")
            .uri("/switches/nonexistent/preview-diff")
            .header("Content-Type", "application/json")
            .body(Body::from("{}"))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    // ============================================================================
    // Overlay file management (delete + read)
    // ============================================================================

    #[tokio::test]
    async fn test_delete_overlay_success() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        // Create a file to delete
        let file_path = config_dir.path().join("test-overlay.yaml");
        std::fs::write(&file_path, "switches:\n  - id: test-sw-01\n").unwrap();
        assert!(file_path.exists());

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/test-sw-01/overlay/test-overlay.yaml")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "Delete should succeed");
        assert!(!file_path.exists(), "File should be deleted");
    }

    #[tokio::test]
    async fn test_delete_overlay_rejects_path_traversal() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/test-sw-01/overlay/..%2Fetc%2Fpasswd")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_delete_overlay_not_found() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/test-sw-01/overlay/nonexistent.yaml")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_merge_preview_valid_switch_returns_config() {
        let store = create_test_config_store();
        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("GET")
            .uri("/switches/test-sw-01/merge-preview")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["valid"], true);
        assert_eq!(json["config"]["id"], "test-sw-01");
    }

    #[tokio::test]
    async fn test_merge_preview_failed_switch_returns_preview_and_sources() {
        let store = create_test_config_store();

        let mut vlan_sources = std::collections::HashMap::new();
        vlan_sources.insert(10u16, std::path::PathBuf::from("/etc/main.yaml"));
        vlan_sources.insert(99u16, std::path::PathBuf::from("/etc/switch-configurator/overlay.yaml"));

        let mut port_sources = std::collections::HashMap::new();
        port_sources.insert("1".to_string(), std::path::PathBuf::from("/etc/main.yaml"));

        let preview = SwitchConfig {
            id: "broken-switch".to_string(),
            hostname: Some("broken-switch".to_string()),
            model: Some(SwitchModel::Aruba2930F),
            management_ip: Some("192.168.1.2".to_string()),
            credentials: None,
            vlans: vec![
                Vlan { id: 10, name: "users".to_string(), description: None, ip_config: VlanIpConfig::None },
                Vlan { id: 99, name: "users".to_string(), description: None, ip_config: VlanIpConfig::None },
            ],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            management_vlan: None,
            validation: None,
            vendor_specific: std::collections::HashMap::new(),
            settings: Default::default(),
        };

        *store.validation_failures.write().await = vec![crate::config::SwitchValidationFailure {
            switch_id: "broken-switch".to_string(),
            hostname: Some("broken-switch".to_string()),
            error: "VLAN name 'users' is ambiguous".to_string(),
            config_sources: vec!["/etc/main.yaml".to_string(), "/etc/switch-configurator/overlay.yaml".to_string()],
            preview: Some(preview),
            vlan_sources,
            port_sources,
        }];

        let app = crate::api::create_router(store);
        let request = Request::builder()
            .method("GET")
            .uri("/switches/broken-switch/merge-preview")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["valid"], false);
        assert_eq!(json["config"]["vlans"].as_array().unwrap().len(), 2, "both colliding rows should be present");
        assert!(json["vlan_sources"]["10"].as_str().unwrap().ends_with("main.yaml"));
        assert!(json["vlan_sources"]["99"].as_str().unwrap().ends_with("overlay.yaml"));
        assert!(json["port_sources"]["1"].as_str().unwrap().ends_with("main.yaml"));
    }

    #[tokio::test]
    async fn test_merge_preview_unknown_switch_is_not_found() {
        let store = create_test_config_store();
        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("GET")
            .uri("/switches/nope/merge-preview")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_read_main_config_returns_content() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        let main_file = config_dir.path().join("main.yaml");
        std::fs::write(&main_file, "merge_priority: 10\nswitches:\n  - id: sw-01\n").unwrap();

        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: main_file.clone(),
            config_folders: vec![],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);
        let request = Request::builder()
            .method("GET")
            .uri("/config/main-file")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("sw-01"), "should return the main config's own content, got: {}", text);
    }

    #[tokio::test]
    async fn test_read_overlay_success() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let file_path = config_dir.path().join("test-overlay.yaml");
        std::fs::write(&file_path, "switches:\n  - id: test-sw-01\n").unwrap();

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("GET")
            .uri("/switches/test-sw-01/overlay/test-overlay.yaml")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("switches:"), "Should return YAML content");
    }

    #[tokio::test]
    async fn test_read_overlay_searches_all_configured_folders() {
        // Regression test: get_first_config_folder used to always look in the
        // FIRST configured folder regardless of where the file actually lives.
        // With two folders, a file that only exists in the second one must
        // still be found.
        let store = create_test_config_store();
        let folder_a = tempfile::tempdir().unwrap();
        let folder_b = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![folder_a.path().to_path_buf(), folder_b.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        // Only folder_b has this file.
        std::fs::write(folder_b.path().join("second-folder.yaml"), "switches:\n  - id: sw-b\n").unwrap();

        let app = crate::api::create_router(store);
        let request = Request::builder()
            .method("GET")
            .uri("/switches/sw-b/overlay/second-folder.yaml")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "should find the file in the second folder, not just the first");
    }

    #[tokio::test]
    async fn test_read_overlay_rejects_mismatched_switch_id() {
        // Two different switches each have an overlay file with the SAME
        // filename in different folders. Requesting one switch's id must
        // never return the other switch's file just because the filename
        // matches somewhere.
        let store = create_test_config_store();
        let folder_a = tempfile::tempdir().unwrap();
        let folder_b = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![folder_a.path().to_path_buf(), folder_b.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 2,
        }).await;

        std::fs::write(folder_a.path().join("overlay.yaml"), "switches:\n  - id: sw-a\n").unwrap();
        std::fs::write(folder_b.path().join("overlay.yaml"), "switches:\n  - id: sw-b\n").unwrap();

        let app = crate::api::create_router(store);

        // Asking for sw-a's overlay.yaml must return sw-a's content, from folder_a.
        let request = Request::builder()
            .method("GET")
            .uri("/switches/sw-a/overlay/overlay.yaml")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("sw-a"), "should return sw-a's own file, got: {}", text);
    }

    #[tokio::test]
    async fn test_read_overlay_unknown_switch_id_is_not_found() {
        let store = create_test_config_store();
        let folder = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![folder.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        std::fs::write(folder.path().join("overlay.yaml"), "switches:\n  - id: sw-a\n").unwrap();

        let app = crate::api::create_router(store);
        let request = Request::builder()
            .method("GET")
            .uri("/switches/sw-does-not-own-this/overlay/overlay.yaml")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_read_overlay_rejects_path_traversal() {
        let store = create_test_config_store();
        let config_dir = tempfile::tempdir().unwrap();
        store.status.set_config_metadata(crate::status::ConfigMetadata {
            config_file: std::path::PathBuf::from("/tmp/main.yaml"),
            config_folders: vec![config_dir.path().to_path_buf()],
            last_loaded: chrono::Utc::now(),
            switches_count: 1,
        }).await;

        let app = crate::api::create_router(store);

        let request = Request::builder()
            .method("GET")
            .uri("/switches/test-sw-01/overlay/..%2Fetc%2Fpasswd")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_poe_reset_switch_not_found() {
        let store = create_test_config_store();
        let response = poe_reset(
            axum::extract::State(store),
            axum::extract::Path(("nonexistent".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_poe_reset_non_poe_switch() {
        let store = create_test_config_store();
        let response = poe_reset(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-03".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert!(json["error"].as_str().unwrap().contains("does not support PoE"));
    }

    #[tokio::test]
    async fn test_poe_reset_non_poe_port() {
        // Port 49 on Aruba2930F is SFP (no PoE)
        let store = create_test_config_store();
        let response = poe_reset(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-01".to_string(), "49".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert!(json["error"].as_str().unwrap().contains("does not support PoE"));
    }

        #[tokio::test]
    async fn test_poe_reset_switch_busy_is_queued() {
        // Busy switch: the request is accepted (202) and waits its turn.
        let store = create_test_config_store();
        let holder = store.status.try_acquire_configuring("test-sw-01".to_string()).await.unwrap();

        let response = poe_reset(
            axum::extract::State(store.clone()),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        for _ in 0..50 {
            if store.status.queued_count("test-sw-01").await == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(store.status.queued_count("test-sw-01").await, 1);
        drop(holder);
    }

    #[tokio::test]
    async fn test_poe_reset_valid_returns_202() {
        // A valid Aruba PoE port returns 202 Accepted; the actual reset runs
        // in a background task (connection happens there).
        let store = create_test_config_store();
        let response = poe_reset(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_poe_reset_emits_connecting_event() {
        // The first SSE event emitted by the background task is a PoeReset
        // "connecting" stage — this arrives before the (slow) connect attempt,
        // so the test is fast and deterministic regardless of connection outcome.
        let store = create_test_config_store();
        let mut rx = store.events.subscribe();

        let response = poe_reset(
            axum::extract::State(store.clone()),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for SSE event")
            .expect("broadcast recv error");

        match ev {
            SseEvent::PoeReset {
                stage,
                port_id,
                switch_id,
                ..
            } => {
                assert_eq!(stage, "connecting");
                assert_eq!(port_id, "1");
                assert_eq!(switch_id, "test-sw-01");
            }
            other => panic!("expected PoeReset connecting event, got {:?}", other),
        }
    }

    #[test]
    fn test_sse_event_poe_reset_serialization() {
        let ev = SseEvent::PoeReset {
            switch_id: "sw1".to_string(),
            port_id: "5".to_string(),
            stage: "waiting".to_string(),
            detail: Some("3".to_string()),
            status: None,
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["event"], "poe-reset");
        assert_eq!(json["data"]["switch_id"], "sw1");
        assert_eq!(json["data"]["port_id"], "5");
        assert_eq!(json["data"]["stage"], "waiting");
        assert_eq!(json["data"]["detail"], "3");
    }

    fn create_fortiswitch_test_store() -> ConfigStore {
        let switch = SwitchConfig {
            id: "test-sw-forti".to_string(),
            hostname: Some("test-fortiswitch".to_string()),
            model: Some(SwitchModel::Fortiswitch124F_FPOE),
            management_ip: Some("192.168.1.4".to_string()),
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
                id: 10,
                name: "vlan10".to_string(),
                description: None,
                ip_config: VlanIpConfig::None,
            }],
            ports: vec![Port {
                port_id: "1".to_string(),
                mode: PortMode::Access,
                vlan: 10,
                tagged_vlans: vec![],
                description: None,
                enabled: true,
                poe_enabled: true,
                mac_notify: false,
                speed_duplex: SpeedDuplex::Auto,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            }],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: test_settings(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        ConfigStore::new(AppConfig { switches: vec![switch] }, 4003)
    }

    /// A FortiSwitch fixture using the serial connection type with a
    /// guaranteed-nonexistent device path, so `connect()` fails fast and
    /// synchronously (see `SerialClient::connect`'s device-exists check)
    /// instead of a slow/hanging network attempt -- safe to use in a test
    /// that needs a real (fast-failing) live-fetch attempt, e.g. the
    /// mac-table refresher's busy-vs-not-busy behavior.
    fn create_fortiswitch_serial_test_store() -> ConfigStore {
        let switch = SwitchConfig {
            id: "test-sw-forti-serial".to_string(),
            hostname: Some("test-fortiswitch-serial".to_string()),
            model: Some(SwitchModel::Fortiswitch124F_FPOE),
            management_ip: Some("192.168.1.5".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("password".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Serial,
                serial_device: Some("/dev/nonexistent-test-serial-device".to_string()),
                baud_rate: 9600,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            settings: test_settings(),
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
        };

        ConfigStore::new(AppConfig { switches: vec![switch] }, 4003)
    }

    #[tokio::test]
    async fn test_refresh_all_lookups_once_skips_busy_switch() {
        let store = create_fortiswitch_serial_test_store();
        store.status.set_currently_configuring("test-sw-forti-serial".to_string()).await;

        // Must return promptly without touching the (nonexistent) serial
        // device or the cache, since the switch is busy.
        refresh_all_lookups_once(&store).await;

        assert!(!store.mac_table_cache.read().await.contains_key("test-sw-forti-serial"));
        // Busy flag must be exactly as this test left it -- the refresher
        // must not have cleared a flag it didn't set itself.
        assert!(store.status.is_currently_configuring("test-sw-forti-serial").await);
    }

    #[tokio::test]
    async fn test_refresh_all_lookups_once_releases_guard_on_fetch_failure() {
        let store = create_fortiswitch_serial_test_store();

        // The switch isn't busy, so the refresher attempts a real fetch --
        // which fails (nonexistent serial device) rather than populating
        // the cache. Takes ~10s: connect_with_retry's default 3 attempts
        // with a 5s delay between them, not a hang -- each individual
        // attempt itself fails immediately (device-exists check). The key
        // behavior under test: the busy flag this acquired for the attempt
        // must be released afterward, not left stuck (exactly the class of
        // bug fixed by try_acquire_configuring/ConfiguringGuard).
        refresh_all_lookups_once(&store).await;

        assert!(!store.mac_table_cache.read().await.contains_key("test-sw-forti-serial"));
        assert!(!store.status.is_currently_configuring("test-sw-forti-serial").await);
    }

    #[tokio::test]
    async fn test_refresh_all_lookups_once_ignores_unsupported_vendor() {
        // test-sw-01 (create_test_config_store) is Aruba over SSH -- IS a
        // supported mac-table vendor, so it's not a good "skip" fixture.
        // Use a config with zero switches instead, to confirm the refresher
        // handles an empty switch list without error (the simplest possible
        // "nothing to do" case, still exercising the real code path).
        let store = ConfigStore::new(AppConfig { switches: vec![] }, 4003);
        refresh_all_lookups_once(&store).await;
        assert!(store.mac_table_cache.read().await.is_empty());
    }

    #[tokio::test]
    async fn test_poe_reset_fortiswitch_returns_202() {
        // FortiSwitch PoE reset is now supported (native poe_disable/enable
        // commands added to FortiswitchSwitch); previously this vendor was
        // rejected outright with "PoE reset not yet supported".
        let store = create_fortiswitch_test_store();
        let response = poe_reset(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-forti".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_poe_reset_is_accepted_for_cisco() {
        // test-sw-02 is a Cisco Catalyst 9300: PoE control is supported there since 0.34.0.
        let store = create_test_config_store();
        let response = poe_reset(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-02".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_poe_off_switch_not_found() {
        let store = create_test_config_store();
        let response = poe_off(
            axum::extract::State(store),
            axum::extract::Path(("nonexistent".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_poe_off_non_poe_port() {
        // Port 49 on Aruba2930F is SFP (no PoE)
        let store = create_test_config_store();
        let response = poe_off(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-01".to_string(), "49".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

        #[tokio::test]
    async fn test_poe_off_switch_busy_is_queued() {
        // Busy switch: the request is accepted (202) and waits its turn.
        let store = create_test_config_store();
        let holder = store.status.try_acquire_configuring("test-sw-01".to_string()).await.unwrap();

        let response = poe_off(
            axum::extract::State(store.clone()),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        for _ in 0..50 {
            if store.status.queued_count("test-sw-01").await == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(store.status.queued_count("test-sw-01").await, 1);
        drop(holder);
    }

    #[tokio::test]
    async fn test_poe_off_valid_returns_202() {
        let store = create_test_config_store();
        let response = poe_off(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_poe_on_valid_returns_202() {
        let store = create_test_config_store();
        let response = poe_on(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_poe_off_emits_connecting_then_action_in_stage() {
        // Unlike poe-reset (disable-wait-enable), poe-off/poe-on emit a
        // PoeSet event carrying an `action` field distinguishing on/off.
        let store = create_test_config_store();
        let mut rx = store.events.subscribe();

        let response = poe_off(
            axum::extract::State(store.clone()),
            axum::extract::Path(("test-sw-01".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for SSE event")
            .expect("broadcast recv error");

        match ev {
            SseEvent::PoeSet {
                stage,
                port_id,
                switch_id,
                action,
                ..
            } => {
                assert_eq!(stage, "connecting");
                assert_eq!(port_id, "1");
                assert_eq!(switch_id, "test-sw-01");
                assert_eq!(action, "off");
            }
            other => panic!("expected PoeSet connecting event, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_poe_on_fortiswitch_returns_202() {
        let store = create_fortiswitch_test_store();
        let response = poe_on(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-forti".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_poe_off_is_accepted_for_cisco() {
        // test-sw-02 is a Cisco Catalyst 9300: PoE control is supported there since 0.34.0.
        let store = create_test_config_store();
        let response = poe_off(
            axum::extract::State(store),
            axum::extract::Path(("test-sw-02".to_string(), "1".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_get_mac_table_switch_not_found() {
        let store = create_test_config_store();
        let response = get_mac_table(
            axum::extract::State(store),
            axum::extract::Path("nonexistent".to_string()),
            axum::extract::Query(MacTableQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
            None,
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

        #[tokio::test]
    async fn test_get_mac_table_waits_for_busy_switch_then_serves_fresh_cache() {
        // Busy switch + empty cache: the request waits its turn, and once the
        // holder has filled the cache it is served from there, not by a
        // second live fetch.
        let store = create_test_config_store();
        let holder = store.status.try_acquire_configuring("test-sw-01".to_string()).await.unwrap();

        let store_req = store.clone();
        let request = tokio::spawn(async move {
            get_mac_table(
                axum::extract::State(store_req),
                axum::extract::Path("test-sw-01".to_string()),
                axum::extract::Query(MacTableQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
                None,
            )
            .await
            .into_response()
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!request.is_finished(), "request must wait while the switch is busy");
        assert_eq!(store.status.queued_count("test-sw-01").await, 1);

        store.mac_table_cache.write().await.insert(
            "test-sw-01".to_string(),
            crate::config::CachedMacTable {
                entries: vec![crate::models::MacTableEntry {
                    mac_address: "00:00:5e:00:53:01".to_string(),
                    vlan_id: Some(10),
                    port_id: "1".to_string(),
                }],
                raw_output: "raw".to_string(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );
        holder.release().await;

        let response = tokio::time::timeout(std::time::Duration::from_secs(5), request)
            .await
            .expect("request must finish once the switch is free")
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["entries"][0]["port_id"], "1");
    }

    #[tokio::test]
    async fn test_get_mac_table_serves_from_cache_when_fresh() {
        let store = create_test_config_store();
        let cached_entries = vec![crate::models::MacTableEntry {
            mac_address: "00:11:22:33:44:55".to_string(),
            vlan_id: Some(10),
            port_id: "5".to_string(),
        }];
        store.mac_table_cache.write().await.insert(
            "test-sw-01".to_string(),
            crate::config::CachedMacTable {
                entries: cached_entries.clone(),
                raw_output: "raw test output".to_string(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );

        // Busy-mark the switch too -- a cache hit must be servable even
        // while the switch is otherwise busy, since it never touches the
        // switch at all.
        store.status.set_currently_configuring("test-sw-01".to_string()).await;

        let response = get_mac_table(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-01".to_string()),
            axum::extract::Query(MacTableQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
            None,
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);

        // Cache facts live in standard HTTP headers (ADR-0001), not the
        // body -- an ETag/Age/Cache-Control on a cache hit is the contract,
        // not a bespoke "cached" JSON field.
        assert!(response.headers().contains_key(axum::http::header::ETAG));
        assert!(response.headers().contains_key(axum::http::header::AGE));
        assert!(response.headers().get(axum::http::header::CACHE_CONTROL).unwrap().to_str().unwrap().contains("max-age"));

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["entries"][0]["mac_address"], "00:11:22:33:44:55");
        assert_eq!(json["raw_output"], "raw test output");
    }

    #[tokio::test]
    async fn test_get_mac_table_matching_if_none_match_returns_304() {
        let store = create_test_config_store();
        let generation_id = uuid::Uuid::new_v4();
        store.mac_table_cache.write().await.insert(
            "test-sw-01".to_string(),
            crate::config::CachedMacTable {
                entries: vec![],
                raw_output: "should not appear in a 304 body".to_string(),
                fetched_at: chrono::Utc::now(),
                generation_id,
            },
        );

        let if_none_match: axum_extra::headers::IfNoneMatch =
            format!("\"{}\"", generation_id).parse::<axum_extra::headers::ETag>().unwrap().into();

        let response = get_mac_table(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-01".to_string()),
            axum::extract::Query(MacTableQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
            Some(axum_extra::TypedHeader(if_none_match)),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert!(response.headers().contains_key(axum::http::header::ETAG));
        // A 304 per RFC 9110 §15.4.5 must not carry a message body.
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn test_get_mac_table_non_matching_if_none_match_returns_full_response() {
        let store = create_test_config_store();
        store.mac_table_cache.write().await.insert(
            "test-sw-01".to_string(),
            crate::config::CachedMacTable {
                entries: vec![],
                raw_output: "current data".to_string(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );

        // A stale/different etag (a UUID that isn't the cache's current one).
        let if_none_match: axum_extra::headers::IfNoneMatch =
            format!("\"{}\"", uuid::Uuid::new_v4()).parse::<axum_extra::headers::ETag>().unwrap().into();

        let response = get_mac_table(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-01".to_string()),
            axum::extract::Query(MacTableQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
            Some(axum_extra::TypedHeader(if_none_match)),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn test_is_mac_table_cache_fresh_within_window() {
        let fetched_at = chrono::Utc::now() - chrono::Duration::seconds(3);
        assert!(is_mac_table_cache_fresh(fetched_at, chrono::Duration::seconds(10)));
    }

    #[test]
    fn test_is_mac_table_cache_fresh_past_window() {
        let fetched_at = chrono::Utc::now() - chrono::Duration::seconds(30);
        assert!(!is_mac_table_cache_fresh(fetched_at, chrono::Duration::seconds(10)));
    }

    #[test]
    fn test_is_mac_table_cache_fresh_zero_max_age_always_stale() {
        // max_age_seconds=0 (an explicit "always bypass the cache" request
        // without needing the fresh=true flag) must never be treated as
        // fresh, even for an entry fetched a moment ago.
        let fetched_at = chrono::Utc::now();
        assert!(!is_mac_table_cache_fresh(fetched_at, chrono::Duration::seconds(0)));
    }

    #[tokio::test]
    async fn test_get_port_status_switch_not_found() {
        let store = create_test_config_store();
        let response = get_port_status(
            axum::extract::State(store),
            axum::extract::Path("nonexistent".to_string()),
            axum::extract::Query(PortStatusQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
            None,
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_get_port_status_unsupported_vendor() {
        // test-sw-01 is Aruba -- port-status is FortiSwitch-only for now.
        let store = create_test_config_store();
        let response = get_port_status(
            axum::extract::State(store),
            axum::extract::Path("test-sw-01".to_string()),
            axum::extract::Query(PortStatusQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
            None,
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert!(json["error"].as_str().unwrap().contains("not yet supported"));
    }

        #[tokio::test]
    async fn test_get_port_status_waits_for_busy_switch() {
        let store = create_fortiswitch_test_store();
        let holder = store.status.try_acquire_configuring("test-sw-forti".to_string()).await.unwrap();

        let store_req = store.clone();
        let request = tokio::spawn(async move {
            get_port_status(
                axum::extract::State(store_req),
                axum::extract::Path("test-sw-forti".to_string()),
                axum::extract::Query(PortStatusQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }),
                None,
            )
            .await
            .into_response()
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!request.is_finished(), "request must wait, not get a 409");
        assert_eq!(store.status.queued_count("test-sw-forti").await, 1);
        request.abort();
        drop(holder);
    }

    #[tokio::test]
    async fn test_vendor_connect_honours_ssh_timeout_secs() {
        // TEST-NET-1 never answers; with ssh_timeout_secs=1 and one attempt
        // the vendor must give up quickly instead of waiting for the OS TCP
        // timeout (minutes), which is what made the get_config tests crawl.
        let store = create_test_config_store();
        let mut cfg = store.config.read().await.switches[0].clone();
        cfg.management_ip = Some("192.0.2.1".to_string());
        cfg.settings.ssh_timeout_secs = 1;
        cfg.settings.max_retries = 1;

        let mut vendor = crate::vendors::create_vendor_with_runtime(
            &cfg,
            &crate::config::RuntimeConfig::default(),
            false,
        )
        .unwrap();

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), vendor.connect()).await;
        assert!(outcome.is_ok(), "connect() ignored ssh_timeout_secs and was still waiting after 5s");
        assert!(outcome.unwrap().is_err());
    }

    // ---- port-status cache + shared refresher session ----

    fn cached_port_status(raw: &str, generation_id: uuid::Uuid) -> crate::config::CachedPortStatus {
        crate::config::CachedPortStatus {
            entries: vec![crate::models::PortStatusEntry {
                port_id: "port1".to_string(),
                link_status: Some("up".to_string()),
                speed: Some("1000Mbps".to_string()),
                duplex: Some("full".to_string()),
                poe_status: None,
                poe_admin: None,
                poe_class: None,
                poe_counters: None,
            }],
            raw_output: raw.to_string(),
            fetched_at: chrono::Utc::now(),
            generation_id,
        }
    }

    async fn port_status_call(
        store: &ConfigStore,
        query: PortStatusQuery,
        if_none_match: Option<axum_extra::headers::IfNoneMatch>,
    ) -> axum::response::Response {
        get_port_status(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-forti".to_string()),
            axum::extract::Query(query),
            if_none_match.map(axum_extra::TypedHeader),
        )
        .await
        .into_response()
    }

    #[tokio::test]
    async fn test_get_port_status_serves_from_cache_when_fresh() {
        let store = create_fortiswitch_test_store();
        store
            .port_status_cache
            .write()
            .await
            .insert("test-sw-forti".to_string(), cached_port_status("raw port output", uuid::Uuid::new_v4()));
        // A cache hit never touches the switch, so a busy switch must not matter.
        store.status.set_currently_configuring("test-sw-forti".to_string()).await;

        let response = port_status_call(&store, PortStatusQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key(axum::http::header::ETAG));
        assert!(response.headers().contains_key(axum::http::header::AGE));
        assert!(response.headers().get(axum::http::header::CACHE_CONTROL).unwrap().to_str().unwrap().contains("max-age"));

        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["entries"][0]["port_id"], "port1");
        assert_eq!(json["raw_output"], "raw port output");
    }

    #[tokio::test]
    async fn test_get_port_status_matching_if_none_match_returns_304() {
        let store = create_fortiswitch_test_store();
        let generation_id = uuid::Uuid::new_v4();
        store
            .port_status_cache
            .write()
            .await
            .insert("test-sw-forti".to_string(), cached_port_status("not in a 304", generation_id));

        let if_none_match: axum_extra::headers::IfNoneMatch =
            format!("\"{}\"", generation_id).parse::<axum_extra::headers::ETag>().unwrap().into();
        let response = port_status_call(&store, PortStatusQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }, Some(if_none_match)).await;

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert!(response.headers().contains_key(axum::http::header::ETAG));
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn test_get_port_status_stale_or_fresh_query_bypasses_cache() {
        let store = create_fortiswitch_test_store();
        store
            .port_status_cache
            .write()
            .await
            .insert("test-sw-forti".to_string(), cached_port_status("cached", uuid::Uuid::new_v4()));

        // max_age 0 = always stale, ?fresh=true = explicit bypass: both must
        // try the switch (unreachable here, so 500) instead of serving the cache.
        for query in [
            PortStatusQuery { fresh: false, max_age_seconds: Some(0), source: DataSource::Auto },
            PortStatusQuery { fresh: true, max_age_seconds: None, source: DataSource::Auto },
        ] {
            let response = port_status_call(&store, query, None).await;
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    #[tokio::test]
    async fn test_get_port_status_waits_for_busy_switch_then_serves_fresh_cache() {
        let store = create_fortiswitch_test_store();
        let holder = store.status.try_acquire_configuring("test-sw-forti".to_string()).await.unwrap();

        let store_req = store.clone();
        let request = tokio::spawn(async move {
            port_status_call(&store_req, PortStatusQuery { fresh: false, max_age_seconds: None, source: DataSource::Auto }, None).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!request.is_finished(), "request must wait while the switch is busy");

        store
            .port_status_cache
            .write()
            .await
            .insert("test-sw-forti".to_string(), cached_port_status("filled by the holder", uuid::Uuid::new_v4()));
        holder.release().await;

        let response = tokio::time::timeout(std::time::Duration::from_secs(5), request)
            .await
            .expect("request must finish once the switch is free")
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_delete_switch_config_prunes_port_status_cache() {
        let store = create_test_config_store();
        store
            .port_status_cache
            .write()
            .await
            .insert("test-sw-01".to_string(), cached_port_status("stale", uuid::Uuid::new_v4()));

        let app = api::create_router(store.clone());
        let request = Request::builder()
            .method("DELETE")
            .uri("/switches/test-sw-01/desired-config")
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);

        assert!(!store.port_status_cache.read().await.contains_key("test-sw-01"));
    }

    /// Opens mock vendors that count how often each lookup runs.
    struct LookupOpener {
        opens: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        mac_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        port_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl crate::session_pool::SessionOpener for LookupOpener {
        async fn open(
            &self,
            _config: &SwitchConfig,
        ) -> Result<Box<dyn crate::vendors::SwitchVendor>, crate::vendors::traits::VendorError> {
            use std::sync::atomic::Ordering;
            self.opens.fetch_add(1, Ordering::SeqCst);
            let mut vendor = crate::vendors::tests::MockVendor::new();
            vendor.expect_supports_session_reuse().returning(|| true);
            vendor.expect_disconnect().returning(|| Ok(()));
            let mac_calls = self.mac_calls.clone();
            vendor.expect_get_mac_table().returning(move || {
                mac_calls.fetch_add(1, Ordering::SeqCst);
                Ok((
                    vec![crate::models::MacTableEntry {
                        mac_address: "00:00:5e:00:53:01".to_string(),
                        vlan_id: Some(10),
                        port_id: "1".to_string(),
                    }],
                    "raw mac table".to_string(),
                ))
            });
            let port_calls = self.port_calls.clone();
            vendor.expect_get_port_status().returning(move || {
                port_calls.fetch_add(1, Ordering::SeqCst);
                Ok((vec![], "raw port status".to_string()))
            });
            Ok(Box::new(vendor))
        }
    }

    fn lookup_opener() -> std::sync::Arc<LookupOpener> {
        let counter = || std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::sync::Arc::new(LookupOpener { opens: counter(), mac_calls: counter(), port_calls: counter() })
    }

    #[tokio::test]
    async fn test_refresher_fetches_mac_table_and_port_status_in_one_session() {
        use std::sync::atomic::Ordering;
        let mut store = create_fortiswitch_test_store();
        let opener = lookup_opener();
        store.session_pool = crate::session_pool::SessionPool::new(opener.clone(), std::time::Duration::from_secs(30));

        refresh_all_lookups_once(&store).await;

        assert_eq!(opener.opens.load(Ordering::SeqCst), 1, "both lookups must share one session");
        assert_eq!(opener.mac_calls.load(Ordering::SeqCst), 1);
        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 1);
        assert!(store.mac_table_cache.read().await.contains_key("test-sw-forti"));
        assert!(store.port_status_cache.read().await.contains_key("test-sw-forti"));
        assert!(!store.status.is_currently_configuring("test-sw-forti").await, "turn must be released");
    }

    #[tokio::test]
    async fn test_refresher_skips_port_status_for_vendors_without_it() {
        use std::sync::atomic::Ordering;
        let mut store = create_test_config_store(); // Aruba: mac-table only
        let opener = lookup_opener();
        store.session_pool = crate::session_pool::SessionPool::new(opener.clone(), std::time::Duration::from_secs(30));

        refresh_all_lookups_once(&store).await;

        let switches = store.config.read().await.switches.len();
        assert_eq!(opener.mac_calls.load(Ordering::SeqCst), switches, "one mac-table lookup per switch");
        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 0, "no port-status lookup for Aruba");
        assert!(store.mac_table_cache.read().await.contains_key("test-sw-01"));
        assert!(store.port_status_cache.read().await.is_empty());
    }

    /// Mock switch whose PoE commands are recorded; the first command list
    /// (the disable) is refused, later ones are accepted.
    struct RefusingDisableOpener {
        sent: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    }

    #[async_trait::async_trait]
    impl crate::session_pool::SessionOpener for RefusingDisableOpener {
        async fn open(
            &self,
            _config: &SwitchConfig,
        ) -> Result<Box<dyn crate::vendors::SwitchVendor>, crate::vendors::traits::VendorError> {
            let mut vendor = crate::vendors::tests::MockVendor::new();
            vendor.expect_supports_session_reuse().returning(|| true);
            vendor.expect_disconnect().returning(|| Ok(()));
            let sent = self.sent.clone();
            vendor.expect_execute_raw_commands().returning(move |commands| {
                let mut sent = sent.lock().unwrap();
                sent.push(commands.to_vec());
                if sent.len() == 1 {
                    Err(crate::vendors::traits::VendorError::CommandError("the switch refused it".to_string()))
                } else {
                    Ok(vec![])
                }
            });
            Ok(Box::new(vendor))
        }
    }

    #[tokio::test]
    async fn test_poe_reset_turns_power_back_on_when_the_disable_fails() {
        let mut store = create_fortiswitch_test_store();
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        store.session_pool = crate::session_pool::SessionPool::new(
            std::sync::Arc::new(RefusingDisableOpener { sent: sent.clone() }),
            std::time::Duration::from_secs(30),
        );
        let switch_config = store.config.read().await.switches[0].clone();

        let result = poe_reset_impl(&store, "test-sw-forti", &switch_config, "1").await;

        let err = result.expect_err("a failed disable fails the reset");
        assert!(err.contains("the switch refused it"), "the cause must be reported: {err}");
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2, "a second command list must follow the failed disable: {sent:?}");
        assert!(
            sent[1].iter().any(|c| c.contains("poe-status enable")),
            "the follow-up must turn PoE back on (fail towards power): {:?}",
            sent[1]
        );
    }

    // ---- batch PoE ----

    use crate::api::poe_batch::{normalize_ports, run_in_chunks, PoeAction, CHUNK_PORTS};

    type PoeCall = Vec<String>;
    type PoeScript = std::sync::Arc<dyn Fn(usize, &[String]) -> Result<Vec<String>, crate::vendors::traits::VendorError> + Send + Sync>;

    /// Mock switch recording every PoE command list; `script(call_index, commands)` decides the outcome.
    struct PoeBatchOpener {
        calls: std::sync::Arc<std::sync::Mutex<Vec<PoeCall>>>,
        opens: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        script: PoeScript,
    }

    #[async_trait::async_trait]
    impl crate::session_pool::SessionOpener for PoeBatchOpener {
        async fn open(
            &self,
            _config: &SwitchConfig,
        ) -> Result<Box<dyn crate::vendors::SwitchVendor>, crate::vendors::traits::VendorError> {
            self.opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut vendor = crate::vendors::tests::MockVendor::new();
            vendor.expect_supports_session_reuse().returning(|| true);
            vendor.expect_disconnect().returning(|| Ok(()));
            vendor.expect_resume_session().returning(|| Ok(()));
            let calls = self.calls.clone();
            let script = self.script.clone();
            vendor.expect_execute_raw_commands().returning(move |commands| {
                let mut calls = calls.lock().unwrap();
                let index = calls.len();
                calls.push(commands.to_vec());
                script(index, commands)
            });
            Ok(Box::new(vendor))
        }
    }

    fn poe_batch_store(script: PoeScript) -> (ConfigStore, std::sync::Arc<std::sync::Mutex<Vec<PoeCall>>>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let mut store = create_fortiswitch_test_store();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let opens = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        store.session_pool = crate::session_pool::SessionPool::new(
            std::sync::Arc::new(PoeBatchOpener { calls: calls.clone(), opens: opens.clone(), script }),
            std::time::Duration::from_secs(30),
        );
        (store, calls, opens)
    }

    fn accept_all() -> PoeScript {
        std::sync::Arc::new(|_, _| Ok(vec![]))
    }

    fn ports(list: &[&str]) -> Vec<String> {
        list.iter().map(|p| p.to_string()).collect()
    }

    const READ_BACK: &str = "get switch poe inline";

    fn is_read_back(commands: &[String]) -> bool {
        commands.iter().any(|c| c == READ_BACK)
    }

    /// What `get switch poe inline` prints for ports with these settings.
    fn inline_output(settings: &[(&str, bool)]) -> String {
        let rows: String = settings
            .iter()
            .map(|(port, on)| format!("port{port}       {}   Searching   0.00   0.00   Low   0\r\n", if *on { "Enabled " } else { "Disabled" }))
            .collect();
        format!("Interface   Status    State\r\n-----\r\n{rows}\r\nS108FPTV21002683 # ")
    }

    /// Accepts every command and reads these settings back.
    fn accept_all_reading(settings: Vec<(&'static str, bool)>) -> PoeScript {
        std::sync::Arc::new(move |_, commands| {
            if is_read_back(commands) {
                Ok(vec![inline_output(&settings)])
            } else {
                Ok(vec![])
            }
        })
    }

    /// (stage, status, port) of every PoE event emitted while `body` ran, plus the batch summary.
    async fn collect_poe_events(rx: &mut tokio::sync::broadcast::Receiver<SseEvent>) -> (Vec<(String, String, String)>, Option<serde_json::Value>) {
        let mut stages = Vec::new();
        let mut summary = None;
        while let Ok(event) = rx.try_recv() {
            let json = serde_json::to_value(&event).unwrap();
            match json["event"].as_str() {
                Some("poe-set") | Some("poe-reset") => stages.push((
                    json["data"]["stage"].as_str().unwrap().to_string(),
                    json["data"]["status"].as_str().unwrap().to_string(),
                    json["data"]["port_id"].as_str().unwrap().to_string(),
                )),
                Some("poe-batch") => summary = Some(json["data"].clone()),
                _ => {}
            }
        }
        (stages, summary)
    }

    #[test]
    fn batch_ports_are_trimmed_deduplicated_and_bounded() {
        assert_eq!(normalize_ports(&ports(&[" 3 ", "port4", "3", "PORT4", "5"])).unwrap(), ports(&["3", "4", "5"]));
        assert!(normalize_ports(&[]).is_err(), "an empty list does nothing and is a mistake");
        assert!(normalize_ports(&ports(&["1", "  "])).is_err(), "a blank entry is a mistake");
        let too_many: Vec<String> = (1..=65).map(|n| n.to_string()).collect();
        assert!(normalize_ports(&too_many).is_err());
        let limit: Vec<String> = (1..=64).map(|n| n.to_string()).collect();
        assert_eq!(normalize_ports(&limit).unwrap().len(), 64);
    }

    #[tokio::test]
    async fn batch_request_names_every_port_without_poe_before_anything_runs() {
        let (store, calls, opens) = poe_batch_store(accept_all());

        let response = crate::api::poe_batch::poe_batch(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-forti".to_string()),
            axum::Json(crate::api::poe_batch::PoeBatchRequest { action: "off".into(), ports: ports(&["1", "99", "98"]) }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("99") && text.contains("98"), "all offending ports must be named: {text}");
        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing may run on a bad request");
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn batch_request_rejects_an_unknown_action_and_an_unknown_switch() {
        let (store, _calls, _opens) = poe_batch_store(accept_all());
        let call = |id: &str, action: &str| {
            crate::api::poe_batch::poe_batch(
                axum::extract::State(store.clone()),
                axum::extract::Path(id.to_string()),
                axum::Json(crate::api::poe_batch::PoeBatchRequest { action: action.into(), ports: ports(&["1"]) }),
            )
        };
        assert_eq!(call("test-sw-forti", "explode").await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(call("nope", "on").await.status(), StatusCode::NOT_FOUND);
        assert_eq!(call("test-sw-forti", "on").await.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn batch_off_runs_one_session_one_list_per_port_and_completes_each_port() {
        let (store, calls, opens) = poe_batch_store(accept_all_reading(vec![("1", false), ("2", false)]));
        let mut rx = store.events.subscribe();
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Off, &ports(&["1", "2"])).await;

        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 1, "one session for the whole batch");
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 3, "one list per port, then the read-back: {calls:?}");
            assert!(calls[0].iter().any(|c| c == "edit port1") && calls[0].iter().any(|c| c.contains("poe-status disable")));
            assert!(calls[1].iter().any(|c| c == "edit port2"));
            assert!(is_read_back(&calls[2]), "the setting is read back from the switch itself, in the same session");
        }
        assert!(outcomes.iter().all(|o| o.status == "completed" && o.detail.is_none()), "confirmed ports carry no note: {outcomes:?}");

        let (events, summary) = collect_poe_events(&mut rx).await;
        for port in ["1", "2"] {
            let mine: Vec<_> = events.iter().filter(|e| e.2 == port).collect();
            assert_eq!(mine.first().unwrap().0, "connecting");
            let last = mine.last().unwrap();
            assert_eq!((last.0.as_str(), last.1.as_str()), ("completed", "completed"), "{mine:?}");
            assert_eq!(mine.iter().filter(|e| e.1 != "in-progress").count(), 1, "exactly one terminal event per port");
        }
        let summary = summary.expect("a summary event");
        assert_eq!(summary["status"], "completed");
        assert_eq!(summary["completed"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn batch_reports_the_refused_port_and_keeps_going() {
        let script: PoeScript = std::sync::Arc::new(|_, commands| {
            if commands.iter().any(|c| c == "edit port2") {
                Err(crate::vendors::traits::VendorError::CommandError(format!(
                    "{} 'edit port2': Command fail. Return code 1",
                    crate::vendors::traits::COMMAND_REFUSED
                )))
            } else {
                Ok(vec![])
            }
        });
        let (store, calls, _opens) = poe_batch_store(script);
        let mut rx = store.events.subscribe();
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::On, &ports(&["1", "2", "3"])).await;

        assert_eq!(calls.lock().unwrap().iter().filter(|c| !is_read_back(c)).count(), 3, "the refusal of port 2 must not stop port 3");
        let status: Vec<&str> = outcomes.iter().map(|o| o.status.as_str()).collect();
        assert_eq!(status, ["completed", "failed", "completed"]);
        assert!(outcomes[1].detail.as_deref().unwrap().contains("Command fail"));
        let (_, summary) = collect_poe_events(&mut rx).await;
        let summary = summary.unwrap();
        assert_eq!(summary["status"], "failed");
        assert_eq!(summary["failed"][0]["port_id"], "2");
    }

    #[tokio::test]
    async fn batch_stops_on_a_lost_session_and_fails_the_rest_with_the_reason() {
        let script: PoeScript = std::sync::Arc::new(|index, _| {
            if index == 1 {
                Err(crate::vendors::traits::VendorError::CommandError("serial port closed".to_string()))
            } else {
                Ok(vec![])
            }
        });
        let (store, calls, _opens) = poe_batch_store(script);
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Off, &ports(&["1", "2", "3", "4"])).await;

        assert_eq!(calls.lock().unwrap().len(), 2, "a dead session must not be asked again");
        let status: Vec<&str> = outcomes.iter().map(|o| o.status.as_str()).collect();
        assert_eq!(status, ["completed", "failed", "failed", "failed"]);
        assert!(outcomes[3].detail.as_deref().unwrap().contains("serial port closed"), "{outcomes:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn batch_reset_turns_all_ports_off_waits_once_then_turns_all_on() {
        let (store, calls, _opens) = poe_batch_store(accept_all());
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Reset, &ports(&["1", "2"])).await;

        let calls = calls.lock().unwrap();
        let order: Vec<String> = calls
            .iter()
            .filter(|c| !is_read_back(c))
            .map(|c| {
                let port = c.iter().find(|x| x.starts_with("edit ")).unwrap().clone();
                let verb = if c.iter().any(|x| x.contains("disable")) { "off" } else { "on" };
                format!("{verb} {port}")
            })
            .collect();
        assert_eq!(order, ["off edit port1", "off edit port2", "on edit port1", "on edit port2"]);
        assert!(outcomes.iter().all(|o| o.status == "completed"), "{outcomes:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn batch_reset_powers_a_port_back_on_when_its_disable_failed() {
        let script: PoeScript = std::sync::Arc::new(|index, _| {
            if index == 0 {
                Err(crate::vendors::traits::VendorError::CommandError(format!("{} 'x'", crate::vendors::traits::COMMAND_REFUSED)))
            } else {
                Ok(vec![])
            }
        });
        let (store, calls, _opens) = poe_batch_store(script);
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Reset, &ports(&["1", "2"])).await;

        let calls = calls.lock().unwrap();
        assert!(calls[1].iter().any(|c| c == "edit port1") && calls[1].iter().any(|c| c.contains("poe-status enable")),
            "fail towards power right after the failed disable: {calls:?}");
        assert_eq!(outcomes[0].status, "failed");
        assert_eq!(outcomes[1].status, "completed");
    }

    #[tokio::test(start_paused = true)]
    async fn batch_waits_for_a_switch_that_applies_the_setting_a_moment_after_accepting_it() {
        // Measured on a FortiSwitch 108F: the first read-back right after the command still shows
        // the old setting, the next one (a couple of seconds later) the new one.
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = reads.clone();
        let script: PoeScript = std::sync::Arc::new(move |_, commands| {
            if is_read_back(commands) {
                let n = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(vec![inline_output(&[("2", n == 0)])])
            } else {
                Ok(vec![])
            }
        });
        let (store, _calls, _opens) = poe_batch_store(script);
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Off, &ports(&["2"])).await;

        assert_eq!(outcomes[0].status, "completed", "{outcomes:?}");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn batch_fails_a_port_whose_setting_did_not_change_on_the_switch() {
        // The switch accepted the commands, but port 3 still reads Enabled; port 4 really is Disabled.
        let (store, _calls, _opens) = poe_batch_store(accept_all_reading(vec![("3", true), ("4", false)]));
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Off, &ports(&["3", "4"])).await;

        assert_eq!(outcomes[0].status, "failed", "{outcomes:?}");
        assert!(outcomes[0].detail.as_deref().unwrap().contains("still enabled"), "{outcomes:?}");
        assert_eq!(outcomes[1].status, "completed", "{outcomes:?}");
        assert_eq!(outcomes[1].detail, None, "confirmed ports carry no note: {outcomes:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn single_port_poe_off_fails_when_the_switch_still_shows_it_enabled() {
        let (store, _calls, _opens) = poe_batch_store(accept_all_reading(vec![("1", true)]));
        let switch_config = store.config.read().await.switches[0].clone();

        let result = poe_set_impl(&store, "test-sw-forti", &switch_config, "1", false).await;

        let err = result.expect_err("an unchanged setting must not be reported as done");
        assert!(err.contains("still enabled"), "{err}");
    }

    #[tokio::test(start_paused = true)]
    async fn single_port_poe_off_is_done_when_the_switch_shows_it_disabled() {
        let (store, calls, _opens) = poe_batch_store(accept_all_reading(vec![("1", false)]));
        let switch_config = store.config.read().await.switches[0].clone();

        poe_set_impl(&store, "test-sw-forti", &switch_config, "port1", false).await.expect("confirmed");

        assert!(is_read_back(calls.lock().unwrap().last().unwrap()), "the setting is read back");
    }

    #[tokio::test(start_paused = true)]
    async fn single_port_reset_fails_when_the_port_is_not_back_on() {
        let (store, _calls, _opens) = poe_batch_store(accept_all_reading(vec![("2", false)]));
        let switch_config = store.config.read().await.switches[0].clone();

        let err = poe_reset_impl(&store, "test-sw-forti", &switch_config, "2").await.expect_err("still disabled");

        assert!(err.contains("still disabled"), "{err}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_large_batch_runs_in_chunks_that_finish_one_after_the_other() {
        let (store, calls, _opens) = poe_batch_store(accept_all_reading((1..=24).map(|n| (PORT_NAMES[n - 1], false)).collect()));
        let switch_config = store.config.read().await.switches[0].clone();
        let all: Vec<String> = (1..=(CHUNK_PORTS + 4)).map(|n| n.to_string()).collect();
        let mut rx = store.events.subscribe();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::Off, &all).await;

        assert_eq!(outcomes.len(), all.len());
        assert!(outcomes.iter().all(|o| o.status == "completed"), "{outcomes:?}");
        // One list per port plus one read-back per chunk (two chunks).
        assert_eq!(calls.lock().unwrap().len(), all.len() + 2);
        assert!(!store.status.is_currently_configuring("test-sw-forti").await, "the turn is released at the end");
        let (events, summary) = collect_poe_events(&mut rx).await;
        // The first chunk is over (terminal events sent, turn released) before the second one starts.
        let last_of_first = events.iter().rposition(|e| e.2 == CHUNK_PORTS.to_string() && e.1 != "in-progress").unwrap();
        let first_of_second = events.iter().position(|e| e.2 == (CHUNK_PORTS + 1).to_string()).unwrap();
        assert!(last_of_first < first_of_second, "chunks overlap: {events:?}");
        for port in &all {
            assert_eq!(events.iter().filter(|e| &e.2 == port && e.1 != "in-progress").count(), 1, "one terminal event for port {port}");
        }
        assert_eq!(summary.expect("one summary")["completed"].as_array().unwrap().len(), all.len());
    }

    const PORT_NAMES: [&str; 24] = [
        "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24",
    ];

    #[tokio::test(start_paused = true)]
    async fn batch_on_an_aruba_switch_reads_the_setting_back_with_its_own_command() {
        let script: PoeScript = std::sync::Arc::new(|_, commands| {
            if commands.iter().any(|c| c == "show power-over-ethernet brief") {
                Ok(vec![" 3      No   low      off     usage usage  0.0 W   0.0 W   Disabled     0   -  \r\n".to_string()])
            } else {
                Ok(vec![])
            }
        });
        let mut store = create_test_config_store();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        store.session_pool = crate::session_pool::SessionPool::new(
            std::sync::Arc::new(PoeBatchOpener { calls: calls.clone(), opens: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)), script }),
            std::time::Duration::from_secs(30),
        );
        let id = store.config.read().await.switches.iter().find(|s| s.model().supports_poe()).expect("a PoE switch").id.clone();
        let switch_config = store.config.read().await.switches.iter().find(|s| s.id == id).unwrap().clone();

        let off = run_in_chunks(&store, &id, &switch_config, PoeAction::Off, &ports(&["3"])).await;
        let on = run_in_chunks(&store, &id, &switch_config, PoeAction::On, &ports(&["3"])).await;

        assert_eq!((off[0].status.as_str(), off[0].detail.clone()), ("completed", None), "{off:?}");
        assert_eq!(on[0].status, "failed", "the switch still shows the port disabled: {on:?}");
        assert!(on[0].detail.as_deref().unwrap().contains("still disabled"), "{on:?}");
    }

    async fn poe_power_json(store: &ConfigStore, id: &str) -> (StatusCode, Value) {
        let response = crate::api::poe_power::get_poe_power(axum::extract::State(store.clone()), axum::extract::Path(id.to_string()))
            .await
            .into_response();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn poe_power_lists_watts_per_port_from_the_console() {
        let script: PoeScript = std::sync::Arc::new(|_, _| {
            Ok(vec![
                "port1       Enabled   Searching         0.00           0.00                   Low        0       \r\n\
port2       Enabled   Delivering        15.40          3.90                   Low        2       \r\n\
port3       Enabled   Delivering        7.00           2.10                   Low        1       \r\n"
                    .to_string(),
            ])
        });
        let (store, calls, _opens) = poe_batch_store(script);

        let (status, body) = poe_power_json(&store, "test-sw-forti").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(calls.lock().unwrap()[0], vec!["get switch poe inline".to_string()]);
        let ports = body["ports"].as_array().unwrap();
        assert_eq!(ports.len(), 3);
        assert_eq!(ports[1]["port_id"], "port2");
        assert_eq!(ports[1]["draw_watts"], 3.9);
        assert_eq!(ports[1]["class"], 2);
        assert!((body["total_draw_watts"].as_f64().unwrap() - 6.0).abs() < 1e-9, "{body}");
        assert!(!store.status.is_currently_configuring("test-sw-forti").await, "the turn is released");
    }

    #[tokio::test]
    async fn poe_power_says_so_when_the_switch_prints_no_listing() {
        let (store, _calls, _opens) = poe_batch_store(accept_all());
        let (status, body) = poe_power_json(&store, "test-sw-forti").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    }

    #[tokio::test]
    async fn poe_power_refuses_unknown_switches_and_models_without_poe() {
        let (store, _calls, _opens) = poe_batch_store(accept_all());
        assert_eq!(poe_power_json(&store, "nope").await.0, StatusCode::NOT_FOUND);
        store.config.write().await.switches[0].model = Some(SwitchModel::Fortiswitch124E);
        assert_eq!(poe_power_json(&store, "test-sw-forti").await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test(start_paused = true)]
    async fn batch_on_a_cisco_switch_enters_the_interface_and_reads_the_setting_back() {
        let script: PoeScript = std::sync::Arc::new(|_, commands| {
            if commands.iter().any(|c| c == "show power inline") {
                Ok(vec!["Gi1/0/3   off    off        0.0     n/a                 n/a   60.0 \r\n".to_string()])
            } else {
                Ok(vec![])
            }
        });
        let mut store = create_test_config_store();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        store.session_pool = crate::session_pool::SessionPool::new(
            std::sync::Arc::new(PoeBatchOpener { calls: calls.clone(), opens: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)), script }),
            std::time::Duration::from_secs(30),
        );
        let switch_config = store.config.read().await.switches.iter().find(|s| s.id == "test-sw-02").unwrap().clone();

        let off = run_in_chunks(&store, "test-sw-02", &switch_config, PoeAction::Off, &ports(&["3"])).await;
        let on = run_in_chunks(&store, "test-sw-02", &switch_config, PoeAction::On, &ports(&["3"])).await;

        assert_eq!((off[0].status.as_str(), off[0].detail.clone()), ("completed", None), "{off:?}");
        assert_eq!(on[0].status, "failed", "the switch still shows the interface off: {on:?}");
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0], vec!["configure terminal", "interface GigabitEthernet1/0/3", "power inline never", "end"]);
    }

    #[tokio::test]
    async fn batch_without_a_readable_setting_completes_with_a_not_confirmed_note() {
        // The read-back prints nothing usable (accept_all returns no output at all).
        let (store, _calls, _opens) = poe_batch_store(accept_all());
        let switch_config = store.config.read().await.switches[0].clone();

        let outcomes = run_in_chunks(&store, "test-sw-forti", &switch_config, PoeAction::On, &ports(&["3"])).await;

        assert_eq!(outcomes[0].status, "completed");
        assert!(outcomes[0].detail.as_deref().unwrap().starts_with("not confirmed"), "{outcomes:?}");
    }

    // ---- /metrics ----

    async fn metrics_text(store: &ConfigStore) -> (StatusCode, String, String) {
        let response = crate::api::metrics::get_metrics(axum::extract::State(store.clone())).await.into_response();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let content_type = parts.headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        (parts.status, content_type, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn poe_entry(name: &str, link: &str, admin: Option<&str>, state: Option<&str>) -> crate::models::PortStatusEntry {
        crate::models::PortStatusEntry {
            port_id: name.into(),
            link_status: Some(link.into()),
            poe_admin: admin.map(String::from),
            poe_status: state.map(String::from),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn metrics_publish_the_cached_port_facts_without_asking_the_switch() {
        let (store, _calls, opens) = poe_batch_store(accept_all());
        store.port_status_cache.write().await.insert(
            "test-sw-forti".to_string(),
            crate::config::CachedPortStatus {
                entries: vec![
                    poe_entry("port1", "up", Some("enabled"), Some("delivering")),
                    poe_entry("port2", "down", Some("disabled"), Some("disabled")),
                    poe_entry("internal", "up", None, None),
                ],
                raw_output: String::new(),
                fetched_at: chrono::Utc::now() - chrono::Duration::seconds(12),
                generation_id: uuid::Uuid::new_v4(),
            },
        );

        let (status, content_type, body) = metrics_text(&store).await;

        assert_eq!(status, StatusCode::OK);
        assert!(content_type.starts_with("text/plain"), "{content_type}");
        for line in [
            r#"switch_port_link_up{switch="test-sw-forti",port="port1"} 1"#,
            r#"switch_port_link_up{switch="test-sw-forti",port="port2"} 0"#,
            r#"switch_port_poe_admin_enabled{switch="test-sw-forti",port="port1"} 1"#,
            r#"switch_port_poe_admin_enabled{switch="test-sw-forti",port="port2"} 0"#,
            r#"switch_port_poe_state{switch="test-sw-forti",port="port1",state="delivering"} 1"#,
            r#"switch_port_poe_state{switch="test-sw-forti",port="port1",state="searching"} 0"#,
            r#"switch_port_poe_state{switch="test-sw-forti",port="port2",state="disabled"} 1"#,
        ] {
            assert!(body.contains(line), "missing {line}\n{body}");
        }
        assert!(!body.contains(r#"port="internal",state"#) && !body.contains(r#"poe_admin_enabled{switch="test-sw-forti",port="internal""#),
            "a port without PoE facts has no PoE series:\n{body}");
        let age_line = body.lines().find(|l| l.starts_with("switch_port_status_age_seconds{")).expect("age series");
        let age: f64 = age_line.rsplit(' ').next().unwrap().parse().unwrap();
        assert!((12.0..60.0).contains(&age), "{age_line}");
        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 0, "a scrape never opens a console session");
    }

    #[tokio::test]
    async fn metrics_are_empty_for_a_switch_without_cached_data_rather_than_zero() {
        let store = create_fortiswitch_test_store();

        let (status, _, body) = metrics_text(&store).await;

        assert_eq!(status, StatusCode::OK);
        assert!(!body.contains("test-sw-forti"), "no data means no series, not zeros:\n{body}");
    }

    #[tokio::test(start_paused = true)]
    async fn metrics_publish_a_console_turn_only_once_it_is_overdue() {
        let store = create_fortiswitch_test_store();
        let held = store.status.try_acquire_configuring("test-sw-forti".to_string()).await.unwrap();
        let series = r#"switch_console_turn_overdue_seconds{switch="test-sw-forti"}"#;

        let (_, _, body) = metrics_text(&store).await;
        assert!(!body.contains(series), "{body}");

        tokio::time::sleep(std::time::Duration::from_secs(15 * 60)).await;
        let (_, _, body) = metrics_text(&store).await;
        assert!(body.contains(&format!("{series} 900")), "{body}");

        held.release().await;
        let (_, _, body) = metrics_text(&store).await;
        assert!(!body.contains(series), "{body}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_switch_can_set_its_own_overdue_threshold_and_a_change_applies_to_the_next_turn() {
        let store = create_fortiswitch_test_store();
        store.config.write().await.switches[0].settings.turn_warn_after_secs = 120;
        let series = r#"switch_console_turn_overdue_seconds{switch="test-sw-forti"}"#;

        let held = store.status.try_acquire_configuring("test-sw-forti".to_string()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(119)).await;
        assert!(!metrics_text(&store).await.2.contains(series));
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(metrics_text(&store).await.2.contains(&format!("{series} 120")));
        held.release().await;

        store.config.write().await.switches[0].settings.turn_warn_after_secs = 1200;
        let _held = store.status.try_acquire_configuring("test-sw-forti".to_string()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(900)).await;
        assert!(!metrics_text(&store).await.2.contains(series));
    }

    #[tokio::test]
    async fn metrics_publish_poe_class_and_the_fault_counters() {
        let store = create_fortiswitch_test_store();
        let mut port = poe_entry("port1", "up", Some("enabled"), Some("delivering"));
        port.poe_class = Some(3);
        port.poe_counters = Some(crate::models::PoeCounters { mps_absent: 5, invalid_signature: 1, power_denied: 2, overload: 7, short: 4 });
        store.port_status_cache.write().await.insert(
            "test-sw-forti".to_string(),
            crate::config::CachedPortStatus {
                entries: vec![port, poe_entry("port2", "down", Some("enabled"), Some("searching"))],
                raw_output: String::new(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );

        let (_, _, body) = metrics_text(&store).await;

        for line in [
            r#"switch_port_poe_class{switch="test-sw-forti",port="port1"} 3"#,
            r#"switch_port_poe_mps_absent_total{switch="test-sw-forti",port="port1"} 5"#,
            r#"switch_port_poe_invalid_signature_total{switch="test-sw-forti",port="port1"} 1"#,
            r#"switch_port_poe_power_denied_total{switch="test-sw-forti",port="port1"} 2"#,
            r#"switch_port_poe_overload_total{switch="test-sw-forti",port="port1"} 7"#,
            r#"switch_port_poe_short_total{switch="test-sw-forti",port="port1"} 4"#,
        ] {
            assert!(body.contains(line), "missing {line}\n{body}");
        }
        assert!(!body.contains(r#"switch_port_poe_class{switch="test-sw-forti",port="port2""#), "no class means no series:\n{body}");
    }

    // ---- link traps ----

    use async_snmp::{Oid, Value as SnmpValue, VarBind};
    use crate::traps::{link_trap, LinkState};

    fn link_down_oid() -> Oid {
        Oid::from_slice(&[1, 3, 6, 1, 6, 3, 1, 1, 5, 3])
    }

    fn link_up_oid() -> Oid {
        Oid::from_slice(&[1, 3, 6, 1, 6, 3, 1, 1, 5, 4])
    }

    /// The varbinds a FortiSwitch 108F puts in a linkDown/linkUp trap (recorded with snmptrapd).
    fn link_varbinds(index: u32, descr: &str, oper: i32) -> Vec<VarBind> {
        vec![
            VarBind::new(Oid::from_slice(&[1, 3, 6, 1, 2, 1, 2, 2, 1, 1, index]), SnmpValue::Integer(index as i32)),
            VarBind::new(Oid::from_slice(&[1, 3, 6, 1, 2, 1, 2, 2, 1, 2, index]), SnmpValue::OctetString(descr.as_bytes().to_vec().into())),
            VarBind::new(Oid::from_slice(&[1, 3, 6, 1, 2, 1, 2, 2, 1, 8, index]), SnmpValue::Integer(oper)),
        ]
    }

    #[test]
    fn link_traps_are_recognised_with_the_port_name_from_the_trap() {
        let down = link_trap(&link_down_oid(), &link_varbinds(9, "port9", 2)).expect("linkDown");
        assert_eq!((down.state, down.port.as_str()), (LinkState::Down, "port9"));
        let up = link_trap(&link_up_oid(), &link_varbinds(9, "port9", 1)).expect("linkUp");
        assert_eq!(up.state, LinkState::Up);
        // Without ifDescr the interface number is all there is.
        let bare = link_trap(&link_up_oid(), &link_varbinds(9, "port9", 1)[..1]).expect("linkUp");
        assert_eq!(bare.port, "9");
        // The config-change trap the switch sends on every change is not a link event.
        assert!(link_trap(&Oid::from_slice(&[1, 3, 6, 1, 2, 1, 47, 2, 0, 1]), &[]).is_none());
    }

    #[tokio::test]
    async fn a_link_trap_from_a_known_switch_is_counted_and_published_and_other_sources_are_ignored() {
        let store = create_fortiswitch_test_store();
        store.config.write().await.switches[0].management_ip = Some("127.0.0.1".to_string());
        let mut rx = store.events.subscribe();

        crate::traps::handle_link_trap(&store, "127.0.0.1".parse().unwrap(), &link_down_oid(), &link_varbinds(9, "port9", 2)).await;
        crate::traps::handle_link_trap(&store, "127.0.0.1".parse().unwrap(), &link_down_oid(), &link_varbinds(9, "port9", 2)).await;
        crate::traps::handle_link_trap(&store, "127.0.0.1".parse().unwrap(), &link_up_oid(), &link_varbinds(9, "port9", 1)).await;
        crate::traps::handle_link_trap(&store, "203.0.113.9".parse().unwrap(), &link_down_oid(), &link_varbinds(9, "port9", 2)).await;

        let counts = store.link_traps.lock().unwrap().get(&("test-sw-forti".to_string(), "9".to_string())).cloned().expect("counted");
        assert_eq!((counts.down, counts.up, counts.last_state.as_str()), (2, 1, "up"));
        assert_eq!(store.link_traps.lock().unwrap().len(), 1, "a trap from an unknown address counts nowhere");
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            let json = serde_json::to_value(&event).unwrap();
            if json["event"] == "link-change" {
                events.push((json["data"]["port_id"].as_str().unwrap().to_string(), json["data"]["state"].as_str().unwrap().to_string()));
            }
        }
        assert_eq!(events, vec![("port9".to_string(), "down".to_string()), ("port9".to_string(), "down".to_string()), ("port9".to_string(), "up".to_string())]);
    }

    #[tokio::test]
    async fn a_trap_sent_over_udp_reaches_the_counters() {
        let store = create_fortiswitch_test_store();
        store.config.write().await.switches[0].management_ip = Some("127.0.0.1".to_string());
        let receiver = async_snmp::NotificationReceiver::bind("127.0.0.1:0").await.expect("bind");
        let addr = receiver.local_addr();
        let serving = tokio::spawn(crate::traps::serve(store.clone(), receiver));

        let client = async_snmp::Client::builder((addr.ip().to_string(), addr.port()), async_snmp::Auth::v2c("public"))
            .connect()
            .await
            .expect("client");
        client.send_trap(&link_down_oid(), 1234, link_varbinds(5, "port5", 2)).await.expect("send");

        let mut seen = false;
        for _ in 0..50 {
            if store.link_traps.lock().unwrap().contains_key(&("test-sw-forti".to_string(), "5".to_string())) {
                seen = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        serving.abort();
        assert!(seen, "the trap never arrived");
        assert_eq!(store.link_traps.lock().unwrap()[&("test-sw-forti".to_string(), "5".to_string())].down, 1);
    }

    #[tokio::test]
    async fn poe_read_and_metrics_show_the_link_trap_counts() {
        let store = store_with_admin_enabled_in_the_snmp_cache().await;
        store.config.write().await.switches[0].management_ip = Some("127.0.0.1".to_string());
        crate::traps::handle_link_trap(&store, "127.0.0.1".parse().unwrap(), &link_down_oid(), &link_varbinds(1, "port1", 2)).await;
        crate::traps::handle_link_trap(&store, "127.0.0.1".parse().unwrap(), &link_up_oid(), &link_varbinds(1, "port1", 1)).await;
        crate::traps::handle_link_trap(&store, "127.0.0.1".parse().unwrap(), &link_down_oid(), &link_varbinds(1, "port1", 2)).await;

        let (_, _, body) = poe_json(&store, Some("1")).await;
        assert_eq!(body["port"]["link_traps"]["down"], 2, "{body}");
        assert_eq!(body["port"]["link_traps"]["up"], 1);
        let (_, _, metrics) = metrics_text(&store).await;
        assert!(metrics.contains(r#"switch_port_link_traps_total{switch="test-sw-forti",port="port1",state="down"} 2"#), "{metrics}");
        assert!(metrics.contains(r#"switch_port_link_traps_total{switch="test-sw-forti",port="port1",state="up"} 1"#), "{metrics}");
    }

    // ---- SNMP community secrets through the API ----

    #[tokio::test]
    async fn test_desired_config_round_trip_keeps_a_file_secret_out_of_responses() {
        let dir = tempfile::tempdir().unwrap();
        let secret_file = dir.path().join("snmp-ro");
        std::fs::write(&secret_file, "api-secret-11\n").unwrap();
        let store = create_test_config_store();
        let app = api::create_router(store.clone());

        // Start from the switch as the API shows it, point its SNMP at a file.
        let get = Request::builder().uri("/switches/test-sw-01/desired-config").body(Body::empty()).unwrap();
        let response = app.clone().oneshot(get).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let mut switch: Value = serde_json::from_slice(&body).unwrap();
        switch["snmp"] = serde_json::json!({
            "communities": [{"name_file": secret_file.to_str().unwrap(), "access": "operator"}],
            "trap_receivers": [],
            "enabled_traps": []
        });
        let put = Request::builder()
            .method("PUT")
            .uri("/switches/test-sw-01/desired-config")
            .header("content-type", "application/json")
            .body(Body::from(switch.to_string()))
            .unwrap();
        let response = app.clone().oneshot(put).await.unwrap();
        let status = response.status();
        let put_body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(status, StatusCode::OK, "PUT failed: {}", String::from_utf8_lossy(&put_body));
        assert!(!String::from_utf8_lossy(&put_body).contains("api-secret-11"), "PUT response leaked the secret");

        // The runtime config has the value (it is what gets applied)...
        let runtime = store.config.read().await;
        assert_eq!(runtime.switches[0].snmp.as_ref().unwrap().communities[0].name, "api-secret-11");
        drop(runtime);

        // ...but reading the desired config back shows only the reference.
        let get = Request::builder().uri("/switches/test-sw-01/desired-config").body(Body::empty()).unwrap();
        let response = app.oneshot(get).await.unwrap();
        let text = String::from_utf8(axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
        assert!(text.contains("name_file"), "reference missing: {text}");
        assert!(!text.contains("api-secret-11"), "GET desired-config leaked the secret: {text}");
    }

    #[tokio::test]
    async fn test_preview_diff_masks_registered_secrets_read_back_from_the_switch() {
        crate::secrets::register_secret("preview-secret-12");
        let store = create_test_config_store(); // test-sw-01 has no SNMP desired
        let current_state = crate::models::SwitchState {
            snmp: Some(crate::models::SnmpConfig {
                communities: vec![crate::models::SnmpCommunity::new("preview-secret-12", crate::models::SnmpAccess::Operator)],
                trap_receivers: vec![],
                enabled_traps: vec![], reads: None,
            }),
            ..Default::default()
        };

        let response = preview_diff(
            axum::extract::State(store),
            axum::extract::Path("test-sw-01".to_string()),
            axum::Json(PreviewDiffRequest { current_state: Some(current_state) }),
        )
        .await
        .map(IntoResponse::into_response)
        .unwrap_or_else(IntoResponse::into_response);
        assert_eq!(response.status(), StatusCode::OK);

        let text = String::from_utf8(axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
        assert!(text.contains("communities_to_remove"), "expected the community removal in the diff: {text}");
        assert!(!text.contains("preview-secret-12"), "preview-diff leaked a registered secret: {text}");
    }

    // ---- ?source=snmp|console|auto ----

    use crate::models::{SnmpAccess, SnmpCommunity, SnmpConfig, SnmpReads, SnmpReadsMode};
    use crate::snmp::testing::{agent_serving, lab_agent_rows};

    /// The FortiSwitch test store with `snmp.reads` pointing at `snmp_port` on
    /// 127.0.0.1 and a pool whose console sessions are counted mock vendors.
    async fn forti_store_with_snmp(snmp_port: u16, mode: SnmpReadsMode) -> (ConfigStore, std::sync::Arc<LookupOpener>) {
        let mut store = create_fortiswitch_test_store();
        {
            let mut config = store.config.write().await;
            let switch = &mut config.switches[0];
            switch.management_ip = Some("127.0.0.1".to_string());
            switch.settings.snmp_port = snmp_port;
            switch.snmp = Some(SnmpConfig {
                communities: vec![],
                trap_receivers: vec![],
                enabled_traps: vec![],
                reads: Some(SnmpReads {
                    mode,
                    community: Some(SnmpCommunity::new("public", SnmpAccess::Operator)),
                }),
            });
        }
        let opener = lookup_opener();
        store.session_pool = crate::session_pool::SessionPool::new(opener.clone(), std::time::Duration::from_secs(30));
        (store, opener)
    }

    async fn port_status_with(store: &ConfigStore, source: DataSource) -> (StatusCode, axum::http::HeaderMap, Value) {
        let response = get_port_status(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-forti".to_string()),
            axum::extract::Query(PortStatusQuery { fresh: true, max_age_seconds: None, source }),
            None,
        )
        .await
        .into_response();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn header<'a>(headers: &'a axum::http::HeaderMap, name: &str) -> Option<&'a str> {
        headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// A UDP port nothing answers on (the socket is kept alive by the caller).
    async fn silent_port() -> (u16, tokio::net::UdpSocket) {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        (socket.local_addr().unwrap().port(), socket)
    }

    #[tokio::test]
    async fn auto_reads_port_status_over_snmp_without_touching_the_console() {
        use std::sync::atomic::Ordering;
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        let (status, headers, body) = port_status_with(&store, DataSource::Auto).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("snmp"));
        assert_eq!(body["entries"].as_array().unwrap().len(), 11);
        assert_eq!(opener.opens.load(Ordering::SeqCst), 0, "SNMP needs no console session");
        assert_eq!(store.port_status_cache.read().await["test-sw-forti"].entries.len(), 11, "the answer is cached");
    }

    #[tokio::test]
    async fn snmp_port_status_refresh_updates_the_cache_even_while_the_console_is_busy() {
        use std::sync::atomic::Ordering;
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;
        let busy = store.status.try_acquire_configuring("test-sw-forti".to_string()).await.expect("turn is free");

        refresh_snmp_port_status_once(&store).await;

        assert_eq!(store.port_status_cache.read().await["test-sw-forti"].entries.len(), 11);
        assert_eq!(opener.opens.load(Ordering::SeqCst), 0, "SNMP needs no console session");
        assert!(store.status.is_currently_configuring("test-sw-forti").await, "the busy turn must be left alone");
        busy.release().await;
    }

    #[tokio::test]
    async fn snmp_port_status_refresh_skips_switches_without_snmp_reads() {
        let store = create_fortiswitch_test_store();

        refresh_snmp_port_status_once(&store).await;

        assert!(store.port_status_cache.read().await.is_empty());
    }

    #[tokio::test]
    async fn the_snmp_refresher_also_caches_the_poe_unit_totals_and_poe_read_and_metrics_show_them() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        refresh_snmp_port_status_once(&store).await;

        let unit = store.poe_unit_cache.read().await["test-sw-forti"].unit.clone();
        assert_eq!((unit.budget_watts, unit.consumption_watts), (Some(65), Some(0)));
        let (_, _, body) = poe_json(&store, None).await;
        assert_eq!(body["unit"]["budget_watts"], 65, "{body}");
        let (_, _, metrics) = metrics_text(&store).await;
        assert!(metrics.contains(r#"switch_poe_budget_watts{switch="test-sw-forti"} 65"#), "{metrics}");
        assert!(metrics.contains(r#"switch_poe_consumption_watts{switch="test-sw-forti"} 0"#), "{metrics}");
    }

    #[tokio::test]
    async fn metrics_count_the_rewalks_a_short_snmp_table_caused() {
        // A serving agent that is hit by overlapping walks answers short; the gate then walks again.
        // Here only the bookkeeping is checked: the counter starts at zero for a healthy switch.
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;
        refresh_snmp_port_status_once(&store).await;

        let (_, _, metrics) = metrics_text(&store).await;

        assert!(metrics.contains(r#"switch_snmp_rewalks_total{switch="test-sw-forti"} 0"#), "{metrics}");
    }

    #[tokio::test]
    async fn auto_falls_back_to_the_console_when_snmp_does_not_answer_and_says_so() {
        use std::sync::atomic::Ordering;
        let (port, _silent) = silent_port().await;
        let (store, opener) = forti_store_with_snmp(port, SnmpReadsMode::Auto).await;

        let (status, headers, body) = port_status_with(&store, DataSource::Auto).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("console"));
        assert!(header(&headers, "x-data-source-fallback").is_some(), "the fallback must be visible: {headers:?}");
        assert_eq!(body["raw_output"], "raw port status");
        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn source_console_skips_snmp_even_when_it_is_enabled() {
        use std::sync::atomic::Ordering;
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        let (status, headers, _) = port_status_with(&store, DataSource::Console).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("console"));
        assert!(header(&headers, "x-data-source-fallback").is_none(), "nothing fell back");
        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn auto_with_reads_off_uses_the_console_without_a_fallback_note() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Off).await;

        let (status, headers, _) = port_status_with(&store, DataSource::Auto).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("console"));
        assert!(header(&headers, "x-data-source-fallback").is_none());
    }

    #[tokio::test]
    async fn source_snmp_without_reads_enabled_is_a_clear_client_error() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Off).await;

        let (status, _, body) = port_status_with(&store, DataSource::Snmp).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("snmp.reads"), "unhelpful error: {body}");
    }

    #[tokio::test]
    async fn source_snmp_that_fails_is_an_error_not_a_silent_console_fallback() {
        use std::sync::atomic::Ordering;
        let (port, _silent) = silent_port().await;
        let (store, opener) = forti_store_with_snmp(port, SnmpReadsMode::Auto).await;

        let (status, _, body) = port_status_with(&store, DataSource::Snmp).await;

        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(body["error"].is_string());
        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 0, "no fallback when SNMP was demanded");
    }

    #[tokio::test]
    async fn the_refresher_reads_port_status_over_snmp_and_only_the_mac_table_over_the_console() {
        use std::sync::atomic::Ordering;
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        refresh_all_lookups_once(&store).await;

        assert_eq!(store.port_status_cache.read().await["test-sw-forti"].entries.len(), 11);
        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 0, "port status did not use the console");
        assert_eq!(opener.mac_calls.load(Ordering::SeqCst), 1, "the mac-table still does (it needs VLANs)");
    }

    #[tokio::test]
    async fn the_refresher_falls_back_to_the_console_for_port_status_when_snmp_fails() {
        use std::sync::atomic::Ordering;
        let (port, _silent) = silent_port().await;
        let (store, opener) = forti_store_with_snmp(port, SnmpReadsMode::Auto).await;

        refresh_all_lookups_once(&store).await;

        assert_eq!(opener.port_calls.load(Ordering::SeqCst), 1);
        assert!(store.port_status_cache.read().await.contains_key("test-sw-forti"));
    }

    async fn poe_json(store: &ConfigStore, port: Option<&str>) -> (StatusCode, axum::http::HeaderMap, Value) {
        let response = match port {
            None => get_poe(axum::extract::State(store.clone()), axum::extract::Path("test-sw-forti".to_string()))
                .await
                .into_response(),
            Some(p) => get_poe_port(
                axum::extract::State(store.clone()),
                axum::extract::Path(("test-sw-forti".to_string(), p.to_string())),
            )
            .await
            .into_response(),
        };
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn poe_read_lists_only_poe_ports_with_setting_and_power_state() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        let (status, headers, body) = poe_json(&store, None).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("snmp"));
        assert!(headers.get("etag").is_none(), "the body also holds in-memory state, so the cache validator would lie");
        let ports = body["ports"].as_array().unwrap();
        assert_eq!(ports.len(), 10, "ports 1-10 carry PoE for the 124F model; `internal` has none: {body}");
        assert!(ports.iter().all(|p| p["port_id"] != "internal"));
        assert_eq!(ports[0]["port_id"], "port1");
        assert_eq!(ports[0]["poe_admin"], "enabled");
        assert_eq!(ports[0]["poe_status"], "searching");
        assert!(ports[0]["last_operation"].is_null());
        assert_eq!(opener.opens.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn poe_read_over_the_console_still_lists_the_ports_and_their_last_operation() {
        // Console output has no PoE fields, so every PoE field is null, but the port list and
        // the in-memory operation must not depend on SNMP.
        let store = create_fortiswitch_test_store();
        store.port_status_cache.write().await.insert(
            "test-sw-forti".to_string(),
            crate::config::CachedPortStatus {
                entries: vec![
                    crate::models::PortStatusEntry { port_id: "port1".into(), link_status: Some("up".into()), ..Default::default() },
                    crate::models::PortStatusEntry { port_id: "internal".into(), ..Default::default() },
                ],
                raw_output: String::new(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );
        store.emit_event(crate::config::SseEvent::PoeSet {
            switch_id: "test-sw-forti".into(),
            port_id: "1".into(),
            action: "off".into(),
            stage: "failed".into(),
            detail: Some("refused".into()),
            status: None,
        });

        let (status, _, body) = poe_json(&store, None).await;

        assert_eq!(status, StatusCode::OK);
        let ports = body["ports"].as_array().unwrap();
        assert_eq!(ports.len(), 1, "only PoE ports are listed: {body}");
        assert!(ports[0]["poe_admin"].is_null() && ports[0]["poe_status"].is_null());
        assert_eq!(ports[0]["last_operation"]["status"], "failed");
    }

    async fn store_with_admin_enabled_in_the_snmp_cache() -> ConfigStore {
        let store = create_fortiswitch_test_store();
        store.port_status_cache.write().await.insert(
            "test-sw-forti".to_string(),
            crate::config::CachedPortStatus {
                entries: vec![crate::models::PortStatusEntry {
                    port_id: "port1".into(),
                    link_status: Some("up".into()),
                    poe_admin: Some("enabled".into()),
                    poe_status: Some("searching".into()),
                    ..Default::default()
                }],
                raw_output: String::new(),
                fetched_at: chrono::Utc::now(),
                generation_id: uuid::Uuid::new_v4(),
            },
        );
        store
    }

    #[tokio::test]
    async fn poe_read_shows_the_confirmed_setting_while_the_snmp_agent_still_lags() {
        // The 108F's agent shows a PoE change ~30 s late; the batch has just confirmed it on the console.
        let store = store_with_admin_enabled_in_the_snmp_cache().await;
        store.emit_event(crate::config::SseEvent::PoeSet {
            switch_id: "test-sw-forti".into(),
            port_id: "1".into(),
            action: "off".into(),
            stage: "completed".into(),
            detail: None,
            status: None,
        });

        let (_, _, body) = poe_json(&store, Some("1")).await;

        assert_eq!(body["port"]["poe_admin"], "disabled", "{body}");
        assert_eq!(body["port"]["poe_admin_from"], "last_operation");
    }

    #[tokio::test]
    async fn poe_read_trusts_snmp_again_once_the_agent_has_caught_up() {
        let store = store_with_admin_enabled_in_the_snmp_cache().await;
        store.poe_operations.lock().unwrap().insert(
            ("test-sw-forti".to_string(), "1".to_string()),
            crate::config::PoeOperation {
                action: "off".into(),
                status: "completed".into(),
                detail: None,
                at: chrono::Utc::now() - chrono::Duration::seconds(120),
            },
        );

        let (_, _, body) = poe_json(&store, Some("1")).await;

        assert_eq!(body["port"]["poe_admin"], "enabled", "an old operation no longer overrides what the switch reports: {body}");
        assert!(body["port"]["poe_admin_from"].is_null());
    }

    #[tokio::test]
    async fn poe_read_includes_class_and_counters_when_the_switch_reports_them() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        let (status, _, body) = poe_json(&store, Some("2")).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["port"]["poe_class"], 0);
        assert_eq!(body["port"]["poe_counters"]["overload"], 0);
        assert_eq!(body["port"]["poe_counters"]["mps_absent"], 0);
    }

    #[tokio::test]
    async fn poe_read_for_one_port_accepts_the_short_and_the_long_name() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        for name in ["3", "port3"] {
            let (status, _, body) = poe_json(&store, Some(name)).await;
            assert_eq!(status, StatusCode::OK, "{name}: {body}");
            assert_eq!(body["port"]["port_id"], "port3");
        }
        let (status, _, _) = poe_json(&store, Some("99")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn poe_read_refuses_a_model_without_poe() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;
        store.config.write().await.switches[0].model = Some(SwitchModel::Fortiswitch124E);

        let (status, _, body) = poe_json(&store, None).await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    #[tokio::test]
    async fn poe_read_for_an_unknown_switch_is_404() {
        let store = create_fortiswitch_test_store();
        let response = get_poe(axum::extract::State(store), axum::extract::Path("nope".to_string())).await.into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn last_operation_follows_the_poe_events_of_a_port() {
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, _opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;
        let set = |stage: &str, detail: Option<&str>| {
            store.emit_event(crate::config::SseEvent::PoeSet {
                switch_id: "test-sw-forti".into(),
                port_id: "2".into(),
                action: "off".into(),
                stage: stage.into(),
                detail: detail.map(String::from),
                status: None,
            })
        };

        set("connecting", None);
        set("setting", None);
        let (_, _, body) = poe_json(&store, Some("2")).await;
        assert_eq!(body["port"]["last_operation"]["status"], "in-progress");
        assert_eq!(body["port"]["last_operation"]["action"], "off");

        set("done", None);
        let (_, _, body) = poe_json(&store, Some("2")).await;
        assert_eq!(body["port"]["last_operation"]["status"], "completed");

        store.emit_event(crate::config::SseEvent::PoeReset {
            switch_id: "test-sw-forti".into(),
            port_id: "port2".into(),
            stage: "failed".into(),
            detail: Some("the switch refused it".into()),
            status: None,
        });
        let (_, _, body) = poe_json(&store, Some("2")).await;
        assert_eq!(body["port"]["last_operation"]["status"], "failed");
        assert_eq!(body["port"]["last_operation"]["action"], "reset");
        assert_eq!(body["port"]["last_operation"]["detail"], "the switch refused it");
        let (_, _, other) = poe_json(&store, Some("3")).await;
        assert!(other["port"]["last_operation"].is_null(), "other ports are unaffected");
    }

    async fn mac_table_with(store: &ConfigStore, source: DataSource) -> (StatusCode, axum::http::HeaderMap, Value) {
        let response = get_mac_table(
            axum::extract::State(store.clone()),
            axum::extract::Path("test-sw-forti".to_string()),
            axum::extract::Query(MacTableQuery { fresh: true, max_age_seconds: None, source }),
            None,
        )
        .await
        .into_response();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn the_mac_table_over_snmp_is_explicit_only_and_has_no_vlan() {
        use std::sync::atomic::Ordering;
        let (addr, _agent) = agent_serving(lab_agent_rows()).await;
        let (store, opener) = forti_store_with_snmp(addr.port(), SnmpReadsMode::Auto).await;

        let (status, headers, body) = mac_table_with(&store, DataSource::Snmp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("snmp"));
        assert_eq!(body["entries"].as_array().unwrap().len(), 3);
        assert!(body["entries"][0]["vlan_id"].is_null());
        assert_eq!(opener.mac_calls.load(Ordering::SeqCst), 0);
        assert!(!store.mac_table_cache.read().await.contains_key("test-sw-forti"), "VLAN-less data must not be cached for auto callers");

        // `auto` keeps using the console: only it can say which VLAN a MAC is on.
        let (status, headers, _) = mac_table_with(&store, DataSource::Auto).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&headers, "x-data-source"), Some("console"));
        assert_eq!(opener.mac_calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn status_endpoint_list_gains_the_forwarded_prefix() {
    let app = crate::api::create_router(create_test_config_store_async().await);
    let req = Request::builder()
        .uri("/api/status")
        .header("x-forwarded-prefix", "/switch-configurator-api")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let endpoints = json["api"]["endpoints"].as_array().unwrap();
    assert!(!endpoints.is_empty());
    for e in endpoints {
        assert!(
            e.as_str().unwrap().contains(" /switch-configurator-api/"),
            "endpoint not prefixed: {e}"
        );
    }
}

#[tokio::test]
async fn status_is_untouched_without_a_forwarded_prefix() {
    let app = crate::api::create_router(create_test_config_store_async().await);
    let req = Request::builder().uri("/api/status").body(Body::empty()).unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(json["api"]["endpoints"][0].as_str().unwrap().starts_with("GET /"));
    assert!(!json["api"]["endpoints"][0].as_str().unwrap().contains("switch-configurator-api"));
}

pub mod apply_status;
pub mod dashboard;
pub mod diff;
pub mod edit;
pub mod events;
pub mod save;
pub mod switch;

use crate::proxy::BackendClient;
use crate::state::DraftStore;
use axum::{routing::{get, post}, Router};
use axum::http::header;

#[derive(Clone)]
pub struct AppState {
    pub backend: BackendClient,
    pub drafts: DraftStore,
}

async fn static_css() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    ([(header::CONTENT_TYPE, "text/css")],
     include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/static/style.css")))
}

async fn static_htmx() -> ([(header::HeaderName, &'static str); 1], &'static [u8]) {
    ([(header::CONTENT_TYPE, "application/javascript")],
     include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/static/htmx.min.js")))
}

async fn static_htmx_sse() -> ([(header::HeaderName, &'static str); 1], &'static [u8]) {
    ([(header::CONTENT_TYPE, "application/javascript")],
     include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/static/htmx-sse.js")))
}

pub fn create_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(dashboard::index))
        .route("/health", get(health))
        .route("/switch/{id}", get(switch::detail))
        .route("/switch/{id}/{tab}", get(switch::detail_with_tab))
        .route("/switch/{id}/tab/{tab}", get(switch::tab_content))
        // Edit views
        .route("/switch/{id}/edit/vlans", get(edit::edit_vlans))
        .route("/switch/{id}/edit/ports", get(edit::edit_ports))
        .route("/switch/{id}/edit/mirrors", get(edit::edit_mirrors))
        .route("/switch/{id}/edit/snmp", get(edit::edit_snmp))
        // Draft lifecycle
        .route("/draft/{id}/start", post(edit::start_draft))
        .route("/draft/{id}/discard", get(edit::discard_draft))
        // VLAN CRUD
        .route("/draft/{id}/vlan/add", post(edit::add_vlan))
        .route("/draft/{id}/vlan/{vlan_id}", post(edit::update_vlan))
        .route("/draft/{id}/vlan/{vlan_id}/remove", get(edit::remove_vlan))
        // Port CRUD
        .route("/draft/{id}/ports", post(edit::update_ports))
        .route("/draft/{id}/port/add", post(edit::add_port))
        .route("/draft/{id}/port/{port_id}/remove", get(edit::remove_port))
        // Mirror CRUD
        .route("/draft/{id}/mirror/add", post(edit::add_mirror))
        .route("/draft/{id}/mirror/{session_id}", post(edit::update_mirror))
        .route("/draft/{id}/mirror/{session_id}/remove", get(edit::remove_mirror))
        // SNMP CRUD
        .route("/draft/{id}/snmp/community/add", post(edit::add_snmp_community))
        .route("/draft/{id}/snmp/community/{name}/remove", get(edit::remove_snmp_community))
        .route("/draft/{id}/snmp/trap-receiver/add", post(edit::add_snmp_trap_receiver))
        .route("/draft/{id}/snmp/trap-receiver/{host}/remove", get(edit::remove_snmp_trap_receiver))
        .route("/draft/{id}/snmp/traps", post(edit::update_snmp_traps))
        .route("/preview/{id}", post(diff::preview))
        .route("/preview/{id}/commands", get(diff::commands))
        .route("/preview/{id}/yaml", get(diff::yaml_diff))
        .route("/save/{id}", get(save::save_dialog))
        .route("/save/{id}/confirm", post(save::save_overlay))
        // PoE reset
        .route("/switch/{id}/poe-reset/{port_id}", post(switch::poe_reset))
        // PoE tab: data, watts and batch control (proxied to the backend)
        .route("/switch/{id}/poe-data", get(switch::poe_data))
        .route("/switch/{id}/poe-power-data", get(switch::poe_power_data))
        .route("/switch/{id}/poe-batch", post(switch::poe_batch))
        // Overlay management (broken config)
        .route("/overlay/{switch_id}/{filename}/view", get(dashboard::view_overlay))
        .route("/overlay/{switch_id}/{filename}/delete", post(dashboard::delete_overlay))
        .route("/main-config/view", get(dashboard::view_main_config))
        .route("/events", get(events::sse_proxy))
        .route("/static/style.css", get(static_css))
        .route("/static/htmx.min.js", get(static_htmx))
        .route("/static/htmx-sse.js", get(static_htmx_sse))
        .with_state(state)
        .layer(axum::middleware::from_fn(crate::prefix::apply))
}

async fn health() -> &'static str {
    "ok"
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn test_state() -> AppState {
        AppState {
            backend: BackendClient::new(crate::config::BackendTransport::Tcp("http://localhost:9999".to_string())),
            drafts: DraftStore::new(),
        }
    }

    #[tokio::test]
    async fn test_health_endpoint() {
        let app = create_router(test_state());
        let req = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn the_poe_data_routes_report_an_unreachable_backend_instead_of_hanging() {
        for uri in ["/switch/sw1/poe-data", "/switch/sw1/poe-power-data"] {
            let resp = create_router(test_state())
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_GATEWAY, "{uri}");
        }
        let resp = create_router(test_state())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/switch/sw1/poe-batch")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"action":"on","ports":["1"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn the_poe_tab_page_is_a_get_on_the_tab_path() {
        // Giving the batch POST the same path made this GET a 405 once; the backend is down here,
        // so the page renders its empty-switch fallback, but it must be a page.
        let resp = create_router(test_state())
            .oneshot(Request::builder().uri("/switch/sw1/poe").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_static_htmx_served() {
        let app = create_router(test_state());
        let req = Request::builder()
            .uri("/static/htmx.min.js")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "htmx.min.js should be served from static/");
    }

    async fn get_with_prefix(uri: &str, prefix: Option<&str>) -> axum::response::Response {
        let mut req = Request::builder().uri(uri);
        if let Some(p) = prefix {
            req = req.header("x-forwarded-prefix", p);
        }
        create_router(test_state()).oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn redirects_gain_the_forwarded_prefix() {
        // No draft exists, so /save/:id redirects back to the switch page.
        let resp = get_with_prefix("/save/sw1", Some("/switch-configurator")).await;
        assert_eq!(resp.headers()["location"], "/switch-configurator/switch/sw1");
    }

    #[tokio::test]
    async fn redirects_are_untouched_without_a_prefix() {
        let resp = get_with_prefix("/save/sw1", None).await;
        assert_eq!(resp.headers()["location"], "/switch/sw1");
    }

    #[tokio::test]
    async fn pages_link_assets_under_the_forwarded_prefix() {
        let resp = get_with_prefix("/", Some("/switch-configurator")).await;
        let body = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec(),
        )
        .unwrap();
        assert!(body.contains("href=\"/switch-configurator/static/style.css?v=2\""), "{body}");
        assert!(body.contains("<meta name=\"base-path\" content=\"/switch-configurator\">"), "{body}");
        assert!(!body.contains("href=\"/static/"), "an unprefixed asset link is left: {body}");
    }

    #[tokio::test]
    async fn a_malicious_prefix_header_is_ignored() {
        let resp = get_with_prefix("/", Some("/x\"><script>alert(1)</script>")).await;
        let body = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec(),
        )
        .unwrap();
        assert!(!body.contains("<script>alert(1)"), "{body}");
        assert!(body.contains("href=\"/static/style.css?v=2\""), "{body}");
    }

    #[tokio::test]
    async fn every_route_reaches_a_handler() {
        let d = "/draft/sw1";
        let mut routes = vec![];
        for p in [
            "/", "/health", "/switch/sw1", "/switch/sw1/ports", "/switch/sw1/tab/ports",
            "/switch/sw1/edit/vlans", "/switch/sw1/edit/ports", "/switch/sw1/edit/mirrors",
            "/switch/sw1/edit/snmp", "/preview/sw1/commands", "/preview/sw1/yaml", "/save/sw1",
            "/switch/sw1/poe-data", "/switch/sw1/poe-power-data", "/overlay/sw1/x.yaml/view",
            "/main-config/view", "/events", "/static/style.css", "/static/htmx.min.js",
            "/static/htmx-sse.js",
        ] {
            routes.push(("GET", p.to_string()));
        }
        for p in [
            "/discard", "/vlan/10/remove", "/port/1/remove", "/mirror/1/remove",
            "/snmp/community/public/remove", "/snmp/trap-receiver/192.0.2.1/remove",
        ] {
            routes.push(("GET", format!("{d}{p}")));
        }
        for p in [
            "/start", "/vlan/add", "/vlan/10", "/ports", "/port/add", "/mirror/add", "/mirror/1",
            "/snmp/community/add", "/snmp/trap-receiver/add", "/snmp/traps",
        ] {
            routes.push(("POST", format!("{d}{p}")));
        }
        for p in ["/preview/sw1", "/save/sw1/confirm", "/switch/sw1/poe-reset/1", "/switch/sw1/poe-batch",
            "/overlay/sw1/x.yaml/delete"]
        {
            routes.push(("POST", p.to_string()));
        }
        for (method, uri) in routes {
            let req = Request::builder().method(method).uri(&uri).body(Body::empty()).unwrap();
            let resp = create_router(test_state()).oneshot(req).await.unwrap();
            assert!(
                !matches!(resp.status(), StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
                "{method} {uri}: {}",
                resp.status()
            );
        }
    }

    #[tokio::test]
    async fn template_pages_are_served_as_utf8_html() {
        let resp = get_with_prefix("/", None).await;
        assert_eq!(resp.headers()["content-type"], "text/html; charset=utf-8");
    }
}

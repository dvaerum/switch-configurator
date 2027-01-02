use crate::config::ConfigStore;
use axum::{
    routing::{get, post},
    Router,
};
use std::net::{IpAddr, SocketAddr};
use tower_http::trace::TraceLayer;
use tracing::info;

use super::handlers;

/// API endpoint definitions - single source of truth
/// Used by both the router and /api/status response
pub const API_ENDPOINTS: &[&str] = &[
    "GET /health",
    "GET /api/status",
    "GET /api/events",
    "GET /switches",
    "POST /switches/:id/apply",
    "POST /switches/:id/reload",
    "POST /switches/:id/preview-diff",
    "POST /switches/:id/save-overlay",
    "GET /switches/:id/config-sources",
    "GET /switches/:id/config",
    "GET /switches/:id/desired-config",
    "PUT /switches/:id/desired-config",
    "PATCH /switches/:id/desired-config",
    "DELETE /switches/:id/desired-config",
    "POST /config/reload",
    "POST /switches/:id/poe-reset/:port_id",
    "POST /switches/:id/poe-on/:port_id",
    "POST /switches/:id/poe-off/:port_id",
    "GET /switches/:id/mac-table",
    "GET /switches/:id/port-status",
    "GET /metrics",
    "GET /switches/:id/poe",
    "GET /switches/:id/poe-power",
    "POST /switches/:id/poe",
    "GET /switches/:id/poe/:port_id",
];

/// TCP address of the API: `listen` (default every interface) on the configured port.
pub fn bind_addr(listen: IpAddr, port: u16) -> SocketAddr {
    SocketAddr::new(listen, port)
}

pub async fn start(
    store: ConfigStore,
    socket_path: Option<std::path::PathBuf>,
    listen: IpAddr,
) -> anyhow::Result<()> {
    let app = create_router(store.clone());

    if let Some(ref path) = socket_path {
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        let uds = tokio::net::UnixListener::bind(path)?;
        info!("API server listening on unix socket: {}", path.display());
        let uds_app = app.clone();
        tokio::spawn(async move {
            serve_unix_socket(uds, uds_app).await;
        });
    }

    let addr = bind_addr(listen, store.api_port);
    info!("Starting API server on {}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

pub async fn serve_unix_socket(listener: tokio::net::UnixListener, app: Router) {
    use hyper::body::Incoming;
    use hyper_util::rt::TokioIo;
    use tower::Service;

    let mut make_service = app.into_make_service();

    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(conn) => conn,
            Err(e) => {
                tracing::error!("Unix socket accept error: {}", e);
                continue;
            }
        };

        let tower_service = unwrap_infallible(make_service.call(&stream).await);

        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let hyper_service = hyper::service::service_fn(move |req: hyper::Request<Incoming>| {
                tower_service.clone().call(req)
            });

            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, hyper_service)
                .await
            {
                if !e.is_incomplete_message() {
                    tracing::error!("Unix socket connection error: {}", e);
                }
            }
        });
    }
}

fn unwrap_infallible<T>(result: Result<T, std::convert::Infallible>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => match err {},
    }
}

pub fn create_router(store: ConfigStore) -> Router {
    Router::new()
        .route("/health", get(handlers::health))
        .route("/api/status", get(handlers::status))
        .route("/switches", get(handlers::list_switches))
        .route("/api/events", get(handlers::events))
        .route("/switches/{id}/apply", post(handlers::apply_config))
        .route("/switches/{id}/reload", post(handlers::reload_switch_config))
        .route("/switches/{id}/preview-diff", post(handlers::preview_diff))
        .route("/switches/{id}/save-overlay", post(handlers::save_overlay))
        .route("/switches/{id}/config-sources", get(handlers::config_sources))
        .route(
            "/switches/{id}/overlay/{filename}",
            get(handlers::read_overlay).delete(handlers::delete_overlay),
        )
        .route("/config/main-file", get(handlers::read_main_config))
        .route("/switches/{id}/merge-preview", get(handlers::get_merge_preview))
        .route("/switches/{id}/poe-reset/{port_id}", post(handlers::poe_reset))
        .route("/switches/{id}/poe-on/{port_id}", post(handlers::poe_on))
        .route("/switches/{id}/poe-off/{port_id}", post(handlers::poe_off))
        .route("/switches/{id}/mac-table", get(handlers::get_mac_table))
        .route("/switches/{id}/port-status", get(handlers::get_port_status))
        .route("/metrics", get(super::metrics::get_metrics))
        .route("/switches/{id}/poe-power", get(super::poe_power::get_poe_power))
        .route("/switches/{id}/poe", get(handlers::get_poe).post(super::poe_batch::poe_batch))
        .route("/switches/{id}/poe/{port_id}", get(handlers::get_poe_port))
        // GET retrieves running config from switch hardware via SSH
        .route("/switches/{id}/config", get(handlers::get_config))
        // PUT creates/replaces in-memory config, PATCH updates, DELETE removes
        .route(
            "/switches/{id}/desired-config",
            get(handlers::get_desired_config)
                .put(handlers::set_switch_config)
                .patch(handlers::patch_switch_config)
                .delete(handlers::delete_switch_config),
        )
        .route("/config/reload", post(handlers::reload_config))
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(super::prefix::apply))
        .with_state(store)
}

#[cfg(test)]
mod bind_tests {
    use super::bind_addr;

    #[test]
    fn loopback_listen_address_is_not_every_interface() {
        let a = bind_addr("127.0.0.1".parse().unwrap(), 4000);
        assert_eq!(a.to_string(), "127.0.0.1:4000");
        assert!(a.ip().is_loopback());
    }

    #[test]
    fn ipv6_listen_address_binds_too() {
        assert_eq!(bind_addr("::1".parse().unwrap(), 4000).to_string(), "[::1]:4000");
    }
}

mod auth;
mod calendar;
mod cgroup;
mod geoip;
mod hardware;
mod input;
mod installer;
mod lifecycle;
mod media;
mod onboarding;
mod ota;
mod server;
mod state;
mod today;
mod voice;

use anyhow::{Context, Result};
use superbird_protocol::WidgetSize;
use superbird_widget_runtime::WidgetSandbox;
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::state::{AppState, Config};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "superbirdd=info".into()),
        )
        .init();

    let config = Config::from_env();
    std::fs::create_dir_all(&config.apps_dir)
        .with_context(|| format!("cannot create apps dir {}", config.apps_dir.display()))?;

    // Smoke-test the QuickJS sandbox so a broken runtime fails loudly at boot.
    WidgetSandbox::new()?
        .render(
            r#"globalThis.renderWidget = () => ({ type: "spacer" });"#,
            "{}",
            WidgetSize::Small2x1,
        )
        .context("QuickJS widget sandbox self-test failed")?;

    if config.admin_token.is_none() && !config.bind_addr.starts_with("127.") && !config.bind_addr.starts_with("localhost") {
        warn!(addr = %config.bind_addr, "Admin endpoints are exposed with SUPERBIRD_AUTH=off");
    }

    let listener = TcpListener::bind(&config.bind_addr)
        .await
        .with_context(|| format!("cannot bind {}", config.bind_addr))?;
    info!(
        addr = %config.bind_addr,
        apps = %config.apps_dir.display(),
        dev_apps = ?config.dev_apps_dir,
        "superbirdd HTTP/WebSocket server listening"
    );

    let app_listener = match &config.app_bind_addr {
        Some(addr) if addr != &config.bind_addr => match TcpListener::bind(addr).await {
            Ok(l) => {
                info!(addr = %addr, "superbirdd loopback WebView app server listening");
                Some(l)
            }
            Err(err) => {
                warn!(addr = %addr, %err, "Failed binding loopback app server; apps still served on main port");
                None
            }
        },
        _ => None,
    };

    let state = AppState::new(config);
    if let Err(err) = state.ota.confirm_boot_healthy() {
        warn!(%err, "Failed confirming A/B OTA boot health");
    }
    state.start_hardware_services();
    today::spawn(state.clone());
    state.start_onboarding();

    if let Some(app_listener) = app_listener {
        let app_router = server::app_runtime_router(state.clone());
        tokio::spawn(async move {
            if let Err(err) = axum::serve(app_listener, app_router).await {
                warn!(%err, "Loopback app server exited");
            }
        });
    }

    axum::serve(listener, server::router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            info!("Shutting down superbirdd");
        })
        .await?;
    Ok(())
}

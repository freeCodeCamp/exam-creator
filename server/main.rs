mod app;
mod config;
mod database;
mod errors;
mod extractor;
mod generate;
mod routes;
mod state;

#[tokio::main]
async fn main() {
    use sentry::integrations::tracing::{BreadcrumbLayer, ErrorLayer, SpanLayer};
    use tracing::{Level, info};
    use tracing_subscriber::{
        Layer,
        filter::{LevelFilter, filter_fn},
        layer::SubscriberExt,
        util::SubscriberInitExt,
    };

    use crate::{app::app, config::EnvVars};

    dotenvy::dotenv().ok();

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| format!("{}=info", env!("CARGO_CRATE_NAME")).into()),
        )
        // Log to stdout
        .with(tracing_subscriber::fmt::layer().pretty())
        // Breadcrumbs must precede errors so they attach to captured error events.
        .with(SpanLayer::new().with_filter(LevelFilter::INFO))
        .with(BreadcrumbLayer::new().with_filter(filter_fn(|metadata| {
            matches!(*metadata.level(), Level::WARN | Level::INFO)
        })))
        .with(ErrorLayer::new().with_filter(LevelFilter::ERROR))
        .init();

    info!("Starting server...");

    let env_vars = EnvVars::new();

    let _guard = if let Some(sentry_dsn) = env_vars.sentry_dsn.clone() {
        info!("initializing Sentry");
        let mut options = sentry::ClientOptions::new()
            .traces_sample_rate(0.2)
            .before_send(|event: sentry::protocol::Event<'static>| {
                // Filter out InvalidConfig errors - check message and exceptions
                let msg = event.message.as_ref().map(|m| m.as_str()).unwrap_or("");
                if msg.contains("InvalidConfig") {
                    return None;
                }

                // Also check exception values
                for exception in &event.exception {
                    if let Some(value) = &exception.value {
                        if value.contains("InvalidConfig") {
                            return None;
                        }
                    }
                }

                Some(event)
            });
        options.release = sentry::release_name!();

        // NOTE: Events are only emitted, once the guard goes out of scope.
        Some(sentry::init((sentry_dsn, options)))
    } else {
        None
    };

    let port = env_vars.port;

    let app = app(env_vars).await.unwrap();

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .unwrap();
    info!(
        "Server listening on 0.0.0.0:{} (accessible from any interface)",
        listener.local_addr().unwrap().port()
    );
    info!("Application: http://127.0.0.1:{port}");

    // Setup graceful shutdown
    let server = axum::serve(listener, app);

    // Create shutdown signal handler
    let shutdown_signal = async {
        let ctrl_c = async {
            tokio::signal::ctrl_c()
                .await
                .expect("failed to install Ctrl+C handler");
        };

        #[cfg(unix)]
        let terminate = async {
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("failed to install SIGTERM handler")
                .recv()
                .await;
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {
                info!("Received SIGINT (Ctrl+C), starting graceful shutdown...");
            },
            _ = terminate => {
                info!("Received SIGTERM, starting graceful shutdown...");
            },
        }
    };

    // Run server with graceful shutdown
    if let Err(err) = server.with_graceful_shutdown(shutdown_signal).await {
        tracing::error!("Server error: {}", err);
    }

    info!("Server shutdown complete.");
}

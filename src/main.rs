use axum::{Json, Router, routing::get};
use serde::Serialize;
use tokio::net::TcpListener;
use tower_http::trace::TraceLayer;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

mod admin;
mod config;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    let config = config::AppConfig::load()?;
    let addr = config.server.addr;
    let listener = TcpListener::bind(addr).await?;

    tracing::info!(%addr, "starting revue hub");
    axum::serve(listener, app(config)).await?;

    Ok(())
}

fn app(config: config::AppConfig) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .merge(admin::router(config.admin.token))
        .layer(TraceLayer::new_for_http())
}

async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("revue_hub=info,tower_http=info"));

    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use super::*;

    fn test_app() -> Router {
        app(config::AppConfig {
            server: config::ServerConfig {
                addr: "127.0.0.1:3000".parse().unwrap(),
            },
            database: config::DatabaseConfig {
                url: "postgres://test".to_owned(),
            },
            redis: config::RedisConfig {
                url: "redis://test".to_owned(),
            },
            admin: config::AdminConfig {
                token: "test-admin-token".to_owned(),
            },
            key_cache: config::KeyCacheConfig {
                mode: config::KeyCacheMode::Local,
                local_ttl_seconds: 30,
            },
            rate_limit: config::RateLimitConfig {
                mode: config::RateLimitMode::Local,
            },
            seed: config::SeedConfig {
                path: "config/seed.test.toml".to_owned(),
            },
        })
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let response = test_app()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }
}

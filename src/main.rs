use axum::{Json, Router, routing::get};
use serde::Serialize;
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::net::TcpListener;
use tower_http::trace::TraceLayer;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

use revue_hub::{admin, config, proxy, seed};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    let config = config::AppConfig::load()?;
    let addr = config.server.addr;
    let pool = connect_database(&config.database.url).await?;
    seed::bootstrap(&pool, &config.seed).await?;
    let listener = TcpListener::bind(addr).await?;

    tracing::info!(%addr, "starting revue hub");
    axum::serve(listener, app(config, pool)).await?;

    Ok(())
}

async fn connect_database(url: &str) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(url)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

fn app(config: config::AppConfig, pool: PgPool) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .merge(proxy::router_with_config(
            pool.clone(),
            config.key_cache.clone(),
            config.rate_limit.clone(),
            config.redis.url.clone(),
        ))
        .merge(admin::router(config.admin.token, pool))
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
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://revue_hub:revue_hub@localhost:5432/revue_hub")
            .unwrap();

        app(
            config::AppConfig {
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
            },
            pool,
        )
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

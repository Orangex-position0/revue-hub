use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone)]
struct ProxyState {
    pool: PgPool,
    client: Client,
    limiter: Arc<Mutex<KeyRateLimiter>>,
}

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(ProxyState {
            pool,
            client: Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("valid reqwest client"),
            limiter: Arc::new(Mutex::new(KeyRateLimiter::new(60))),
        })
}

async fn chat_completions(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let started = Instant::now();
    let key = match authenticate(&state.pool, &headers).await {
        Ok(key) => key,
        Err(error) => {
            record_failure(
                LogBase::new(
                    state.pool.clone(),
                    None,
                    None,
                    None,
                    error.status,
                    started.elapsed(),
                    false,
                ),
                None,
                error.code,
            );
            return Err(error);
        }
    };
    if let Err(error) = require_rate_limit(&state, key.id) {
        record_failure(
            LogBase::new(
                state.pool.clone(),
                Some(key.id),
                None,
                None,
                error.status,
                started.elapsed(),
                false,
            ),
            None,
            error.code,
        );
        return Err(error);
    }

    let mut request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            let error = ProxyError::bad_request("invalid_json");
            record_failure(
                LogBase::new(
                    state.pool.clone(),
                    Some(key.id),
                    None,
                    None,
                    error.status,
                    started.elapsed(),
                    false,
                ),
                None,
                error.code,
            );
            return Err(error);
        }
    };
    let Some(model_name) = request
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        let error = ProxyError::bad_request("missing_model");
        record_failure(
            LogBase::new(
                state.pool.clone(),
                Some(key.id),
                None,
                None,
                error.status,
                started.elapsed(),
                false,
            ),
            None,
            error.code,
        );
        return Err(error);
    };
    if request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let error = ProxyError::bad_request("streaming_not_supported");
        record_failure(
            LogBase::new(
                state.pool.clone(),
                Some(key.id),
                None,
                Some(model_name),
                error.status,
                started.elapsed(),
                false,
            ),
            None,
            error.code,
        );
        return Err(error);
    }

    let model_id = match model_id(&state.pool, &model_name).await {
        Ok(model_id) => model_id,
        Err(error) => {
            record_failure(
                LogBase::new(
                    state.pool.clone(),
                    Some(key.id),
                    None,
                    Some(model_name),
                    error.status,
                    started.elapsed(),
                    false,
                ),
                None,
                error.code,
            );
            return Err(error);
        }
    };
    if let Err(error) = require_model_access(&state.pool, key.id, model_id).await {
        record_failure(
            LogBase::new(
                state.pool.clone(),
                Some(key.id),
                Some(model_id),
                Some(model_name),
                error.status,
                started.elapsed(),
                false,
            ),
            None,
            error.code,
        );
        return Err(error);
    }
    let deployments = deployments(&state.pool, model_id).await?;
    if deployments.is_empty() {
        let error = ProxyError::not_found("model_not_found");
        record_failure(
            LogBase::new(
                state.pool.clone(),
                Some(key.id),
                Some(model_id),
                Some(model_name),
                error.status,
                started.elapsed(),
                false,
            ),
            None,
            error.code,
        );
        return Err(error);
    }

    let mut fallback_used = false;
    let mut last_error = None;
    for (index, deployment) in deployments.iter().enumerate() {
        request["model"] = Value::String(deployment.upstream_model_name.clone());
        match forward(&state.client, deployment, &request).await {
            Ok(ProviderResult::Success { status, body }) => {
                record_later(LogRecord::success(
                    LogBase::new(
                        state.pool.clone(),
                        Some(key.id),
                        Some(model_id),
                        Some(model_name),
                        status,
                        started.elapsed(),
                        fallback_used,
                    ),
                    deployment,
                    &body,
                ));
                return Ok((status, Json(body)).into_response());
            }
            Ok(ProviderResult::CallerError { status, body }) => {
                record_failure(
                    LogBase::new(
                        state.pool.clone(),
                        Some(key.id),
                        Some(model_id),
                        Some(model_name),
                        status,
                        started.elapsed(),
                        fallback_used,
                    ),
                    Some(deployment),
                    "provider_error",
                );
                return Ok((status, Json(body)).into_response());
            }
            Err(error) => {
                last_error = Some(error);
                if index + 1 < deployments.len() {
                    fallback_used = true;
                }
            }
        }
    }

    let error = last_error.unwrap_or(ProxyError::gateway("provider_unavailable"));
    record_failure(
        LogBase::new(
            state.pool.clone(),
            Some(key.id),
            Some(model_id),
            Some(model_name),
            error.log_status(),
            started.elapsed(),
            fallback_used,
        ),
        deployments.last(),
        error.code,
    );
    Err(ProxyError::gateway(error.code))
}

async fn authenticate(pool: &PgPool, headers: &HeaderMap) -> Result<VirtualKey, ProxyError> {
    let Some(token) = bearer(headers) else {
        return Err(ProxyError::unauthorized("invalid_api_key"));
    };

    sqlx::query_as(
        r#"
        select id
        from virtual_keys
        where key_hash = $1 and revoked_at is null
        "#,
    )
    .bind(sha256_hex(token.as_bytes()))
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ProxyError::unauthorized("invalid_api_key"))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

fn require_rate_limit(state: &ProxyState, key_id: Uuid) -> Result<(), ProxyError> {
    if state.limiter.lock().unwrap().allow(key_id, Instant::now()) {
        Ok(())
    } else {
        Err(ProxyError::rate_limited("rate_limit_exceeded"))
    }
}

async fn model_id(pool: &PgPool, model_name: &str) -> Result<Uuid, ProxyError> {
    let row: Option<(Uuid,)> =
        sqlx::query_as("select id from models where name = $1 and disabled = false")
            .bind(model_name)
            .fetch_optional(pool)
            .await?;

    row.map(|row| row.0)
        .ok_or_else(|| ProxyError::not_found("model_not_found"))
}

async fn require_model_access(
    pool: &PgPool,
    key_id: Uuid,
    model_id: Uuid,
) -> Result<(), ProxyError> {
    let row: Option<(i64,)> = sqlx::query_as(
        r#"
        select 1
        from virtual_key_model_access
        where virtual_key_id = $1 and model_id = $2
        "#,
    )
    .bind(key_id)
    .bind(model_id)
    .fetch_optional(pool)
    .await?;

    row.map(|_| ())
        .ok_or_else(|| ProxyError::forbidden("model_access_denied"))
}

async fn deployments(pool: &PgPool, model_id: Uuid) -> Result<Vec<RouteDeployment>, ProxyError> {
    sqlx::query_as(
        r#"
        select d.id, d.provider_id, d.upstream_model_name, p.base_url, p.api_key_env_var
        from model_deployments d
        join providers p on p.id = d.provider_id
        where d.model_id = $1 and d.disabled = false and p.disabled = false
        order by d.priority, d.created_at
        "#,
    )
    .bind(model_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

async fn forward(
    client: &Client,
    deployment: &RouteDeployment,
    body: &Value,
) -> Result<ProviderResult, ProxyError> {
    let api_key = std::env::var(&deployment.api_key_env_var)
        .map_err(|_| ProxyError::gateway("provider_api_key_missing"))?;
    let response = client
        .post(format!(
            "{}/chat/completions",
            deployment.base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key)
        .json(body)
        .send()
        .await
        .map_err(|_| ProxyError::gateway("provider_unreachable"))?;
    let status = response.status();
    let body = response
        .json::<Value>()
        .await
        .unwrap_or_else(|_| json!({ "error": { "message": "invalid provider response" } }));

    if status.is_success() {
        Ok(ProviderResult::Success { status, body })
    } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Err(ProxyError::upstream_failure(status, "provider_unavailable"))
    } else {
        Ok(ProviderResult::CallerError { status, body })
    }
}

fn record_later(record: LogRecord) {
    tokio::spawn(async move {
        if let Err(error) = record.insert().await {
            tracing::warn!(%error, "failed to record request log");
        }
    });
}

fn record_failure(base: LogBase, deployment: Option<&RouteDeployment>, code: &'static str) {
    record_later(LogRecord::failure(base, deployment, code));
}

fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

struct KeyRateLimiter {
    max_per_minute: usize,
    hits: HashMap<Uuid, VecDeque<Instant>>,
}

impl KeyRateLimiter {
    fn new(max_per_minute: usize) -> Self {
        Self {
            max_per_minute,
            hits: HashMap::new(),
        }
    }

    fn allow(&mut self, key_id: Uuid, now: Instant) -> bool {
        let hits = self.hits.entry(key_id).or_default();
        while hits
            .front()
            .is_some_and(|hit| now.duration_since(*hit) >= Duration::from_secs(60))
        {
            hits.pop_front();
        }
        if hits.len() >= self.max_per_minute {
            return false;
        }
        hits.push_back(now);
        true
    }
}

struct LogRecord {
    pool: PgPool,
    virtual_key_id: Option<Uuid>,
    model_id: Option<Uuid>,
    model_name: Option<String>,
    provider_id: Option<Uuid>,
    model_deployment_id: Option<Uuid>,
    status_code: StatusCode,
    latency_ms: i32,
    fallback_used: bool,
    error_code: Option<&'static str>,
    error_message: Option<&'static str>,
    usage: Usage,
}

struct LogBase {
    pool: PgPool,
    virtual_key_id: Option<Uuid>,
    model_id: Option<Uuid>,
    model_name: Option<String>,
    status_code: StatusCode,
    latency_ms: i32,
    fallback_used: bool,
}

impl LogBase {
    fn new(
        pool: PgPool,
        virtual_key_id: Option<Uuid>,
        model_id: Option<Uuid>,
        model_name: Option<String>,
        status_code: StatusCode,
        latency: Duration,
        fallback_used: bool,
    ) -> Self {
        Self {
            pool,
            virtual_key_id,
            model_id,
            model_name,
            status_code,
            latency_ms: latency.as_millis().min(i32::MAX as u128) as i32,
            fallback_used,
        }
    }
}

impl LogRecord {
    fn success(base: LogBase, deployment: &RouteDeployment, body: &Value) -> Self {
        Self {
            pool: base.pool,
            virtual_key_id: base.virtual_key_id,
            model_id: base.model_id,
            model_name: base.model_name,
            provider_id: Some(deployment.provider_id),
            model_deployment_id: Some(deployment.id),
            status_code: base.status_code,
            latency_ms: base.latency_ms,
            fallback_used: base.fallback_used,
            error_code: None,
            error_message: None,
            usage: Usage::from_body(body),
        }
    }

    fn failure(base: LogBase, deployment: Option<&RouteDeployment>, code: &'static str) -> Self {
        Self {
            pool: base.pool,
            virtual_key_id: base.virtual_key_id,
            model_id: base.model_id,
            model_name: base.model_name,
            provider_id: deployment.map(|deployment| deployment.provider_id),
            model_deployment_id: deployment.map(|deployment| deployment.id),
            status_code: base.status_code,
            latency_ms: base.latency_ms,
            fallback_used: base.fallback_used,
            error_code: Some(code),
            error_message: Some(code),
            usage: Usage::default(),
        }
    }

    async fn insert(self) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            insert into request_logs (
                id, virtual_key_id, model_id, model_name, provider_id, model_deployment_id,
                status_code, latency_ms, fallback_used, error_code, error_message,
                prompt_tokens, completion_tokens, total_tokens
            )
            values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(self.virtual_key_id)
        .bind(self.model_id)
        .bind(self.model_name)
        .bind(self.provider_id)
        .bind(self.model_deployment_id)
        .bind(self.status_code.as_u16() as i32)
        .bind(self.latency_ms)
        .bind(self.fallback_used)
        .bind(self.error_code)
        .bind(self.error_message)
        .bind(self.usage.prompt_tokens)
        .bind(self.usage.completion_tokens)
        .bind(self.usage.total_tokens)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[derive(Default)]
struct Usage {
    prompt_tokens: Option<i32>,
    completion_tokens: Option<i32>,
    total_tokens: Option<i32>,
}

impl Usage {
    fn from_body(body: &Value) -> Self {
        let usage = &body["usage"];
        Self {
            prompt_tokens: token_value(usage, "prompt_tokens"),
            completion_tokens: token_value(usage, "completion_tokens"),
            total_tokens: token_value(usage, "total_tokens"),
        }
    }
}

fn token_value(value: &Value, name: &str) -> Option<i32> {
    value
        .get(name)?
        .as_i64()
        .and_then(|value| i32::try_from(value).ok())
}

enum ProviderResult {
    Success { status: StatusCode, body: Value },
    CallerError { status: StatusCode, body: Value },
}

#[derive(sqlx::FromRow)]
struct VirtualKey {
    id: Uuid,
}

#[derive(sqlx::FromRow)]
struct RouteDeployment {
    id: Uuid,
    provider_id: Uuid,
    upstream_model_name: String,
    base_url: String,
    api_key_env_var: String,
}

#[derive(Debug)]
struct ProxyError {
    status: StatusCode,
    upstream_status: Option<StatusCode>,
    kind: &'static str,
    code: &'static str,
}

impl ProxyError {
    fn bad_request(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", code)
    }

    fn unauthorized(code: &'static str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "authentication_error", code)
    }

    fn forbidden(code: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, "permission_error", code)
    }

    fn rate_limited(code: &'static str) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", code)
    }

    fn not_found(code: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, "invalid_request_error", code)
    }

    fn gateway(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "gateway_error", code)
    }

    fn upstream_failure(status: StatusCode, code: &'static str) -> Self {
        Self {
            upstream_status: Some(status),
            ..Self::gateway(code)
        }
    }

    fn log_status(&self) -> StatusCode {
        self.upstream_status.unwrap_or(self.status)
    }

    fn new(status: StatusCode, kind: &'static str, code: &'static str) -> Self {
        Self {
            status,
            upstream_status: None,
            kind,
            code,
        }
    }
}

impl From<sqlx::Error> for ProxyError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "proxy database error");
        Self::gateway("database_error")
    }
}

impl IntoResponse for ProxyError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorResponse {
                error: ErrorBody {
                    message: self.code,
                    error_type: self.kind,
                    code: self.code,
                },
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    error: ErrorBody,
}

#[derive(Serialize)]
struct ErrorBody {
    message: &'static str,
    #[serde(rename = "type")]
    error_type: &'static str,
    code: &'static str,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::Value;
    use sqlx::postgres::PgPoolOptions;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn chat_completion_requires_virtual_key() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://revue_hub:revue_hub@localhost:5432/revue_hub")
            .unwrap();

        let response = router(pool)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"gpt-4o-mini","messages":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = json_body(response).await;
        assert_eq!(body["error"]["code"], "invalid_api_key");
    }

    #[tokio::test]
    async fn proxies_chat_completion_and_records_usage() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed proxy test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test","usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"model":"gpt-4o-mini","messages":[{"role":"user","content":"hello"}],"temperature":0.2}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(body["id"], "chatcmpl-test");

        let log = latest_log(&pool).await;
        assert_eq!(log.0, 200);
        assert_eq!(log.1, Some(8));
        assert!(!log.2);
    }

    #[tokio::test]
    async fn falls_back_on_provider_5xx() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed fallback test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let failing = upstream(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":{"message":"no"}}"#,
        )
        .await;
        let winning = upstream(StatusCode::OK, r#"{"id":"chatcmpl-fallback"}"#).await;
        let fixture = seed_route(&pool, &failing, 10).await;
        seed_deployment(&pool, fixture.model_id, &winning, 20).await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"gpt-4o-mini","messages":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await["id"], "chatcmpl-fallback");
        assert!(latest_log(&pool).await.2);
    }

    #[tokio::test]
    async fn returns_gateway_error_when_all_fallbacks_fail() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed fallback failure test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let first = upstream(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":{"message":"first"}}"#,
        )
        .await;
        let second = upstream(
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"second"}}"#,
        )
        .await;
        let fixture = seed_route(&pool, &first, 10).await;
        seed_deployment(&pool, fixture.model_id, &second, 20).await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"gpt-4o-mini","messages":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            json_body(response).await["error"]["code"],
            "provider_unavailable"
        );
        let log = latest_log(&pool).await;
        assert_eq!(log.0, 429);
        assert!(log.2);
    }

    async fn integration_pool() -> Option<PgPool> {
        let url = std::env::var("REVUE_HUB_TEST_DATABASE_URL").ok()?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .ok()?;

        sqlx::migrate!().run(&pool).await.ok()?;
        sqlx::query("truncate request_logs, virtual_key_model_access, virtual_keys, model_deployments, models, providers cascade")
            .execute(&pool)
            .await
            .ok()?;

        Some(pool)
    }

    async fn upstream(status: StatusCode, response: &'static str) -> String {
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["model"], "upstream-gpt");
                (
                    status,
                    Json(serde_json::from_str::<Value>(response).unwrap()),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    async fn seed_route(pool: &PgPool, upstream: &str, priority: i32) -> Fixture {
        let model_id = Uuid::now_v7();
        let provider_id = Uuid::now_v7();
        let deployment_id = Uuid::now_v7();
        let key_id = Uuid::now_v7();
        let plaintext_key = format!(
            "rh_test_{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let env_var = format!("REVUE_HUB_TEST_PROVIDER_KEY_{}", provider_id.simple());
        unsafe {
            std::env::set_var(&env_var, "provider-key");
        }

        sqlx::query("insert into models (id, name) values ($1, 'gpt-4o-mini')")
            .bind(model_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into providers (id, name, base_url, api_key_env_var) values ($1, $2, $3, $4)",
        )
        .bind(provider_id)
        .bind(format!("provider-{provider_id}"))
        .bind(upstream)
        .bind(&env_var)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("insert into model_deployments (id, model_id, provider_id, upstream_model_name, priority) values ($1, $2, $3, 'upstream-gpt', $4)")
            .bind(deployment_id)
            .bind(model_id)
            .bind(provider_id)
            .bind(priority)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("insert into virtual_keys (id, name, key_hash, key_prefix, key_kind) values ($1, 'test-key', $2, $3, 'test')")
            .bind(key_id)
            .bind(sha256_hex(plaintext_key.as_bytes()))
            .bind(&plaintext_key[..16])
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into virtual_key_model_access (virtual_key_id, model_id) values ($1, $2)",
        )
        .bind(key_id)
        .bind(model_id)
        .execute(pool)
        .await
        .unwrap();

        Fixture {
            model_id,
            plaintext_key,
        }
    }

    async fn seed_deployment(pool: &PgPool, model_id: Uuid, upstream: &str, priority: i32) {
        let provider_id = Uuid::now_v7();
        let env_var = format!("REVUE_HUB_TEST_PROVIDER_KEY_{}", provider_id.simple());
        unsafe {
            std::env::set_var(&env_var, "provider-key");
        }
        sqlx::query(
            "insert into providers (id, name, base_url, api_key_env_var) values ($1, $2, $3, $4)",
        )
        .bind(provider_id)
        .bind(format!("provider-{provider_id}"))
        .bind(upstream)
        .bind(&env_var)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("insert into model_deployments (id, model_id, provider_id, upstream_model_name, priority) values ($1, $2, $3, 'upstream-gpt', $4)")
            .bind(Uuid::now_v7())
            .bind(model_id)
            .bind(provider_id)
            .bind(priority)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn latest_log(pool: &PgPool) -> (i32, Option<i32>, bool) {
        for _ in 0..20 {
            if let Some(row) = sqlx::query_as::<_, (i32, Option<i32>, bool)>(
                "select status_code, total_tokens, fallback_used from request_logs order by created_at desc limit 1",
            )
            .fetch_optional(pool)
            .await
            .unwrap()
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("request log was not recorded");
    }

    async fn json_body(response: Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    struct Fixture {
        model_id: Uuid,
        plaintext_key: String,
    }
}

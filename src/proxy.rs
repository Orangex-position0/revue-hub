use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::StreamExt;
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::{KeyCacheConfig, KeyCacheMode, RateLimitConfig, RateLimitMode};

#[derive(Clone)]
struct ProxyState {
    pool: PgPool,
    client: Client,
    key_cache: KeyCacheConfig,
    local_keys: Arc<Mutex<HashMap<String, CachedKey>>>,
    rate_limit: RateLimitConfig,
    local_limiter: Arc<Mutex<KeyRateLimiter>>,
    redis: Option<redis::Client>,
}

#[cfg(test)]
fn router(pool: PgPool) -> Router {
    router_with_config(
        pool,
        KeyCacheConfig {
            mode: KeyCacheMode::Local,
            local_ttl_seconds: 30,
        },
        RateLimitConfig {
            mode: RateLimitMode::Local,
        },
        "redis://localhost:6379/0".to_owned(),
    )
}

pub fn router_with_config(
    pool: PgPool,
    key_cache: KeyCacheConfig,
    rate_limit: RateLimitConfig,
    redis_url: String,
) -> Router {
    let redis = (matches!(key_cache.mode, KeyCacheMode::Redis)
        || matches!(rate_limit.mode, RateLimitMode::Redis))
    .then(|| redis::Client::open(redis_url.as_str()).ok())
    .flatten();

    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(ProxyState {
            pool,
            client: Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("valid reqwest client"),
            key_cache,
            local_keys: Arc::new(Mutex::new(HashMap::new())),
            rate_limit,
            local_limiter: Arc::new(Mutex::new(KeyRateLimiter::new(60))),
            redis,
        })
}

async fn chat_completions(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let started = Instant::now();
    let key = match authenticate(&state, &headers).await {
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
    if let Err(error) = require_rate_limit(&state, key.id).await {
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
    let streaming = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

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
    if streaming {
        return stream_chat(
            state,
            key.id,
            model_id,
            model_name,
            deployments,
            request,
            started,
        )
        .await;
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

async fn stream_chat(
    state: ProxyState,
    key_id: Uuid,
    model_id: Uuid,
    model_name: String,
    deployments: Vec<RouteDeployment>,
    mut request: Value,
    started: Instant,
) -> Result<Response, ProxyError> {
    let mut fallback_used = false;
    let mut last_error = None;
    for (index, deployment) in deployments.iter().enumerate() {
        request["model"] = Value::String(deployment.upstream_model_name.clone());
        match forward_stream(&state.client, deployment, &request).await {
            Ok(ProviderStreamResult::Success { status, response }) => {
                let mut stream = response.bytes_stream();
                let record = StreamLogRecord {
                    pool: state.pool.clone(),
                    started,
                    base: LogBase::new(
                        state.pool.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name),
                        status,
                        started.elapsed(),
                        fallback_used,
                    ),
                    provider_id: deployment.provider_id,
                    deployment_id: deployment.id,
                };
                let body = Body::from_stream(async_stream::stream! {
                    let mut interrupted = false;
                    let mut usage = Usage::default();
                    while let Some(chunk) = stream.next().await {
                        match chunk {
                            Ok(bytes) => {
                                usage.merge_sse_bytes(&bytes);
                                yield Ok::<Bytes, std::io::Error>(bytes);
                            }
                            Err(error) => {
                                interrupted = true;
                                tracing::warn!(%error, "streaming upstream interrupted");
                                break;
                            }
                        }
                    }
                    record.insert(interrupted, usage).await;
                });
                return Ok(
                    (status, [(header::CONTENT_TYPE, "text/event-stream")], body).into_response(),
                );
            }
            Ok(ProviderStreamResult::CallerError { status, body }) => {
                record_failure(
                    LogBase::new(
                        state.pool.clone(),
                        Some(key_id),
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
            Some(key_id),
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

async fn authenticate(state: &ProxyState, headers: &HeaderMap) -> Result<VirtualKey, ProxyError> {
    let Some(token) = bearer(headers) else {
        return Err(ProxyError::unauthorized("invalid_api_key"));
    };
    let hash = sha256_hex(token.as_bytes());

    match state.key_cache.mode {
        KeyCacheMode::Off => authenticate_pg(&state.pool, &hash).await,
        KeyCacheMode::Local => authenticate_local(state, &hash).await,
        KeyCacheMode::Redis => authenticate_redis(state, &hash).await,
    }
}

async fn authenticate_pg(pool: &PgPool, hash: &str) -> Result<VirtualKey, ProxyError> {
    sqlx::query_as(
        r#"
        select id
        from virtual_keys
        where key_hash = $1 and revoked_at is null
        "#,
    )
    .bind(hash)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ProxyError::unauthorized("invalid_api_key"))
}

async fn authenticate_local(state: &ProxyState, hash: &str) -> Result<VirtualKey, ProxyError> {
    if let Some(key) = state.local_keys.lock().unwrap().get(hash) {
        if key.expires_at > Instant::now() {
            return Ok(VirtualKey { id: key.id });
        }
    }

    let key = authenticate_pg(&state.pool, hash).await?;
    cache_local_key(state, hash, key.id);
    Ok(key)
}

async fn authenticate_redis(state: &ProxyState, hash: &str) -> Result<VirtualKey, ProxyError> {
    if let Some(key) = state.local_keys.lock().unwrap().get(hash) {
        if key.expires_at > Instant::now() {
            return Ok(VirtualKey { id: key.id });
        }
    }

    if let Some(redis) = &state.redis {
        if let Ok(Some(id)) = redis_get(redis, &format!("vk:{hash}")).await {
            if let Ok(id) = Uuid::parse_str(&id) {
                cache_local_key(state, hash, id);
                return Ok(VirtualKey { id });
            }
        }
    }

    let key = authenticate_pg(&state.pool, hash).await?;
    cache_local_key(state, hash, key.id);
    if let Some(redis) = &state.redis {
        let _ = redis_set_ex(
            redis,
            &format!("vk:{hash}"),
            &key.id.to_string(),
            state.key_cache.local_ttl_seconds,
        )
        .await;
    }
    Ok(key)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn require_rate_limit(state: &ProxyState, key_id: Uuid) -> Result<(), ProxyError> {
    match state.rate_limit.mode {
        RateLimitMode::Local => {
            if state
                .local_limiter
                .lock()
                .unwrap()
                .allow(key_id, Instant::now())
            {
                Ok(())
            } else {
                Err(ProxyError::rate_limited("rate_limit_exceeded"))
            }
        }
        RateLimitMode::Redis => {
            if let Some(redis) = &state.redis {
                let minute = time::OffsetDateTime::now_utc().unix_timestamp() / 60;
                let count = redis_incr_minute(redis, &format!("rl:{key_id}:{minute}")).await?;
                if count <= 60 {
                    Ok(())
                } else {
                    Err(ProxyError::rate_limited("rate_limit_exceeded"))
                }
            } else {
                Err(ProxyError::gateway("redis_unavailable"))
            }
        }
    }
}

fn cache_local_key(state: &ProxyState, hash: &str, id: Uuid) {
    state.local_keys.lock().unwrap().insert(
        hash.to_owned(),
        CachedKey {
            id,
            expires_at: Instant::now() + Duration::from_secs(state.key_cache.local_ttl_seconds),
        },
    );
}

async fn redis_get(client: &redis::Client, key: &str) -> Result<Option<String>, redis::RedisError> {
    let mut connection = client.get_multiplexed_async_connection().await?;
    redis::cmd("GET")
        .arg(key)
        .query_async::<Option<String>>(&mut connection)
        .await
}

async fn redis_set_ex(
    client: &redis::Client,
    key: &str,
    value: &str,
    ttl_seconds: u64,
) -> Result<(), redis::RedisError> {
    let mut connection = client.get_multiplexed_async_connection().await?;
    redis::cmd("SETEX")
        .arg(key)
        .arg(ttl_seconds)
        .arg(value)
        .query_async::<()>(&mut connection)
        .await
}

async fn redis_incr_minute(client: &redis::Client, key: &str) -> Result<i64, ProxyError> {
    let mut connection = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| ProxyError::gateway("redis_unavailable"))?;
    redis::Script::new(
        r#"
        local count = redis.call("INCR", KEYS[1])
        if count == 1 then
          redis.call("EXPIRE", KEYS[1], ARGV[1])
        end
        return count
        "#,
    )
    .key(key)
    .arg(60)
    .invoke_async::<i64>(&mut connection)
    .await
    .map_err(|_| ProxyError::gateway("redis_unavailable"))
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

async fn forward_stream(
    client: &Client,
    deployment: &RouteDeployment,
    body: &Value,
) -> Result<ProviderStreamResult, ProxyError> {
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

    if status.is_success() {
        Ok(ProviderStreamResult::Success { status, response })
    } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Err(ProxyError::upstream_failure(status, "provider_unavailable"))
    } else {
        let body = response
            .json::<Value>()
            .await
            .unwrap_or_else(|_| json!({ "error": { "message": "invalid provider response" } }));
        Ok(ProviderStreamResult::CallerError { status, body })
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

struct CachedKey {
    id: Uuid,
    expires_at: Instant,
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

struct StreamLogRecord {
    pool: PgPool,
    started: Instant,
    base: LogBase,
    provider_id: Uuid,
    deployment_id: Uuid,
}

impl StreamLogRecord {
    async fn insert(mut self, interrupted: bool, usage: Usage) {
        let code = interrupted.then_some("stream_interrupted");
        self.base.latency_ms = self.started.elapsed().as_millis().min(i32::MAX as u128) as i32;
        if let Err(error) = (LogRecord {
            pool: self.pool,
            virtual_key_id: self.base.virtual_key_id,
            model_id: self.base.model_id,
            model_name: self.base.model_name,
            provider_id: Some(self.provider_id),
            model_deployment_id: Some(self.deployment_id),
            status_code: self.base.status_code,
            latency_ms: self.base.latency_ms,
            fallback_used: self.base.fallback_used,
            error_code: code,
            error_message: code,
            usage,
        })
        .insert()
        .await
        {
            tracing::warn!(%error, "failed to record streaming request log");
        }
    }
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

    fn merge_sse_bytes(&mut self, bytes: &Bytes) {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return;
        };
        for line in text.lines() {
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            if data == "[DONE]" {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            let usage = Self::from_body(&value);
            self.prompt_tokens = usage.prompt_tokens.or(self.prompt_tokens);
            self.completion_tokens = usage.completion_tokens.or(self.completion_tokens);
            self.total_tokens = usage.total_tokens.or(self.total_tokens);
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

enum ProviderStreamResult {
    Success {
        status: StatusCode,
        response: reqwest::Response,
    },
    CallerError {
        status: StatusCode,
        body: Value,
    },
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

    #[tokio::test]
    async fn proxies_streaming_chat_completion() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed streaming test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let upstream =
            streaming_upstream(StatusCode::OK, &["data: one\n\n", "data: [DONE]\n\n"]).await;
        let fixture = seed_route(&pool, &upstream, 10).await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"model":"gpt-4o-mini","messages":[],"stream":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "text/event-stream"
        );
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            "data: one\n\ndata: [DONE]\n\n"
        );
        assert_eq!(latest_log(&pool).await.0, 200);
    }

    #[tokio::test]
    async fn streams_from_fallback_before_first_chunk() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed streaming fallback test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let failing = upstream(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":{"message":"no"}}"#,
        )
        .await;
        let winning = streaming_upstream(StatusCode::OK, &["data: fallback\n\n"]).await;
        let fixture = seed_route(&pool, &failing, 10).await;
        seed_deployment(&pool, fixture.model_id, &winning, 20).await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"model":"gpt-4o-mini","messages":[],"stream":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "data: fallback\n\n");
        assert!(latest_log(&pool).await.2);
    }

    #[tokio::test]
    async fn key_cache_off_reads_postgres_each_time() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed key cache off test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let app = router_with_config(
            pool.clone(),
            KeyCacheConfig {
                mode: KeyCacheMode::Off,
                local_ttl_seconds: 60,
            },
            RateLimitConfig {
                mode: RateLimitMode::Local,
            },
            "redis://localhost:6379/0".to_owned(),
        );

        assert_eq!(
            chat_once(app.clone(), &fixture.plaintext_key)
                .await
                .status(),
            StatusCode::OK
        );
        revoke_key(&pool, fixture.key_id).await;
        assert_eq!(
            chat_once(app, &fixture.plaintext_key).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn key_cache_local_uses_ttl_cache() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed local key cache test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let app = router_with_config(
            pool.clone(),
            KeyCacheConfig {
                mode: KeyCacheMode::Local,
                local_ttl_seconds: 60,
            },
            RateLimitConfig {
                mode: RateLimitMode::Local,
            },
            "redis://localhost:6379/0".to_owned(),
        );

        assert_eq!(
            chat_once(app.clone(), &fixture.plaintext_key)
                .await
                .status(),
            StatusCode::OK
        );
        revoke_key(&pool, fixture.key_id).await;
        assert_eq!(
            chat_once(app, &fixture.plaintext_key).await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn local_rate_limit_rejects_sixty_first_request() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed local rate limit test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let app = router(pool);

        for _ in 0..60 {
            assert_eq!(
                chat_once(app.clone(), &fixture.plaintext_key)
                    .await
                    .status(),
                StatusCode::OK
            );
        }
        assert_eq!(
            chat_once(app, &fixture.plaintext_key).await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn redis_rate_limit_uses_shared_counter() {
        let Ok(url) = std::env::var("REVUE_HUB_TEST_REDIS_URL") else {
            eprintln!("skipping redis-backed rate limit test; set REVUE_HUB_TEST_REDIS_URL");
            return;
        };
        let client = redis::Client::open(url.as_str()).unwrap();
        let key = format!("test-rl-{}", Uuid::now_v7());

        for expected in 1..=61 {
            assert_eq!(redis_incr_minute(&client, &key).await.unwrap(), expected);
        }
        let mut connection = client.get_multiplexed_async_connection().await.unwrap();
        let ttl = redis::cmd("TTL")
            .arg(&key)
            .query_async::<i64>(&mut connection)
            .await
            .unwrap();
        assert!(ttl > 0);
    }

    #[tokio::test]
    async fn redis_rate_limit_works_when_key_cache_is_off() {
        let Ok(redis_url) = std::env::var("REVUE_HUB_TEST_REDIS_URL") else {
            eprintln!("skipping redis-backed proxy rate limit test; set REVUE_HUB_TEST_REDIS_URL");
            return;
        };
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed redis rate limit test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let app = router_with_config(
            pool,
            KeyCacheConfig {
                mode: KeyCacheMode::Off,
                local_ttl_seconds: 60,
            },
            RateLimitConfig {
                mode: RateLimitMode::Redis,
            },
            redis_url,
        );

        for _ in 0..60 {
            assert_eq!(
                chat_once(app.clone(), &fixture.plaintext_key)
                    .await
                    .status(),
                StatusCode::OK
            );
        }
        assert_eq!(
            chat_once(app, &fixture.plaintext_key).await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn key_cache_redis_shares_lookup_across_router_instances() {
        let Ok(redis_url) = std::env::var("REVUE_HUB_TEST_REDIS_URL") else {
            eprintln!("skipping redis-backed key cache test; set REVUE_HUB_TEST_REDIS_URL");
            return;
        };
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed redis key cache test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let config = KeyCacheConfig {
            mode: KeyCacheMode::Redis,
            local_ttl_seconds: 60,
        };
        let rate_limit = RateLimitConfig {
            mode: RateLimitMode::Local,
        };

        let first = router_with_config(
            pool.clone(),
            config.clone(),
            rate_limit.clone(),
            redis_url.clone(),
        );
        assert_eq!(
            chat_once(first, &fixture.plaintext_key).await.status(),
            StatusCode::OK
        );
        revoke_key(&pool, fixture.key_id).await;

        let second = router_with_config(pool, config, rate_limit, redis_url);
        assert_eq!(
            chat_once(second, &fixture.plaintext_key).await.status(),
            StatusCode::OK
        );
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

    async fn streaming_upstream(status: StatusCode, chunks: &[&'static str]) -> String {
        let chunks = chunks.to_vec();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let chunks = chunks.clone();
                async move {
                    assert_eq!(body["model"], "upstream-gpt");
                    let stream = async_stream::stream! {
                        for chunk in chunks {
                            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(chunk.as_bytes()));
                        }
                    };
                    (
                        status,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        Body::from_stream(stream),
                    )
                }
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
            key_id,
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

    async fn chat_once(app: Router, key: &str) -> Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"model":"gpt-4o-mini","messages":[]}"#))
                .unwrap(),
        )
        .await
        .unwrap()
    }

    async fn revoke_key(pool: &PgPool, key_id: Uuid) {
        sqlx::query("update virtual_keys set revoked_at = now() where id = $1")
            .bind(key_id)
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
        key_id: Uuid,
        model_id: Uuid,
        plaintext_key: String,
    }
}

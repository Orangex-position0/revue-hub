use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::{KeyCacheConfig, KeyCacheMode, RateLimitConfig, RateLimitMode};

type SecretResolver = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
const TRACE_ID_HEADER: &str = "x-revue-trace-id";

#[derive(Clone)]
pub(crate) struct ProxyState {
    pub(crate) pool: PgPool,
    pub(crate) client: Client,
    pub(crate) secret_resolver: SecretResolver,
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
    router_with_secret_resolver(
        pool,
        key_cache,
        rate_limit,
        redis_url,
        Arc::new(|name| std::env::var(name).ok()),
    )
}

pub fn router_with_secret_resolver(
    pool: PgPool,
    key_cache: KeyCacheConfig,
    rate_limit: RateLimitConfig,
    redis_url: String,
    secret_resolver: SecretResolver,
) -> Router {
    let redis = (matches!(key_cache.mode, KeyCacheMode::Redis)
        || matches!(rate_limit.mode, RateLimitMode::Redis))
    .then(|| redis::Client::open(redis_url.as_str()).ok())
    .flatten();

    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", get(list_models))
        .with_state(ProxyState {
            pool,
            client: Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("valid reqwest client"),
            secret_resolver,
            key_cache,
            local_keys: Arc::new(Mutex::new(HashMap::new())),
            rate_limit,
            local_limiter: Arc::new(Mutex::new(KeyRateLimiter::new())),
            redis,
        })
}

async fn list_models(
    State(state): State<ProxyState>,
    headers: HeaderMap,
) -> Result<Json<OpenAiModelList>, ProxyError> {
    let key = authenticate(&state, bearer(&headers)).await?;
    let models = available_models(&state.pool, key.id).await?;

    Ok(Json(OpenAiModelList {
        object: "list",
        data: models
            .into_iter()
            .map(|id| OpenAiModel {
                id,
                object: "model",
                created: 0,
                owned_by: "revue-hub",
            })
            .collect(),
    }))
}

async fn chat_completions(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let trace_id = Uuid::now_v7();
    let command = crate::usecases::chat_completion::ChatCompletionCommand {
        bearer_token: bearer(&headers).map(str::to_owned),
        body,
        trace_id,
    };

    match crate::usecases::chat_completion::execute(state, command).await? {
        crate::usecases::chat_completion::ChatCompletionResult::Json {
            status,
            body,
            trace_id,
        } => Ok(with_trace_header(
            (status, Json(body)).into_response(),
            trace_id,
        )),
        crate::usecases::chat_completion::ChatCompletionResult::Stream {
            status,
            stream,
            trace_id,
        } => Ok(with_trace_header(
            (
                status,
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response(),
            trace_id,
        )),
    }
}

fn with_trace_header(mut response: Response, trace_id: Uuid) -> Response {
    response.headers_mut().insert(
        TRACE_ID_HEADER,
        HeaderValue::from_str(&trace_id.to_string()).expect("uuid is a valid header value"),
    );
    response
}

pub(crate) async fn stream_chat(
    state: ProxyState,
    input: StreamChatInput,
) -> Result<crate::usecases::chat_completion::ChatCompletionResult, ProxyError> {
    let StreamChatInput {
        key_id,
        model_id,
        model_name,
        deployments,
        mut request,
        started,
        trace_id,
    } = input;
    let log_context = LogContext {
        pool: state.pool.clone(),
        trace_id,
        is_streaming: true,
    };
    let mut fallback_used = false;
    let mut last_error = None;
    for (index, deployment) in deployments.iter().enumerate() {
        let attempt_count = index as i32 + 1;
        request["model"] = Value::String(deployment.upstream_model_name.clone());
        match forward_stream(
            &state.client,
            state.secret_resolver.as_ref(),
            deployment,
            &request,
        )
        .await
        {
            Ok(ProviderStreamResult::Success { status, response }) => {
                let mut stream = response.bytes_stream();
                let first_chunk = match stream.next().await {
                    Some(Ok(bytes)) => bytes,
                    Some(Err(error)) => {
                        tracing::warn!(%error, "streaming upstream failed before first chunk");
                        last_error = Some(ProxyError::fallbackable_gateway("provider_unreachable"));
                        if index + 1 < deployments.len() {
                            fallback_used = true;
                        }
                        continue;
                    }
                    None => Bytes::new(),
                };
                let record = StreamLogRecord {
                    pool: state.pool.clone(),
                    started,
                    base: LogBase::new(
                        log_context.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name),
                        status,
                        started.elapsed(),
                        fallback_used,
                    )
                    .with_routing(
                        attempt_count,
                        if fallback_used {
                            "fallback_success"
                        } else {
                            "primary_success"
                        },
                    ),
                    provider_id: deployment.provider_id,
                    deployment_id: deployment.id,
                };
                let stream = Box::pin(async_stream::stream! {
                    let mut interrupted = false;
                    let mut usage = Usage::default();
                    if !first_chunk.is_empty() {
                        usage.merge_sse_bytes(&first_chunk);
                        yield Ok::<Bytes, std::io::Error>(first_chunk);
                    }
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
                    tokio::spawn(async move {
                        record.insert(interrupted, usage).await;
                    });
                });
                return Ok(
                    crate::usecases::chat_completion::ChatCompletionResult::Stream {
                        status,
                        stream,
                        trace_id,
                    },
                );
            }
            Ok(ProviderStreamResult::CallerError { status }) => {
                record_failure(
                    LogBase::new(
                        log_context.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name),
                        status,
                        started.elapsed(),
                        fallback_used,
                    )
                    .with_routing(
                        attempt_count,
                        if fallback_used {
                            "fallback_success"
                        } else {
                            "primary_success"
                        },
                    ),
                    Some(deployment),
                    "provider_error",
                );
                return Ok(
                    crate::usecases::chat_completion::ChatCompletionResult::Json {
                        status,
                        body: error_body("provider_error"),
                        trace_id,
                    },
                );
            }
            Err(error) => {
                if error.fallbackable && index + 1 < deployments.len() {
                    last_error = Some(error);
                    fallback_used = true;
                    continue;
                }
                record_failure(
                    LogBase::new(
                        log_context.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name),
                        error.log_status(),
                        started.elapsed(),
                        fallback_used,
                    )
                    .with_routing(
                        if error.code == "provider_api_key_missing" {
                            attempt_count - 1
                        } else {
                            attempt_count
                        },
                        if error.code == "provider_api_key_missing" {
                            "not_routed"
                        } else {
                            "all_attempts_failed"
                        },
                    ),
                    Some(deployment),
                    error.code,
                );
                return Err(ProxyError::gateway(error.code).with_trace_id(trace_id));
            }
        }
    }

    let error = last_error.unwrap_or(ProxyError::gateway("provider_unavailable"));
    let attempt_count = deployments.len() as i32;
    record_failure(
        LogBase::new(
            log_context,
            Some(key_id),
            Some(model_id),
            Some(model_name),
            error.log_status(),
            started.elapsed(),
            fallback_used,
        )
        .with_routing(attempt_count, "all_attempts_failed"),
        deployments.last(),
        error.code,
    );
    Err(ProxyError::gateway(error.code).with_trace_id(trace_id))
}

pub(crate) async fn authenticate(
    state: &ProxyState,
    token: Option<&str>,
) -> Result<VirtualKey, ProxyError> {
    let Some(token) = token else {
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
    let key: Option<VirtualKey> = sqlx::query_as(
        r#"
        select id, budget_tokens, rpm_limit, tpm_limit, expires_at
        from virtual_keys
        where key_hash = $1 and revoked_at is null
        "#,
    )
    .bind(hash)
    .fetch_optional(pool)
    .await?;

    reject_expired_key(key.ok_or_else(|| ProxyError::unauthorized("invalid_api_key"))?)
}

async fn authenticate_local(state: &ProxyState, hash: &str) -> Result<VirtualKey, ProxyError> {
    if let Some(key) = state.local_keys.lock().unwrap().get(hash) {
        if key.expires_at > Instant::now() {
            let key = VirtualKey {
                id: key.id,
                budget_tokens: key.budget_tokens,
                rpm_limit: key.rpm_limit,
                tpm_limit: key.tpm_limit,
                expires_at: key.key_expires_at,
            };
            return reject_expired_key(key);
        }
    }

    let key = authenticate_pg(&state.pool, hash).await?;
    cache_local_key(state, hash, &key);
    Ok(key)
}

async fn authenticate_redis(state: &ProxyState, hash: &str) -> Result<VirtualKey, ProxyError> {
    if let Some(key) = state.local_keys.lock().unwrap().get(hash) {
        if key.expires_at > Instant::now() {
            let key = VirtualKey {
                id: key.id,
                budget_tokens: key.budget_tokens,
                rpm_limit: key.rpm_limit,
                tpm_limit: key.tpm_limit,
                expires_at: key.key_expires_at,
            };
            return reject_expired_key(key);
        }
    }

    if let Some(redis) = &state.redis {
        if let Ok(Some(value)) = redis_get(redis, &format!("vk:{hash}")).await {
            if let Some(key) = parse_cached_key(&value) {
                cache_local_key(state, hash, &key);
                return reject_expired_key(key);
            }
            if Uuid::parse_str(&value).is_ok() {
                let key = authenticate_pg(&state.pool, hash).await?;
                cache_local_key(state, hash, &key);
                return Ok(key);
            }
        }
    }

    let key = authenticate_pg(&state.pool, hash).await?;
    cache_local_key(state, hash, &key);
    if let Some(redis) = &state.redis {
        let _ = redis_set_ex(
            redis,
            &format!("vk:{hash}"),
            &format!(
                "{}:{}:{}:{}:{}",
                key.id,
                key.rpm_limit,
                cache_i32(key.tpm_limit),
                cache_i32(key.budget_tokens),
                cache_time(key.expires_at)
            ),
            state.key_cache.local_ttl_seconds,
        )
        .await;
    }
    Ok(key)
}

fn reject_expired_key(key: VirtualKey) -> Result<VirtualKey, ProxyError> {
    if key.is_expired() {
        Err(ProxyError::unauthorized("expired_api_key"))
    } else {
        Ok(key)
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

pub(crate) async fn require_key_rate_limit(
    state: &ProxyState,
    key_id: Uuid,
    rpm_limit: i32,
) -> Result<(), ProxyError> {
    match state.rate_limit.mode {
        RateLimitMode::Local => {
            if state
                .local_limiter
                .lock()
                .unwrap()
                .allow(key_id, rpm_limit as usize, Instant::now())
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
                if count <= rpm_limit as i64 {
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

pub(crate) async fn require_key_token_limits(
    pool: &PgPool,
    key: &VirtualKey,
) -> Result<(), ProxyError> {
    if let Some(budget_tokens) = key.budget_tokens {
        let used_tokens: i64 = sqlx::query_scalar(
            r#"
            select coalesce(sum(total_tokens), 0)::bigint
            from request_logs
            where virtual_key_id = $1
            "#,
        )
        .bind(key.id)
        .fetch_one(pool)
        .await?;

        if used_tokens >= i64::from(budget_tokens) {
            return Err(ProxyError::rate_limited("budget_exhausted"));
        }
    }

    if let Some(tpm_limit) = key.tpm_limit {
        let used_tokens: i64 = sqlx::query_scalar(
            r#"
            select coalesce(sum(total_tokens), 0)::bigint
            from request_logs
            where virtual_key_id = $1
              and created_at >= now() - interval '60 seconds'
            "#,
        )
        .bind(key.id)
        .fetch_one(pool)
        .await?;

        if used_tokens >= i64::from(tpm_limit) {
            return Err(ProxyError::rate_limited("token_rate_limit_exceeded"));
        }
    }

    Ok(())
}

fn cache_local_key(state: &ProxyState, hash: &str, key: &VirtualKey) {
    state.local_keys.lock().unwrap().insert(
        hash.to_owned(),
        CachedKey {
            id: key.id,
            budget_tokens: key.budget_tokens,
            rpm_limit: key.rpm_limit,
            tpm_limit: key.tpm_limit,
            key_expires_at: key.expires_at,
            expires_at: Instant::now() + Duration::from_secs(state.key_cache.local_ttl_seconds),
        },
    );
}

fn parse_cached_key(value: &str) -> Option<VirtualKey> {
    let parts = value.split(':').collect::<Vec<_>>();
    if parts.len() == 2 {
        return Some(VirtualKey {
            id: Uuid::parse_str(parts[0]).ok()?,
            budget_tokens: None,
            rpm_limit: parts[1].parse().ok()?,
            tpm_limit: None,
            expires_at: None,
        });
    }
    if parts.len() != 5 {
        return None;
    }
    Some(VirtualKey {
        id: Uuid::parse_str(parts[0]).ok()?,
        rpm_limit: parts[1].parse().ok()?,
        tpm_limit: parse_cached_i32(parts[2])?,
        budget_tokens: parse_cached_i32(parts[3])?,
        expires_at: parse_cached_time(parts[4])?,
    })
}

fn cache_i32(value: Option<i32>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| value.to_string())
}

fn parse_cached_i32(value: &str) -> Option<Option<i32>> {
    if value == "-" {
        Some(None)
    } else {
        Some(Some(value.parse().ok()?))
    }
}

fn cache_time(value: Option<OffsetDateTime>) -> String {
    value.map_or_else(
        || "-".to_owned(),
        |value| value.unix_timestamp().to_string(),
    )
}

fn parse_cached_time(value: &str) -> Option<Option<OffsetDateTime>> {
    if value == "-" {
        Some(None)
    } else {
        Some(Some(
            OffsetDateTime::from_unix_timestamp(value.parse().ok()?).ok()?,
        ))
    }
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

pub(crate) async fn model_id(pool: &PgPool, model_name: &str) -> Result<Uuid, ProxyError> {
    let row: Option<(Uuid,)> =
        sqlx::query_as("select id from models where name = $1 and disabled = false")
            .bind(model_name)
            .fetch_optional(pool)
            .await?;

    row.map(|row| row.0)
        .ok_or_else(|| ProxyError::not_found("model_not_found"))
}

pub(crate) async fn available_models(
    pool: &PgPool,
    key_id: Uuid,
) -> Result<Vec<String>, ProxyError> {
    sqlx::query_scalar(
        r#"
        select m.name
        from models m
        where m.disabled = false
          and (
            not exists (
                select 1
                from virtual_key_model_access a
                where a.virtual_key_id = $1
            )
            or exists (
                select 1
                from virtual_key_model_access a
                where a.virtual_key_id = $1 and a.model_id = m.id
            )
          )
        order by m.created_at, m.name
        "#,
    )
    .bind(key_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

pub(crate) async fn require_model_access(
    pool: &PgPool,
    key_id: Uuid,
    model_id: Uuid,
) -> Result<(), ProxyError> {
    let row: (bool,) = sqlx::query_as(
        r#"
        select
          not exists (
              select 1
              from virtual_key_model_access
              where virtual_key_id = $1
          )
          or exists (
              select 1
              from virtual_key_model_access
              where virtual_key_id = $1 and model_id = $2
          )
        "#,
    )
    .bind(key_id)
    .bind(model_id)
    .fetch_one(pool)
    .await?;

    row.0
        .then_some(())
        .ok_or_else(|| ProxyError::forbidden("model_access_denied"))
}

pub(crate) async fn deployments(
    pool: &PgPool,
    model_id: Uuid,
) -> Result<Vec<RouteDeployment>, ProxyError> {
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

pub(crate) async fn forward(
    client: &Client,
    secret_resolver: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    deployment: &RouteDeployment,
    body: &Value,
) -> Result<ProviderResult, ProxyError> {
    let api_key = secret_resolver(&deployment.api_key_env_var)
        .ok_or_else(|| ProxyError::gateway("provider_api_key_missing"))?;
    let response = client
        .post(format!(
            "{}/chat/completions",
            deployment.base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key)
        .json(body)
        .send()
        .await
        .map_err(|_| ProxyError::fallbackable_gateway("provider_unreachable"))?;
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
        Ok(ProviderResult::CallerError { status })
    }
}

async fn forward_stream(
    client: &Client,
    secret_resolver: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    deployment: &RouteDeployment,
    body: &Value,
) -> Result<ProviderStreamResult, ProxyError> {
    let api_key = secret_resolver(&deployment.api_key_env_var)
        .ok_or_else(|| ProxyError::gateway("provider_api_key_missing"))?;
    let response = client
        .post(format!(
            "{}/chat/completions",
            deployment.base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key)
        .json(body)
        .send()
        .await
        .map_err(|_| ProxyError::fallbackable_gateway("provider_unreachable"))?;
    let status = response.status();

    if status.is_success() {
        Ok(ProviderStreamResult::Success { status, response })
    } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Err(ProxyError::upstream_failure(status, "provider_unavailable"))
    } else {
        Ok(ProviderStreamResult::CallerError { status })
    }
}

pub(crate) fn record_later(record: LogRecord) {
    tokio::spawn(async move {
        if let Err(error) = record.insert().await {
            tracing::warn!(%error, "failed to record request log");
        }
    });
}

pub(crate) fn record_failure(
    base: LogBase,
    deployment: Option<&RouteDeployment>,
    code: &'static str,
) {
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
    hits: HashMap<Uuid, VecDeque<Instant>>,
}

struct CachedKey {
    id: Uuid,
    budget_tokens: Option<i32>,
    rpm_limit: i32,
    tpm_limit: Option<i32>,
    key_expires_at: Option<OffsetDateTime>,
    expires_at: Instant,
}

impl KeyRateLimiter {
    fn new() -> Self {
        Self {
            hits: HashMap::new(),
        }
    }

    fn allow(&mut self, key_id: Uuid, max_per_minute: usize, now: Instant) -> bool {
        let hits = self.hits.entry(key_id).or_default();
        while hits
            .front()
            .is_some_and(|hit| now.duration_since(*hit) >= Duration::from_secs(60))
        {
            hits.pop_front();
        }
        if hits.len() >= max_per_minute {
            return false;
        }
        hits.push_back(now);
        true
    }
}

pub(crate) struct LogRecord {
    pool: PgPool,
    trace_id: Uuid,
    virtual_key_id: Option<Uuid>,
    model_id: Option<Uuid>,
    model_name: Option<String>,
    provider_id: Option<Uuid>,
    model_deployment_id: Option<Uuid>,
    status_code: StatusCode,
    latency_ms: i32,
    fallback_used: bool,
    is_streaming: bool,
    attempt_count: i32,
    routing_outcome: &'static str,
    error_code: Option<&'static str>,
    error_message: Option<&'static str>,
    usage: Usage,
}

pub(crate) struct StreamChatInput {
    pub(crate) key_id: Uuid,
    pub(crate) model_id: Uuid,
    pub(crate) model_name: String,
    pub(crate) deployments: Vec<RouteDeployment>,
    pub(crate) request: Value,
    pub(crate) started: Instant,
    pub(crate) trace_id: Uuid,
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
            trace_id: self.base.trace_id,
            virtual_key_id: self.base.virtual_key_id,
            model_id: self.base.model_id,
            model_name: self.base.model_name,
            provider_id: Some(self.provider_id),
            model_deployment_id: Some(self.deployment_id),
            status_code: self.base.status_code,
            latency_ms: self.base.latency_ms,
            fallback_used: self.base.fallback_used,
            is_streaming: self.base.is_streaming,
            attempt_count: self.base.attempt_count,
            routing_outcome: if interrupted {
                "stream_interrupted"
            } else {
                self.base.routing_outcome
            },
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

#[derive(Clone)]
pub(crate) struct LogContext {
    pub(crate) pool: PgPool,
    pub(crate) trace_id: Uuid,
    pub(crate) is_streaming: bool,
}

pub(crate) struct LogBase {
    pool: PgPool,
    trace_id: Uuid,
    virtual_key_id: Option<Uuid>,
    model_id: Option<Uuid>,
    model_name: Option<String>,
    status_code: StatusCode,
    latency_ms: i32,
    fallback_used: bool,
    is_streaming: bool,
    attempt_count: i32,
    routing_outcome: &'static str,
}

impl LogBase {
    pub(crate) fn new(
        context: LogContext,
        virtual_key_id: Option<Uuid>,
        model_id: Option<Uuid>,
        model_name: Option<String>,
        status_code: StatusCode,
        latency: Duration,
        fallback_used: bool,
    ) -> Self {
        Self {
            pool: context.pool,
            trace_id: context.trace_id,
            virtual_key_id,
            model_id,
            model_name,
            status_code,
            latency_ms: latency.as_millis().min(i32::MAX as u128) as i32,
            fallback_used,
            is_streaming: context.is_streaming,
            attempt_count: 0,
            routing_outcome: "not_routed",
        }
    }

    pub(crate) fn with_routing(
        mut self,
        attempt_count: i32,
        routing_outcome: &'static str,
    ) -> Self {
        self.attempt_count = attempt_count;
        self.routing_outcome = routing_outcome;
        self
    }
}

impl LogRecord {
    pub(crate) fn success(
        base: LogBase,
        attempt_count: i32,
        routing_outcome: &'static str,
        deployment: &RouteDeployment,
        body: &Value,
    ) -> Self {
        let base = base.with_routing(attempt_count, routing_outcome);
        Self {
            pool: base.pool,
            trace_id: base.trace_id,
            virtual_key_id: base.virtual_key_id,
            model_id: base.model_id,
            model_name: base.model_name,
            provider_id: Some(deployment.provider_id),
            model_deployment_id: Some(deployment.id),
            status_code: base.status_code,
            latency_ms: base.latency_ms,
            fallback_used: base.fallback_used,
            is_streaming: base.is_streaming,
            attempt_count: base.attempt_count,
            routing_outcome: base.routing_outcome,
            error_code: None,
            error_message: None,
            usage: Usage::from_body(body),
        }
    }

    fn failure(base: LogBase, deployment: Option<&RouteDeployment>, code: &'static str) -> Self {
        Self {
            pool: base.pool,
            trace_id: base.trace_id,
            virtual_key_id: base.virtual_key_id,
            model_id: base.model_id,
            model_name: base.model_name,
            provider_id: deployment.map(|deployment| deployment.provider_id),
            model_deployment_id: deployment.map(|deployment| deployment.id),
            status_code: base.status_code,
            latency_ms: base.latency_ms,
            fallback_used: base.fallback_used,
            is_streaming: base.is_streaming,
            attempt_count: base.attempt_count,
            routing_outcome: base.routing_outcome,
            error_code: Some(code),
            error_message: Some(code),
            usage: Usage::default(),
        }
    }

    async fn insert(self) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            insert into request_logs (
                id, trace_id, virtual_key_id, model_id, model_name, provider_id, model_deployment_id,
                status_code, latency_ms, fallback_used, is_streaming, attempt_count, routing_outcome,
                error_code, error_message, prompt_tokens, completion_tokens, total_tokens
            )
            values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(self.trace_id)
        .bind(self.virtual_key_id)
        .bind(self.model_id)
        .bind(self.model_name)
        .bind(self.provider_id)
        .bind(self.model_deployment_id)
        .bind(self.status_code.as_u16() as i32)
        .bind(self.latency_ms)
        .bind(self.fallback_used)
        .bind(self.is_streaming)
        .bind(self.attempt_count)
        .bind(self.routing_outcome)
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

pub(crate) enum ProviderResult {
    Success { status: StatusCode, body: Value },
    CallerError { status: StatusCode },
}

enum ProviderStreamResult {
    Success {
        status: StatusCode,
        response: reqwest::Response,
    },
    CallerError {
        status: StatusCode,
    },
}

#[derive(sqlx::FromRow)]
pub(crate) struct VirtualKey {
    pub(crate) id: Uuid,
    pub(crate) budget_tokens: Option<i32>,
    pub(crate) rpm_limit: i32,
    pub(crate) tpm_limit: Option<i32>,
    expires_at: Option<OffsetDateTime>,
}

impl VirtualKey {
    fn is_expired(&self) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at <= OffsetDateTime::now_utc())
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct RouteDeployment {
    id: Uuid,
    provider_id: Uuid,
    pub(crate) upstream_model_name: String,
    base_url: String,
    api_key_env_var: String,
}

#[derive(Debug)]
pub(crate) struct ProxyError {
    pub(crate) status: StatusCode,
    upstream_status: Option<StatusCode>,
    kind: &'static str,
    pub(crate) code: &'static str,
    pub(crate) fallbackable: bool,
    trace_id: Option<Uuid>,
}

impl ProxyError {
    pub(crate) fn bad_request(code: &'static str) -> Self {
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

    pub(crate) fn not_found(code: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, "invalid_request_error", code)
    }

    pub(crate) fn gateway(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "gateway_error", code)
    }

    pub(crate) fn fallbackable_gateway(code: &'static str) -> Self {
        Self {
            fallbackable: true,
            ..Self::gateway(code)
        }
    }

    fn upstream_failure(status: StatusCode, code: &'static str) -> Self {
        Self {
            upstream_status: Some(status),
            ..Self::fallbackable_gateway(code)
        }
    }

    pub(crate) fn log_status(&self) -> StatusCode {
        self.upstream_status.unwrap_or(self.status)
    }

    pub(crate) fn with_trace_id(mut self, trace_id: Uuid) -> Self {
        self.trace_id = Some(trace_id);
        self
    }

    fn new(status: StatusCode, kind: &'static str, code: &'static str) -> Self {
        Self {
            status,
            upstream_status: None,
            kind,
            code,
            fallbackable: false,
            trace_id: None,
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
        let mut response = (
            self.status,
            Json(error_body_with_kind(self.kind, self.code)),
        )
            .into_response();
        if let Some(trace_id) = self.trace_id {
            response = with_trace_header(response, trace_id);
        }
        response
    }
}

pub(crate) fn error_body(code: &'static str) -> Value {
    error_body_with_kind("gateway_error", code)
}

#[derive(Serialize)]
struct OpenAiModelList {
    object: &'static str,
    data: Vec<OpenAiModel>,
}

#[derive(Serialize)]
struct OpenAiModel {
    id: String,
    object: &'static str,
    created: i64,
    owned_by: &'static str,
}

fn error_body_with_kind(kind: &'static str, code: &'static str) -> Value {
    json!({
        "error": {
            "message": code,
            "type": kind,
            "code": code
        }
    })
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

    #[test]
    fn cached_key_round_trips_virtual_key_governance_fields() {
        let key_id = Uuid::now_v7();
        let expires_at = OffsetDateTime::from_unix_timestamp(1_893_456_000).unwrap();
        let cached = format!(
            "{}:{}:{}:{}:{}",
            key_id,
            60,
            cache_i32(Some(500)),
            cache_i32(Some(1_000)),
            cache_time(Some(expires_at))
        );

        let key = parse_cached_key(&cached).unwrap();

        assert_eq!(key.id, key_id);
        assert_eq!(key.rpm_limit, 60);
        assert_eq!(key.tpm_limit, Some(500));
        assert_eq!(key.budget_tokens, Some(1_000));
        assert_eq!(key.expires_at, Some(expires_at));
    }

    #[tokio::test]
    async fn models_requires_virtual_key() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://revue_hub:revue_hub@localhost:5432/revue_hub")
            .unwrap();

        let response = router(pool)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = json_body(response).await;
        assert_eq!(body["error"]["code"], "invalid_api_key");
    }

    #[tokio::test]
    async fn models_lists_enabled_models_available_to_key() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed models test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let hidden_model_id = seed_model(&pool, "hidden-model", false).await;
        let _disabled_model_id = seed_model(&pool, "disabled-model", true).await;
        allow_model(&pool, fixture.key_id, hidden_model_id).await;

        let response = models_once(router(pool), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(body["object"], "list");
        assert_eq!(body["data"].as_array().unwrap().len(), 2);
        assert_eq!(body["data"][0]["id"], "gpt-4o-mini");
        assert_eq!(body["data"][0]["object"], "model");
        assert_eq!(body["data"][0]["created"], 0);
        assert_eq!(body["data"][0]["owned_by"], "revue-hub");
        assert_eq!(body["data"][1]["id"], "hidden-model");
    }

    #[tokio::test]
    async fn models_lists_all_enabled_models_when_key_has_no_allowlist() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed unrestricted models test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        sqlx::query("delete from virtual_key_model_access where virtual_key_id = $1")
            .bind(fixture.key_id)
            .execute(&pool)
            .await
            .unwrap();
        let _second_model_id = seed_model(&pool, "second-model", false).await;
        let _disabled_model_id = seed_model(&pool, "disabled-model", true).await;

        let response = models_once(router(pool), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(body["object"], "list");
        assert_eq!(body["data"].as_array().unwrap().len(), 2);
        assert_eq!(body["data"][0]["id"], "gpt-4o-mini");
        assert_eq!(body["data"][1]["id"], "second-model");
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        let body = json_body(response).await;
        assert_eq!(body["id"], "chatcmpl-test");

        let log = latest_log(&pool).await;
        assert_eq!(log.0, 200);
        assert_eq!(log.1, Some(8));
        assert!(!log.2);
        assert_eq!(log.3, trace_id);
        assert!(!log.4);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "primary_success");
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
        let log = latest_log(&pool).await;
        assert!(log.2);
        assert_eq!(log.5, 2);
        assert_eq!(log.6, "fallback_success");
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        assert_eq!(
            json_body(response).await["error"]["code"],
            "provider_unavailable"
        );
        let log = latest_log(&pool).await;
        assert_eq!(log.0, 429);
        assert!(log.2);
        assert_eq!(log.3, trace_id);
        assert_eq!(log.5, 2);
        assert_eq!(log.6, "all_attempts_failed");
    }

    #[tokio::test]
    async fn missing_provider_secret_does_not_fallback() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed provider secret test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let missing = upstream(StatusCode::OK, r#"{"id":"should-not-call"}"#).await;
        let winning = upstream(StatusCode::OK, r#"{"id":"should-not-fallback"}"#).await;
        let fixture = seed_route(&pool, &missing, 10).await;
        seed_deployment(&pool, fixture.model_id, &winning, 20).await;
        sqlx::query("update providers set api_key_env_var = $2 where id = $1")
            .bind(fixture.provider_id)
            .bind(format!(
                "REVUE_HUB_MISSING_PROVIDER_KEY_{}",
                Uuid::now_v7().simple()
            ))
            .execute(&pool)
            .await
            .unwrap();

        let response = chat_once(router(pool.clone()), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            json_body(response).await["error"]["code"],
            "provider_api_key_missing"
        );
        let log = latest_log(&pool).await;
        assert!(!log.2);
        assert_eq!(log.5, 0);
        assert_eq!(log.6, "not_routed");
    }

    #[tokio::test]
    async fn provider_4xx_uses_gateway_error_envelope() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed provider 4xx test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::BAD_REQUEST, r#"{"provider":"shape"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;

        let response = chat_once(router(pool), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = json_body(response).await;
        assert_eq!(body["error"]["code"], "provider_error");
        assert_eq!(body["error"]["type"], "gateway_error");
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            "data: one\n\ndata: [DONE]\n\n"
        );
        let log = latest_log(&pool).await;
        assert_eq!(log.0, 200);
        assert_eq!(log.3, trace_id);
        assert!(log.4);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "primary_success");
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
        let log = latest_log(&pool).await;
        assert!(log.2);
        assert!(log.4);
        assert_eq!(log.5, 2);
        assert_eq!(log.6, "fallback_success");
    }

    #[tokio::test]
    async fn streams_from_fallback_when_first_chunk_fails() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed streaming first chunk fallback test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let failing = streaming_error_upstream().await;
        let winning = streaming_upstream(StatusCode::OK, &["data: fallback-after-error\n\n"]).await;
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
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            "data: fallback-after-error\n\n"
        );
        let log = latest_log(&pool).await;
        assert!(log.2);
        assert!(log.4);
        assert_eq!(log.5, 2);
        assert_eq!(log.6, "fallback_success");
    }

    #[tokio::test]
    async fn records_stream_interruption_after_first_chunk() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed streaming interruption test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = streaming_interrupted_upstream().await;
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
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "data: first\n\n");
        let log = latest_log(&pool).await;
        assert!(!log.2);
        assert!(log.4);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "stream_interrupted");
        assert_eq!(log.7.as_deref(), Some("stream_interrupted"));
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
    async fn local_rate_limit_uses_virtual_key_rpm_limit() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed local rate limit test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        set_key_rpm(&pool, fixture.key_id, 2).await;
        let app = router(pool);

        for _ in 0..2 {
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
    async fn rejects_chat_completion_when_virtual_key_budget_is_exhausted() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed budget enforcement test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"should-not-call"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        set_key_budget(&pool, fixture.key_id, 8).await;
        seed_request_tokens(&pool, fixture.key_id, fixture.model_id, 8).await;

        let response = chat_once(router(pool.clone()), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = json_body(response).await;
        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert_eq!(body["error"]["code"], "budget_exhausted");
        let log = latest_log(&pool).await;
        assert_eq!(log.7.as_deref(), Some("budget_exhausted"));
        assert_eq!(log.5, 0);
        assert_eq!(log.6, "not_routed");
    }

    #[tokio::test]
    async fn rejects_chat_completion_when_virtual_key_tpm_limit_is_exhausted() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed tpm test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"should-not-call"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        set_key_tpm(&pool, fixture.key_id, 8).await;
        seed_request_tokens(&pool, fixture.key_id, fixture.model_id, 8).await;

        let response = chat_once(router(pool.clone()), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = json_body(response).await;
        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert_eq!(body["error"]["code"], "token_rate_limit_exceeded");
        let log = latest_log(&pool).await;
        assert_eq!(log.7.as_deref(), Some("token_rate_limit_exceeded"));
        assert_eq!(log.5, 0);
        assert_eq!(log.6, "not_routed");
    }

    #[tokio::test]
    async fn rejects_chat_completion_when_virtual_key_is_expired() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed key expiration test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"should-not-call"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        expire_key(&pool, fixture.key_id).await;

        let response = chat_once(router(pool.clone()), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = json_body(response).await;
        assert_eq!(body["error"]["type"], "authentication_error");
        assert_eq!(body["error"]["code"], "expired_api_key");
        let log = latest_log(&pool).await;
        assert_eq!(log.7.as_deref(), Some("expired_api_key"));
        assert_eq!(log.5, 0);
        assert_eq!(log.6, "not_routed");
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

    #[tokio::test]
    async fn key_cache_redis_uses_cached_rpm_limit_without_postgres_read() {
        let Ok(redis_url) = std::env::var("REVUE_HUB_TEST_REDIS_URL") else {
            eprintln!("skipping redis-backed key rpm cache test; set REVUE_HUB_TEST_REDIS_URL");
            return;
        };
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed redis key rpm cache test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-test"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        set_key_rpm(&pool, fixture.key_id, 2).await;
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
        set_key_rpm(&pool, fixture.key_id, 60).await;

        let second = router_with_config(pool, config, rate_limit, redis_url);
        for _ in 0..2 {
            assert_eq!(
                chat_once(second.clone(), &fixture.plaintext_key)
                    .await
                    .status(),
                StatusCode::OK
            );
        }
        assert_eq!(
            chat_once(second, &fixture.plaintext_key).await.status(),
            StatusCode::TOO_MANY_REQUESTS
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

    async fn streaming_error_upstream() -> String {
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["model"], "upstream-gpt");
                let stream = async_stream::stream! {
                    yield Err::<Bytes, std::io::Error>(std::io::Error::other("stream failed"));
                };
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(stream),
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

    async fn streaming_interrupted_upstream() -> String {
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["model"], "upstream-gpt");
                let stream = async_stream::stream! {
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: first\n\n"));
                    yield Err::<Bytes, std::io::Error>(std::io::Error::other("stream interrupted"));
                };
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(stream),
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
        sqlx::query("insert into virtual_keys (id, name, key_hash, key_prefix, key_kind, rpm_limit) values ($1, 'test-key', $2, $3, 'test', 60)")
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
            provider_id,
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

    async fn seed_model(pool: &PgPool, name: &str, disabled: bool) -> Uuid {
        let model_id = Uuid::now_v7();
        sqlx::query("insert into models (id, name, disabled) values ($1, $2, $3)")
            .bind(model_id)
            .bind(name)
            .bind(disabled)
            .execute(pool)
            .await
            .unwrap();
        model_id
    }

    async fn allow_model(pool: &PgPool, key_id: Uuid, model_id: Uuid) {
        sqlx::query(
            "insert into virtual_key_model_access (virtual_key_id, model_id) values ($1, $2)",
        )
        .bind(key_id)
        .bind(model_id)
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

    async fn models_once(app: Router, key: &str) -> Response {
        app.oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/models")
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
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

    async fn set_key_rpm(pool: &PgPool, key_id: Uuid, rpm_limit: i32) {
        sqlx::query("update virtual_keys set rpm_limit = $2 where id = $1")
            .bind(key_id)
            .bind(rpm_limit)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn set_key_budget(pool: &PgPool, key_id: Uuid, budget_tokens: i32) {
        sqlx::query("update virtual_keys set budget_tokens = $2 where id = $1")
            .bind(key_id)
            .bind(budget_tokens)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn set_key_tpm(pool: &PgPool, key_id: Uuid, tpm_limit: i32) {
        sqlx::query("update virtual_keys set tpm_limit = $2 where id = $1")
            .bind(key_id)
            .bind(tpm_limit)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn expire_key(pool: &PgPool, key_id: Uuid) {
        sqlx::query(
            "update virtual_keys set expires_at = now() - interval '1 second' where id = $1",
        )
        .bind(key_id)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_request_tokens(pool: &PgPool, key_id: Uuid, model_id: Uuid, total_tokens: i32) {
        sqlx::query(
            r#"
            insert into request_logs (
                id, trace_id, virtual_key_id, model_id, model_name, status_code,
                latency_ms, routing_outcome, total_tokens
            )
            values ($1, $2, $3, $4, 'gpt-4o-mini', 200, 1, 'primary_success', $5)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(key_id)
        .bind(model_id)
        .bind(total_tokens)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn latest_log(
        pool: &PgPool,
    ) -> (
        i32,
        Option<i32>,
        bool,
        Uuid,
        bool,
        i32,
        String,
        Option<String>,
    ) {
        for _ in 0..20 {
            if let Some(row) = sqlx::query_as::<
                _,
                (
                    i32,
                    Option<i32>,
                    bool,
                    Uuid,
                    bool,
                    i32,
                    String,
                    Option<String>,
                ),
            >(
                r#"
                select
                    status_code, total_tokens, fallback_used, trace_id,
                    is_streaming, attempt_count, routing_outcome, error_code
                from request_logs
                order by created_at desc limit 1
                "#,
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
        provider_id: Uuid,
        plaintext_key: String,
    }
}

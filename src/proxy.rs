use std::{
    collections::{HashMap, VecDeque},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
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
use futures_util::{Stream, StreamExt};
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
const MAX_PENDING_SSE_EVENT_BYTES: usize = 1024 * 1024;
const TIKTOKEN_RS_VERSION: &str = "0.7.0";
static LOG_PERSISTENCE_FAILURES: AtomicU64 = AtomicU64::new(0);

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
    let mut attempts: Vec<RouteAttemptRecord> = Vec::new();
    'deployments: for (index, deployment) in deployments.iter().enumerate() {
        request["model"] = Value::String(deployment.upstream_model_name.clone());
        let api_key = match provider_api_key(&state, deployment) {
            Ok(api_key) => api_key,
            Err(error) => {
                if let Some(last_attempt) = attempts.last_mut() {
                    last_attempt.next_attempt_followed = false;
                }
                let routing_outcome = if attempts.is_empty() {
                    "not_routed"
                } else {
                    "all_attempts_failed"
                };
                record_failure_with_attempts(
                    LogBase::new(
                        log_context.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name),
                        error.log_status(),
                        started.elapsed(),
                        fallback_used,
                    )
                    .with_routing(attempts.len() as i32, routing_outcome),
                    None,
                    error.code,
                    attempts,
                );
                return Err(ProxyError::gateway(error.code).with_trace_id(trace_id));
            }
        };
        let attempt_order = attempts.len().min(i32::MAX as usize) as i32 + 1;
        let attempt_started_at = OffsetDateTime::now_utc();
        let attempt_started = Instant::now();
        match forward_stream(&state.client, &api_key, deployment, &request).await {
            Ok(ProviderStreamResult::Success { status, response }) => {
                let record = StreamLogRecord {
                    pool: state.pool.clone(),
                    started,
                    base: LogBase::new(
                        log_context.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name.clone()),
                        status,
                        started.elapsed(),
                        fallback_used,
                    )
                    .with_routing(
                        attempt_order,
                        if fallback_used {
                            "fallback_success"
                        } else {
                            "primary_success"
                        },
                    ),
                    deployment: deployment.clone(),
                    attempt_started_at,
                    attempt_started,
                    attempts: std::mem::take(&mut attempts),
                };
                let mut pre_first_chunk = PreFirstChunkGuard::new(record);
                let mut stream = response.bytes_stream();
                let first_chunk = loop {
                    match stream.next().await {
                        Some(Ok(bytes)) if bytes.is_empty() => continue,
                        Some(Ok(bytes)) => break bytes,
                        Some(Err(error)) => {
                            tracing::warn!(%error, "streaming upstream failed before first chunk");
                            let next_attempt_followed = index + 1 < deployments.len();
                            let (updated_attempts, proxy_error) = pre_first_failure(
                                &mut pre_first_chunk,
                                "upstream_read_failed",
                                next_attempt_followed,
                            );
                            attempts = updated_attempts;
                            last_error = Some(proxy_error);
                            if next_attempt_followed {
                                fallback_used = true;
                            }
                            continue 'deployments;
                        }
                        None => {
                            let next_attempt_followed = index + 1 < deployments.len();
                            let (updated_attempts, proxy_error) = pre_first_failure(
                                &mut pre_first_chunk,
                                "upstream_empty_stream",
                                next_attempt_followed,
                            );
                            attempts = updated_attempts;
                            last_error = Some(proxy_error);
                            if next_attempt_followed {
                                fallback_used = true;
                            }
                            continue 'deployments;
                        }
                    }
                };
                let record = pre_first_chunk.disarm();
                let input_text = request_input_text(&request);
                let stream = Box::pin(StreamLogGuard::new(stream, first_chunk, record, input_text));
                return Ok(
                    crate::usecases::chat_completion::ChatCompletionResult::Stream {
                        status,
                        stream,
                        trace_id,
                    },
                );
            }
            Ok(ProviderStreamResult::CallerError { status }) => {
                attempts.push(RouteAttemptRecord::rejected(
                    attempt_order,
                    deployment,
                    attempt_started_at,
                    elapsed_ms(attempt_started),
                    status,
                ));
                record_failure_with_attempts(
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
                        attempt_order,
                        if fallback_used {
                            "fallback_success"
                        } else {
                            "primary_success"
                        },
                    ),
                    Some(deployment),
                    "provider_error",
                    attempts,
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
                let next_attempt_followed = error.fallbackable && index + 1 < deployments.len();
                attempts.push(RouteAttemptRecord::failed(
                    attempt_order,
                    deployment,
                    attempt_started_at,
                    elapsed_ms(attempt_started),
                    &error,
                    next_attempt_followed,
                ));
                if next_attempt_followed {
                    last_error = Some(error);
                    fallback_used = true;
                    continue;
                }
                record_failure_with_attempts(
                    LogBase::new(
                        log_context.clone(),
                        Some(key_id),
                        Some(model_id),
                        Some(model_name),
                        error.log_status(),
                        started.elapsed(),
                        fallback_used,
                    )
                    .with_routing(attempt_order, "all_attempts_failed"),
                    Some(deployment),
                    error.code,
                    attempts,
                );
                return Err(ProxyError::gateway(error.code).with_trace_id(trace_id));
            }
        }
    }

    let error = last_error.unwrap_or(ProxyError::gateway("provider_unavailable"));
    let attempt_count = attempts.len().min(i32::MAX as usize) as i32;
    record_failure_with_attempts(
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
        attempts,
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
        select d.id, d.provider_id, p.name as provider_name, d.upstream_model_name,
               d.tokenizer_key, p.base_url, p.api_key_env_var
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

pub(crate) fn provider_api_key(
    state: &ProxyState,
    deployment: &RouteDeployment,
) -> Result<String, ProxyError> {
    (state.secret_resolver)(&deployment.api_key_env_var)
        .ok_or_else(|| ProxyError::gateway("provider_api_key_missing"))
}

pub(crate) fn elapsed_ms(started: Instant) -> i32 {
    started.elapsed().as_millis().min(i32::MAX as u128) as i32
}

pub(crate) async fn forward(
    client: &Client,
    api_key: &str,
    deployment: &RouteDeployment,
    body: &Value,
) -> Result<ProviderResult, ProxyError> {
    let response = client
        .post(format!(
            "{}/chat/completions",
            deployment.base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key)
        .json(body)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                ProxyError::fallbackable_gateway("provider_timeout")
            } else {
                ProxyError::fallbackable_gateway("provider_unreachable")
            }
        })?;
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
    api_key: &str,
    deployment: &RouteDeployment,
    body: &Value,
) -> Result<ProviderStreamResult, ProxyError> {
    let response = client
        .post(format!(
            "{}/chat/completions",
            deployment.base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key)
        .json(body)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                ProxyError::fallbackable_gateway("provider_timeout")
            } else {
                ProxyError::fallbackable_gateway("provider_unreachable")
            }
        })?;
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
    let trace_id = record.trace_id;
    tokio::spawn(async move {
        if record.insert().await.is_err() {
            record_persistence_failure(trace_id, "transaction_failed");
        }
    });
}

pub(crate) fn record_persistence_failure(trace_id: Uuid, storage_error_class: &'static str) {
    LOG_PERSISTENCE_FAILURES.fetch_add(1, Ordering::Relaxed);
    tracing::warn!(
        %trace_id,
        storage_error_class,
        "failed to persist request log bundle"
    );
}

pub(crate) fn log_persistence_failure_count() -> u64 {
    LOG_PERSISTENCE_FAILURES.load(Ordering::Relaxed)
}

pub(crate) fn record_failure(
    base: LogBase,
    deployment: Option<&RouteDeployment>,
    code: &'static str,
) {
    record_failure_with_attempts(base, deployment, code, Vec::new());
}

pub(crate) fn record_failure_with_attempts(
    base: LogBase,
    deployment: Option<&RouteDeployment>,
    code: &'static str,
    attempts: Vec<RouteAttemptRecord>,
) {
    let is_streaming = base.is_streaming;
    let record = LogRecord::failure(base, deployment, code).with_attempts(attempts);
    let record = if is_streaming {
        record.with_stream_terminal(
            StreamOutcome::Failed,
            Some(StreamInterruptionClass::UpstreamBeforeFirstChunk),
        )
    } else {
        record
    };
    record_later(record);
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
    stream_outcome: Option<StreamOutcome>,
    stream_interruption_class: Option<StreamInterruptionClass>,
    error_code: Option<&'static str>,
    error_message: Option<&'static str>,
    usage: Usage,
    attempts: Vec<RouteAttemptRecord>,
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
    deployment: RouteDeployment,
    attempt_started_at: OffsetDateTime,
    attempt_started: Instant,
    attempts: Vec<RouteAttemptRecord>,
}

impl StreamLogRecord {
    fn into_record(mut self, terminal: StreamTerminal, usage: Usage) -> LogRecord {
        self.base.latency_ms = self.started.elapsed().as_millis().min(i32::MAX as u128) as i32;
        let attempt_order = self.attempts.len().min(i32::MAX as usize) as i32 + 1;
        let (attempt, stream_outcome, stream_interruption_class, code) = match terminal {
            StreamTerminal::Completed => (
                RouteAttemptRecord::succeeded(
                    attempt_order,
                    &self.deployment,
                    self.attempt_started_at,
                    elapsed_ms(self.attempt_started),
                    self.base.status_code,
                ),
                StreamOutcome::Completed,
                None,
                None,
            ),
            StreamTerminal::UpstreamInterrupted { code } => (
                RouteAttemptRecord::stream_interrupted(
                    attempt_order,
                    &self.deployment,
                    self.attempt_started_at,
                    elapsed_ms(self.attempt_started),
                    self.base.status_code,
                ),
                StreamOutcome::Interrupted,
                Some(StreamInterruptionClass::UpstreamAfterFirstChunk),
                Some(code),
            ),
            StreamTerminal::CallerDisconnected => (
                RouteAttemptRecord::caller_disconnected(
                    attempt_order,
                    &self.deployment,
                    self.attempt_started_at,
                    elapsed_ms(self.attempt_started),
                    self.base.status_code,
                ),
                StreamOutcome::Interrupted,
                Some(StreamInterruptionClass::CallerDisconnected),
                None,
            ),
        };
        self.attempts.push(attempt);
        (LogRecord {
            pool: self.pool,
            trace_id: self.base.trace_id,
            virtual_key_id: self.base.virtual_key_id,
            model_id: self.base.model_id,
            model_name: self.base.model_name,
            provider_id: Some(self.deployment.provider_id),
            model_deployment_id: Some(self.deployment.id),
            status_code: self.base.status_code,
            latency_ms: self.base.latency_ms,
            fallback_used: self.base.fallback_used,
            is_streaming: self.base.is_streaming,
            attempt_count: self.base.attempt_count,
            routing_outcome: self.base.routing_outcome,
            stream_outcome: Some(stream_outcome),
            stream_interruption_class,
            error_code: code,
            error_message: code,
            usage,
            attempts: Vec::new(),
        })
        .with_attempts(self.attempts)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum StreamTerminal {
    Completed,
    UpstreamInterrupted { code: &'static str },
    CallerDisconnected,
}

#[derive(Clone, Copy)]
enum StreamOutcome {
    Completed,
    Failed,
    Interrupted,
}

impl StreamOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Copy)]
enum StreamInterruptionClass {
    UpstreamBeforeFirstChunk,
    UpstreamAfterFirstChunk,
    CallerDisconnected,
}

impl StreamInterruptionClass {
    fn as_str(self) -> &'static str {
        match self {
            Self::UpstreamBeforeFirstChunk => "upstream_before_first_chunk",
            Self::UpstreamAfterFirstChunk => "upstream_after_first_chunk",
            Self::CallerDisconnected => "caller_disconnected",
        }
    }
}

struct PreFirstChunkGuard {
    record: Option<StreamLogRecord>,
}

impl PreFirstChunkGuard {
    fn new(record: StreamLogRecord) -> Self {
        Self {
            record: Some(record),
        }
    }

    fn disarm(&mut self) -> StreamLogRecord {
        self.record
            .take()
            .expect("pre-first-chunk record is taken exactly once")
    }
}

impl Drop for PreFirstChunkGuard {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            record_later(record.into_record(
                StreamTerminal::CallerDisconnected,
                Usage::unavailable(UsageUnavailableReason::IncompleteStream),
            ));
        }
    }
}

fn pre_first_failure(
    guard: &mut PreFirstChunkGuard,
    code: &'static str,
    next_attempt_followed: bool,
) -> (Vec<RouteAttemptRecord>, ProxyError) {
    let mut record = guard.disarm();
    let error = ProxyError::fallbackable_gateway(code);
    let mut attempt = RouteAttemptRecord::failed(
        record.attempts.len().min(i32::MAX as usize) as i32 + 1,
        &record.deployment,
        record.attempt_started_at,
        elapsed_ms(record.attempt_started),
        &error,
        next_attempt_followed,
    );
    attempt.upstream_status_code = Some(record.base.status_code.as_u16() as i32);
    record.attempts.push(attempt);
    (record.attempts, error)
}

struct StreamLogGuard {
    upstream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    pending: Option<Bytes>,
    record: Option<StreamLogRecord>,
    usage: Usage,
    observer: SseObserver,
    input_text: String,
    output_text: String,
    done_pending: bool,
    finished: bool,
}

impl StreamLogGuard {
    fn new(
        upstream: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static,
        first_chunk: Bytes,
        record: StreamLogRecord,
        input_text: String,
    ) -> Self {
        Self {
            upstream: Box::pin(upstream),
            pending: Some(first_chunk),
            record: Some(record),
            usage: Usage::default(),
            observer: SseObserver::default(),
            input_text,
            output_text: String::new(),
            done_pending: false,
            finished: false,
        }
    }

    fn finish(&mut self, terminal: StreamTerminal) {
        if let Some(record) = self.record.take() {
            let usage = Usage::for_stream_terminal(
                terminal,
                std::mem::take(&mut self.usage),
                record.deployment.tokenizer_key.as_deref(),
                &self.input_text,
                &self.output_text,
            );
            record_later(record.into_record(terminal, usage));
        }
        self.finished = true;
    }
}

impl Stream for StreamLogGuard {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if self.finished {
                return Poll::Ready(None);
            }
            if self.done_pending {
                self.finish(StreamTerminal::Completed);
                return Poll::Ready(None);
            }

            let next = if let Some(bytes) = self.pending.take() {
                Some(Ok(bytes))
            } else {
                match self.upstream.as_mut().poll_next(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(next) => next,
                }
            };

            match next {
                Some(Ok(bytes)) if bytes.is_empty() => continue,
                Some(Ok(bytes)) => {
                    let mut usage = std::mem::take(&mut self.usage);
                    let this = self.as_mut().get_mut();
                    if this
                        .observer
                        .observe(&bytes, &mut usage, &mut this.output_text)
                        .is_err()
                    {
                        self.usage = usage;
                        tracing::warn!(
                            max_pending_bytes = MAX_PENDING_SSE_EVENT_BYTES,
                            "streaming upstream SSE event exceeded buffer limit"
                        );
                        self.finish(StreamTerminal::UpstreamInterrupted {
                            code: "upstream_read_failed",
                        });
                        return Poll::Ready(Some(Err(std::io::Error::other(
                            "upstream_read_failed",
                        ))));
                    }
                    self.usage = usage;
                    if self.observer.done {
                        self.done_pending = true;
                    }
                    return Poll::Ready(Some(Ok(bytes)));
                }
                Some(Err(error)) => {
                    tracing::warn!(%error, "streaming upstream interrupted");
                    self.finish(StreamTerminal::UpstreamInterrupted {
                        code: "upstream_read_failed",
                    });
                    return Poll::Ready(Some(Err(std::io::Error::other("upstream_read_failed"))));
                }
                None => {
                    self.finish(StreamTerminal::UpstreamInterrupted {
                        code: "upstream_missing_done",
                    });
                    return Poll::Ready(Some(Err(std::io::Error::other("upstream_missing_done"))));
                }
            }
        }
    }
}

impl Drop for StreamLogGuard {
    fn drop(&mut self) {
        if self.record.is_some() {
            self.finish(StreamTerminal::CallerDisconnected);
        }
    }
}

#[derive(Default)]
struct SseObserver {
    buffer: Vec<u8>,
    done: bool,
}

impl SseObserver {
    fn observe(
        &mut self,
        bytes: &Bytes,
        usage: &mut Usage,
        output_text: &mut String,
    ) -> Result<(), ()> {
        if self.buffer.len().saturating_add(bytes.len()) > MAX_PENDING_SSE_EVENT_BYTES {
            self.buffer.clear();
            return Err(());
        }
        self.buffer.extend_from_slice(bytes);
        while let Some((event_end, delimiter_len)) = sse_event_boundary(&self.buffer) {
            let event = self.buffer[..event_end].to_vec();
            self.buffer.drain(..event_end + delimiter_len);
            let Ok(event) = std::str::from_utf8(&event) else {
                continue;
            };
            let mut data = String::new();
            for line in event.lines() {
                let line = line.trim_end_matches('\r');
                let Some(value) = line.strip_prefix("data:") else {
                    continue;
                };
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
            }
            if data == "[DONE]" {
                self.done = true;
            } else if let Ok(value) = serde_json::from_str::<Value>(&data) {
                usage.merge_sse_value(&value);
                append_delta_text(output_text, &value);
            }
        }
        Ok(())
    }
}

fn sse_event_boundary(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes.windows(2).position(|window| window == b"\n\n");
    let crlf = bytes.windows(4).position(|window| window == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(lf), Some(crlf)) if lf <= crlf => Some((lf, 2)),
        (Some(_), Some(crlf)) => Some((crlf, 4)),
        (Some(lf), None) => Some((lf, 2)),
        (None, Some(crlf)) => Some((crlf, 4)),
        (None, None) => None,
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
    pub(crate) fn with_attempts(mut self, attempts: Vec<RouteAttemptRecord>) -> Self {
        self.attempt_count = attempts.len().min(i32::MAX as usize) as i32;
        self.fallback_used = attempts.len() > 1;
        if let Some(last_attempt) = attempts.last() {
            self.provider_id = Some(last_attempt.provider_id);
            self.model_deployment_id = Some(last_attempt.model_deployment_id);
        }
        self.attempts = attempts;
        self
    }

    fn with_stream_terminal(
        mut self,
        outcome: StreamOutcome,
        interruption_class: Option<StreamInterruptionClass>,
    ) -> Self {
        self.stream_outcome = Some(outcome);
        self.stream_interruption_class = interruption_class;
        self
    }

    pub(crate) fn success(
        base: LogBase,
        attempt_count: i32,
        routing_outcome: &'static str,
        deployment: &RouteDeployment,
        request: &Value,
        body: &Value,
    ) -> Self {
        let base = base.with_routing(attempt_count, routing_outcome);
        let usage = Usage::for_success(deployment.tokenizer_key.as_deref(), request, body);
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
            stream_outcome: None,
            stream_interruption_class: None,
            error_code: None,
            error_message: None,
            usage,
            attempts: Vec::new(),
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
            stream_outcome: None,
            stream_interruption_class: None,
            error_code: Some(code),
            error_message: Some(code),
            usage: Usage::default(),
            attempts: Vec::new(),
        }
    }

    async fn insert(self) -> Result<(), sqlx::Error> {
        let request_log_id = Uuid::now_v7();
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            r#"
            insert into request_logs (
                id, trace_id, virtual_key_id, model_id, model_name, provider_id, model_deployment_id,
                status_code, latency_ms, fallback_used, is_streaming, attempt_count, routing_outcome,
                stream_outcome, stream_interruption_class, error_code, error_message,
                prompt_tokens, completion_tokens, total_tokens,
                usage_provenance, tokenizer_version, usage_unavailable_reason,
                route_attempts_complete
            )
            values (
                $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                $11, $12, $13, $14, $15, $16, $17, $18, $19, $20,
                $21, $22, $23, true
            )
            "#,
        )
        .bind(request_log_id)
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
        .bind(self.stream_outcome.map(StreamOutcome::as_str))
        .bind(
            self.stream_interruption_class
                .map(StreamInterruptionClass::as_str),
        )
        .bind(self.error_code)
        .bind(self.error_message)
        .bind(self.usage.prompt_tokens)
        .bind(self.usage.completion_tokens)
        .bind(self.usage.total_tokens)
        .bind(self.usage.provenance.as_str())
        .bind(self.usage.tokenizer_version)
        .bind(
            self.usage
                .unavailable_reason
                .map(UsageUnavailableReason::as_str),
        )
        .execute(&mut *transaction)
        .await?;

        for attempt in self.attempts {
            sqlx::query(
                r#"
                insert into route_attempt_logs (
                    id, request_log_id, attempt_order, provider_id, provider_name,
                    model_deployment_id, upstream_model_name, started_at, latency_ms,
                    outcome, error_class, upstream_status_code, next_attempt_followed
                )
                values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                "#,
            )
            .bind(Uuid::now_v7())
            .bind(request_log_id)
            .bind(attempt.attempt_order)
            .bind(attempt.provider_id)
            .bind(attempt.provider_name)
            .bind(attempt.model_deployment_id)
            .bind(attempt.upstream_model_name)
            .bind(attempt.started_at)
            .bind(attempt.latency_ms)
            .bind(attempt.outcome.as_str())
            .bind(attempt.error_class.map(RouteAttemptErrorClass::as_str))
            .bind(attempt.upstream_status_code)
            .bind(attempt.next_attempt_followed)
            .execute(&mut *transaction)
            .await?;
        }

        transaction.commit().await?;
        Ok(())
    }
}

struct Usage {
    prompt_tokens: Option<i32>,
    completion_tokens: Option<i32>,
    total_tokens: Option<i32>,
    provenance: UsageProvenance,
    tokenizer_version: Option<String>,
    unavailable_reason: Option<UsageUnavailableReason>,
}

impl Default for Usage {
    fn default() -> Self {
        Self::unavailable(UsageUnavailableReason::MissingProviderUsage)
    }
}

impl Usage {
    fn for_success(tokenizer_key: Option<&str>, request: &Value, body: &Value) -> Self {
        let reported = Self::from_provider_body(body);
        if reported.provenance == UsageProvenance::Reported {
            return reported;
        }

        let Some(tokenizer_key) = tokenizer_key else {
            return Self::unavailable(UsageUnavailableReason::TokenizerUnavailable);
        };

        Self::estimate_from_text(
            tokenizer_key,
            &request_input_text(request),
            &response_output_text(body),
        )
        .unwrap_or_else(Self::unavailable)
    }

    fn for_stream_terminal(
        terminal: StreamTerminal,
        usage: Self,
        tokenizer_key: Option<&str>,
        input_text: &str,
        output_text: &str,
    ) -> Self {
        if usage.provenance == UsageProvenance::Reported {
            return usage;
        }
        if terminal != StreamTerminal::Completed {
            return Self::unavailable(UsageUnavailableReason::IncompleteStream);
        }

        let Some(tokenizer_key) = tokenizer_key else {
            return Self::unavailable(UsageUnavailableReason::TokenizerUnavailable);
        };

        Self::estimate_from_text(tokenizer_key, input_text, output_text)
            .unwrap_or_else(Self::unavailable)
    }

    fn from_provider_body(body: &Value) -> Self {
        let usage = &body["usage"];
        let prompt_tokens = token_value(usage, "prompt_tokens");
        let completion_tokens = token_value(usage, "completion_tokens");
        let total_tokens = token_value(usage, "total_tokens");
        match (prompt_tokens, completion_tokens, total_tokens) {
            (Some(prompt_tokens), Some(completion_tokens), Some(total_tokens)) => Self {
                prompt_tokens: Some(prompt_tokens),
                completion_tokens: Some(completion_tokens),
                total_tokens: Some(total_tokens),
                provenance: UsageProvenance::Reported,
                tokenizer_version: None,
                unavailable_reason: None,
            },
            (None, None, None) => Self::unavailable(UsageUnavailableReason::MissingProviderUsage),
            _ => Self::unavailable(UsageUnavailableReason::IncompleteProviderUsage),
        }
    }

    fn unavailable(reason: UsageUnavailableReason) -> Self {
        Self {
            prompt_tokens: None,
            completion_tokens: None,
            total_tokens: None,
            provenance: UsageProvenance::Unavailable,
            tokenizer_version: None,
            unavailable_reason: Some(reason),
        }
    }

    fn estimate_from_text(
        tokenizer_key: &str,
        input_text: &str,
        output_text: &str,
    ) -> Result<Self, UsageUnavailableReason> {
        let bpe = match tokenizer_key {
            "cl100k_base" => tiktoken_rs::cl100k_base(),
            "o200k_base" => tiktoken_rs::o200k_base(),
            _ => return Err(UsageUnavailableReason::TokenizerUnavailable),
        }
        .map_err(|_| UsageUnavailableReason::EstimationFailed)?;

        let prompt_tokens = i32::try_from(bpe.encode_with_special_tokens(input_text).len())
            .map_err(|_| UsageUnavailableReason::EstimationFailed)?;
        let completion_tokens = i32::try_from(bpe.encode_with_special_tokens(output_text).len())
            .map_err(|_| UsageUnavailableReason::EstimationFailed)?;
        let total_tokens = prompt_tokens
            .checked_add(completion_tokens)
            .ok_or(UsageUnavailableReason::EstimationFailed)?;

        Ok(Self {
            prompt_tokens: Some(prompt_tokens),
            completion_tokens: Some(completion_tokens),
            total_tokens: Some(total_tokens),
            provenance: UsageProvenance::Estimated,
            tokenizer_version: Some(format!("tiktoken-rs/{tokenizer_key}@{TIKTOKEN_RS_VERSION}")),
            unavailable_reason: None,
        })
    }

    fn merge_sse_value(&mut self, value: &Value) {
        let usage = Self::from_provider_body(value);
        let current_is_not_reported = self.provenance != UsageProvenance::Reported;
        if usage.provenance == UsageProvenance::Reported || current_is_not_reported {
            *self = usage;
        }
    }
}

/// Append the model-visible text of a message `content` value (string or text-part array).
fn append_content_text(out: &mut String, content: &Value) {
    match content {
        Value::String(text) => out.push_str(text),
        Value::Array(parts) => {
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
        }
        _ => {}
    }
}

/// Append tool-call `function.arguments` text from a message or stream delta holder.
fn append_tool_call_arguments(out: &mut String, holder: &Value) {
    if let Some(calls) = holder["tool_calls"].as_array() {
        for call in calls {
            if let Some(args) = call["function"]["arguments"].as_str() {
                out.push_str(args);
            }
        }
    }
}

/// Message content the gateway estimates input tokens from in a chat request.
fn request_input_text(request: &Value) -> String {
    let mut text = String::new();
    if let Some(messages) = request["messages"].as_array() {
        for message in messages {
            append_content_text(&mut text, &message["content"]);
        }
    }
    text
}

/// Assistant text the gateway estimates output tokens from in a non-streaming response body.
fn response_output_text(body: &Value) -> String {
    let mut text = String::new();
    if let Some(choices) = body["choices"].as_array() {
        if let Some(choice) = choices.first() {
            let message = &choice["message"];
            append_content_text(&mut text, &message["content"]);
            append_tool_call_arguments(&mut text, message);
        }
    }
    text
}

/// Append model-visible delta text from a streaming SSE data payload.
fn append_delta_text(out: &mut String, data: &Value) {
    if let Some(choices) = data["choices"].as_array() {
        for choice in choices {
            let delta = &choice["delta"];
            append_content_text(out, &delta["content"]);
            append_tool_call_arguments(out, delta);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum UsageProvenance {
    Reported,
    Estimated,
    #[default]
    Unavailable,
}

impl UsageProvenance {
    fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Estimated => "estimated",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UsageUnavailableReason {
    MissingProviderUsage,
    IncompleteProviderUsage,
    TokenizerUnavailable,
    EstimationFailed,
    IncompleteStream,
}

impl UsageUnavailableReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::MissingProviderUsage => "missing_provider_usage",
            Self::IncompleteProviderUsage => "incomplete_provider_usage",
            Self::TokenizerUnavailable => "tokenizer_unavailable",
            Self::EstimationFailed => "estimation_failed",
            Self::IncompleteStream => "incomplete_stream",
        }
    }
}

fn token_value(value: &Value, name: &str) -> Option<i32> {
    value
        .get(name)?
        .as_i64()
        .and_then(|value| i32::try_from(value).ok())
}

#[cfg(test)]
mod usage_tests {
    use super::{
        StreamTerminal, Usage, UsageProvenance, UsageUnavailableReason, append_delta_text,
        request_input_text, response_output_text,
    };
    use serde_json::json;

    #[test]
    fn complete_provider_usage_is_reported() {
        let usage = Usage::from_provider_body(&json!({
            "usage": {
                "prompt_tokens": 3,
                "completion_tokens": 5,
                "total_tokens": 8
            }
        }));

        assert_eq!(usage.prompt_tokens, Some(3));
        assert_eq!(usage.completion_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(8));
        assert_eq!(usage.provenance, UsageProvenance::Reported);
        assert_eq!(usage.tokenizer_version, None);
        assert_eq!(usage.unavailable_reason, None);
    }

    #[test]
    fn partial_provider_usage_is_not_recorded_as_token_counts() {
        let usage = Usage::from_provider_body(&json!({
            "usage": {
                "prompt_tokens": 3,
                "total_tokens": 8
            }
        }));

        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.completion_tokens, None);
        assert_eq!(usage.total_tokens, None);
        assert_eq!(usage.provenance, UsageProvenance::Unavailable);
        assert_eq!(
            usage.unavailable_reason,
            Some(UsageUnavailableReason::IncompleteProviderUsage)
        );
    }

    #[test]
    fn streaming_usage_ignores_partial_events_before_complete_reported_usage() {
        let mut usage = Usage::default();

        usage.merge_sse_value(&json!({"usage": {"prompt_tokens": 3}}));
        usage.merge_sse_value(&json!({"usage": {"completion_tokens": 5, "total_tokens": 8}}));
        assert_eq!(usage.provenance, UsageProvenance::Unavailable);
        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.completion_tokens, None);
        assert_eq!(usage.total_tokens, None);

        usage.merge_sse_value(&json!({
            "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}
        }));
        assert_eq!(usage.provenance, UsageProvenance::Reported);
        assert_eq!(usage.prompt_tokens, Some(3));
        assert_eq!(usage.completion_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(8));
    }

    #[test]
    fn estimates_usage_with_configured_openai_family_tokenizer() {
        let usage =
            Usage::estimate_from_text("cl100k_base", "hello", "world").expect("tokenizer exists");

        assert_eq!(usage.prompt_tokens, Some(1));
        assert_eq!(usage.completion_tokens, Some(1));
        assert_eq!(usage.total_tokens, Some(2));
        assert_eq!(usage.provenance, UsageProvenance::Estimated);
        assert_eq!(
            usage.tokenizer_version.as_deref(),
            Some("tiktoken-rs/cl100k_base@0.7.0")
        );
        assert_eq!(usage.unavailable_reason, None);
    }

    #[test]
    fn rejects_unconfigured_tokenizer_keys() {
        let usage = Usage::estimate_from_text("gpt-4o-mini", "hello", "world");

        assert!(matches!(
            usage,
            Err(UsageUnavailableReason::TokenizerUnavailable)
        ));
    }

    #[test]
    fn estimates_from_message_content_not_json_envelope() {
        let request = json!({
            "model": "gpt-4o-mini",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "hello world"}
            ]
        });
        let body = json!({
            "id": "chatcmpl-x",
            "choices": [{"message": {"role": "assistant", "content": "hi there"}}]
        });

        let usage = Usage::for_success(Some("cl100k_base"), &request, &body);

        let expected = Usage::estimate_from_text(
            "cl100k_base",
            &request_input_text(&request),
            &response_output_text(&body),
        )
        .expect("tokenizer exists");
        assert_eq!(usage.prompt_tokens, expected.prompt_tokens);
        assert_eq!(usage.completion_tokens, expected.completion_tokens);
        assert_eq!(usage.total_tokens, expected.total_tokens);
        assert!(usage.prompt_tokens.is_some_and(|tokens| tokens > 0));
        assert!(usage.completion_tokens.is_some_and(|tokens| tokens > 0));
        assert_eq!(usage.provenance, UsageProvenance::Estimated);
    }

    #[test]
    fn appends_streaming_delta_content_only() {
        let mut output = String::new();
        append_delta_text(
            &mut output,
            &json!({"choices": [{"delta": {"role": "assistant"}, "index": 0}]}),
        );
        append_delta_text(
            &mut output,
            &json!({"choices": [{"delta": {"content": "hello"}, "index": 0}]}),
        );
        append_delta_text(
            &mut output,
            &json!({"choices": [{"delta": {"content": " world"}, "index": 0}]}),
        );
        append_delta_text(
            &mut output,
            &json!({"choices": [], "usage": {"prompt_tokens": 1, "completion_tokens": 1}}),
        );

        assert_eq!(output, "hello world");
    }

    #[test]
    fn extracts_text_content_parts_and_tool_call_arguments() {
        let request = json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "look at"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,..."}}
                ]}
            ]
        });
        let body = json!({
            "choices": [{"message": {
                "content": null,
                "tool_calls": [
                    {"function": {"name": "search", "arguments": "{\"q\":\"x\"}"}}
                ]
            }}]
        });

        assert_eq!(request_input_text(&request), "look at");
        assert_eq!(response_output_text(&body), "{\"q\":\"x\"}");
    }

    #[test]
    fn interrupted_stream_without_complete_usage_is_incomplete_stream() {
        let usage = Usage::for_stream_terminal(
            StreamTerminal::UpstreamInterrupted {
                code: "upstream_read_failed",
            },
            Usage::default(),
            Some("cl100k_base"),
            "hi",
            "partial",
        );

        assert_eq!(usage.provenance, UsageProvenance::Unavailable);
        assert_eq!(
            usage.unavailable_reason,
            Some(UsageUnavailableReason::IncompleteStream)
        );
        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.completion_tokens, None);
    }

    #[test]
    fn interrupted_stream_keeps_reported_usage() {
        let reported = Usage::from_provider_body(&json!({
            "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}
        }));
        let usage = Usage::for_stream_terminal(
            StreamTerminal::UpstreamInterrupted {
                code: "upstream_read_failed",
            },
            reported,
            Some("cl100k_base"),
            "",
            "",
        );

        assert_eq!(usage.provenance, UsageProvenance::Reported);
        assert_eq!(usage.prompt_tokens, Some(3));
        assert_eq!(usage.completion_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(8));
        assert_eq!(usage.unavailable_reason, None);
    }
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

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct RouteDeployment {
    id: Uuid,
    provider_id: Uuid,
    provider_name: String,
    pub(crate) upstream_model_name: String,
    tokenizer_key: Option<String>,
    base_url: String,
    api_key_env_var: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)]
enum RouteAttemptOutcome {
    Succeeded,
    Rejected,
    Failed,
    Cancelled,
}

impl RouteAttemptOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)]
enum RouteAttemptErrorClass {
    ProviderRejected,
    RateLimited,
    ProviderUnavailable,
    Timeout,
    TransportError,
    InvalidResponse,
    StreamInterrupted,
    CallerDisconnected,
    Unknown,
}

impl RouteAttemptErrorClass {
    fn from_proxy_error(error: &ProxyError) -> Self {
        match error.upstream_status {
            Some(StatusCode::TOO_MANY_REQUESTS) => Self::RateLimited,
            Some(status) if status.is_server_error() => Self::ProviderUnavailable,
            _ if error.code == "provider_timeout" => Self::Timeout,
            _ if error.code == "provider_unreachable" => Self::TransportError,
            _ => Self::Unknown,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::ProviderRejected => "provider_rejected",
            Self::RateLimited => "rate_limited",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::Timeout => "timeout",
            Self::TransportError => "transport_error",
            Self::InvalidResponse => "invalid_response",
            Self::StreamInterrupted => "stream_interrupted",
            Self::CallerDisconnected => "caller_disconnected",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RouteAttemptRecord {
    attempt_order: i32,
    provider_id: Uuid,
    provider_name: String,
    model_deployment_id: Uuid,
    upstream_model_name: String,
    started_at: OffsetDateTime,
    latency_ms: i32,
    outcome: RouteAttemptOutcome,
    error_class: Option<RouteAttemptErrorClass>,
    upstream_status_code: Option<i32>,
    next_attempt_followed: bool,
}

impl RouteAttemptRecord {
    pub(crate) fn mark_not_followed(&mut self) {
        self.next_attempt_followed = false;
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        attempt_order: i32,
        deployment: &RouteDeployment,
        started_at: OffsetDateTime,
        latency_ms: i32,
        outcome: RouteAttemptOutcome,
        error_class: Option<RouteAttemptErrorClass>,
        upstream_status_code: Option<i32>,
        next_attempt_followed: bool,
    ) -> Self {
        Self {
            attempt_order,
            provider_id: deployment.provider_id,
            provider_name: deployment.provider_name.clone(),
            model_deployment_id: deployment.id,
            upstream_model_name: deployment.upstream_model_name.clone(),
            started_at,
            latency_ms,
            outcome,
            error_class,
            upstream_status_code,
            next_attempt_followed,
        }
    }

    pub(crate) fn succeeded(
        attempt_order: i32,
        deployment: &RouteDeployment,
        started_at: OffsetDateTime,
        latency_ms: i32,
        status: StatusCode,
    ) -> Self {
        Self::new(
            attempt_order,
            deployment,
            started_at,
            latency_ms,
            RouteAttemptOutcome::Succeeded,
            None,
            Some(status.as_u16() as i32),
            false,
        )
    }

    pub(crate) fn rejected(
        attempt_order: i32,
        deployment: &RouteDeployment,
        started_at: OffsetDateTime,
        latency_ms: i32,
        status: StatusCode,
    ) -> Self {
        Self::new(
            attempt_order,
            deployment,
            started_at,
            latency_ms,
            RouteAttemptOutcome::Rejected,
            Some(RouteAttemptErrorClass::ProviderRejected),
            Some(status.as_u16() as i32),
            false,
        )
    }

    pub(crate) fn failed(
        attempt_order: i32,
        deployment: &RouteDeployment,
        started_at: OffsetDateTime,
        latency_ms: i32,
        error: &ProxyError,
        next_attempt_followed: bool,
    ) -> Self {
        Self::new(
            attempt_order,
            deployment,
            started_at,
            latency_ms,
            RouteAttemptOutcome::Failed,
            Some(RouteAttemptErrorClass::from_proxy_error(error)),
            error.upstream_status.map(|status| status.as_u16() as i32),
            next_attempt_followed,
        )
    }

    fn stream_interrupted(
        attempt_order: i32,
        deployment: &RouteDeployment,
        started_at: OffsetDateTime,
        latency_ms: i32,
        status: StatusCode,
    ) -> Self {
        Self::new(
            attempt_order,
            deployment,
            started_at,
            latency_ms,
            RouteAttemptOutcome::Failed,
            Some(RouteAttemptErrorClass::StreamInterrupted),
            Some(status.as_u16() as i32),
            false,
        )
    }

    fn caller_disconnected(
        attempt_order: i32,
        deployment: &RouteDeployment,
        started_at: OffsetDateTime,
        latency_ms: i32,
        status: StatusCode,
    ) -> Self {
        Self::new(
            attempt_order,
            deployment,
            started_at,
            latency_ms,
            RouteAttemptOutcome::Cancelled,
            Some(RouteAttemptErrorClass::CallerDisconnected),
            Some(status.as_u16() as i32),
            false,
        )
    }
}

#[cfg(test)]
mod route_attempt_unit_tests {
    use super::{
        ProxyError, RouteAttemptErrorClass, RouteAttemptOutcome, RouteAttemptRecord,
        RouteDeployment, log_persistence_failure_count, record_persistence_failure,
    };
    use axum::http::StatusCode;
    use time::OffsetDateTime;
    use uuid::Uuid;

    #[test]
    fn route_attempt_classifies_provider_failures_safely() {
        let cases = [
            (
                ProxyError::upstream_failure(StatusCode::TOO_MANY_REQUESTS, "provider_unavailable"),
                RouteAttemptErrorClass::RateLimited,
            ),
            (
                ProxyError::upstream_failure(StatusCode::BAD_GATEWAY, "provider_unavailable"),
                RouteAttemptErrorClass::ProviderUnavailable,
            ),
            (
                ProxyError::fallbackable_gateway("provider_timeout"),
                RouteAttemptErrorClass::Timeout,
            ),
            (
                ProxyError::fallbackable_gateway("provider_unreachable"),
                RouteAttemptErrorClass::TransportError,
            ),
        ];

        for (error, expected) in cases {
            assert_eq!(RouteAttemptErrorClass::from_proxy_error(&error), expected);
        }
    }

    #[test]
    fn route_attempt_preserves_order_snapshots_and_actual_continuation() {
        let deployment = RouteDeployment {
            id: Uuid::now_v7(),
            provider_id: Uuid::now_v7(),
            provider_name: "primary-openai".to_owned(),
            upstream_model_name: "gpt-4o-mini-2024-07-18".to_owned(),
            tokenizer_key: None,
            base_url: "https://provider.test/v1".to_owned(),
            api_key_env_var: "PROVIDER_KEY".to_owned(),
        };

        let attempt = RouteAttemptRecord::new(
            2,
            &deployment,
            OffsetDateTime::UNIX_EPOCH,
            37,
            RouteAttemptOutcome::Failed,
            Some(RouteAttemptErrorClass::RateLimited),
            Some(429),
            true,
        );

        assert_eq!(attempt.attempt_order, 2);
        assert_eq!(attempt.provider_name, "primary-openai");
        assert_eq!(attempt.upstream_model_name, "gpt-4o-mini-2024-07-18");
        assert_eq!(attempt.started_at, OffsetDateTime::UNIX_EPOCH);
        assert_eq!(attempt.latency_ms, 37);
        assert_eq!(attempt.outcome, RouteAttemptOutcome::Failed);
        assert_eq!(
            attempt.error_class,
            Some(RouteAttemptErrorClass::RateLimited)
        );
        assert_eq!(attempt.upstream_status_code, Some(429));
        assert!(attempt.next_attempt_followed);
    }

    #[test]
    fn route_attempt_constructors_keep_fact_separate_from_retry_policy() {
        let deployment = RouteDeployment {
            id: Uuid::now_v7(),
            provider_id: Uuid::now_v7(),
            provider_name: "primary-openai".to_owned(),
            upstream_model_name: "gpt-4o-mini-2024-07-18".to_owned(),
            tokenizer_key: None,
            base_url: "https://provider.test/v1".to_owned(),
            api_key_env_var: "PROVIDER_KEY".to_owned(),
        };

        let succeeded = RouteAttemptRecord::succeeded(
            1,
            &deployment,
            OffsetDateTime::UNIX_EPOCH,
            11,
            StatusCode::OK,
        );
        assert_eq!(succeeded.outcome, RouteAttemptOutcome::Succeeded);
        assert_eq!(succeeded.error_class, None);
        assert_eq!(succeeded.upstream_status_code, Some(200));
        assert!(!succeeded.next_attempt_followed);

        let rejected = RouteAttemptRecord::rejected(
            1,
            &deployment,
            OffsetDateTime::UNIX_EPOCH,
            12,
            StatusCode::BAD_REQUEST,
        );
        assert_eq!(rejected.outcome, RouteAttemptOutcome::Rejected);
        assert_eq!(
            rejected.error_class,
            Some(RouteAttemptErrorClass::ProviderRejected)
        );
        assert_eq!(rejected.upstream_status_code, Some(400));
        assert!(!rejected.next_attempt_followed);

        let failure =
            ProxyError::upstream_failure(StatusCode::TOO_MANY_REQUESTS, "provider_unavailable");
        let failed = RouteAttemptRecord::failed(
            1,
            &deployment,
            OffsetDateTime::UNIX_EPOCH,
            13,
            &failure,
            true,
        );
        assert_eq!(failed.outcome, RouteAttemptOutcome::Failed);
        assert_eq!(
            failed.error_class,
            Some(RouteAttemptErrorClass::RateLimited)
        );
        assert_eq!(failed.upstream_status_code, Some(429));
        assert!(failed.next_attempt_followed);
    }

    #[test]
    fn streaming_interruption_is_a_terminal_failed_attempt() {
        let deployment = RouteDeployment {
            id: Uuid::now_v7(),
            provider_id: Uuid::now_v7(),
            provider_name: "primary-openai".to_owned(),
            upstream_model_name: "gpt-4o-mini-2024-07-18".to_owned(),
            tokenizer_key: None,
            base_url: "https://provider.test/v1".to_owned(),
            api_key_env_var: "PROVIDER_KEY".to_owned(),
        };

        let attempt = RouteAttemptRecord::stream_interrupted(
            1,
            &deployment,
            OffsetDateTime::UNIX_EPOCH,
            41,
            StatusCode::OK,
        );

        assert_eq!(attempt.outcome, RouteAttemptOutcome::Failed);
        assert_eq!(
            attempt.error_class,
            Some(RouteAttemptErrorClass::StreamInterrupted)
        );
        assert_eq!(attempt.upstream_status_code, Some(200));
        assert!(!attempt.next_attempt_followed);
    }

    #[test]
    fn persistence_failure_increments_the_internal_counter() {
        let before = log_persistence_failure_count();

        record_persistence_failure(Uuid::now_v7(), "transaction_failed");

        assert_eq!(log_persistence_failure_count(), before + 1);
    }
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
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::Notify,
    };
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
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].0, 1);
        assert_eq!(attempts[0].1, "succeeded");
        assert_eq!(attempts[0].2, None);
        assert_eq!(attempts[0].3, Some(200));
        assert!(!attempts[0].4);
    }

    #[tokio::test]
    async fn estimates_missing_usage_when_deployment_has_tokenizer() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed usage estimation test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(
            StatusCode::OK,
            r#"{"id":"chatcmpl-estimated","choices":[{"message":{"role":"assistant","content":"world"}}]}"#,
        )
        .await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        set_deployment_tokenizer(&pool, fixture.model_id, "cl100k_base").await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"model":"gpt-4o-mini","messages":[{"role":"user","content":"hello"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await["id"], "chatcmpl-estimated");

        let usage = latest_usage(&pool).await;
        assert!(usage.prompt_tokens.is_some_and(|tokens| tokens > 0));
        assert!(usage.completion_tokens.is_some_and(|tokens| tokens > 0));
        assert_eq!(
            usage.total_tokens,
            Some(usage.prompt_tokens.unwrap() + usage.completion_tokens.unwrap())
        );
        assert_eq!(usage.provenance.as_deref(), Some("estimated"));
        assert_eq!(
            usage.tokenizer_version.as_deref(),
            Some("tiktoken-rs/cl100k_base@0.7.0")
        );
        assert_eq!(usage.unavailable_reason, None);
    }

    #[tokio::test]
    async fn records_unavailable_usage_when_tokenizer_is_not_configured() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed usage unavailable test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = upstream(StatusCode::OK, r#"{"id":"chatcmpl-no-usage"}"#).await;
        let fixture = seed_route(&pool, &upstream, 10).await;

        let response = chat_once(router(pool.clone()), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::OK);
        let usage = latest_usage(&pool).await;
        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.completion_tokens, None);
        assert_eq!(usage.total_tokens, None);
        assert_eq!(usage.provenance.as_deref(), Some("unavailable"));
        assert_eq!(
            usage.unavailable_reason.as_deref(),
            Some("tokenizer_unavailable")
        );
    }

    #[tokio::test]
    async fn estimates_streaming_usage_from_delta_content_when_tokenizer_configured() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed streaming estimation test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = streaming_upstream(
            StatusCode::OK,
            &[
                "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"},\"index\":0}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"index\":0}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"index\":0}]}\n\n",
                "data: [DONE]\n\n",
            ],
        )
        .await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        set_deployment_tokenizer(&pool, fixture.model_id, "cl100k_base").await;

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", fixture.plaintext_key))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"model":"gpt-4o-mini","messages":[{"role":"user","content":"hi"}],"stream":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();

        let usage = latest_usage(&pool).await;
        assert_eq!(usage.provenance.as_deref(), Some("estimated"));
        assert_eq!(usage.prompt_tokens, Some(1));
        assert_eq!(usage.completion_tokens, Some(2));
        assert_eq!(usage.total_tokens, Some(3));
        assert_eq!(
            usage.tokenizer_version.as_deref(),
            Some("tiktoken-rs/cl100k_base@0.7.0")
        );
        assert_eq!(usage.unavailable_reason, None);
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        assert_eq!(json_body(response).await["id"], "chatcmpl-fallback");
        let log = latest_log(&pool).await;
        assert!(log.2);
        assert_eq!(log.5, 2);
        assert_eq!(log.6, "fallback_success");
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].1, "failed");
        assert_eq!(attempts[0].2.as_deref(), Some("provider_unavailable"));
        assert!(attempts[0].4);
        assert_eq!(attempts[1].1, "succeeded");
        assert!(!attempts[1].4);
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
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].3, Some(500));
        assert!(attempts[0].4);
        assert_eq!(attempts[1].2.as_deref(), Some("rate_limited"));
        assert_eq!(attempts[1].3, Some(429));
        assert!(!attempts[1].4);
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        assert_eq!(
            json_body(response).await["error"]["code"],
            "provider_api_key_missing"
        );
        let log = latest_log(&pool).await;
        assert!(!log.2);
        assert_eq!(log.5, 0);
        assert_eq!(log.6, "not_routed");
        assert!(route_attempts(&pool, trace_id).await.is_empty());
    }

    #[tokio::test]
    async fn missing_fallback_secret_does_not_claim_an_attempt_followed() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed fallback secret test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let failing = upstream(StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"no"}"#).await;
        let missing = upstream(StatusCode::OK, r#"{"id":"should-not-call"}"#).await;
        let fixture = seed_route(&pool, &failing, 10).await;
        seed_deployment(&pool, fixture.model_id, &missing, 20).await;
        sqlx::query(
            r#"
            update providers p
            set api_key_env_var = $2
            from model_deployments d
            where d.provider_id = p.id and d.model_id = $1 and d.priority = 20
            "#,
        )
        .bind(fixture.model_id)
        .bind(format!(
            "REVUE_HUB_MISSING_FALLBACK_KEY_{}",
            Uuid::now_v7().simple()
        ))
        .execute(&pool)
        .await
        .unwrap();

        let response = chat_once(router(pool.clone()), &fixture.plaintext_key).await;

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        assert_eq!(
            json_body(response).await["error"]["code"],
            "provider_api_key_missing"
        );
        let log = latest_log(&pool).await;
        assert!(!log.2);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "all_attempts_failed");
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].1, "failed");
        assert!(!attempts[0].4);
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
        let upstream = streaming_upstream(
            StatusCode::OK,
            &[
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,",
                "\"completion_tokens\":5,\"total_tokens\":8}}\n\n",
                "data: [DO",
                "NE]\n\n",
            ],
        )
        .await;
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
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}\n\ndata: [DONE]\n\n"
        );
        let log = latest_log(&pool).await;
        assert_eq!(log.0, 200);
        assert_eq!(log.1, Some(8));
        assert_eq!(log.3, trace_id);
        assert!(log.4);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "primary_success");
        assert_eq!(log.8.as_deref(), Some("completed"));
        assert_eq!(log.9, None);
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].1, "succeeded");
        assert_eq!(attempts[0].3, Some(200));
    }

    #[tokio::test]
    async fn upstream_error_after_done_does_not_change_completion() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed post-DONE test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let upstream = streaming_done_then_error_upstream().await;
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
        assert_eq!(body, Bytes::from_static(b"data: [DONE]\n\n"));
        let log = latest_log(&pool).await;
        assert_eq!(log.6, "primary_success");
        assert_eq!(log.7, None);
        assert_eq!(log.8.as_deref(), Some("completed"));
        assert_eq!(log.9, None);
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
        let winning =
            streaming_upstream(StatusCode::OK, &["data: fallback\n\n", "data: [DONE]\n\n"]).await;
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            "data: fallback\n\ndata: [DONE]\n\n"
        );
        let log = latest_log(&pool).await;
        assert!(log.2);
        assert!(log.4);
        assert_eq!(log.5, 2);
        assert_eq!(log.6, "fallback_success");
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].1, "failed");
        assert!(attempts[0].4);
        assert_eq!(attempts[1].1, "succeeded");
        assert!(!attempts[1].4);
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
        let winning = streaming_upstream(
            StatusCode::OK,
            &["data: fallback-after-error\n\n", "data: [DONE]\n\n"],
        )
        .await;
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
            "data: fallback-after-error\n\ndata: [DONE]\n\n"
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
        let trace_id =
            Uuid::parse_str(response.headers()[TRACE_ID_HEADER].to_str().unwrap()).unwrap();
        let mut body = response.into_body().into_data_stream();
        assert_eq!(
            body.next().await.unwrap().unwrap(),
            Bytes::from_static(b"data: first\n\n")
        );
        assert!(body.next().await.unwrap().is_err());
        let log = latest_log(&pool).await;
        assert!(!log.2);
        assert!(log.4);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "primary_success");
        assert_eq!(log.7.as_deref(), Some("upstream_read_failed"));
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("upstream_after_first_chunk"));
        let attempts = route_attempts(&pool, trace_id).await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].1, "failed");
        assert_eq!(attempts[0].2.as_deref(), Some("stream_interrupted"));
        assert_eq!(attempts[0].3, Some(200));
    }

    #[tokio::test]
    async fn upstream_failure_after_first_chunk_aborts_real_tcp_response() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed real TCP interruption test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = streaming_interrupted_upstream().await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let gateway = serve_gateway(router(pool.clone())).await;
        let mut caller = connect_streaming_caller(gateway, &fixture.plaintext_key).await;

        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), caller.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();

        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(
            response
                .windows(b"data: first\n\n".len())
                .any(|window| window == b"data: first\n\n")
        );
        assert!(!response.windows(6).any(|window| window == b"[DONE]"));
        assert!(!response.ends_with(b"0\r\n\r\n"));

        let log = latest_log(&pool).await;
        assert_eq!(log.7.as_deref(), Some("upstream_read_failed"));
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("upstream_after_first_chunk"));
    }

    #[tokio::test]
    async fn empty_stream_fails_before_first_chunk() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed empty stream test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = streaming_upstream(StatusCode::OK, &[]).await;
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

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            json_body(response).await["error"]["code"],
            "upstream_empty_stream"
        );
        let log = latest_log(&pool).await;
        assert_eq!(log.7.as_deref(), Some("upstream_empty_stream"));
        assert_eq!(log.8.as_deref(), Some("failed"));
        assert_eq!(log.9.as_deref(), Some("upstream_before_first_chunk"));
    }

    #[tokio::test]
    async fn eof_without_done_interrupts_after_first_chunk() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed missing done test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let upstream = streaming_upstream(StatusCode::OK, &["data: first\n\n"]).await;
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
        let mut body = response.into_body().into_data_stream();
        assert_eq!(
            body.next().await.unwrap().unwrap(),
            Bytes::from_static(b"data: first\n\n")
        );
        assert!(body.next().await.unwrap().is_err());
        let log = latest_log(&pool).await;
        assert_eq!(log.6, "primary_success");
        assert_eq!(log.7.as_deref(), Some("upstream_missing_done"));
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("upstream_after_first_chunk"));
    }

    #[tokio::test]
    async fn oneshot_cancellation_before_first_chunk_records_caller_disconnect() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed oneshot disconnect test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let (upstream, ready) = disconnect_upstream(false).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let app = router(pool.clone());
        let request = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("authorization", format!("Bearer {}", fixture.plaintext_key))
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"model":"gpt-4o-mini","messages":[],"stream":true}"#,
            ))
            .unwrap();
        let caller = tokio::spawn(async move { app.oneshot(request).await });

        tokio::time::timeout(Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());

        let log = latest_log(&pool).await;
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("caller_disconnected"));
        assert_eq!(request_log_count(&pool).await, 1);
    }

    #[tokio::test]
    async fn oneshot_body_drop_after_first_chunk_records_caller_disconnect() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed oneshot disconnect test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let (upstream, _) = disconnect_upstream(true).await;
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
        let mut body = response.into_body().into_data_stream();

        assert!(body.next().await.unwrap().is_ok());
        drop(body);

        let log = latest_log(&pool).await;
        assert_eq!(log.1, Some(8));
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("caller_disconnected"));
        assert_eq!(request_log_count(&pool).await, 1);
    }

    #[tokio::test]
    async fn caller_disconnect_before_first_chunk_is_terminal() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed caller disconnect test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let (upstream, ready) = disconnect_upstream(false).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let gateway = serve_gateway(router(pool.clone())).await;
        let mut caller = connect_streaming_caller(gateway, &fixture.plaintext_key).await;

        tokio::time::timeout(Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        caller.shutdown().await.unwrap();
        drop(caller);

        let log = latest_log(&pool).await;
        assert_eq!(log.0, 200);
        assert!(!log.2);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "primary_success");
        assert_eq!(log.7, None);
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("caller_disconnected"));
        assert_eq!(request_log_count(&pool).await, 1);
    }

    #[tokio::test]
    async fn caller_disconnect_after_first_chunk_retains_observed_usage() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed caller disconnect test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let (upstream, ready) = disconnect_upstream(true).await;
        let fixture = seed_route(&pool, &upstream, 10).await;
        let gateway = serve_gateway(router(pool.clone())).await;
        let mut caller = connect_streaming_caller(gateway, &fixture.plaintext_key).await;

        tokio::time::timeout(Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        let mut response = Vec::new();
        while !response
            .windows(13)
            .any(|window| window == b"total_tokens\"")
        {
            let mut buffer = [0_u8; 1024];
            let read = tokio::time::timeout(Duration::from_secs(2), caller.read(&mut buffer))
                .await
                .unwrap()
                .unwrap();
            assert!(read > 0);
            response.extend_from_slice(&buffer[..read]);
        }
        caller.shutdown().await.unwrap();
        drop(caller);

        let log = latest_log(&pool).await;
        assert_eq!(log.0, 200);
        assert_eq!(log.1, Some(8));
        assert!(!log.2);
        assert_eq!(log.5, 1);
        assert_eq!(log.6, "primary_success");
        assert_eq!(log.7, None);
        assert_eq!(log.8.as_deref(), Some("interrupted"));
        assert_eq!(log.9.as_deref(), Some("caller_disconnected"));
        assert_eq!(request_log_count(&pool).await, 1);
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

    async fn streaming_done_then_error_upstream() -> String {
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["model"], "upstream-gpt");
                let stream = async_stream::stream! {
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: [DONE]\n\n"));
                    yield Err::<Bytes, std::io::Error>(std::io::Error::other("after done"));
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

    async fn disconnect_upstream(after_first_chunk: bool) -> (String, Arc<Notify>) {
        let ready = Arc::new(Notify::new());
        let route_ready = ready.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let ready = route_ready.clone();
                async move {
                    assert_eq!(body["model"], "upstream-gpt");
                    let stream = async_stream::stream! {
                        if after_first_chunk {
                            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                                b"data: {\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}\n\n",
                            ));
                        }
                        ready.notify_one();
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: [DONE]\n\n"));
                    };
                    (
                        StatusCode::OK,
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
        (format!("http://{addr}"), ready)
    }

    async fn serve_gateway(app: Router) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        addr
    }

    async fn connect_streaming_caller(gateway: std::net::SocketAddr, key: &str) -> TcpStream {
        let body = r#"{"model":"gpt-4o-mini","messages":[],"stream":true}"#;
        let request = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: {gateway}\r\nAuthorization: Bearer {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut caller = TcpStream::connect(gateway).await.unwrap();
        caller.write_all(request.as_bytes()).await.unwrap();
        caller
    }

    async fn request_log_count(pool: &PgPool) -> i64 {
        sqlx::query_scalar("select count(*)::bigint from request_logs")
            .fetch_one(pool)
            .await
            .unwrap()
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

    async fn set_deployment_tokenizer(pool: &PgPool, model_id: Uuid, tokenizer_key: &str) {
        sqlx::query("update model_deployments set tokenizer_key = $2 where model_id = $1")
            .bind(model_id)
            .bind(tokenizer_key)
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
        Option<String>,
        Option<String>,
    ) {
        for _ in 0..80 {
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
                    Option<String>,
                    Option<String>,
                ),
            >(
                r#"
                select
                    status_code, total_tokens, fallback_used, trace_id,
                    is_streaming, attempt_count, routing_outcome, error_code,
                    stream_outcome, stream_interruption_class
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

    async fn latest_usage(pool: &PgPool) -> LatestUsage {
        for _ in 0..80 {
            if let Some(row) = sqlx::query_as::<
                _,
                (
                    Option<i32>,
                    Option<i32>,
                    Option<i32>,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                ),
            >(
                r#"
                select
                    prompt_tokens, completion_tokens, total_tokens,
                    usage_provenance, tokenizer_version, usage_unavailable_reason
                from request_logs
                order by created_at desc limit 1
                "#,
            )
            .fetch_optional(pool)
            .await
            .unwrap()
            {
                return LatestUsage {
                    prompt_tokens: row.0,
                    completion_tokens: row.1,
                    total_tokens: row.2,
                    provenance: row.3,
                    tokenizer_version: row.4,
                    unavailable_reason: row.5,
                };
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("request log was not recorded");
    }

    async fn route_attempts(
        pool: &PgPool,
        trace_id: Uuid,
    ) -> Vec<(
        i32,
        String,
        Option<String>,
        Option<i32>,
        bool,
        String,
        String,
    )> {
        sqlx::query_as(
            r#"
            select
                a.attempt_order, a.outcome, a.error_class, a.upstream_status_code,
                a.next_attempt_followed, a.provider_name, a.upstream_model_name
            from route_attempt_logs a
            join request_logs l on l.id = a.request_log_id
            where l.trace_id = $1
            order by a.attempt_order
            "#,
        )
        .bind(trace_id)
        .fetch_all(pool)
        .await
        .unwrap()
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

    struct LatestUsage {
        prompt_tokens: Option<i32>,
        completion_tokens: Option<i32>,
        total_tokens: Option<i32>,
        provenance: Option<String>,
        tokenizer_version: Option<String>,
        unavailable_reason: Option<String>,
    }
}

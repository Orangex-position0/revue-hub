use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, QueryBuilder, Transaction};
use time::{Duration as TimeDuration, OffsetDateTime, format_description::well_known::Rfc3339};
use tower_http::services::ServeDir;
use uuid::Uuid;

const ADMIN_SESSION_COOKIE: &str = "revue_hub_admin_session";
const ADMIN_CSRF_HEADER: &str = "x-csrf-token";
const ADMIN_SESSION_TTL: TimeDuration = TimeDuration::hours(12);

#[derive(Clone)]
struct AdminState {
    token: String,
    pool: PgPool,
    client: reqwest::Client,
    admin_dist_dir: PathBuf,
    limiter: Arc<Mutex<AdminRateLimiter>>,
}

pub fn router(token: String, pool: PgPool) -> Router {
    router_with_admin_assets(token, pool, PathBuf::from("admin-web/dist"))
}

fn router_with_admin_assets(token: String, pool: PgPool, admin_dist_dir: PathBuf) -> Router {
    let state = AdminState {
        token,
        pool,
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("valid reqwest client"),
        admin_dist_dir: admin_dist_dir.clone(),
        limiter: Arc::new(Mutex::new(AdminRateLimiter::new(60))),
    };

    Router::new()
        .nest_service(
            "/admin/assets",
            ServeDir::new(admin_dist_dir.join("assets")),
        )
        .route("/admin", get(admin_spa))
        .route(
            "/admin/api/session",
            get(session_status).post(sign_in).delete(sign_out),
        )
        .route("/admin/api/request-logs", get(list_request_logs))
        .route(
            "/admin/api/request-logs/by-trace/{trace_id}",
            get(get_request_log_by_trace),
        )
        .route("/admin/api/dashboard", get(dashboard))
        .route("/admin/api/metrics", get(metrics))
        .route(
            "/admin/api/providers",
            get(list_providers).post(create_provider),
        )
        .route("/admin/api/providers/{id}", patch(update_provider))
        .route("/admin/api/providers/{id}/test", post(test_provider))
        .route("/admin/api/providers/{id}/disable", post(disable_provider))
        .route("/admin/api/models", get(list_models).post(create_model))
        .route("/admin/api/openai-models", get(list_openai_models))
        .route("/admin/api/models/{id}", patch(update_model))
        .route("/admin/api/models/{id}/disable", post(disable_model))
        .route(
            "/admin/api/model-deployments",
            get(list_deployments).post(create_deployment),
        )
        .route(
            "/admin/api/model-deployments/{id}",
            patch(update_deployment),
        )
        .route(
            "/admin/api/model-deployments/{id}/disable",
            post(disable_deployment),
        )
        .route(
            "/admin/api/virtual-keys",
            get(list_virtual_keys).post(create_virtual_key),
        )
        .route(
            "/admin/api/virtual-keys/{id}/revoke",
            post(revoke_virtual_key),
        )
        .route(
            "/admin/api/virtual-keys/{id}/regenerate",
            post(regenerate_virtual_key),
        )
        .route(
            "/admin/api/virtual-keys/{id}/model-access",
            post(configure_virtual_key_model_access),
        )
        .route("/admin/{*path}", get(admin_spa))
        .with_state(state)
}

async fn admin_spa(State(state): State<AdminState>) -> Response {
    match tokio::fs::read_to_string(state.admin_dist_dir.join("index.html")).await {
        Ok(index) => Html(index).into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Admin Console assets are not built. Run `pnpm build` in admin-web.",
        )
            .into_response(),
        Err(error) => {
            tracing::error!(%error, "failed to read admin console assets");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Admin Console assets are unavailable.",
            )
                .into_response()
        }
    }
}

async fn sign_in(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, AdminError> {
    require_rate_limit(&state)?;
    let token = sign_in_token(&headers, &body)?;
    require_admin_token(&token, &state.token)?;

    let session_token = new_secret_token();
    let csrf_token = new_secret_token();
    let expires_at = OffsetDateTime::now_utc() + ADMIN_SESSION_TTL;
    sqlx::query(
        r#"
        insert into admin_sessions (id, session_hash, csrf_hash, expires_at)
        values ($1, $2, $3, $4)
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(secret_hash(&session_token))
    .bind(secret_hash(&csrf_token))
    .bind(expires_at)
    .execute(&state.pool)
    .await?;

    let cookie = session_cookie_header(&headers, &session_token, Some(ADMIN_SESSION_TTL));
    Ok((
        StatusCode::CREATED,
        [(header::SET_COOKIE, cookie)],
        Json(AdminSessionResponse {
            status: "ok",
            csrf_token: Some(csrf_token),
            expires_at,
        }),
    ))
}

async fn session_status(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<AdminSessionResponse>, AdminError> {
    let session = authorize_read(&state, &headers).await?;
    let csrf_token = new_secret_token();
    sqlx::query("update admin_sessions set csrf_hash = $1 where id = $2")
        .bind(secret_hash(&csrf_token))
        .bind(session.id)
        .execute(&state.pool)
        .await?;

    Ok(Json(AdminSessionResponse {
        status: "ok",
        csrf_token: Some(csrf_token),
        expires_at: session.expires_at,
    }))
}

async fn sign_out(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AdminError> {
    let session = authorize_write(&state, &headers).await?;
    sqlx::query("update admin_sessions set revoked_at = now() where id = $1")
        .bind(session.id)
        .execute(&state.pool)
        .await?;

    Ok((
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            session_cookie_header(&headers, "", Some(TimeDuration::seconds(0))),
        )],
        Json(AdminStatusResponse { status: "ok" }),
    ))
}

async fn list_request_logs(
    State(state): State<AdminState>,
    Query(query): Query<RequestLogQuery>,
    headers: HeaderMap,
) -> Result<Json<RequestLogPage>, AdminError> {
    authorize_read(&state, &headers).await?;
    let filters = RequestLogFilters::try_from(query)?;

    let mut count_query =
        QueryBuilder::<Postgres>::new("select count(*)::bigint from request_logs l");
    append_request_log_filters(&mut count_query, &filters);
    let (total,): (i64,) = count_query.build_query_as().fetch_one(&state.pool).await?;

    let mut rows_query = QueryBuilder::<Postgres>::new(
        r#"
        select
            l.id, l.trace_id, l.virtual_key_id, l.model_id, l.model_name,
            l.provider_id, p.name as provider_name, l.model_deployment_id,
            l.status_code, l.latency_ms,
            l.fallback_used, l.is_streaming, l.attempt_count, l.routing_outcome,
            l.route_attempts_complete,
            l.stream_outcome, l.stream_interruption_class,
            l.error_code, l.error_message,
            l.prompt_tokens, l.completion_tokens, l.total_tokens,
            l.usage_provenance, null::text as tokenizer_version,
            null::text as usage_unavailable_reason, l.created_at
        from request_logs l
        left join providers p on p.id = l.provider_id
        "#,
    );
    append_request_log_filters(&mut rows_query, &filters);
    rows_query
        .push(" order by l.created_at desc, l.id desc limit ")
        .push_bind(filters.limit)
        .push(" offset ")
        .push_bind(filters.offset);

    let rows = rows_query.build_query_as().fetch_all(&state.pool).await?;

    Ok(Json(RequestLogPage {
        data: rows,
        limit: filters.limit,
        offset: filters.offset,
        total,
    }))
}

async fn get_request_log_by_trace(
    State(state): State<AdminState>,
    Path(trace_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RequestLogDetail>, AdminError> {
    authorize_read(&state, &headers).await?;
    let trace_id = Uuid::parse_str(&trace_id).map_err(|_| AdminError::InvalidInput)?;

    let row: RequestLog = sqlx::query_as(
        r#"
        select
            l.id, l.trace_id, l.virtual_key_id, l.model_id, l.model_name,
            l.provider_id, p.name as provider_name, l.model_deployment_id,
            l.status_code, l.latency_ms,
            l.fallback_used, l.is_streaming, l.attempt_count, l.routing_outcome,
            l.route_attempts_complete,
            l.stream_outcome, l.stream_interruption_class,
            l.error_code, l.error_message,
            l.prompt_tokens, l.completion_tokens, l.total_tokens,
            l.usage_provenance, l.tokenizer_version, l.usage_unavailable_reason,
            l.created_at
        from request_logs l
        left join providers p on p.id = l.provider_id
        where l.trace_id = $1
        "#,
    )
    .bind(trace_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    let route_attempts = sqlx::query_as(
        r#"
        select
            id, attempt_order, provider_id, provider_name, model_deployment_id,
            upstream_model_name, started_at, latency_ms, outcome, error_class,
            upstream_status_code, next_attempt_followed
        from route_attempt_logs
        where request_log_id = $1
        order by attempt_order
        "#,
    )
    .bind(row.id)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(RequestLogDetail {
        log: row,
        route_attempts,
    }))
}

fn append_request_log_filters(query: &mut QueryBuilder<'_, Postgres>, filters: &RequestLogFilters) {
    let mut has_filter = false;

    if let Some(created_from) = filters.created_from {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.created_at >= ").push_bind(created_from);
    }
    if let Some(created_to) = filters.created_to {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.created_at < ").push_bind(created_to);
    }
    if let Some(virtual_key_id) = filters.virtual_key_id {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.virtual_key_id = ").push_bind(virtual_key_id);
    }
    if let Some(provider_id) = filters.provider_id {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.provider_id = ").push_bind(provider_id);
    }
    if let Some(model_id) = filters.model_id {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.model_id = ").push_bind(model_id);
    }
    if let Some(model_name) = &filters.model_name {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.model_name = ").push_bind(model_name.clone());
    }
    if let Some(status_code) = filters.status_code {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.status_code = ").push_bind(status_code);
    }
    if let Some(status_min) = filters.status_min {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.status_code >= ").push_bind(status_min);
    }
    if let Some(status_max) = filters.status_max {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.status_code <= ").push_bind(status_max);
    }
    if let Some(error_code) = &filters.error_code {
        push_request_log_filter_prefix(query, &mut has_filter);
        query.push("l.error_code = ").push_bind(error_code.clone());
    }
    if let Some(stream_outcome) = &filters.stream_outcome {
        push_request_log_filter_prefix(query, &mut has_filter);
        query
            .push("l.stream_outcome = ")
            .push_bind(stream_outcome.clone());
    }
    if let Some(stream_interruption_class) = &filters.stream_interruption_class {
        push_request_log_filter_prefix(query, &mut has_filter);
        query
            .push("l.stream_interruption_class = ")
            .push_bind(stream_interruption_class.clone());
    }
    if let Some(has_error) = filters.has_error {
        push_request_log_filter_prefix(query, &mut has_filter);
        if has_error {
            query.push("(l.error_code is not null or l.status_code >= 400)");
        } else {
            query.push("(l.error_code is null and l.status_code < 400)");
        }
    }
}

fn push_request_log_filter_prefix(query: &mut QueryBuilder<'_, Postgres>, has_filter: &mut bool) {
    if *has_filter {
        query.push(" and ");
    } else {
        query.push(" where ");
        *has_filter = true;
    }
}

async fn dashboard(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Dashboard>, AdminError> {
    authorize_read(&state, &headers).await?;
    Ok(Json(fetch_dashboard(&state.pool).await?))
}

async fn metrics(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<(StatusCode, [(&'static str, &'static str); 1], String), AdminError> {
    authorize_read(&state, &headers).await?;
    let dashboard = fetch_dashboard(&state.pool).await?;

    Ok((
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4")],
        format!(
            "revue_hub_requests_total {}\nrevue_hub_latency_ms_avg {}\nrevue_hub_errors_total {}\nrevue_hub_error_rate {}\nrevue_hub_fallbacks_total {}\nrevue_hub_prompt_tokens_total {}\nrevue_hub_completion_tokens_total {}\nrevue_hub_tokens_total {}\nrevue_hub_log_persistence_failures_total {}\n",
            dashboard.request_count,
            dashboard.avg_latency_ms,
            dashboard.error_count,
            dashboard.error_rate,
            dashboard.fallback_count,
            dashboard.prompt_tokens,
            dashboard.completion_tokens,
            dashboard.total_tokens,
            crate::proxy::log_persistence_failure_count()
        ),
    ))
}

async fn fetch_dashboard(pool: &PgPool) -> Result<Dashboard, AdminError> {
    sqlx::query_as(
        r#"
        select
            count(*)::bigint as request_count,
            coalesce(round(avg(latency_ms)), 0)::bigint as avg_latency_ms,
            count(*) filter (where status_code >= 400 or error_code is not null)::bigint as error_count,
            case
                when count(*) = 0 then 0.0
                else (count(*) filter (where status_code >= 400 or error_code is not null))::double precision / count(*)::double precision
            end as error_rate,
            count(*) filter (where fallback_used)::bigint as fallback_count,
            coalesce(sum(prompt_tokens), 0)::bigint as prompt_tokens,
            coalesce(sum(completion_tokens), 0)::bigint as completion_tokens,
            coalesce(sum(total_tokens), 0)::bigint as total_tokens
        from request_logs
        "#,
    )
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

async fn list_providers(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Provider>>, AdminError> {
    authorize_read(&state, &headers).await?;

    let rows = sqlx::query_as(
        r#"
        select id, name, base_url, api_key_env_var, disabled,
            last_test_status, last_test_message, last_test_latency_ms, last_tested_at,
            created_at, updated_at
        from providers
        order by name
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

async fn create_provider(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Provider>), AdminError> {
    authorize_write(&state, &headers).await?;
    let request: CreateProviderRequest = parse_json(&body)?;
    let row = crate::usecases::admin::create_provider(&state.pool, request).await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_provider(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Provider>, AdminError> {
    authorize_write(&state, &headers).await?;
    let request: UpdateProviderRequest = parse_json(&body)?;
    let row = crate::usecases::admin::update_provider(&state.pool, id, request).await?;
    Ok(Json(row))
}

async fn disable_provider(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Provider>, AdminError> {
    authorize_write(&state, &headers).await?;
    let row = crate::usecases::admin::disable_provider(&state.pool, id).await?;
    Ok(Json(row))
}

async fn test_provider(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Provider>, AdminError> {
    authorize_write(&state, &headers).await?;
    let id = Uuid::parse_str(&id).map_err(|_| AdminError::InvalidInput)?;
    let row = crate::usecases::admin::test_provider_connectivity(
        &state.pool,
        &state.client,
        id,
        |name| std::env::var(name).ok(),
    )
    .await?;
    Ok(Json(row))
}

async fn list_models(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Model>>, AdminError> {
    authorize_read(&state, &headers).await?;

    let rows = sqlx::query_as(
        r#"
        select id, name, disabled, created_at, updated_at
        from models
        order by name
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

async fn list_openai_models(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<OpenAiModelList>, AdminError> {
    authorize_read(&state, &headers).await?;

    let models: Vec<String> = sqlx::query_scalar(
        r#"
        select name
        from models
        where disabled = false
        order by created_at, name
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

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

async fn create_model(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Model>), AdminError> {
    authorize_write(&state, &headers).await?;
    let request: CreateModelRequest = parse_json(&body)?;
    let row = crate::usecases::admin::create_model(&state.pool, request).await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_model(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Model>, AdminError> {
    authorize_write(&state, &headers).await?;
    let request: UpdateModelRequest = parse_json(&body)?;
    let row = crate::usecases::admin::update_model(&state.pool, id, request).await?;
    Ok(Json(row))
}

async fn disable_model(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Model>, AdminError> {
    authorize_write(&state, &headers).await?;
    let row = crate::usecases::admin::disable_model(&state.pool, id).await?;
    Ok(Json(row))
}

async fn list_deployments(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ModelDeployment>>, AdminError> {
    authorize_read(&state, &headers).await?;

    let rows = sqlx::query_as(
        r#"
        select id, model_id, provider_id, upstream_model_name, tokenizer_key, priority, disabled, created_at, updated_at
        from model_deployments
        order by model_id, priority, upstream_model_name
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

async fn create_deployment(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<ModelDeployment>), AdminError> {
    authorize_write(&state, &headers).await?;
    let request: CreateDeploymentRequest = parse_json(&body)?;
    let row = crate::usecases::admin::create_deployment(&state.pool, request).await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_deployment(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ModelDeployment>, AdminError> {
    authorize_write(&state, &headers).await?;
    let request: UpdateDeploymentRequest = parse_json(&body)?;
    let row = crate::usecases::admin::update_deployment(&state.pool, id, request).await?;
    Ok(Json(row))
}

async fn disable_deployment(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<ModelDeployment>, AdminError> {
    authorize_write(&state, &headers).await?;
    let row = crate::usecases::admin::disable_deployment(&state.pool, id).await?;
    Ok(Json(row))
}

async fn list_virtual_keys(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<VirtualKey>>, AdminError> {
    authorize_read(&state, &headers).await?;

    let rows = sqlx::query_as(
        r#"
        select
            vk.id, vk.name, vk.key_prefix, vk.key_kind, vk.budget_tokens, vk.rpm_limit,
            vk.tpm_limit, vk.expires_at, vk.revoked_at,
            vk.created_at, vk.updated_at,
            coalesce(sum(l.total_tokens), 0)::bigint as used_tokens,
            case
                when vk.budget_tokens is null then null
                else greatest(vk.budget_tokens::bigint - coalesce(sum(l.total_tokens), 0)::bigint, 0)
            end as remaining_tokens
        from virtual_keys vk
        left join request_logs l on l.virtual_key_id = vk.id
        group by vk.id
        order by vk.name
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

async fn create_virtual_key(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<VirtualKeySecretResponse>), AdminError> {
    authorize_write(&state, &headers).await?;
    let request: CreateVirtualKeyRequest = parse_json(&body)?;
    let row = crate::usecases::admin::create_virtual_key(&state.pool, request).await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn revoke_virtual_key(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<VirtualKey>, AdminError> {
    authorize_write(&state, &headers).await?;
    let row = crate::usecases::admin::revoke_virtual_key(&state.pool, id).await?;
    Ok(Json(row))
}

async fn regenerate_virtual_key(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<VirtualKeySecretResponse>, AdminError> {
    authorize_write(&state, &headers).await?;
    let row = crate::usecases::admin::regenerate_virtual_key(&state.pool, id).await?;
    Ok(Json(row))
}

async fn configure_virtual_key_model_access(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<VirtualKeyAccessResponse>, AdminError> {
    authorize_write(&state, &headers).await?;
    let request: ModelAccessRequest = parse_json(&body)?;
    let row = crate::usecases::admin::configure_virtual_key_model_access(&state.pool, id, request)
        .await?;
    Ok(Json(row))
}

async fn authorize_read(
    state: &AdminState,
    headers: &HeaderMap,
) -> Result<AuthenticatedAdminSession, AdminError> {
    require_rate_limit(state)?;
    let session_token = session_cookie_value(headers).ok_or(AdminError::Unauthorized)?;
    let session_hash = secret_hash(session_token);
    let now = OffsetDateTime::now_utc();
    let session: AuthenticatedAdminSession = sqlx::query_as(
        r#"
        update admin_sessions
        set last_seen_at = now()
        where session_hash = $1
          and revoked_at is null
          and expires_at > $2
        returning id, csrf_hash, expires_at
        "#,
    )
    .bind(session_hash)
    .bind(now)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::Unauthorized)?;

    Ok(session)
}

async fn authorize_write(
    state: &AdminState,
    headers: &HeaderMap,
) -> Result<AuthenticatedAdminSession, AdminError> {
    let session = authorize_read(state, headers).await?;
    let csrf_token = headers
        .get(ADMIN_CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or(AdminError::Unauthorized)?;

    if constant_time_eq(
        secret_hash(csrf_token).as_bytes(),
        session.csrf_hash.as_bytes(),
    ) {
        Ok(session)
    } else {
        Err(AdminError::Unauthorized)
    }
}

fn require_admin_token(actual: &str, expected: &str) -> Result<(), AdminError> {
    if constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err(AdminError::Unauthorized)
    }
}

fn sign_in_token(headers: &HeaderMap, body: &Bytes) -> Result<String, AdminError> {
    if !body.is_empty() {
        let request: AdminSignInRequest = parse_json(body)?;
        return Ok(request.admin_token);
    }

    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(ToOwned::to_owned)
        .ok_or(AdminError::Unauthorized)
}

fn session_cookie_value(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            (name == ADMIN_SESSION_COOKIE).then_some(value)
        })
}

fn session_cookie_header(
    headers: &HeaderMap,
    value: &str,
    max_age: Option<TimeDuration>,
) -> String {
    let mut cookie = format!(
        "{}={}; HttpOnly; SameSite=Strict; Path=/admin",
        ADMIN_SESSION_COOKIE, value
    );
    if let Some(max_age) = max_age {
        cookie.push_str(&format!("; Max-Age={}", max_age.whole_seconds()));
    }
    if request_is_secure(headers) {
        cookie.push_str("; Secure");
    }
    cookie
}

fn request_is_secure(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

fn new_secret_token() -> String {
    format!("{}.{}", Uuid::new_v4(), Uuid::new_v4())
}

fn secret_hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn require_rate_limit(state: &AdminState) -> Result<(), AdminError> {
    if state.limiter.lock().unwrap().allow(Instant::now()) {
        Ok(())
    } else {
        Err(AdminError::RateLimited)
    }
}

fn parse_json<T>(body: &Bytes) -> Result<T, AdminError>
where
    T: for<'de> Deserialize<'de>,
{
    serde_json::from_slice(body).map_err(|_| AdminError::InvalidInput)
}

pub(crate) fn validate_name(value: &str) -> Result<(), AdminError> {
    let value = value.trim();
    if value.is_empty() || value.len() > 128 {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

pub(crate) fn validate_non_empty(value: &str) -> Result<(), AdminError> {
    if value.trim().is_empty() || value.len() > 256 {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

pub(crate) fn validate_base_url(value: &str) -> Result<(), AdminError> {
    validate_non_empty(value)?;
    let url = reqwest::Url::parse(value.trim()).map_err(|_| AdminError::InvalidInput)?;
    match url.scheme() {
        "http" | "https" => Ok(()),
        _ => Err(AdminError::InvalidInput),
    }
}

pub(crate) fn validate_priority(value: i32) -> Result<(), AdminError> {
    if value < 0 {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

pub(crate) fn validate_tokenizer_key(value: Option<&str>) -> Result<(), AdminError> {
    match value.map(str::trim) {
        None | Some("") | Some("o200k_base") | Some("cl100k_base") => Ok(()),
        _ => Err(AdminError::InvalidInput),
    }
}

pub(crate) fn validate_key_kind(value: &str) -> Result<(), AdminError> {
    match value.trim() {
        "live" | "test" => Ok(()),
        _ => Err(AdminError::InvalidInput),
    }
}

pub(crate) fn validate_optional_non_negative(value: Option<i32>) -> Result<(), AdminError> {
    if value.is_some_and(|value| value < 0) {
        Err(AdminError::InvalidInput)
    } else {
        Ok(())
    }
}

pub(crate) fn validate_positive(value: i32) -> Result<(), AdminError> {
    if value <= 0 {
        Err(AdminError::InvalidInput)
    } else {
        Ok(())
    }
}

pub(crate) fn validate_env_var(value: &str) -> Result<(), AdminError> {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err(AdminError::InvalidInput);
    };
    if !(first == '_' || first.is_ascii_alphabetic()) {
        return Err(AdminError::InvalidInput);
    }
    if chars.any(|ch| !(ch == '_' || ch.is_ascii_alphanumeric())) {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

pub(crate) async fn fetch_virtual_key(pool: &PgPool, id: Uuid) -> Result<VirtualKey, AdminError> {
    sqlx::query_as(
        r#"
        select
            vk.id, vk.name, vk.key_prefix, vk.key_kind, vk.budget_tokens, vk.rpm_limit,
            vk.tpm_limit, vk.expires_at, vk.revoked_at,
            vk.created_at, vk.updated_at,
            coalesce(sum(l.total_tokens), 0)::bigint as used_tokens,
            case
                when vk.budget_tokens is null then null
                else greatest(vk.budget_tokens::bigint - coalesce(sum(l.total_tokens), 0)::bigint, 0)
            end as remaining_tokens
        from virtual_keys vk
        left join request_logs l on l.virtual_key_id = vk.id
        where vk.id = $1
        group by vk.id
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn allowed_model_ids(pool: &PgPool, id: Uuid) -> Result<Vec<Uuid>, AdminError> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        r#"
        select model_id
        from virtual_key_model_access
        where virtual_key_id = $1
        order by model_id
        "#,
    )
    .bind(id)
    .fetch_all(pool)
    .await?;

    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub(crate) async fn insert_model_access(
    tx: &mut Transaction<'_, Postgres>,
    key_id: Uuid,
    model_ids: &[Uuid],
) -> Result<(), AdminError> {
    for model_id in model_ids {
        sqlx::query(
            r#"
            insert into virtual_key_model_access (virtual_key_id, model_id)
            values ($1, $2)
            on conflict do nothing
            "#,
        )
        .bind(key_id)
        .bind(model_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) struct GeneratedVirtualKey {
    pub(crate) plaintext: String,
    pub(crate) hash: String,
    pub(crate) display_prefix: String,
}

pub(crate) fn new_virtual_key(kind: &str) -> GeneratedVirtualKey {
    let prefix = match kind.trim() {
        "test" => "rh_test_",
        _ => "rh_live_",
    };
    let plaintext = format!(
        "{}{}{}",
        prefix,
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let hash = sha256_hex(plaintext.as_bytes());
    let display_prefix = plaintext.chars().take(prefix.len() + 8).collect();

    GeneratedVirtualKey {
        plaintext,
        hash,
        display_prefix,
    }
}

fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

struct AdminRateLimiter {
    max_per_minute: usize,
    hits: VecDeque<Instant>,
}

impl AdminRateLimiter {
    fn new(max_per_minute: usize) -> Self {
        Self {
            max_per_minute,
            hits: VecDeque::new(),
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        while self
            .hits
            .front()
            .is_some_and(|hit| now.duration_since(*hit) >= Duration::from_secs(60))
        {
            self.hits.pop_front();
        }

        if self.hits.len() >= self.max_per_minute {
            return false;
        }

        self.hits.push_back(now);
        true
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }

    let mut diff = 0;
    for (left, right) in left.iter().zip(right) {
        diff |= left ^ right;
    }
    diff == 0
}

#[derive(Debug)]
pub(crate) enum AdminError {
    Unauthorized,
    InvalidInput,
    RateLimited,
    NotFound,
    Database(sqlx::Error),
}

impl From<sqlx::Error> for AdminError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", "unauthorized"),
            Self::InvalidInput => (StatusCode::BAD_REQUEST, "invalid_input", "invalid input"),
            Self::RateLimited => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "rate limited",
            ),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found", "not found"),
            Self::Database(error) if db_code_is(&error, &["23505"]) => {
                (StatusCode::CONFLICT, "conflict", "conflict")
            }
            Self::Database(error) if db_code_is(&error, &["23503", "23514"]) => {
                (StatusCode::BAD_REQUEST, "invalid_input", "invalid input")
            }
            Self::Database(error) => {
                tracing::error!(%error, "admin database error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "database_error",
                    "database error",
                )
            }
        };

        (status, Json(AdminErrorResponse::new(message, code))).into_response()
    }
}

fn db_code_is(error: &sqlx::Error, codes: &[&str]) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| codes.contains(&code.as_ref()))
}

#[derive(Serialize)]
struct AdminStatusResponse {
    status: &'static str,
}

#[derive(Serialize)]
struct AdminSessionResponse {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    csrf_token: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdminSignInRequest {
    admin_token: String,
}

#[derive(sqlx::FromRow)]
struct AuthenticatedAdminSession {
    id: Uuid,
    csrf_hash: String,
    expires_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct Provider {
    id: Uuid,
    name: String,
    base_url: String,
    api_key_env_var: String,
    disabled: bool,
    last_test_status: Option<String>,
    last_test_message: Option<String>,
    last_test_latency_ms: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    last_tested_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct Model {
    id: Uuid,
    name: String,
    disabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize)]
struct OpenAiModelList {
    object: &'static str,
    data: Vec<OpenAiModel>,
}

#[derive(Debug, Serialize)]
struct OpenAiModel {
    id: String,
    object: &'static str,
    created: i64,
    owned_by: &'static str,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct ModelDeployment {
    id: Uuid,
    model_id: Uuid,
    provider_id: Uuid,
    upstream_model_name: String,
    tokenizer_key: Option<String>,
    priority: i32,
    disabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct VirtualKey {
    id: Uuid,
    name: String,
    key_prefix: String,
    key_kind: String,
    budget_tokens: Option<i32>,
    rpm_limit: i32,
    tpm_limit: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    revoked_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
    used_tokens: i64,
    remaining_tokens: Option<i64>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct RequestLog {
    id: Uuid,
    trace_id: Uuid,
    virtual_key_id: Option<Uuid>,
    model_id: Option<Uuid>,
    model_name: Option<String>,
    provider_id: Option<Uuid>,
    provider_name: Option<String>,
    model_deployment_id: Option<Uuid>,
    status_code: i32,
    latency_ms: i32,
    fallback_used: bool,
    is_streaming: bool,
    attempt_count: i32,
    routing_outcome: String,
    route_attempts_complete: bool,
    stream_outcome: Option<String>,
    stream_interruption_class: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
    prompt_tokens: Option<i32>,
    completion_tokens: Option<i32>,
    total_tokens: Option<i32>,
    usage_provenance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokenizer_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage_unavailable_reason: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct RouteAttemptLog {
    id: Uuid,
    attempt_order: i32,
    provider_id: Option<Uuid>,
    provider_name: String,
    model_deployment_id: Option<Uuid>,
    upstream_model_name: String,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    latency_ms: i32,
    outcome: String,
    error_class: Option<String>,
    upstream_status_code: Option<i32>,
    next_attempt_followed: bool,
}

#[derive(Debug, Serialize)]
struct RequestLogDetail {
    #[serde(flatten)]
    log: RequestLog,
    route_attempts: Vec<RouteAttemptLog>,
}

#[derive(Debug, Serialize)]
struct RequestLogPage {
    data: Vec<RequestLog>,
    limit: i64,
    offset: i64,
    total: i64,
}

#[derive(Debug, Deserialize)]
struct RequestLogQuery {
    limit: Option<String>,
    offset: Option<String>,
    created_from: Option<String>,
    created_to: Option<String>,
    virtual_key_id: Option<String>,
    provider_id: Option<String>,
    model_id: Option<String>,
    model_name: Option<String>,
    status_code: Option<String>,
    status_min: Option<String>,
    status_max: Option<String>,
    error_code: Option<String>,
    has_error: Option<String>,
    stream_outcome: Option<String>,
    stream_interruption_class: Option<String>,
}

struct RequestLogFilters {
    limit: i64,
    offset: i64,
    created_from: Option<OffsetDateTime>,
    created_to: Option<OffsetDateTime>,
    virtual_key_id: Option<Uuid>,
    provider_id: Option<Uuid>,
    model_id: Option<Uuid>,
    model_name: Option<String>,
    status_code: Option<i32>,
    status_min: Option<i32>,
    status_max: Option<i32>,
    error_code: Option<String>,
    has_error: Option<bool>,
    stream_outcome: Option<String>,
    stream_interruption_class: Option<String>,
}

impl TryFrom<RequestLogQuery> for RequestLogFilters {
    type Error = AdminError;

    fn try_from(query: RequestLogQuery) -> Result<Self, Self::Error> {
        let limit = parse_optional_i64(query.limit.as_deref())?.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err(AdminError::InvalidInput);
        }
        let offset = parse_optional_i64(query.offset.as_deref())?.unwrap_or(0);
        if offset < 0 {
            return Err(AdminError::InvalidInput);
        }

        Ok(Self {
            limit,
            offset,
            created_from: parse_optional_time(query.created_from.as_deref())?,
            created_to: parse_optional_time(query.created_to.as_deref())?,
            virtual_key_id: parse_optional_uuid(query.virtual_key_id.as_deref())?,
            provider_id: parse_optional_uuid(query.provider_id.as_deref())?,
            model_id: parse_optional_uuid(query.model_id.as_deref())?,
            model_name: query.model_name,
            status_code: parse_optional_status(query.status_code.as_deref())?,
            status_min: parse_optional_status(query.status_min.as_deref())?,
            status_max: parse_optional_status(query.status_max.as_deref())?,
            error_code: query.error_code,
            has_error: parse_optional_bool(query.has_error.as_deref())?,
            stream_outcome: parse_optional_choice(
                query.stream_outcome,
                &["completed", "failed", "interrupted"],
            )?,
            stream_interruption_class: parse_optional_choice(
                query.stream_interruption_class,
                &[
                    "upstream_before_first_chunk",
                    "upstream_after_first_chunk",
                    "caller_disconnected",
                ],
            )?,
        })
    }
}

fn parse_optional_choice(
    value: Option<String>,
    allowed: &[&str],
) -> Result<Option<String>, AdminError> {
    match value {
        Some(value) if allowed.contains(&value.as_str()) => Ok(Some(value)),
        Some(_) => Err(AdminError::InvalidInput),
        None => Ok(None),
    }
}

fn parse_optional_i64(value: Option<&str>) -> Result<Option<i64>, AdminError> {
    value
        .map(|value| value.parse().map_err(|_| AdminError::InvalidInput))
        .transpose()
}

fn parse_optional_status(value: Option<&str>) -> Result<Option<i32>, AdminError> {
    let Some(status) = value
        .map(|value| value.parse::<i32>().map_err(|_| AdminError::InvalidInput))
        .transpose()?
    else {
        return Ok(None);
    };

    if (100..=599).contains(&status) {
        Ok(Some(status))
    } else {
        Err(AdminError::InvalidInput)
    }
}

fn parse_optional_uuid(value: Option<&str>) -> Result<Option<Uuid>, AdminError> {
    value
        .map(|value| Uuid::parse_str(value).map_err(|_| AdminError::InvalidInput))
        .transpose()
}

fn parse_optional_time(value: Option<&str>) -> Result<Option<OffsetDateTime>, AdminError> {
    value
        .map(|value| OffsetDateTime::parse(value, &Rfc3339).map_err(|_| AdminError::InvalidInput))
        .transpose()
}

fn parse_optional_bool(value: Option<&str>) -> Result<Option<bool>, AdminError> {
    value
        .map(|value| match value {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(AdminError::InvalidInput),
        })
        .transpose()
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Dashboard {
    request_count: i64,
    avg_latency_ms: i64,
    error_count: i64,
    error_rate: f64,
    fallback_count: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    total_tokens: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateProviderRequest {
    pub(crate) name: String,
    pub(crate) base_url: String,
    pub(crate) api_key_env_var: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateProviderRequest {
    pub(crate) name: Option<String>,
    pub(crate) base_url: Option<String>,
    pub(crate) api_key_env_var: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateModelRequest {
    pub(crate) name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateModelRequest {
    pub(crate) name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateDeploymentRequest {
    pub(crate) model_id: Uuid,
    pub(crate) provider_id: Uuid,
    pub(crate) upstream_model_name: String,
    pub(crate) tokenizer_key: Option<String>,
    pub(crate) priority: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateDeploymentRequest {
    pub(crate) model_id: Option<Uuid>,
    pub(crate) provider_id: Option<Uuid>,
    pub(crate) upstream_model_name: Option<String>,
    pub(crate) tokenizer_key: Option<String>,
    pub(crate) priority: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateVirtualKeyRequest {
    pub(crate) name: String,
    pub(crate) key_kind: String,
    pub(crate) budget_tokens: Option<i32>,
    pub(crate) rpm_limit: Option<i32>,
    pub(crate) tpm_limit: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub(crate) expires_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub(crate) model_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelAccessRequest {
    pub(crate) model_ids: Vec<Uuid>,
}

#[derive(Serialize)]
pub(crate) struct VirtualKeySecretResponse {
    #[serde(flatten)]
    pub(crate) key: VirtualKey,
    pub(crate) plaintext_key: String,
    pub(crate) allowed_model_ids: Vec<Uuid>,
}

#[derive(Serialize)]
pub(crate) struct VirtualKeyAccessResponse {
    #[serde(flatten)]
    pub(crate) key: VirtualKey,
    pub(crate) allowed_model_ids: Vec<Uuid>,
}

#[derive(Serialize)]
struct AdminErrorResponse {
    error: AdminErrorBody,
}

impl AdminErrorResponse {
    fn new(message: &'static str, code: &'static str) -> Self {
        Self {
            error: AdminErrorBody {
                message,
                error_type: "admin_error",
                code,
            },
        }
    }
}

#[derive(Serialize)]
struct AdminErrorBody {
    message: &'static str,
    #[serde(rename = "type")]
    error_type: &'static str,
    code: &'static str,
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
        routing::get,
    };
    use serde_json::Value;
    use sqlx::postgres::PgPoolOptions;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;

    fn test_router() -> Router {
        router("test-admin-token".to_owned(), test_pool())
    }

    fn test_pool() -> PgPool {
        PgPoolOptions::new()
            .connect_lazy("postgres://revue_hub:revue_hub@localhost:5432/revue_hub")
            .unwrap()
    }

    #[tokio::test]
    async fn admin_api_rejects_missing_token() {
        let app = test_router();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_rejects_invalid_token() {
        let app = test_router();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"admin_token":"wrong-token"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_accepts_valid_token() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin sign-in test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);
        let (cookie, csrf_token) = sign_in(app).await;

        assert!(cookie.contains(ADMIN_SESSION_COOKIE));
        assert!(csrf_token.len() >= 32);
    }

    #[tokio::test]
    async fn admin_session_sign_in_sets_cookie_and_allows_cookie_reads() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin session test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);

        let sign_in = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"admin_token":"test-admin-token"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(sign_in.status(), StatusCode::CREATED);
        let cookie = session_cookie(&sign_in);
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Path=/admin"));

        let body = axum::body::to_bytes(sign_in.into_body(), 4096)
            .await
            .unwrap();
        let created: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(created["status"], "ok");
        assert!(created["csrf_token"].as_str().unwrap().len() >= 32);
        assert!(created["expires_at"].is_string());

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .header("cookie", cookie_pair(&cookie))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn admin_api_requires_session_cookie_after_sign_in() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin session test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/admin/api/providers")
                    .header("authorization", "Bearer test-admin-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_requires_csrf_for_session_cookie_writes() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed admin csrf test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);
        let (cookie, _csrf_token) = sign_in(app.clone()).await;

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers")
                    .header("cookie", cookie_pair(&cookie))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"name":"openai-test","base_url":"https://api.openai.com/v1","api_key_env_var":"OPENAI_API_KEY"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_session_sign_out_invalidates_cookie() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin sign-out test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);
        let (cookie, csrf_token) = sign_in(app.clone()).await;

        let sign_out = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/admin/api/session")
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(sign_out.status(), StatusCode::OK);
        assert!(session_cookie(&sign_out).contains("Max-Age=0"));

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .header("cookie", cookie_pair(&cookie))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_session_rejects_expired_cookie() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin expiration test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());
        let session_token = new_secret_token();
        sqlx::query(
            r#"
            insert into admin_sessions (id, session_hash, csrf_hash, expires_at)
            values ($1, $2, $3, $4)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(secret_hash(&session_token))
        .bind(secret_hash("csrf"))
        .bind(OffsetDateTime::now_utc() - TimeDuration::seconds(1))
        .execute(&pool)
        .await
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .header(
                        "cookie",
                        format!("{}={}", ADMIN_SESSION_COOKIE, session_token),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_authenticates_before_validating_input() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn provider_connectivity_test_rejects_invalid_provider_id_after_authentication() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed provider id validation test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);
        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers/not-a-uuid/test")
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn provider_connectivity_test_authenticates_before_validating_id() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers/not-a-uuid/test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_authenticates_before_creating_virtual_key() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/virtual-keys")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_rejects_invalid_input() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin invalid input test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);
        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers")
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"name":"","base_url":"","api_key_env_var":"raw-key"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn admin_api_rate_limits_requests() {
        let app = test_router();

        for _ in 0..60 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/admin/api/session")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn admin_api_rate_limits_invalid_tokens() {
        let app = test_router();

        for _ in 0..60 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/admin/api/session")
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"admin_token":"wrong-token"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"admin_token":"wrong-token"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn admin_console_returns_503_when_assets_are_missing() {
        let missing_dist =
            std::env::temp_dir().join(format!("revue-hub-missing-admin-dist-{}", Uuid::now_v7()));
        let response =
            router_with_admin_assets("test-admin-token".to_owned(), test_pool(), missing_dist)
                .oneshot(
                    Request::builder()
                        .uri("/admin")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let text = std::str::from_utf8(&body).unwrap();

        assert!(text.contains("Admin Console assets are not built"));
    }

    #[tokio::test]
    async fn admin_console_serves_spa_for_deep_links() {
        let dist = std::env::temp_dir().join(format!("revue-hub-admin-dist-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(
            dist.join("index.html"),
            r#"<!doctype html><div id="root">Revue Hub Admin Shell</div>"#,
        )
        .unwrap();

        let response = router_with_admin_assets("test-admin-token".to_owned(), test_pool(), dist)
            .oneshot(
                Request::builder()
                    .uri("/admin/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();

        assert!(html.contains("Revue Hub Admin Shell"));
    }

    #[tokio::test]
    async fn admin_api_rejects_non_http_provider_urls() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin provider validation test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);
        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers")
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"name":"bad-provider","base_url":"file:///tmp/key","api_key_env_var":"OPENAI_API_KEY"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn admin_api_manages_catalog_resources() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin catalog test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());

        let provider = post_json(
            app.clone(),
            "/admin/api/providers",
            r#"{"name":"openai-test","base_url":"https://api.openai.com/v1","api_key_env_var":"OPENAI_API_KEY"}"#,
        )
        .await;
        assert_eq!(provider["api_key_env_var"], "OPENAI_API_KEY");
        assert!(provider.get("api_key").is_none());

        let model = post_json(
            app.clone(),
            "/admin/api/models",
            r#"{"name":"gpt-4o-mini"}"#,
        )
        .await;

        let deployment = post_json(
            app.clone(),
            "/admin/api/model-deployments",
            &format!(
                r#"{{"model_id":"{}","provider_id":"{}","upstream_model_name":"gpt-4o-mini","tokenizer_key":"cl100k_base","priority":10}}"#,
                model["id"].as_str().unwrap(),
                provider["id"].as_str().unwrap()
            ),
        )
        .await;
        assert_eq!(deployment["priority"], 10);
        assert_eq!(deployment["tokenizer_key"], "cl100k_base");

        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/admin/api/model-deployments/{}/disable",
                        deployment["id"].as_str().unwrap()
                    ))
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let disabled: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(disabled["disabled"], true);

        let openai_models = get_json(app, "/admin/api/openai-models").await;
        assert_eq!(openai_models["object"], "list");
        assert_eq!(openai_models["data"][0]["id"], "gpt-4o-mini");
        assert_eq!(openai_models["data"][0]["object"], "model");
        assert_eq!(openai_models["data"][0]["owned_by"], "revue-hub");
    }

    #[tokio::test]
    async fn admin_api_tests_provider_connectivity_success() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed provider connectivity test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());
        let upstream = models_upstream(StatusCode::OK).await;
        let env_var = format!("REVUE_HUB_TEST_PROVIDER_KEY_{}", Uuid::now_v7().simple());
        unsafe {
            std::env::set_var(&env_var, "test-provider-secret");
        }

        let provider = post_json(
            app.clone(),
            "/admin/api/providers",
            &format!(
                r#"{{"name":"provider-test-{}","base_url":"{}","api_key_env_var":"{}"}}"#,
                Uuid::now_v7().simple(),
                upstream,
                env_var
            ),
        )
        .await;

        let tested = post_json_ok(
            app,
            &format!(
                "/admin/api/providers/{}/test",
                provider["id"].as_str().unwrap()
            ),
            "{}",
        )
        .await;

        assert_eq!(tested["last_test_status"], "success");
        assert_eq!(tested["last_test_message"], "upstream returned HTTP 200");
        assert!(
            tested["last_test_latency_ms"]
                .as_i64()
                .is_some_and(|latency| latency >= 0)
        );
        assert!(tested["last_tested_at"].as_str().is_some());
        assert!(tested.get("api_key").is_none());
    }

    #[tokio::test]
    async fn admin_api_tests_provider_connectivity_failure_and_missing_secret() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed provider connectivity test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());
        let upstream = models_upstream(StatusCode::UNAUTHORIZED).await;
        let env_var = format!("REVUE_HUB_TEST_PROVIDER_KEY_{}", Uuid::now_v7().simple());
        unsafe {
            std::env::set_var(&env_var, "test-provider-secret");
        }

        let provider = post_json(
            app.clone(),
            "/admin/api/providers",
            &format!(
                r#"{{"name":"provider-test-{}","base_url":"{}","api_key_env_var":"{}"}}"#,
                Uuid::now_v7().simple(),
                upstream,
                env_var
            ),
        )
        .await;
        let failed = post_json_ok(
            app.clone(),
            &format!(
                "/admin/api/providers/{}/test",
                provider["id"].as_str().unwrap()
            ),
            "{}",
        )
        .await;
        assert_eq!(failed["last_test_status"], "failure");
        assert_eq!(failed["last_test_message"], "upstream returned HTTP 401");
        assert!(failed["last_test_latency_ms"].as_i64().is_some());

        let missing_env_var = format!(
            "REVUE_HUB_TEST_MISSING_PROVIDER_KEY_{}",
            Uuid::now_v7().simple()
        );
        let missing_provider = post_json(
            app.clone(),
            "/admin/api/providers",
            &format!(
                r#"{{"name":"provider-test-{}","base_url":"https://example.test/v1","api_key_env_var":"{}"}}"#,
                Uuid::now_v7().simple(),
                missing_env_var
            ),
        )
        .await;
        let missing = post_json_ok(
            app,
            &format!(
                "/admin/api/providers/{}/test",
                missing_provider["id"].as_str().unwrap()
            ),
            "{}",
        )
        .await;
        assert_eq!(missing["last_test_status"], "missing_secret");
        assert_eq!(
            missing["last_test_message"],
            "provider secret environment variable is not set"
        );
        assert!(missing["last_test_latency_ms"].is_null());
    }

    #[tokio::test]
    async fn admin_api_maps_database_constraints_to_client_errors() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin constraint test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);

        let body = r#"{"name":"openai-test","base_url":"https://api.openai.com/v1","api_key_env_var":"OPENAI_API_KEY"}"#;
        let _ = post_json(app.clone(), "/admin/api/providers", body).await;
        assert_eq!(
            post_status(app.clone(), "/admin/api/providers", body).await,
            StatusCode::CONFLICT
        );

        assert_eq!(
            post_status(
                app,
                "/admin/api/model-deployments",
                &format!(
                    r#"{{"model_id":"{}","provider_id":"{}","upstream_model_name":"gpt","priority":10}}"#,
                    Uuid::now_v7(),
                    Uuid::now_v7()
                ),
            )
            .await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn admin_api_manages_virtual_keys() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin virtual key test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());

        let model = post_json(
            app.clone(),
            "/admin/api/models",
            r#"{"name":"gpt-4o-mini"}"#,
        )
        .await;

        let created = post_json(
            app.clone(),
            "/admin/api/virtual-keys",
            &format!(
                r#"{{"name":"orders-service","key_kind":"test","budget_tokens":100,"rpm_limit":2,"tpm_limit":50,"expires_at":"2030-01-01T00:00:00Z","model_ids":["{}"]}}"#,
                model["id"].as_str().unwrap()
            ),
        )
        .await;
        let plaintext = created["plaintext_key"].as_str().unwrap();
        assert!(plaintext.starts_with("rh_test_"));
        assert!(created.get("key_hash").is_none());
        assert_eq!(created["budget_tokens"], 100);
        assert_eq!(created["rpm_limit"], 2);
        assert_eq!(created["tpm_limit"], 50);
        assert_eq!(created["expires_at"], "2030-01-01T00:00:00Z");
        assert_eq!(created["used_tokens"], 0);
        assert_eq!(created["remaining_tokens"], 100);
        assert_eq!(created["allowed_model_ids"][0], model["id"]);

        sqlx::query(
            r#"
            insert into request_logs (id, virtual_key_id, model_id, model_name, status_code, latency_ms, total_tokens)
            values ($1, $2, $3, 'gpt-4o-mini', 200, 10, 12)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(Uuid::parse_str(created["id"].as_str().unwrap()).unwrap())
        .bind(Uuid::parse_str(model["id"].as_str().unwrap()).unwrap())
        .execute(&pool)
        .await
        .unwrap();

        let listed = get_json(app.clone(), "/admin/api/virtual-keys").await;
        assert_eq!(listed[0]["key_prefix"], &plaintext[..16]);
        assert!(listed[0].get("plaintext_key").is_none());
        assert!(listed[0].get("key_hash").is_none());
        assert_eq!(listed[0]["budget_tokens"], 100);
        assert_eq!(listed[0]["rpm_limit"], 2);
        assert_eq!(listed[0]["tpm_limit"], 50);
        assert_eq!(listed[0]["expires_at"], "2030-01-01T00:00:00Z");
        assert_eq!(listed[0]["used_tokens"], 12);
        assert_eq!(listed[0]["remaining_tokens"], 88);

        let access = post_json_ok(
            app.clone(),
            &format!(
                "/admin/api/virtual-keys/{}/model-access",
                created["id"].as_str().unwrap()
            ),
            r#"{"model_ids":[]}"#,
        )
        .await;
        assert_eq!(access["allowed_model_ids"].as_array().unwrap().len(), 0);

        let regenerated = post_json_ok(
            app.clone(),
            &format!(
                "/admin/api/virtual-keys/{}/regenerate",
                created["id"].as_str().unwrap()
            ),
            "",
        )
        .await;
        assert_ne!(regenerated["plaintext_key"], created["plaintext_key"]);
        assert!(
            regenerated["plaintext_key"]
                .as_str()
                .unwrap()
                .starts_with("rh_test_")
        );
        assert!(regenerated.get("key_hash").is_none());

        let revoked = post_json_ok(
            app,
            &format!(
                "/admin/api/virtual-keys/{}/revoke",
                created["id"].as_str().unwrap()
            ),
            "",
        )
        .await;
        assert!(revoked["revoked_at"].is_string());
    }

    #[tokio::test]
    async fn admin_api_exposes_logs_dashboard_and_metrics() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed admin metrics test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let provider_id = Uuid::now_v7();
        let model_id = Uuid::now_v7();
        sqlx::query("insert into providers (id, name, base_url, api_key_env_var) values ($1, 'metrics-provider', 'https://example.test/v1', 'TEST_PROVIDER_KEY')")
            .bind(provider_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("insert into models (id, name) values ($1, 'metrics-model')")
            .bind(model_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            r#"
            insert into request_logs (
                id, model_id, model_name, provider_id, status_code, latency_ms,
                fallback_used, error_code, prompt_tokens, completion_tokens, total_tokens
            )
            values ($1, $2, 'metrics-model', $3, 502, 42, true, 'provider_unavailable', 2, 3, 5)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(model_id)
        .bind(provider_id)
        .execute(&pool)
        .await
        .unwrap();
        let app = router("test-admin-token".to_owned(), pool);

        let logs = get_json(app.clone(), "/admin/api/request-logs").await;
        assert_eq!(logs["data"][0]["model_name"], "metrics-model");
        assert_eq!(logs["data"][0]["provider_name"], "metrics-provider");
        assert_eq!(logs["data"][0]["fallback_used"], true);
        assert!(logs["data"][0].get("api_key_env_var").is_none());
        assert!(logs["data"][0].get("plaintext_key").is_none());

        let dashboard = get_json(app.clone(), "/admin/api/dashboard").await;
        assert_eq!(dashboard["request_count"], 1);
        assert_eq!(dashboard["error_count"], 1);
        assert_eq!(dashboard["error_rate"], 1.0);
        assert_eq!(dashboard["fallback_count"], 1);
        assert_eq!(dashboard["total_tokens"], 5);

        let metrics = get_text(app, "/admin/api/metrics").await;
        assert!(metrics.contains("revue_hub_requests_total 1"));
        assert!(metrics.contains("revue_hub_errors_total 1"));
        assert!(metrics.contains("revue_hub_error_rate 1"));
        assert!(metrics.contains("revue_hub_tokens_total 5"));
    }

    #[tokio::test]
    async fn request_logs_are_paginated_deterministically() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed request log pagination test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());
        let provider_id = insert_provider(&pool, "pagination-provider").await;
        let model_id = insert_model(&pool, "pagination-model").await;
        let virtual_key_id = insert_virtual_key(&pool, "pagination-key").await;
        let oldest = Uuid::now_v7();
        let middle = Uuid::now_v7();
        let newest = Uuid::now_v7();

        insert_request_log(
            &pool,
            TestRequestLog {
                id: oldest,
                virtual_key_id,
                model_id,
                model_name: Some("pagination-model"),
                provider_id,
                status_code: 200,
                error_code: None,
                created_at: OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap(),
            },
        )
        .await;
        insert_request_log(
            &pool,
            TestRequestLog {
                id: middle,
                virtual_key_id,
                model_id,
                model_name: Some("pagination-model"),
                provider_id,
                status_code: 201,
                error_code: None,
                created_at: OffsetDateTime::from_unix_timestamp(1_800_000_001).unwrap(),
            },
        )
        .await;
        insert_request_log(
            &pool,
            TestRequestLog {
                id: newest,
                virtual_key_id,
                model_id,
                model_name: Some("pagination-model"),
                provider_id,
                status_code: 202,
                error_code: None,
                created_at: OffsetDateTime::from_unix_timestamp(1_800_000_002).unwrap(),
            },
        )
        .await;

        sqlx::query(
            "update request_logs set route_attempts_complete = true, attempt_count = 2, fallback_used = true, provider_id = $2, usage_provenance = 'estimated', tokenizer_version = 'tiktoken-rs/cl100k_base@0.7.0' where id = $1",
        )
        .bind(middle)
        .bind(provider_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            insert into route_attempt_logs (
                id, request_log_id, attempt_order, provider_id, provider_name,
                upstream_model_name, started_at, latency_ms, outcome, error_class,
                upstream_status_code, next_attempt_followed
            )
            values
                ($1, $2, 1, $3, 'primary-provider', 'upstream-primary', $4, 25, 'failed', 'provider_unavailable', 503, true),
                ($5, $2, 2, $3, 'fallback-provider', 'upstream-fallback', $6, 18, 'succeeded', null, 200, false)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(middle)
        .bind(provider_id)
        .bind(OffsetDateTime::from_unix_timestamp(1_800_000_001).unwrap())
        .bind(Uuid::now_v7())
        .bind(OffsetDateTime::from_unix_timestamp(1_800_000_002).unwrap())
        .execute(&pool)
        .await
        .unwrap();

        let page = get_json(app.clone(), "/admin/api/request-logs?limit=1&offset=1").await;
        assert_eq!(page["limit"], 1);
        assert_eq!(page["offset"], 1);
        assert_eq!(page["total"], 3);
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        assert_eq!(page["data"][0]["id"], middle.to_string());
        assert_eq!(
            page["data"][0]["virtual_key_id"],
            virtual_key_id.to_string()
        );
        assert_eq!(page["data"][0]["model_id"], model_id.to_string());
        assert_eq!(page["data"][0]["provider_id"], provider_id.to_string());
        let trace_id = page["data"][0]["trace_id"].as_str().unwrap();
        Uuid::parse_str(trace_id).unwrap();
        assert_eq!(page["data"][0]["is_streaming"], false);
        assert_eq!(page["data"][0]["attempt_count"], 2);
        assert_eq!(page["data"][0]["routing_outcome"], "primary_success");
        assert_eq!(page["data"][0]["route_attempts_complete"], true);
        assert_eq!(page["data"][0]["usage_provenance"], "estimated");
        assert!(page["data"][0].get("tokenizer_version").is_none());
        assert!(page["data"][0].get("usage_unavailable_reason").is_none());
        assert!(page["data"][0].get("route_attempts").is_none());

        let trace_log = get_json(
            app.clone(),
            &format!("/admin/api/request-logs/by-trace/{trace_id}"),
        )
        .await;
        assert_eq!(trace_log["id"], middle.to_string());
        assert_eq!(trace_log["trace_id"], trace_id);
        assert_eq!(trace_log["provider_name"], "pagination-provider");
        assert_eq!(
            trace_log["tokenizer_version"],
            "tiktoken-rs/cl100k_base@0.7.0"
        );
        assert!(trace_log.get("usage_unavailable_reason").is_none());
        assert_eq!(trace_log["route_attempts"].as_array().unwrap().len(), 2);
        assert_eq!(trace_log["route_attempts"][0]["attempt_order"], 1);
        assert_eq!(trace_log["route_attempts"][0]["outcome"], "failed");
        assert_eq!(
            trace_log["route_attempts"][0]["error_class"],
            "provider_unavailable"
        );
        assert_eq!(
            trace_log["route_attempts"][0]["next_attempt_followed"],
            true
        );
        assert_eq!(trace_log["route_attempts"][1]["attempt_order"], 2);
        assert_eq!(
            trace_log["route_attempts"][1]["provider_name"],
            "fallback-provider"
        );
        assert_eq!(trace_log["route_attempts"][1]["outcome"], "succeeded");
        assert_eq!(
            get_status(
                app.clone(),
                &format!("/admin/api/request-logs/by-trace/{}", Uuid::now_v7())
            )
            .await,
            StatusCode::NOT_FOUND
        );

        let empty_page = get_json(app, "/admin/api/request-logs?limit=50&offset=99").await;
        assert_eq!(empty_page["total"], 3);
        assert!(empty_page["data"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn request_logs_support_admin_filters() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed request log filter test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool.clone());
        let provider_id = insert_provider(&pool, "filter-provider").await;
        let other_provider_id = insert_provider(&pool, "other-filter-provider").await;
        let model_id = insert_model(&pool, "filter-model").await;
        let other_model_id = insert_model(&pool, "other-filter-model").await;
        let virtual_key_id = insert_virtual_key(&pool, "filter-key").await;
        let other_virtual_key_id = insert_virtual_key(&pool, "other-filter-key").await;
        let matching = Uuid::now_v7();

        insert_request_log(
            &pool,
            TestRequestLog {
                id: matching,
                virtual_key_id,
                model_id,
                model_name: Some("filter-model"),
                provider_id,
                status_code: 429,
                error_code: Some("budget_exhausted"),
                created_at: OffsetDateTime::from_unix_timestamp(1_800_000_010).unwrap(),
            },
        )
        .await;
        sqlx::query(
            "update request_logs set stream_outcome = 'interrupted', stream_interruption_class = 'caller_disconnected' where id = $1",
        )
        .bind(matching)
        .execute(&pool)
        .await
        .unwrap();
        insert_request_log(
            &pool,
            TestRequestLog {
                id: Uuid::now_v7(),
                virtual_key_id: other_virtual_key_id,
                model_id: other_model_id,
                model_name: Some("other-filter-model"),
                provider_id: other_provider_id,
                status_code: 200,
                error_code: None,
                created_at: OffsetDateTime::from_unix_timestamp(1_800_000_020).unwrap(),
            },
        )
        .await;

        let page = get_json(
            app.clone(),
            &format!(
                "/admin/api/request-logs?created_from=2027-01-15T08:00:00Z&created_to=2027-01-15T08:00:20Z&virtual_key_id={virtual_key_id}&provider_id={provider_id}&model_id={model_id}&model_name=filter-model&status_code=429&status_min=400&status_max=499&error_code=budget_exhausted&has_error=true&stream_outcome=interrupted&stream_interruption_class=caller_disconnected"
            ),
        )
        .await;

        assert_eq!(page["total"], 1);
        assert_eq!(page["data"][0]["id"], matching.to_string());
        assert_eq!(page["data"][0]["stream_outcome"], "interrupted");
        assert_eq!(
            page["data"][0]["stream_interruption_class"],
            "caller_disconnected"
        );
        assert!(page["data"][0].get("plaintext_key").is_none());
        assert!(page["data"][0].get("key_hash").is_none());
        assert!(page["data"][0].get("api_key_env_var").is_none());

        let success_page = get_json(app, "/admin/api/request-logs?has_error=false").await;
        assert_eq!(success_page["total"], 1);
        assert_eq!(success_page["data"][0]["status_code"], 200);
    }

    #[tokio::test]
    async fn request_logs_reject_invalid_query_parameters() {
        let Some(pool) = integration_pool().await else {
            eprintln!(
                "skipping postgres-backed request log validation test; set REVUE_HUB_TEST_DATABASE_URL"
            );
            return;
        };
        let app = router("test-admin-token".to_owned(), pool);

        assert_eq!(
            get_status(app.clone(), "/admin/api/request-logs?limit=201").await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_status(app.clone(), "/admin/api/request-logs?offset=-1").await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_status(
                app.clone(),
                "/admin/api/request-logs?created_from=2026-08-08T10:00:00"
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_status(
                app.clone(),
                "/admin/api/request-logs?virtual_key_id=not-a-uuid"
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_status(
                app.clone(),
                "/admin/api/request-logs?stream_outcome=unknown"
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_status(
                app,
                "/admin/api/request-logs?stream_interruption_class=network"
            )
            .await,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn request_log_filters_parse_stream_terminal_fields() {
        let filters = RequestLogFilters::try_from(RequestLogQuery {
            limit: None,
            offset: None,
            created_from: None,
            created_to: None,
            virtual_key_id: None,
            provider_id: None,
            model_id: None,
            model_name: None,
            status_code: None,
            status_min: None,
            status_max: None,
            error_code: None,
            has_error: None,
            stream_outcome: Some("interrupted".to_owned()),
            stream_interruption_class: Some("caller_disconnected".to_owned()),
        })
        .unwrap();

        assert_eq!(filters.stream_outcome.as_deref(), Some("interrupted"));
        assert_eq!(
            filters.stream_interruption_class.as_deref(),
            Some("caller_disconnected")
        );
    }

    #[tokio::test]
    async fn request_logs_authenticate_before_validating_query_parameters() {
        assert_eq!(
            get_status(test_router(), "/admin/api/request-logs?limit=201").await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn request_log_trace_lookup_authenticates_before_validating_uuid() {
        assert_eq!(
            get_status(test_router(), "/admin/api/request-logs/by-trace/not-a-uuid").await,
            StatusCode::UNAUTHORIZED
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
        sqlx::query("truncate admin_sessions, request_logs, virtual_key_model_access, virtual_keys, model_deployments, models, providers cascade")
            .execute(&pool)
            .await
            .ok()?;

        Some(pool)
    }

    async fn sign_in(app: Router) -> (String, String) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"admin_token":"test-admin-token"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::CREATED);
        let cookie = session_cookie(&response);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        (cookie, body["csrf_token"].as_str().unwrap().to_owned())
    }

    fn session_cookie(response: &axum::response::Response) -> String {
        response
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn cookie_pair(cookie: &str) -> &str {
        cookie.split(';').next().unwrap()
    }

    async fn insert_provider(pool: &PgPool, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "insert into providers (id, name, base_url, api_key_env_var) values ($1, $2, 'https://example.test/v1', 'TEST_PROVIDER_KEY')",
        )
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    async fn insert_model(pool: &PgPool, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("insert into models (id, name) values ($1, $2)")
            .bind(id)
            .bind(name)
            .execute(pool)
            .await
            .unwrap();
        id
    }

    async fn insert_virtual_key(pool: &PgPool, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "insert into virtual_keys (id, name, key_hash, key_prefix, key_kind) values ($1, $2, $3, $4, 'test')",
        )
        .bind(id)
        .bind(name)
        .bind(format!("{name}-hash"))
        .bind(format!("{name}-prefix"))
        .execute(pool)
        .await
        .unwrap();
        id
    }

    struct TestRequestLog {
        id: Uuid,
        virtual_key_id: Uuid,
        model_id: Uuid,
        model_name: Option<&'static str>,
        provider_id: Uuid,
        status_code: i32,
        error_code: Option<&'static str>,
        created_at: OffsetDateTime,
    }

    async fn insert_request_log(pool: &PgPool, log: TestRequestLog) {
        sqlx::query(
            r#"
            insert into request_logs (
                id, virtual_key_id, model_id, model_name, provider_id,
                status_code, latency_ms, error_code, created_at
            )
            values ($1, $2, $3, $4, $5, $6, 10, $7, $8)
            "#,
        )
        .bind(log.id)
        .bind(log.virtual_key_id)
        .bind(log.model_id)
        .bind(log.model_name)
        .bind(log.provider_id)
        .bind(log.status_code)
        .bind(log.error_code)
        .bind(log.created_at)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn post_json(app: Router, uri: &str, body: &str) -> Value {
        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::CREATED);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn post_json_ok(app: Router, uri: &str, body: &str) -> Value {
        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("cookie", cookie_pair(&cookie))
                    .header("x-csrf-token", csrf_token)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn models_upstream(status: StatusCode) -> String {
        let app = Router::new().route(
            "/models",
            get(move |headers: HeaderMap| async move {
                assert_eq!(
                    headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok()),
                    Some("Bearer test-provider-secret")
                );
                (
                    status,
                    Json(serde_json::json!({
                        "object": "list",
                        "data": []
                    })),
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

    async fn post_status(app: Router, uri: &str, body: &str) -> StatusCode {
        let (cookie, csrf_token) = sign_in(app.clone()).await;
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("cookie", cookie_pair(&cookie))
                .header("x-csrf-token", csrf_token)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
    }

    async fn get_json(app: Router, uri: &str) -> Value {
        let (cookie, _csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("cookie", cookie_pair(&cookie))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn get_status(app: Router, uri: &str) -> StatusCode {
        app.oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", "Bearer test-admin-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
    }

    async fn get_text(app: Router, uri: &str) -> String {
        let (cookie, _csrf_token) = sign_in(app.clone()).await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("cookie", cookie_pair(&cookie))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }
}

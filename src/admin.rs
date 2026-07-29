use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Clone)]
struct AdminState {
    token: String,
    pool: PgPool,
    limiter: Arc<Mutex<AdminRateLimiter>>,
}

pub fn router(token: String, pool: PgPool) -> Router {
    let state = AdminState {
        token,
        pool,
        limiter: Arc::new(Mutex::new(AdminRateLimiter::new(60))),
    };

    Router::new()
        .route("/admin", get(console))
        .route("/admin/api/session", get(session))
        .route("/admin/api/request-logs", get(list_request_logs))
        .route("/admin/api/dashboard", get(dashboard))
        .route("/admin/api/metrics", get(metrics))
        .route(
            "/admin/api/providers",
            get(list_providers).post(create_provider),
        )
        .route("/admin/api/providers/{id}", patch(update_provider))
        .route("/admin/api/providers/{id}/disable", post(disable_provider))
        .route("/admin/api/models", get(list_models).post(create_model))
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
        .with_state(state)
}

async fn console(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Html<&'static str>, AdminError> {
    authorize(&state, &headers)?;
    Ok(Html(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Revue Hub Admin</title></head>
<body>
  <main>
    <h1>Revue Hub Admin</h1>
    <input id="token" type="password" autocomplete="off" aria-label="Admin token">
    <button id="connect" type="button">Connect</button>
    <output id="status"></output>
    <pre id="dashboard"></pre>
    <pre id="logs"></pre>
  </main>
  <script>
    let adminToken = "";
    document.getElementById("connect").addEventListener("click", async () => {
      adminToken = document.getElementById("token").value;
      const response = await fetch("/admin/api/session", {
        headers: { "Authorization": `Bearer ${adminToken}` }
      });
      document.getElementById("status").textContent = response.ok ? "Connected" : "Rejected";
      if (response.ok) {
        const headers = { "Authorization": `Bearer ${adminToken}` };
        const dashboard = await fetch("/admin/api/dashboard", { headers });
        const logs = await fetch("/admin/api/request-logs", { headers });
        document.getElementById("dashboard").textContent = JSON.stringify(await dashboard.json(), null, 2);
        document.getElementById("logs").textContent = JSON.stringify(await logs.json(), null, 2);
      }
    });
  </script>
</body>
</html>"#,
    ))
}

async fn session(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<AdminStatusResponse>, AdminError> {
    authorize(&state, &headers)?;
    Ok(Json(AdminStatusResponse { status: "ok" }))
}

async fn list_request_logs(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<RequestLog>>, AdminError> {
    authorize(&state, &headers)?;

    let rows = sqlx::query_as(
        r#"
        select
            l.id, l.model_name, p.name as provider_name, l.status_code, l.latency_ms,
            l.fallback_used, l.error_code, l.error_message,
            l.prompt_tokens, l.completion_tokens, l.total_tokens, l.created_at
        from request_logs l
        left join providers p on p.id = l.provider_id
        order by l.created_at desc
        limit 100
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

async fn dashboard(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Dashboard>, AdminError> {
    authorize(&state, &headers)?;
    Ok(Json(fetch_dashboard(&state.pool).await?))
}

async fn metrics(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<(StatusCode, [(&'static str, &'static str); 1], String), AdminError> {
    authorize(&state, &headers)?;
    let dashboard = fetch_dashboard(&state.pool).await?;

    Ok((
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4")],
        format!(
            "revue_hub_requests_total {}\nrevue_hub_latency_ms_avg {}\nrevue_hub_errors_total {}\nrevue_hub_error_rate {}\nrevue_hub_fallbacks_total {}\nrevue_hub_prompt_tokens_total {}\nrevue_hub_completion_tokens_total {}\nrevue_hub_tokens_total {}\n",
            dashboard.request_count,
            dashboard.avg_latency_ms,
            dashboard.error_count,
            dashboard.error_rate,
            dashboard.fallback_count,
            dashboard.prompt_tokens,
            dashboard.completion_tokens,
            dashboard.total_tokens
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
    authorize(&state, &headers)?;

    let rows = sqlx::query_as(
        r#"
        select id, name, base_url, api_key_env_var, disabled, created_at, updated_at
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
    authorize(&state, &headers)?;
    let request: CreateProviderRequest = parse_json(&body)?;
    validate_name(&request.name)?;
    validate_base_url(&request.base_url)?;
    validate_env_var(&request.api_key_env_var)?;

    let row = sqlx::query_as(
        r#"
        insert into providers (id, name, base_url, api_key_env_var)
        values ($1, $2, $3, $4)
        returning id, name, base_url, api_key_env_var, disabled, created_at, updated_at
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(request.name.trim())
    .bind(request.base_url.trim())
    .bind(request.api_key_env_var.trim())
    .fetch_one(&state.pool)
    .await?;

    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_provider(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Provider>, AdminError> {
    authorize(&state, &headers)?;
    let request: UpdateProviderRequest = parse_json(&body)?;
    if let Some(name) = &request.name {
        validate_name(name)?;
    }
    if let Some(base_url) = &request.base_url {
        validate_base_url(base_url)?;
    }
    if let Some(api_key_env_var) = &request.api_key_env_var {
        validate_env_var(api_key_env_var)?;
    }

    let row = sqlx::query_as(
        r#"
        update providers
        set name = coalesce($2, name),
            base_url = coalesce($3, base_url),
            api_key_env_var = coalesce($4, api_key_env_var),
            updated_at = now()
        where id = $1
        returning id, name, base_url, api_key_env_var, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(request.name.map(|value| value.trim().to_owned()))
    .bind(request.base_url.map(|value| value.trim().to_owned()))
    .bind(request.api_key_env_var.map(|value| value.trim().to_owned()))
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    Ok(Json(row))
}

async fn disable_provider(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Provider>, AdminError> {
    authorize(&state, &headers)?;

    let row = sqlx::query_as(
        r#"
        update providers
        set disabled = true, updated_at = now()
        where id = $1
        returning id, name, base_url, api_key_env_var, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    Ok(Json(row))
}

async fn list_models(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Model>>, AdminError> {
    authorize(&state, &headers)?;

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

async fn create_model(
    State(state): State<AdminState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Model>), AdminError> {
    authorize(&state, &headers)?;
    let request: CreateModelRequest = parse_json(&body)?;
    validate_name(&request.name)?;

    let row = sqlx::query_as(
        r#"
        insert into models (id, name)
        values ($1, $2)
        returning id, name, disabled, created_at, updated_at
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(request.name.trim())
    .fetch_one(&state.pool)
    .await?;

    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_model(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Model>, AdminError> {
    authorize(&state, &headers)?;
    let request: UpdateModelRequest = parse_json(&body)?;
    validate_name(&request.name)?;

    let row = sqlx::query_as(
        r#"
        update models
        set name = $2, updated_at = now()
        where id = $1
        returning id, name, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(request.name.trim())
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    Ok(Json(row))
}

async fn disable_model(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Model>, AdminError> {
    authorize(&state, &headers)?;

    let row = sqlx::query_as(
        r#"
        update models
        set disabled = true, updated_at = now()
        where id = $1
        returning id, name, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    Ok(Json(row))
}

async fn list_deployments(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ModelDeployment>>, AdminError> {
    authorize(&state, &headers)?;

    let rows = sqlx::query_as(
        r#"
        select id, model_id, provider_id, upstream_model_name, priority, disabled, created_at, updated_at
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
    authorize(&state, &headers)?;
    let request: CreateDeploymentRequest = parse_json(&body)?;
    validate_non_empty(&request.upstream_model_name)?;
    validate_priority(request.priority)?;

    let row = sqlx::query_as(
        r#"
        insert into model_deployments (id, model_id, provider_id, upstream_model_name, priority)
        values ($1, $2, $3, $4, $5)
        returning id, model_id, provider_id, upstream_model_name, priority, disabled, created_at, updated_at
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(request.model_id)
    .bind(request.provider_id)
    .bind(request.upstream_model_name.trim())
    .bind(request.priority)
    .fetch_one(&state.pool)
    .await?;

    Ok((StatusCode::CREATED, Json(row)))
}

async fn update_deployment(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ModelDeployment>, AdminError> {
    authorize(&state, &headers)?;
    let request: UpdateDeploymentRequest = parse_json(&body)?;
    if let Some(upstream_model_name) = &request.upstream_model_name {
        validate_non_empty(upstream_model_name)?;
    }
    if let Some(priority) = request.priority {
        validate_priority(priority)?;
    }

    let row = sqlx::query_as(
        r#"
        update model_deployments
        set model_id = coalesce($2, model_id),
            provider_id = coalesce($3, provider_id),
            upstream_model_name = coalesce($4, upstream_model_name),
            priority = coalesce($5, priority),
            updated_at = now()
        where id = $1
        returning id, model_id, provider_id, upstream_model_name, priority, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(request.model_id)
    .bind(request.provider_id)
    .bind(request.upstream_model_name.map(|value| value.trim().to_owned()))
    .bind(request.priority)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    Ok(Json(row))
}

async fn disable_deployment(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<ModelDeployment>, AdminError> {
    authorize(&state, &headers)?;

    let row = sqlx::query_as(
        r#"
        update model_deployments
        set disabled = true, updated_at = now()
        where id = $1
        returning id, model_id, provider_id, upstream_model_name, priority, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    Ok(Json(row))
}

async fn list_virtual_keys(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Json<Vec<VirtualKey>>, AdminError> {
    authorize(&state, &headers)?;

    let rows = sqlx::query_as(
        r#"
        select
            vk.id, vk.name, vk.key_prefix, vk.key_kind, vk.budget_tokens, vk.revoked_at,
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
    authorize(&state, &headers)?;
    let request: CreateVirtualKeyRequest = parse_json(&body)?;
    validate_name(&request.name)?;
    validate_key_kind(&request.key_kind)?;
    validate_optional_non_negative(request.budget_tokens)?;

    let secret = new_virtual_key(&request.key_kind);
    let id = Uuid::now_v7();
    let mut tx = state.pool.begin().await?;

    sqlx::query(
        r#"
        insert into virtual_keys (id, name, key_hash, key_prefix, key_kind, budget_tokens)
        values ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(id)
    .bind(request.name.trim())
    .bind(&secret.hash)
    .bind(&secret.display_prefix)
    .bind(request.key_kind.trim())
    .bind(request.budget_tokens)
    .execute(&mut *tx)
    .await?;

    insert_model_access(&mut tx, id, &request.model_ids).await?;
    tx.commit().await?;
    let key = fetch_virtual_key(&state.pool, id).await?;

    Ok((
        StatusCode::CREATED,
        Json(VirtualKeySecretResponse {
            key,
            plaintext_key: secret.plaintext,
            allowed_model_ids: request.model_ids,
        }),
    ))
}

async fn revoke_virtual_key(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<VirtualKey>, AdminError> {
    authorize(&state, &headers)?;

    sqlx::query_as::<_, (Uuid,)>(
        r#"
        update virtual_keys
        set revoked_at = coalesce(revoked_at, now()), updated_at = now()
        where id = $1
        returning id
        "#,
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    let row = fetch_virtual_key(&state.pool, id).await?;
    Ok(Json(row))
}

async fn regenerate_virtual_key(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<VirtualKeySecretResponse>, AdminError> {
    authorize(&state, &headers)?;

    let current: (String,) = sqlx::query_as(
        r#"
        select key_kind
        from virtual_keys
        where id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    let secret = new_virtual_key(&current.0);
    sqlx::query(
        r#"
        update virtual_keys
        set key_hash = $2, key_prefix = $3, updated_at = now()
        where id = $1
        "#,
    )
    .bind(id)
    .bind(&secret.hash)
    .bind(&secret.display_prefix)
    .execute(&state.pool)
    .await?;
    let key = fetch_virtual_key(&state.pool, id).await?;

    Ok(Json(VirtualKeySecretResponse {
        key,
        plaintext_key: secret.plaintext,
        allowed_model_ids: allowed_model_ids(&state.pool, id).await?,
    }))
}

async fn configure_virtual_key_model_access(
    State(state): State<AdminState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<VirtualKeyAccessResponse>, AdminError> {
    authorize(&state, &headers)?;
    let request: ModelAccessRequest = parse_json(&body)?;
    let key = fetch_virtual_key(&state.pool, id).await?;

    let mut tx = state.pool.begin().await?;
    sqlx::query("delete from virtual_key_model_access where virtual_key_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    insert_model_access(&mut tx, id, &request.model_ids).await?;
    tx.commit().await?;

    Ok(Json(VirtualKeyAccessResponse {
        key,
        allowed_model_ids: request.model_ids,
    }))
}

fn authorize(state: &AdminState, headers: &HeaderMap) -> Result<(), AdminError> {
    require_rate_limit(state)?;
    require_token(headers, &state.token)
}

fn require_token(headers: &HeaderMap, expected: &str) -> Result<(), AdminError> {
    let Some(actual) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return Err(AdminError::Unauthorized);
    };

    if constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err(AdminError::Unauthorized)
    }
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

fn validate_name(value: &str) -> Result<(), AdminError> {
    let value = value.trim();
    if value.is_empty() || value.len() > 128 {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

fn validate_non_empty(value: &str) -> Result<(), AdminError> {
    if value.trim().is_empty() || value.len() > 256 {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

fn validate_base_url(value: &str) -> Result<(), AdminError> {
    validate_non_empty(value)?;
    let url = reqwest::Url::parse(value.trim()).map_err(|_| AdminError::InvalidInput)?;
    match url.scheme() {
        "http" | "https" => Ok(()),
        _ => Err(AdminError::InvalidInput),
    }
}

fn validate_priority(value: i32) -> Result<(), AdminError> {
    if value < 0 {
        return Err(AdminError::InvalidInput);
    }
    Ok(())
}

fn validate_key_kind(value: &str) -> Result<(), AdminError> {
    match value.trim() {
        "live" | "test" => Ok(()),
        _ => Err(AdminError::InvalidInput),
    }
}

fn validate_optional_non_negative(value: Option<i32>) -> Result<(), AdminError> {
    if value.is_some_and(|value| value < 0) {
        Err(AdminError::InvalidInput)
    } else {
        Ok(())
    }
}

fn validate_env_var(value: &str) -> Result<(), AdminError> {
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

async fn fetch_virtual_key(pool: &PgPool, id: Uuid) -> Result<VirtualKey, AdminError> {
    sqlx::query_as(
        r#"
        select
            vk.id, vk.name, vk.key_prefix, vk.key_kind, vk.budget_tokens, vk.revoked_at,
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

async fn allowed_model_ids(pool: &PgPool, id: Uuid) -> Result<Vec<Uuid>, AdminError> {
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

async fn insert_model_access(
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

struct GeneratedVirtualKey {
    plaintext: String,
    hash: String,
    display_prefix: String,
}

fn new_virtual_key(kind: &str) -> GeneratedVirtualKey {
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
enum AdminError {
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

#[derive(Serialize)]
struct AdminStatusResponse {
    status: &'static str,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Provider {
    id: Uuid,
    name: String,
    base_url: String,
    api_key_env_var: String,
    disabled: bool,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Model {
    id: Uuid,
    name: String,
    disabled: bool,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct ModelDeployment {
    id: Uuid,
    model_id: Uuid,
    provider_id: Uuid,
    upstream_model_name: String,
    priority: i32,
    disabled: bool,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct VirtualKey {
    id: Uuid,
    name: String,
    key_prefix: String,
    key_kind: String,
    budget_tokens: Option<i32>,
    revoked_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    used_tokens: i64,
    remaining_tokens: Option<i64>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct RequestLog {
    id: Uuid,
    model_name: Option<String>,
    provider_name: Option<String>,
    status_code: i32,
    latency_ms: i32,
    fallback_used: bool,
    error_code: Option<String>,
    error_message: Option<String>,
    prompt_tokens: Option<i32>,
    completion_tokens: Option<i32>,
    total_tokens: Option<i32>,
    created_at: OffsetDateTime,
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
struct CreateProviderRequest {
    name: String,
    base_url: String,
    api_key_env_var: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateProviderRequest {
    name: Option<String>,
    base_url: Option<String>,
    api_key_env_var: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateModelRequest {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateModelRequest {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDeploymentRequest {
    model_id: Uuid,
    provider_id: Uuid,
    upstream_model_name: String,
    priority: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateDeploymentRequest {
    model_id: Option<Uuid>,
    provider_id: Option<Uuid>,
    upstream_model_name: Option<String>,
    priority: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateVirtualKeyRequest {
    name: String,
    key_kind: String,
    budget_tokens: Option<i32>,
    #[serde(default)]
    model_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelAccessRequest {
    model_ids: Vec<Uuid>,
}

#[derive(Serialize)]
struct VirtualKeySecretResponse {
    #[serde(flatten)]
    key: VirtualKey,
    plaintext_key: String,
    allowed_model_ids: Vec<Uuid>,
}

#[derive(Serialize)]
struct VirtualKeyAccessResponse {
    #[serde(flatten)]
    key: VirtualKey,
    allowed_model_ids: Vec<Uuid>,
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
    };
    use serde_json::Value;
    use sqlx::postgres::PgPoolOptions;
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
        let response = test_router()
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

    #[tokio::test]
    async fn admin_api_rejects_invalid_token() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .header("authorization", "Bearer wrong-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn admin_api_accepts_valid_token() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .header("authorization", "Bearer test-admin-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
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
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers")
                    .header("authorization", "Bearer test-admin-token")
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
                        .header("authorization", "Bearer test-admin-token")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK);
        }

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/admin/api/session")
                    .header("authorization", "Bearer test-admin-token")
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
                        .uri("/admin/api/session")
                        .header("authorization", "Bearer wrong-token")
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
                    .header("authorization", "Bearer wrong-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn admin_console_requires_token_and_does_not_persist_token() {
        let unauthorized = test_router()
            .oneshot(
                Request::builder()
                    .uri("/admin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let response = test_router()
            .oneshot(
                Request::builder()
                    .uri("/admin")
                    .header("authorization", "Bearer test-admin-token")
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

        assert!(!html.contains("localStorage"));
        assert!(!html.contains("sessionStorage"));
    }

    #[tokio::test]
    async fn admin_api_rejects_non_http_provider_urls() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/api/providers")
                    .header("authorization", "Bearer test-admin-token")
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
                r#"{{"model_id":"{}","provider_id":"{}","upstream_model_name":"gpt-4o-mini","priority":10}}"#,
                model["id"].as_str().unwrap(),
                provider["id"].as_str().unwrap()
            ),
        )
        .await;
        assert_eq!(deployment["priority"], 10);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/admin/api/model-deployments/{}/disable",
                        deployment["id"].as_str().unwrap()
                    ))
                    .header("authorization", "Bearer test-admin-token")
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
                r#"{{"name":"orders-service","key_kind":"test","budget_tokens":100,"model_ids":["{}"]}}"#,
                model["id"].as_str().unwrap()
            ),
        )
        .await;
        let plaintext = created["plaintext_key"].as_str().unwrap();
        assert!(plaintext.starts_with("rh_test_"));
        assert!(created.get("key_hash").is_none());
        assert_eq!(created["budget_tokens"], 100);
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
        assert_eq!(logs[0]["model_name"], "metrics-model");
        assert_eq!(logs[0]["provider_name"], "metrics-provider");
        assert_eq!(logs[0]["fallback_used"], true);
        assert!(logs[0].get("api_key_env_var").is_none());
        assert!(logs[0].get("plaintext_key").is_none());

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

    async fn post_json(app: Router, uri: &str, body: &str) -> Value {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("authorization", "Bearer test-admin-token")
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
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("authorization", "Bearer test-admin-token")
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

    async fn get_json(app: Router, uri: &str) -> Value {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", "Bearer test-admin-token")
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

    async fn get_text(app: Router, uri: &str) -> String {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", "Bearer test-admin-token")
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

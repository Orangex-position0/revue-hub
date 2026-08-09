use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use time::{Duration as TimeDuration, OffsetDateTime};
use uuid::Uuid;

const ADMIN_SESSION_COOKIE: &str = "revue_hub_admin_session";
const ADMIN_CSRF_HEADER: &str = "x-csrf-token";
const ADMIN_SESSION_TTL: TimeDuration = TimeDuration::hours(12);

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
        .route(
            "/admin/api/session",
            get(session_status).post(sign_in).delete(sign_out),
        )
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

async fn console() -> Html<&'static str> {
    Html(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Revue Hub Admin</title></head>
<body>
  <main>
    <h1>Revue Hub Admin</h1>
    <input id="token" type="password" autocomplete="off" aria-label="Admin token">
    <button id="connect" type="button">Connect</button>
    <output id="status"></output>
    <section>
      <h2>Providers</h2>
      <input id="provider-name" placeholder="name">
      <input id="provider-url" placeholder="https://provider.example/v1">
      <input id="provider-env" placeholder="PROVIDER_API_KEY">
      <button id="create-provider" type="button">Create Provider</button>
      <pre id="providers"></pre>
    </section>
    <section>
      <h2>Models</h2>
      <input id="model-name" placeholder="gpt-4o-mini">
      <button id="create-model" type="button">Create Model</button>
      <pre id="models"></pre>
    </section>
    <section>
      <h2>Model Deployments</h2>
      <input id="deployment-model" placeholder="model id">
      <input id="deployment-provider" placeholder="provider id">
      <input id="deployment-upstream" placeholder="upstream model">
      <input id="deployment-priority" type="number" value="10">
      <button id="create-deployment" type="button">Create Deployment</button>
      <pre id="deployments"></pre>
    </section>
    <section>
      <h2>Virtual Keys</h2>
      <input id="key-name" placeholder="orders-service">
      <select id="key-kind"><option value="test">test</option><option value="live">live</option></select>
      <input id="key-budget" type="number" placeholder="budget tokens">
      <input id="key-rpm" type="number" value="60">
      <input id="key-models" placeholder="model ids, comma separated">
      <button id="create-key" type="button">Create Key</button>
      <pre id="keys"></pre>
    </section>
    <pre id="dashboard"></pre>
    <pre id="logs"></pre>
    <button id="sign-out" type="button">Sign out</button>
  </main>
  <script>
    let csrfToken = "";
    const readHeaders = () => ({});
    const writeHeaders = () => ({ "Content-Type": "application/json", "X-CSRF-Token": csrfToken });
    const get = async (url, target) => {
      const response = await fetch(url, { headers: readHeaders() });
      document.getElementById(target).textContent = JSON.stringify(await response.json(), null, 2);
    };
    const refresh = async () => {
      await get("/admin/api/providers", "providers");
      await get("/admin/api/models", "models");
      await get("/admin/api/model-deployments", "deployments");
      await get("/admin/api/virtual-keys", "keys");
      await get("/admin/api/dashboard", "dashboard");
      await get("/admin/api/request-logs", "logs");
    };
    document.getElementById("connect").addEventListener("click", async () => {
      const response = await fetch("/admin/api/session", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ admin_token: document.getElementById("token").value })
      });
      if (response.ok) csrfToken = (await response.json()).csrf_token;
      document.getElementById("status").textContent = response.ok ? "Connected" : "Rejected";
      if (response.ok) await refresh();
    });
    document.getElementById("create-provider").addEventListener("click", async () => {
      await fetch("/admin/api/providers", { method: "POST", headers: writeHeaders(), body: JSON.stringify({
        name: document.getElementById("provider-name").value,
        base_url: document.getElementById("provider-url").value,
        api_key_env_var: document.getElementById("provider-env").value
      })});
      await refresh();
    });
    document.getElementById("create-model").addEventListener("click", async () => {
      await fetch("/admin/api/models", { method: "POST", headers: writeHeaders(), body: JSON.stringify({
        name: document.getElementById("model-name").value
      })});
      await refresh();
    });
    document.getElementById("create-deployment").addEventListener("click", async () => {
      await fetch("/admin/api/model-deployments", { method: "POST", headers: writeHeaders(), body: JSON.stringify({
        model_id: document.getElementById("deployment-model").value,
        provider_id: document.getElementById("deployment-provider").value,
        upstream_model_name: document.getElementById("deployment-upstream").value,
        priority: Number(document.getElementById("deployment-priority").value)
      })});
      await refresh();
    });
    document.getElementById("create-key").addEventListener("click", async () => {
      const budget = document.getElementById("key-budget").value;
      await fetch("/admin/api/virtual-keys", { method: "POST", headers: writeHeaders(), body: JSON.stringify({
        name: document.getElementById("key-name").value,
        key_kind: document.getElementById("key-kind").value,
        budget_tokens: budget ? Number(budget) : null,
        rpm_limit: Number(document.getElementById("key-rpm").value),
        model_ids: document.getElementById("key-models").value.split(",").map(v => v.trim()).filter(Boolean)
      })});
      await refresh();
    });
    document.getElementById("sign-out").addEventListener("click", async () => {
      await fetch("/admin/api/session", { method: "DELETE", headers: { "X-CSRF-Token": csrfToken } });
      csrfToken = "";
      document.getElementById("status").textContent = "Signed out";
    });
  </script>
</body>
</html>"#,
    )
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
    Ok(Json(AdminSessionResponse {
        status: "ok",
        csrf_token: None,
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
    headers: HeaderMap,
) -> Result<Json<Vec<RequestLog>>, AdminError> {
    authorize_read(&state, &headers).await?;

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
    authorize_read(&state, &headers).await?;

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
            vk.id, vk.name, vk.key_prefix, vk.key_kind, vk.budget_tokens, vk.rpm_limit, vk.revoked_at,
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
            vk.id, vk.name, vk.key_prefix, vk.key_kind, vk.budget_tokens, vk.rpm_limit, vk.revoked_at,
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

#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct ModelDeployment {
    id: Uuid,
    model_id: Uuid,
    provider_id: Uuid,
    upstream_model_name: String,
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
    #[serde(with = "time::serde::rfc3339")]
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
    pub(crate) priority: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateDeploymentRequest {
    pub(crate) model_id: Option<Uuid>,
    pub(crate) provider_id: Option<Uuid>,
    pub(crate) upstream_model_name: Option<String>,
    pub(crate) priority: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateVirtualKeyRequest {
    pub(crate) name: String,
    pub(crate) key_kind: String,
    pub(crate) budget_tokens: Option<i32>,
    pub(crate) rpm_limit: Option<i32>,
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
    async fn admin_console_loads_without_persisting_token() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .uri("/admin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();

        assert!(!html.contains("localStorage"));
        assert!(!html.contains("sessionStorage"));
        assert!(!html.contains("Authorization"));
        assert!(!html.contains("adminToken"));
        assert!(html.contains("/admin/api/providers"));
        assert!(html.contains("/admin/api/models"));
        assert!(html.contains("/admin/api/model-deployments"));
        assert!(html.contains("/admin/api/virtual-keys"));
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
                r#"{{"model_id":"{}","provider_id":"{}","upstream_model_name":"gpt-4o-mini","priority":10}}"#,
                model["id"].as_str().unwrap(),
                provider["id"].as_str().unwrap()
            ),
        )
        .await;
        assert_eq!(deployment["priority"], 10);

        let (cookie, csrf_token) = sign_in(app.clone()).await;
        let response = app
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
                r#"{{"name":"orders-service","key_kind":"test","budget_tokens":100,"rpm_limit":2,"model_ids":["{}"]}}"#,
                model["id"].as_str().unwrap()
            ),
        )
        .await;
        let plaintext = created["plaintext_key"].as_str().unwrap();
        assert!(plaintext.starts_with("rh_test_"));
        assert!(created.get("key_hash").is_none());
        assert_eq!(created["budget_tokens"], 100);
        assert_eq!(created["rpm_limit"], 2);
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

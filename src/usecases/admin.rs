use std::time::Instant;

use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::admin::{
    AdminError, CreateDeploymentRequest, CreateModelRequest, CreateProviderRequest,
    CreateVirtualKeyRequest, Model, ModelAccessRequest, ModelDeployment, Provider,
    UpdateDeploymentRequest, UpdateModelRequest, UpdateProviderRequest, VirtualKey,
    VirtualKeyAccessResponse, VirtualKeySecretResponse, allowed_model_ids, fetch_virtual_key,
    insert_model_access, new_virtual_key, validate_base_url, validate_env_var, validate_key_kind,
    validate_name, validate_non_empty, validate_optional_non_negative, validate_positive,
    validate_priority, validate_tokenizer_key,
};

pub(crate) async fn create_provider(
    pool: &PgPool,
    request: CreateProviderRequest,
) -> Result<Provider, AdminError> {
    validate_name(&request.name)?;
    validate_base_url(&request.base_url)?;
    validate_env_var(&request.api_key_env_var)?;

    sqlx::query_as(
        r#"
        insert into providers (id, name, base_url, api_key_env_var)
        values ($1, $2, $3, $4)
        returning id, name, base_url, api_key_env_var, disabled,
            last_test_status, last_test_message, last_test_latency_ms, last_tested_at,
            created_at, updated_at
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(request.name.trim())
    .bind(request.base_url.trim())
    .bind(request.api_key_env_var.trim())
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub(crate) async fn update_provider(
    pool: &PgPool,
    id: Uuid,
    request: UpdateProviderRequest,
) -> Result<Provider, AdminError> {
    if let Some(name) = &request.name {
        validate_name(name)?;
    }
    if let Some(base_url) = &request.base_url {
        validate_base_url(base_url)?;
    }
    if let Some(api_key_env_var) = &request.api_key_env_var {
        validate_env_var(api_key_env_var)?;
    }

    sqlx::query_as(
        r#"
        update providers
        set name = coalesce($2, name),
            base_url = coalesce($3, base_url),
            api_key_env_var = coalesce($4, api_key_env_var),
            updated_at = now()
        where id = $1
        returning id, name, base_url, api_key_env_var, disabled,
            last_test_status, last_test_message, last_test_latency_ms, last_tested_at,
            created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(request.name.map(|value| value.trim().to_owned()))
    .bind(request.base_url.map(|value| value.trim().to_owned()))
    .bind(request.api_key_env_var.map(|value| value.trim().to_owned()))
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn disable_provider(pool: &PgPool, id: Uuid) -> Result<Provider, AdminError> {
    sqlx::query_as(
        r#"
        update providers
        set disabled = true, updated_at = now()
        where id = $1
        returning id, name, base_url, api_key_env_var, disabled,
            last_test_status, last_test_message, last_test_latency_ms, last_tested_at,
            created_at, updated_at
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn test_provider_connectivity(
    pool: &PgPool,
    client: &reqwest::Client,
    id: Uuid,
    resolve_secret: impl Fn(&str) -> Option<String>,
) -> Result<Provider, AdminError> {
    let provider: ProviderConnectivityConfig = sqlx::query_as(
        r#"
        select base_url, api_key_env_var
        from providers
        where id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    let result = match resolve_secret(&provider.api_key_env_var) {
        Some(secret) if !secret.is_empty() => {
            test_provider_models(client, &provider.base_url, secret).await
        }
        _ => ProviderTestResult::local_failure(
            "missing_secret",
            "provider secret environment variable is not set",
        ),
    };

    update_provider_test_result(pool, id, result).await
}

async fn test_provider_models(
    client: &reqwest::Client,
    base_url: &str,
    secret: String,
) -> ProviderTestResult {
    let Some(url) = provider_models_url(base_url) else {
        return ProviderTestResult::local_failure("failure", "invalid provider base URL");
    };
    let started = Instant::now();
    let response = match client.get(url).bearer_auth(secret).send().await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return ProviderTestResult::remote(
                "timeout",
                "request timed out".to_owned(),
                elapsed_millis(started),
            );
        }
        Err(_) => {
            return ProviderTestResult::remote(
                "failure",
                "failed to connect to upstream".to_owned(),
                elapsed_millis(started),
            );
        }
    };
    let latency_ms = elapsed_millis(started);
    let status = response.status();
    let message = format!("upstream returned HTTP {}", status.as_u16());

    if status.is_success() {
        ProviderTestResult::remote("success", message, latency_ms)
    } else {
        ProviderTestResult::remote("failure", message, latency_ms)
    }
}

fn provider_models_url(base_url: &str) -> Option<reqwest::Url> {
    let mut url = base_url.trim_end_matches('/').to_owned();
    url.push_str("/models");
    reqwest::Url::parse(&url).ok()
}

fn elapsed_millis(started: Instant) -> i32 {
    started.elapsed().as_millis().min(i32::MAX as u128) as i32
}

async fn update_provider_test_result(
    pool: &PgPool,
    id: Uuid,
    result: ProviderTestResult,
) -> Result<Provider, AdminError> {
    sqlx::query_as(
        r#"
        update providers
        set last_test_status = $2,
            last_test_message = $3,
            last_test_latency_ms = $4,
            last_tested_at = $5,
            updated_at = now()
        where id = $1
        returning id, name, base_url, api_key_env_var, disabled,
            last_test_status, last_test_message, last_test_latency_ms, last_tested_at,
            created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(result.status)
    .bind(result.message)
    .bind(result.latency_ms)
    .bind(result.tested_at)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

#[derive(sqlx::FromRow)]
struct ProviderConnectivityConfig {
    base_url: String,
    api_key_env_var: String,
}

struct ProviderTestResult {
    status: &'static str,
    message: String,
    latency_ms: Option<i32>,
    tested_at: OffsetDateTime,
}

impl ProviderTestResult {
    fn remote(status: &'static str, message: String, latency_ms: i32) -> Self {
        Self {
            status,
            message,
            latency_ms: Some(latency_ms),
            tested_at: OffsetDateTime::now_utc(),
        }
    }

    fn local_failure(status: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            latency_ms: None,
            tested_at: OffsetDateTime::now_utc(),
        }
    }
}

pub(crate) async fn create_model(
    pool: &PgPool,
    request: CreateModelRequest,
) -> Result<Model, AdminError> {
    validate_name(&request.name)?;

    sqlx::query_as(
        r#"
        insert into models (id, name)
        values ($1, $2)
        returning id, name, disabled, created_at, updated_at
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(request.name.trim())
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub(crate) async fn update_model(
    pool: &PgPool,
    id: Uuid,
    request: UpdateModelRequest,
) -> Result<Model, AdminError> {
    validate_name(&request.name)?;

    sqlx::query_as(
        r#"
        update models
        set name = $2, updated_at = now()
        where id = $1
        returning id, name, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(request.name.trim())
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn disable_model(pool: &PgPool, id: Uuid) -> Result<Model, AdminError> {
    sqlx::query_as(
        r#"
        update models
        set disabled = true, updated_at = now()
        where id = $1
        returning id, name, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn create_deployment(
    pool: &PgPool,
    request: CreateDeploymentRequest,
) -> Result<ModelDeployment, AdminError> {
    validate_non_empty(&request.upstream_model_name)?;
    validate_tokenizer_key(request.tokenizer_key.as_deref())?;
    validate_priority(request.priority)?;

    sqlx::query_as(
        r#"
        insert into model_deployments (id, model_id, provider_id, upstream_model_name, tokenizer_key, priority)
        values ($1, $2, $3, $4, $5, $6)
        returning id, model_id, provider_id, upstream_model_name, tokenizer_key, priority, disabled, created_at, updated_at
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(request.model_id)
    .bind(request.provider_id)
    .bind(request.upstream_model_name.trim())
    .bind(request.tokenizer_key.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()))
    .bind(request.priority)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub(crate) async fn update_deployment(
    pool: &PgPool,
    id: Uuid,
    request: UpdateDeploymentRequest,
) -> Result<ModelDeployment, AdminError> {
    if let Some(upstream_model_name) = &request.upstream_model_name {
        validate_non_empty(upstream_model_name)?;
    }
    validate_tokenizer_key(request.tokenizer_key.as_deref())?;
    if let Some(priority) = request.priority {
        validate_priority(priority)?;
    }

    sqlx::query_as(
        r#"
        update model_deployments
        set model_id = coalesce($2, model_id),
            provider_id = coalesce($3, provider_id),
            upstream_model_name = coalesce($4, upstream_model_name),
            tokenizer_key = case
                when $5::text = '' then null
                else coalesce($5, tokenizer_key)
            end,
            priority = coalesce($6, priority),
            updated_at = now()
        where id = $1
        returning id, model_id, provider_id, upstream_model_name, tokenizer_key, priority, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(request.model_id)
    .bind(request.provider_id)
    .bind(request.upstream_model_name.map(|value| value.trim().to_owned()))
    .bind(request.tokenizer_key.map(|value| value.trim().to_owned()))
    .bind(request.priority)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn disable_deployment(
    pool: &PgPool,
    id: Uuid,
) -> Result<ModelDeployment, AdminError> {
    sqlx::query_as(
        r#"
        update model_deployments
        set disabled = true, updated_at = now()
        where id = $1
        returning id, model_id, provider_id, upstream_model_name, tokenizer_key, priority, disabled, created_at, updated_at
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)
}

pub(crate) async fn create_virtual_key(
    pool: &PgPool,
    request: CreateVirtualKeyRequest,
) -> Result<VirtualKeySecretResponse, AdminError> {
    validate_name(&request.name)?;
    validate_key_kind(&request.key_kind)?;
    validate_optional_non_negative(request.budget_tokens)?;
    validate_positive(request.rpm_limit.unwrap_or(60))?;
    if let Some(tpm_limit) = request.tpm_limit {
        validate_positive(tpm_limit)?;
    }

    let secret = new_virtual_key(&request.key_kind);
    let id = Uuid::now_v7();
    let mut tx = pool.begin().await?;

    sqlx::query(
        r#"
        insert into virtual_keys (
            id, name, key_hash, key_prefix, key_kind, budget_tokens, rpm_limit, tpm_limit, expires_at
        )
        values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        "#,
    )
    .bind(id)
    .bind(request.name.trim())
    .bind(&secret.hash)
    .bind(&secret.display_prefix)
    .bind(request.key_kind.trim())
    .bind(request.budget_tokens)
    .bind(request.rpm_limit.unwrap_or(60))
    .bind(request.tpm_limit)
    .bind(request.expires_at)
    .execute(&mut *tx)
    .await?;

    insert_model_access(&mut tx, id, &request.model_ids).await?;
    tx.commit().await?;
    let key = fetch_virtual_key(pool, id).await?;

    Ok(VirtualKeySecretResponse {
        key,
        plaintext_key: secret.plaintext,
        allowed_model_ids: request.model_ids,
    })
}

pub(crate) async fn revoke_virtual_key(pool: &PgPool, id: Uuid) -> Result<VirtualKey, AdminError> {
    sqlx::query_as::<_, (Uuid,)>(
        r#"
        update virtual_keys
        set revoked_at = coalesce(revoked_at, now()), updated_at = now()
        where id = $1
        returning id
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(AdminError::NotFound)?;

    fetch_virtual_key(pool, id).await
}

pub(crate) async fn regenerate_virtual_key(
    pool: &PgPool,
    id: Uuid,
) -> Result<VirtualKeySecretResponse, AdminError> {
    let current: (String,) = sqlx::query_as(
        r#"
        select key_kind
        from virtual_keys
        where id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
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
    .execute(pool)
    .await?;
    let key = fetch_virtual_key(pool, id).await?;

    Ok(VirtualKeySecretResponse {
        key,
        plaintext_key: secret.plaintext,
        allowed_model_ids: allowed_model_ids(pool, id).await?,
    })
}

pub(crate) async fn configure_virtual_key_model_access(
    pool: &PgPool,
    id: Uuid,
    request: ModelAccessRequest,
) -> Result<VirtualKeyAccessResponse, AdminError> {
    let key = fetch_virtual_key(pool, id).await?;

    let mut tx = pool.begin().await?;
    sqlx::query("delete from virtual_key_model_access where virtual_key_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    insert_model_access(&mut tx, id, &request.model_ids).await?;
    tx.commit().await?;

    Ok(VirtualKeyAccessResponse {
        key,
        allowed_model_ids: request.model_ids,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{Router, routing::get};
    use tokio::{net::TcpListener, time::sleep};

    use super::*;

    #[tokio::test]
    async fn provider_models_test_classifies_timeout() {
        let upstream = slow_models_upstream().await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1))
            .build()
            .unwrap();

        let result =
            test_provider_models(&client, &format!("{upstream}/"), "test-secret".to_owned()).await;

        assert_eq!(result.status, "timeout");
        assert_eq!(result.message, "request timed out");
        assert!(result.latency_ms.is_some());
    }

    #[test]
    fn provider_models_url_appends_models_to_base_url() {
        let url = provider_models_url("https://example.test/v1/").unwrap();

        assert_eq!(url.as_str(), "https://example.test/v1/models");
    }

    async fn slow_models_upstream() -> String {
        let app = Router::new().route(
            "/models",
            get(|| async {
                sleep(Duration::from_millis(100)).await;
                "ok"
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }
}

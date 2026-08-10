use std::{fs, path::Path};

use anyhow::Context;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::SeedConfig;

/// Bootstraps local/dev/demo data from a seed file.
///
/// This is not a production configuration mechanism; manage production
/// providers, models, deployments, and virtual keys through admin operations.
pub async fn bootstrap(pool: &PgPool, config: &SeedConfig) -> anyhow::Result<()> {
    let path = Path::new(&config.path);
    if !path.exists() {
        tracing::warn!(path = %config.path, "seed config not found; skipping bootstrap");
        return Ok(());
    }

    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read seed config {}", path.display()))?;
    let seed: FileSeed = toml::from_str(&raw).context("failed to parse seed config TOML")?;

    for provider in seed.providers {
        sqlx::query(
            r#"
            insert into providers (id, name, base_url, api_key_env_var)
            values ($1, $2, $3, $4)
            on conflict (name) do nothing
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(provider.name.trim())
        .bind(provider.base_url.trim())
        .bind(provider.api_key_env_var.trim())
        .execute(pool)
        .await?;
    }

    for model in seed.models {
        sqlx::query("insert into models (id, name) values ($1, $2) on conflict (name) do nothing")
            .bind(Uuid::now_v7())
            .bind(model.name.trim())
            .execute(pool)
            .await?;
    }

    for deployment in seed.deployments {
        let Some(model_id) = id_by_name(pool, "models", deployment.model.trim()).await? else {
            tracing::warn!(model = %deployment.model, "seed deployment model not found");
            continue;
        };
        let Some(provider_id) = id_by_name(pool, "providers", deployment.provider.trim()).await?
        else {
            tracing::warn!(provider = %deployment.provider, "seed deployment provider not found");
            continue;
        };
        sqlx::query(
            r#"
            insert into model_deployments (id, model_id, provider_id, upstream_model_name, priority)
            values ($1, $2, $3, $4, $5)
            on conflict (model_id, priority) do nothing
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(model_id)
        .bind(provider_id)
        .bind(deployment.upstream_model_name.trim())
        .bind(deployment.priority)
        .execute(pool)
        .await?;
    }

    for key in seed.virtual_keys {
        if id_by_name(pool, "virtual_keys", key.name.trim())
            .await?
            .is_some()
        {
            continue;
        }
        let mut tx = pool.begin().await?;
        let key_id = Uuid::now_v7();
        let secret = new_virtual_key(key.key_kind.trim());
        sqlx::query(
            r#"
            insert into virtual_keys (
                id, name, key_hash, key_prefix, key_kind, budget_tokens, rpm_limit, tpm_limit, expires_at
            )
            values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            "#,
        )
        .bind(key_id)
        .bind(key.name.trim())
        .bind(&secret.hash)
        .bind(&secret.display_prefix)
        .bind(key.key_kind.trim())
        .bind(key.budget_tokens)
        .bind(key.rpm_limit.unwrap_or(60))
        .bind(key.tpm_limit)
        .bind(key.expires_at)
        .execute(&mut *tx)
        .await?;

        insert_model_access(&mut tx, key_id, &key.models).await?;
        tx.commit().await?;
        tracing::info!(name = %key.name, plaintext_key = %secret.plaintext, "created seed virtual key");
    }

    Ok(())
}

async fn id_by_name(pool: &PgPool, table: &str, name: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let sql = match table {
        "providers" => "select id from providers where name = $1",
        "models" => "select id from models where name = $1",
        "virtual_keys" => "select id from virtual_keys where name = $1",
        _ => unreachable!("known seed table"),
    };
    let row: Option<(Uuid,)> = sqlx::query_as(sql).bind(name).fetch_optional(pool).await?;
    Ok(row.map(|row| row.0))
}

async fn insert_model_access(
    tx: &mut Transaction<'_, Postgres>,
    key_id: Uuid,
    model_names: &[String],
) -> Result<(), sqlx::Error> {
    for model_name in model_names {
        let row: Option<(Uuid,)> = sqlx::query_as("select id from models where name = $1")
            .bind(model_name.trim())
            .fetch_optional(&mut **tx)
            .await?;
        let Some(model_id) = row.map(|row| row.0) else {
            tracing::warn!(model = %model_name, "seed key model access target not found");
            continue;
        };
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
    let prefix = match kind {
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

#[derive(Deserialize)]
struct FileSeed {
    #[serde(default)]
    providers: Vec<SeedProvider>,
    #[serde(default)]
    models: Vec<SeedModel>,
    #[serde(default)]
    deployments: Vec<SeedDeployment>,
    #[serde(default)]
    virtual_keys: Vec<SeedVirtualKey>,
}

#[derive(Deserialize)]
struct SeedProvider {
    name: String,
    base_url: String,
    api_key_env_var: String,
}

#[derive(Deserialize)]
struct SeedModel {
    name: String,
}

#[derive(Deserialize)]
struct SeedDeployment {
    model: String,
    provider: String,
    upstream_model_name: String,
    priority: i32,
}

#[derive(Deserialize)]
struct SeedVirtualKey {
    name: String,
    key_kind: String,
    budget_tokens: Option<i32>,
    rpm_limit: Option<i32>,
    tpm_limit: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    #[serde(default)]
    models: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;

    #[tokio::test]
    async fn seed_bootstrap_creates_demo_resources_once() {
        let Some(pool) = integration_pool().await else {
            eprintln!("skipping postgres-backed seed test; set REVUE_HUB_TEST_DATABASE_URL");
            return;
        };
        let path = std::env::temp_dir().join(format!("revue-hub-seed-{}.toml", Uuid::now_v7()));
        fs::write(
            &path,
            r#"
            [[providers]]
            name = "seed-openai"
            base_url = "https://api.openai.com/v1"
            api_key_env_var = "OPENAI_API_KEY"

            [[models]]
            name = "gpt-4o-mini"

            [[deployments]]
            model = "gpt-4o-mini"
            provider = "seed-openai"
            upstream_model_name = "gpt-4o-mini"
            priority = 10

            [[virtual_keys]]
            name = "seed-orders"
            key_kind = "test"
            budget_tokens = 100
            rpm_limit = 30
            tpm_limit = 50
            expires_at = "2030-01-01T00:00:00Z"
            models = ["gpt-4o-mini"]
            "#,
        )
        .unwrap();
        let config = SeedConfig {
            path: path.display().to_string(),
        };

        bootstrap(&pool, &config).await.unwrap();
        bootstrap(&pool, &config).await.unwrap();

        let count: (i64,) =
            sqlx::query_as("select count(*) from providers where name = 'seed-openai'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count.0, 1);
        let key: (
            String,
            Option<i32>,
            i32,
            Option<i32>,
            Option<OffsetDateTime>,
            Option<String>,
        ) = sqlx::query_as(
            r#"
                select key_prefix, budget_tokens, rpm_limit, tpm_limit, expires_at, revoked_at::text
                from virtual_keys
                where name = 'seed-orders'
                "#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(key.0.starts_with("rh_test_"));
        assert_eq!(key.1, Some(100));
        assert_eq!(key.2, 30);
        assert_eq!(key.3, Some(50));
        assert_eq!(key.4.unwrap().unix_timestamp(), 1_893_456_000);
        assert!(key.5.is_none());

        let _ = fs::remove_file(path);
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
}

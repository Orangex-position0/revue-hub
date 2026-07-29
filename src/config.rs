use std::{env, fs, net::SocketAddr, path::Path};

use anyhow::Context;
use serde::Deserialize;

/// Runtime configuration loaded once from TOML and environment values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub admin: AdminConfig,
    pub key_cache: KeyCacheConfig,
    pub rate_limit: RateLimitConfig,
    pub seed: SeedConfig,
}

/// HTTP server configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub addr: SocketAddr,
}

/// PostgreSQL source-of-truth connection settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseConfig {
    pub url: String,
}

/// Redis connection settings used by cache and distributed rate limit modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisConfig {
    pub url: String,
}

/// Shared admin surface authentication settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminConfig {
    pub token: String,
}

/// Virtual Key lookup cache settings for the request hot path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCacheConfig {
    pub mode: KeyCacheMode,
    pub local_ttl_seconds: u64,
}

/// Virtual Key cache backend mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCacheMode {
    Off,
    Local,
    Redis,
}

/// Requests-per-minute rate limit settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitConfig {
    pub mode: RateLimitMode,
}

/// Rate limit counter backend mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateLimitMode {
    Local,
    Redis,
}

/// Bootstrap seed file settings for demo and local development data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedConfig {
    pub path: String,
}

impl AppConfig {
    pub fn load() -> anyhow::Result<Self> {
        let path =
            env::var("REVUE_HUB_CONFIG").unwrap_or_else(|_| "config/default.toml".to_owned());
        Self::load_from_path(path, |key| env::var(key).ok())
    }

    pub fn load_from_path(
        path: impl AsRef<Path>,
        env_value: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read config {}", path.as_ref().display()))?;
        Self::from_toml(&raw, env_value)
    }

    fn from_toml(raw: &str, env_value: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let file: FileConfig = toml::from_str(raw).context("failed to parse config TOML")?;

        let server_addr = env_value("REVUE_HUB_ADDR")
            .or(file.server.and_then(|server| server.addr))
            .unwrap_or_else(|| "127.0.0.1:3000".to_owned())
            .parse()
            .context("invalid server address")?;

        Ok(Self {
            server: ServerConfig { addr: server_addr },
            database: DatabaseConfig {
                url: env_value("DATABASE_URL")
                    .or(file.database.and_then(|database| database.url))
                    .unwrap_or_else(|| {
                        "postgres://revue_hub:revue_hub@localhost:5432/revue_hub".to_owned()
                    }),
            },
            redis: RedisConfig {
                url: env_value("REDIS_URL")
                    .or(file.redis.and_then(|redis| redis.url))
                    .unwrap_or_else(|| "redis://localhost:6379/0".to_owned()),
            },
            admin: AdminConfig {
                token: env_value("REVUE_HUB_ADMIN_TOKEN")
                    .filter(|token| !token.trim().is_empty())
                    .context("REVUE_HUB_ADMIN_TOKEN is required")?,
            },
            key_cache: KeyCacheConfig {
                mode: file
                    .key_cache
                    .as_ref()
                    .and_then(|cache| cache.mode.as_deref())
                    .unwrap_or("local")
                    .parse()?,
                local_ttl_seconds: file
                    .key_cache
                    .and_then(|cache| cache.local_ttl_seconds)
                    .unwrap_or(30),
            },
            rate_limit: RateLimitConfig {
                mode: file
                    .rate_limit
                    .and_then(|limit| limit.mode)
                    .unwrap_or_else(|| "local".to_owned())
                    .parse()?,
            },
            seed: SeedConfig {
                path: file
                    .seed
                    .and_then(|seed| seed.path)
                    .unwrap_or_else(|| "config/seed.dev.toml".to_owned()),
            },
        })
    }
}

impl std::str::FromStr for KeyCacheMode {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "off" => Ok(Self::Off),
            "local" => Ok(Self::Local),
            "redis" => Ok(Self::Redis),
            _ => anyhow::bail!("invalid key cache mode: {value}"),
        }
    }
}

impl std::str::FromStr for RateLimitMode {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "local" => Ok(Self::Local),
            "redis" => Ok(Self::Redis),
            _ => anyhow::bail!("invalid rate limit mode: {value}"),
        }
    }
}

/// Raw TOML configuration shape before defaults and environment overrides.
#[derive(Debug, Deserialize)]
struct FileConfig {
    server: Option<FileServerConfig>,
    database: Option<FileDatabaseConfig>,
    redis: Option<FileRedisConfig>,
    key_cache: Option<FileKeyCacheConfig>,
    rate_limit: Option<FileRateLimitConfig>,
    seed: Option<FileSeedConfig>,
}

/// Raw TOML server section.
#[derive(Debug, Deserialize)]
struct FileServerConfig {
    addr: Option<String>,
}

/// Raw TOML PostgreSQL section.
#[derive(Debug, Deserialize)]
struct FileDatabaseConfig {
    url: Option<String>,
}

/// Raw TOML Redis section.
#[derive(Debug, Deserialize)]
struct FileRedisConfig {
    url: Option<String>,
}

/// Raw TOML Virtual Key cache section.
#[derive(Debug, Deserialize)]
struct FileKeyCacheConfig {
    mode: Option<String>,
    local_ttl_seconds: Option<u64>,
}

/// Raw TOML rate limit section.
#[derive(Debug, Deserialize)]
struct FileRateLimitConfig {
    mode: Option<String>,
}

/// Raw TOML bootstrap seed section.
#[derive(Debug, Deserialize)]
struct FileSeedConfig {
    path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toml_config() {
        let config = AppConfig::from_toml(
            r#"
            [server]
            addr = "127.0.0.1:4000"

            [database]
            url = "postgres://app:secret@localhost:5432/app"

            [redis]
            url = "redis://localhost:6380/1"

            [admin]
            token = "admin-token"

            [key_cache]
            mode = "redis"
            local_ttl_seconds = 60

            [rate_limit]
            mode = "redis"

            [seed]
            path = "config/seed.test.toml"
            "#,
            |key| (key == "REVUE_HUB_ADMIN_TOKEN").then(|| "admin-token".to_owned()),
        )
        .unwrap();

        assert_eq!(config.server.addr, "127.0.0.1:4000".parse().unwrap());
        assert_eq!(
            config.database.url,
            "postgres://app:secret@localhost:5432/app"
        );
        assert_eq!(config.redis.url, "redis://localhost:6380/1");
        assert_eq!(config.admin.token, "admin-token");
        assert_eq!(config.key_cache.mode, KeyCacheMode::Redis);
        assert_eq!(config.key_cache.local_ttl_seconds, 60);
        assert_eq!(config.rate_limit.mode, RateLimitMode::Redis);
        assert_eq!(config.seed.path, "config/seed.test.toml");
    }

    #[test]
    fn environment_values_override_toml() {
        let config = AppConfig::from_toml(
            r#"
            [server]
            addr = "127.0.0.1:4000"

            [database]
            url = "postgres://toml@localhost:5432/revue_hub"
            "#,
            |key| match key {
                "REVUE_HUB_ADDR" => Some("127.0.0.1:5000".to_owned()),
                "DATABASE_URL" => Some("postgres://env@localhost:5432/revue_hub".to_owned()),
                "REVUE_HUB_ADMIN_TOKEN" => Some("env-admin-token".to_owned()),
                _ => None,
            },
        )
        .unwrap();

        assert_eq!(config.server.addr, "127.0.0.1:5000".parse().unwrap());
        assert_eq!(
            config.database.url,
            "postgres://env@localhost:5432/revue_hub"
        );
        assert_eq!(config.admin.token, "env-admin-token");
    }

    #[test]
    fn admin_token_must_come_from_environment() {
        let error = AppConfig::from_toml("[admin]\ntoken = \"dev-admin-token\"\n", |_| None)
            .unwrap_err()
            .to_string();

        assert!(error.contains("REVUE_HUB_ADMIN_TOKEN is required"));
    }
}

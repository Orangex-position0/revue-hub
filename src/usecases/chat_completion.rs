use std::{pin::Pin, time::Instant};

use bytes::Bytes;
use futures_util::Stream;
use serde_json::Value;

use crate::proxy::{
    LogBase, LogRecord, ProviderResult, ProxyError, ProxyState, authenticate, deployments,
    error_body, forward, model_id, record_failure, record_later, require_key_rate_limit,
    require_model_access, stream_chat,
};

pub(crate) struct ChatCompletionCommand {
    pub(crate) bearer_token: Option<String>,
    pub(crate) body: Bytes,
}

pub(crate) enum ChatCompletionResult {
    Json {
        status: http::StatusCode,
        body: Value,
    },
    Stream {
        status: http::StatusCode,
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
    },
}

pub(crate) async fn execute(
    state: ProxyState,
    command: ChatCompletionCommand,
) -> Result<ChatCompletionResult, ProxyError> {
    let started = Instant::now();
    let key = match authenticate(&state, command.bearer_token.as_deref()).await {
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
    if let Err(error) = require_key_rate_limit(&state, key.id, key.rpm_limit).await {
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

    let mut request: Value = match serde_json::from_slice(&command.body) {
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
        match forward(
            &state.client,
            state.secret_resolver.as_ref(),
            deployment,
            &request,
        )
        .await
        {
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
                return Ok(ChatCompletionResult::Json { status, body });
            }
            Ok(ProviderResult::CallerError { status }) => {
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
                return Ok(ChatCompletionResult::Json {
                    status,
                    body: error_body("provider_error"),
                });
            }
            Err(error) => {
                if error.fallbackable && index + 1 < deployments.len() {
                    last_error = Some(error);
                    fallback_used = true;
                    continue;
                }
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
                    Some(deployment),
                    error.code,
                );
                return Err(ProxyError::gateway(error.code));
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

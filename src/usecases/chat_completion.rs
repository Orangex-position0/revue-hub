use std::time::Instant;

use axum::{
    Json,
    body::Bytes,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde_json::Value;

use crate::proxy::{
    LogBase, LogRecord, ProviderResult, ProxyError, ProxyState, authenticate, deployments, forward,
    model_id, record_failure, record_later, require_model_access, require_rate_limit, stream_chat,
};

pub(crate) async fn execute(
    state: ProxyState,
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

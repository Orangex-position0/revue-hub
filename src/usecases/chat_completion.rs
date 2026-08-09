use std::{pin::Pin, time::Instant};

use bytes::Bytes;
use futures_util::Stream;
use serde_json::Value;

use crate::proxy::{
    LogBase, LogContext, LogRecord, ProviderResult, ProxyError, ProxyState, StreamChatInput,
    authenticate, deployments, error_body, forward, model_id, record_failure, record_later,
    require_key_rate_limit, require_key_token_limits, require_model_access, stream_chat,
};

pub(crate) struct ChatCompletionCommand {
    pub(crate) bearer_token: Option<String>,
    pub(crate) body: Bytes,
    pub(crate) trace_id: uuid::Uuid,
}

pub(crate) enum ChatCompletionResult {
    Json {
        status: http::StatusCode,
        body: Value,
        trace_id: uuid::Uuid,
    },
    Stream {
        status: http::StatusCode,
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
        trace_id: uuid::Uuid,
    },
}

pub(crate) async fn execute(
    state: ProxyState,
    command: ChatCompletionCommand,
) -> Result<ChatCompletionResult, ProxyError> {
    let started = Instant::now();
    let trace_id = command.trace_id;
    let log_context = LogContext {
        pool: state.pool.clone(),
        trace_id,
        is_streaming: false,
    };
    let key = match authenticate(&state, command.bearer_token.as_deref()).await {
        Ok(key) => key,
        Err(error) => {
            record_failure(
                LogBase::new(
                    log_context.clone(),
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
            return Err(error.with_trace_id(trace_id));
        }
    };
    if let Err(error) = require_key_token_limits(&state.pool, &key).await {
        record_failure(
            LogBase::new(
                log_context.clone(),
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
        return Err(error.with_trace_id(trace_id));
    }
    if let Err(error) = require_key_rate_limit(&state, key.id, key.rpm_limit).await {
        record_failure(
            LogBase::new(
                log_context.clone(),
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
        return Err(error.with_trace_id(trace_id));
    }

    let mut request: Value = match serde_json::from_slice(&command.body) {
        Ok(request) => request,
        Err(_) => {
            let error = ProxyError::bad_request("invalid_json");
            record_failure(
                LogBase::new(
                    log_context.clone(),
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
            return Err(error.with_trace_id(trace_id));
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
                log_context.clone(),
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
        return Err(error.with_trace_id(trace_id));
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
                    log_context.clone(),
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
            return Err(error.with_trace_id(trace_id));
        }
    };
    if let Err(error) = require_model_access(&state.pool, key.id, model_id).await {
        record_failure(
            LogBase::new(
                log_context.clone(),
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
        return Err(error.with_trace_id(trace_id));
    }
    let deployments = deployments(&state.pool, model_id)
        .await
        .map_err(|error| error.with_trace_id(trace_id))?;
    if deployments.is_empty() {
        let error = ProxyError::not_found("model_not_found");
        record_failure(
            LogBase::new(
                log_context.clone(),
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
        return Err(error.with_trace_id(trace_id));
    }
    if streaming {
        return stream_chat(
            state,
            StreamChatInput {
                key_id: key.id,
                model_id,
                model_name,
                deployments,
                request,
                started,
                trace_id,
            },
        )
        .await;
    }

    let mut fallback_used = false;
    let mut last_error = None;
    for (index, deployment) in deployments.iter().enumerate() {
        let attempt_count = index as i32 + 1;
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
                        log_context.clone(),
                        Some(key.id),
                        Some(model_id),
                        Some(model_name),
                        status,
                        started.elapsed(),
                        fallback_used,
                    ),
                    attempt_count,
                    if fallback_used {
                        "fallback_success"
                    } else {
                        "primary_success"
                    },
                    deployment,
                    &body,
                ));
                return Ok(ChatCompletionResult::Json {
                    status,
                    body,
                    trace_id,
                });
            }
            Ok(ProviderResult::CallerError { status }) => {
                record_failure(
                    LogBase::new(
                        log_context.clone(),
                        Some(key.id),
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
                return Ok(ChatCompletionResult::Json {
                    status,
                    body: error_body("provider_error"),
                    trace_id,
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
                        log_context.clone(),
                        Some(key.id),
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
            Some(key.id),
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

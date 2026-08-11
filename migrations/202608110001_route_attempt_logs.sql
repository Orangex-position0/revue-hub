alter table request_logs
    add column route_attempts_complete boolean not null default false;

create table route_attempt_logs (
    id uuid primary key,
    request_log_id uuid not null references request_logs(id) on delete cascade,
    attempt_order integer not null,
    provider_id uuid references providers(id) on delete set null,
    provider_name text not null,
    model_deployment_id uuid references model_deployments(id) on delete set null,
    upstream_model_name text not null,
    started_at timestamptz not null,
    latency_ms integer not null,
    outcome text not null,
    error_class text,
    upstream_status_code integer,
    next_attempt_followed boolean not null default false,
    constraint route_attempt_logs_order_positive check (attempt_order > 0),
    constraint route_attempt_logs_provider_name_nonblank check (length(btrim(provider_name)) > 0),
    constraint route_attempt_logs_upstream_model_nonblank check (length(btrim(upstream_model_name)) > 0),
    constraint route_attempt_logs_latency_non_negative check (latency_ms >= 0),
    constraint route_attempt_logs_outcome_valid check (
        outcome in ('succeeded', 'rejected', 'failed', 'cancelled')
    ),
    constraint route_attempt_logs_error_class_valid check (
        error_class is null or error_class in (
            'provider_rejected',
            'rate_limited',
            'provider_unavailable',
            'timeout',
            'transport_error',
            'invalid_response',
            'stream_interrupted',
            'caller_disconnected',
            'unknown'
        )
    ),
    constraint route_attempt_logs_outcome_error_consistent check (
        (outcome = 'succeeded' and error_class is null)
        or (outcome <> 'succeeded' and error_class is not null)
    ),
    constraint route_attempt_logs_upstream_status_valid check (
        upstream_status_code is null
        or upstream_status_code between 100 and 599
    ),
    constraint route_attempt_logs_request_order_unique unique (request_log_id, attempt_order)
);

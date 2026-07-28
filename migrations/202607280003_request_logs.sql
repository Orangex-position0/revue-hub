create table request_logs (
    id uuid primary key,
    virtual_key_id uuid references virtual_keys(id) on delete set null,
    model_id uuid references models(id) on delete set null,
    model_name text,
    provider_id uuid references providers(id) on delete set null,
    model_deployment_id uuid references model_deployments(id) on delete set null,
    status_code integer not null,
    latency_ms integer not null,
    fallback_used boolean not null default false,
    error_code text,
    error_message text,
    prompt_tokens integer,
    completion_tokens integer,
    total_tokens integer,
    created_at timestamptz not null default now(),
    constraint request_logs_model_name_not_blank check (model_name is null or length(btrim(model_name)) > 0),
    constraint request_logs_status_code_valid check (status_code between 100 and 599),
    constraint request_logs_latency_non_negative check (latency_ms >= 0)
);

create index request_logs_created_at_idx on request_logs (created_at desc);

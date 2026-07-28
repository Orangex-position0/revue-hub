create table providers (
    id uuid primary key,
    name text not null unique,
    base_url text not null,
    api_key_env_var text not null,
    disabled boolean not null default false,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint providers_name_not_blank check (length(btrim(name)) > 0),
    constraint providers_base_url_not_blank check (length(btrim(base_url)) > 0),
    constraint providers_api_key_env_var_not_blank check (length(btrim(api_key_env_var)) > 0)
);

create table models (
    id uuid primary key,
    name text not null unique,
    disabled boolean not null default false,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint models_name_not_blank check (length(btrim(name)) > 0)
);

create table model_deployments (
    id uuid primary key,
    model_id uuid not null references models (id),
    provider_id uuid not null references providers (id),
    upstream_model_name text not null,
    priority integer not null,
    disabled boolean not null default false,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint model_deployments_upstream_not_blank check (length(btrim(upstream_model_name)) > 0),
    constraint model_deployments_priority_non_negative check (priority >= 0),
    constraint model_deployments_priority_unique unique (model_id, priority)
);

create index model_deployments_route_idx
    on model_deployments (model_id, disabled, priority);

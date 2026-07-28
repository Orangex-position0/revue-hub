create table virtual_keys (
    id uuid primary key,
    name text not null unique,
    key_hash text not null unique,
    key_prefix text not null,
    key_kind text not null,
    revoked_at timestamptz,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint virtual_keys_name_nonblank check (length(btrim(name)) > 0),
    constraint virtual_keys_hash_nonblank check (length(btrim(key_hash)) > 0),
    constraint virtual_keys_prefix_nonblank check (length(btrim(key_prefix)) > 0),
    constraint virtual_keys_kind_valid check (key_kind in ('live', 'test'))
);

create table virtual_key_model_access (
    virtual_key_id uuid not null references virtual_keys(id) on delete cascade,
    model_id uuid not null references models(id) on delete cascade,
    created_at timestamptz not null default now(),
    primary key (virtual_key_id, model_id)
);

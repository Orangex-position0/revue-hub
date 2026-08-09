create table admin_sessions (
    id uuid primary key,
    session_hash text not null unique,
    csrf_hash text not null,
    expires_at timestamptz not null,
    revoked_at timestamptz,
    created_at timestamptz not null default now(),
    last_seen_at timestamptz not null default now(),
    constraint admin_sessions_session_hash_nonblank check (length(btrim(session_hash)) > 0),
    constraint admin_sessions_csrf_hash_nonblank check (length(btrim(csrf_hash)) > 0)
);

create index admin_sessions_active_hash_idx
    on admin_sessions (session_hash)
    where revoked_at is null;

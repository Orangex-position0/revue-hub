alter table request_logs
    add column trace_id uuid not null default gen_random_uuid(),
    add column is_streaming boolean not null default false,
    add column attempt_count integer not null default 1,
    add column routing_outcome text not null default 'primary_success',
    add constraint request_logs_attempt_count_non_negative check (attempt_count >= 0),
    add constraint request_logs_routing_outcome_valid check (
        routing_outcome in (
            'not_routed',
            'primary_success',
            'fallback_success',
            'all_attempts_failed',
            'stream_interrupted'
        )
    );

create unique index request_logs_trace_id_idx on request_logs (trace_id);

alter table providers
add column last_test_status text,
add column last_test_message text,
add column last_test_latency_ms integer,
add column last_tested_at timestamptz;

alter table providers
add constraint providers_last_test_status_check
check (
    last_test_status is null
    or last_test_status in ('success', 'failure', 'timeout', 'missing_secret')
);

alter table providers
add constraint providers_last_test_latency_ms_check
check (last_test_latency_ms is null or last_test_latency_ms >= 0);

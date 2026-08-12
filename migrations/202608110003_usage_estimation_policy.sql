alter table model_deployments
    add column tokenizer_key text,
    add constraint model_deployments_tokenizer_key_valid
        check (tokenizer_key is null or tokenizer_key in ('o200k_base', 'cl100k_base'));

alter table request_logs
    add column usage_provenance text,
    add column tokenizer_version text,
    add column usage_unavailable_reason text,
    add constraint request_logs_usage_provenance_valid
        check (usage_provenance is null or usage_provenance in ('reported', 'estimated', 'unavailable')),
    add constraint request_logs_usage_unavailable_reason_valid
        check (
            usage_unavailable_reason is null
            or usage_unavailable_reason in (
                'missing_provider_usage',
                'incomplete_provider_usage',
                'tokenizer_unavailable',
                'estimation_failed',
                'incomplete_stream'
            )
        ),
    add constraint request_logs_usage_counts_complete
        check (
            (prompt_tokens is null and completion_tokens is null and total_tokens is null)
            or (prompt_tokens is not null and completion_tokens is not null and total_tokens is not null)
        );

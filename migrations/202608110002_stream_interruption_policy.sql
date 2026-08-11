alter table request_logs
    add column stream_outcome text,
    add column stream_interruption_class text,
    add constraint request_logs_stream_outcome_check
        check (
            stream_outcome is null
            or stream_outcome in ('completed', 'failed', 'interrupted')
        ),
    add constraint request_logs_stream_interruption_class_check
        check (
            stream_interruption_class is null
            or stream_interruption_class in (
                'upstream_before_first_chunk',
                'upstream_after_first_chunk',
                'caller_disconnected'
            )
        );

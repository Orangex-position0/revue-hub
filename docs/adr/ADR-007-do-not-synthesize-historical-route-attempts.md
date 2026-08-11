# Do not synthesize historical route attempts

Do not backfill Route Attempt Logs from existing Request Log summaries because the original attempt sequence cannot be reconstructed reliably. Mark pre-feature Request Logs as having incomplete attempt details, while every new atomically persisted log group marks its sequence complete even when it contains zero attempts; this preserves the distinction between unavailable history and a request that never reached a provider.

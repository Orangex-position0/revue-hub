alter table virtual_keys
    add column tpm_limit integer,
    add column expires_at timestamptz,
    add constraint virtual_keys_tpm_limit_positive check (tpm_limit is null or tpm_limit > 0);

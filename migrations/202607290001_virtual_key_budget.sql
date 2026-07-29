alter table virtual_keys
    add column budget_tokens integer;

alter table virtual_keys
    add constraint virtual_keys_budget_tokens_non_negative
    check (budget_tokens is null or budget_tokens >= 0);

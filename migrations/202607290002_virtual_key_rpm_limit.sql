alter table virtual_keys
    add column rpm_limit integer not null default 60;

alter table virtual_keys
    add constraint virtual_keys_rpm_limit_positive
    check (rpm_limit > 0);

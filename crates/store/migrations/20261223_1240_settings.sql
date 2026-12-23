create table settings (
    key text primary key,
    -- JSON
    value text not null
) strict, without rowid;

create table layouts (
    name text primary key,
    -- JSON
    value text not null
) strict, without rowid;

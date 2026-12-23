create table history (
    id integer primary key,
    -- Not a reference: the history outlives a deleted connection.
    connection_id text,
    connection text not null,
    sql text not null,
    started_ms integer not null,
    elapsed_us integer not null,
    rows integer,
    error text
) strict;

create index history_started on history (started_ms);

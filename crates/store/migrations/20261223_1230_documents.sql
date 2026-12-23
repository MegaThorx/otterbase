create table documents (
    id text primary key,
    kind text not null,
    connection_id text,
    -- What the kind of document needs besides its text, as JSON.
    state text not null,
    text text not null
) strict;

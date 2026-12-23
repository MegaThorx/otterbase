create table snippets (
    id text primary key,
    name text not null,
    folder text not null default '',
    -- What to type in the editor to insert it.
    abbreviation text,
    sql text not null,
    -- Set if it only makes sense for one connection.
    connection_id text references connections (id) on delete set null
) strict;

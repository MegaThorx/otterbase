create table diagrams (
    id text primary key,
    connection_id text not null references connections (id) on delete cascade,
    -- Empty if the connection shows all databases of its server.
    database text not null,
    name text not null,
    -- What it shows and where, as JSON.
    state text not null
) strict;

create table virtual_keys (
    connection_id text not null references connections (id) on delete cascade,
    database text not null,
    -- A list of VirtualKey as JSON.
    keys text not null,
    primary key (connection_id, database)
) strict;

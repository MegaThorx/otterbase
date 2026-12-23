create table folders (
    id text primary key,
    parent_id text references folders (id) on delete cascade,
    name text not null,
    position integer not null default 0
) strict;

create table connections (
    id text primary key,
    folder_id text references folders (id) on delete set null,
    position integer not null default 0,
    -- A ConnectionProfile as JSON. It has no field for a password.
    profile text not null
) strict;

create table schedules (
    id text primary key,
    -- When, what, and whom to tell, as JSON.
    plan text not null,
    is_paused integer not null default 0,
    created text not null default (datetime('now'))
) strict;

create table schedule_runs (
    id integer primary key autoincrement,
    schedule_id text not null references schedules (id) on delete cascade,
    -- Milliseconds since 1970.
    started integer not null,
    ended integer,
    -- Whether a person started it, and not the clock.
    by_hand integer not null,
    -- running, done, partial, failed, or skipped.
    state text not null,
    -- One line. How far it is while it runs.
    summary text not null,
    log text not null default '',
    -- Whether the user was told about it, or watched.
    is_seen integer not null default 0
) strict;

create index schedule_runs_by_schedule on schedule_runs (schedule_id, id);

-- What a job wrote and may delete again. The runs may be forgotten earlier.
create table schedule_files (
    id integer primary key autoincrement,
    schedule_id text not null references schedules (id) on delete cascade,
    step_id text not null,
    run_id integer not null,
    file text not null
) strict;

create index schedule_files_by_step on schedule_files (schedule_id, step_id, run_id);

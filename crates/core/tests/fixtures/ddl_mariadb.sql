create sequence numbers start with 5 minvalue 1 maxvalue 1000 increment by 2 cache 7 cycle
    comment = 'Counts';
create sequence plain;
create sequence small as smallint unsigned;
create table versioned (a int, b int without system versioning, c int) with system versioning;
create table periods (a int check (a > 1), started timestamp(6) generated always as row start,
    ended timestamp(6) generated always as row end invisible, period for system_time (started, ended),
    constraint later check (a < 100)) with system versioning;
create table packed (a varchar(100) compressed, b varchar(100) compressed character set utf8mb4,
    n bigint default (nextval(numbers)), i int, key unused (i) ignored,
    u uuid default uuid(), t text default 'x', unique key long_one (t));
create table aria_one (a int) engine = Aria page_checksum = 1 transactional = 1;
create table meaning (id int primary key, v vector(4) not null, vector index (v));
create role otter_ddl_group;
grant otter_ddl_group to otter_ddl_reader@localhost;
grant select on otter_ddl.* to otter_ddl_group;

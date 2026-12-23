create table shapes (
    place point not null srid 4326,
    label varchar(20),
    size int,
    computed int generated always as (size + 1) stored invisible,
    spatial key (place),
    key upper_label ((upper(label)), size desc),
    key unused (size) invisible,
    unique key made ((size * 2)) comment 'An expression',
    constraint relaxed check (size > 0) not enforced,
    word varchar(20) default (concat('a', 'b''c')),
    code varchar(36) default (uuid())
);
create role if not exists otter_ddl_group;
grant otter_ddl_group to otter_ddl_reader@localhost;

drop database if exists otter_ddl;
drop database if exists `otter ddl``2`;
drop user if exists `otter ddl`@`%`, otter_ddl_reader@localhost;
create user `otter ddl`@`%` with max_user_connections 3;
create user otter_ddl_reader@localhost;
grant reload, process on *.* to otter_ddl_reader@localhost;
create database otter_ddl collate latin1_german1_ci;
create database `otter ddl``2` character set utf8mb4;
create table `otter ddl``2`.far (id int primary key);
use otter_ddl;
create table kinds (
    id bigint unsigned not null auto_increment,
    name varchar(50) not null default 'it''s \\ "me"' comment 'It''s a \\ name',
    bytes varbinary(20) default 0xff41,
    other varchar(20) character set utf8mb4 collate utf8mb4_bin default 'é',
    kind enum('a', 'b''c', 'd,e') default 'b''c',
    kinds set('x', 'y') not null default 'x,y',
    price decimal(10, 2) not null default 1.50,
    ratio double default 1.5e10,
    small tinyint(1) default 1,
    flags bit(3) default b'101',
    padded int(5) unsigned zerofill default null,
    created timestamp not null default current_timestamp,
    changed timestamp(3) null default null on update current_timestamp(3),
    touched datetime not null default '2020-01-01 00:00:00' on update current_timestamp,
    nothing timestamp null,
    settings json default null,
    computed int default (1 + 2),
    doubled decimal(12, 2) generated always as (price * 2) virtual comment 'Twice',
    joined varchar(80) generated always as (concat(name, ' \'x\' "')) stored,
    long_text mediumtext,
    hidden int invisible default 3,
    primary key (id),
    unique key name_key (name, price),
    key prefixed (long_text(20), name desc) comment 'Finds ''it''',
    key dates (created),
    fulltext key words (name),
    constraint positive check (price > 0 and (name <> 'it''s' or price < 100)),
    check (small in (0, 1))
) engine = InnoDB row_format = dynamic stats_persistent = 1 comment = 'All ''kinds''';
create table `odd ``name` (`a``b` int not null, `select` int, primary key (`a``b`), key `k (x)` (`select`));
create table old (a int, b varchar(5), key (a)) engine = MyISAM max_rows = 100 pack_keys = 1;
create table quick (a int, b int, key plain (a), key tree (b) using btree) engine = MEMORY;
create table parents (id int primary key, other int, constraint to_child foreign key (other)
    references parents (id));
create table children (a int, b int, parent int, primary key (a, b), unique key (a),
    constraint `to parent` foreign key (parent) references parents (id)
        on delete cascade on update set null,
    constraint far foreign key (b) references `otter ddl``2`.far (id) on delete restrict);
alter table parents add constraint around foreign key (id) references children (a);
create table by_range (a int, b int) partition by range (a) subpartition by hash (b) subpartitions 2
    (partition low values less than (10) comment 'Few', partition `high est` values less than maxvalue);
create table by_named (a int, b int) partition by range (a) subpartition by hash (b)
    (partition p0 values less than (10) (subpartition s0, subpartition s1),
     partition p1 values less than (20) (subpartition s2, subpartition s3));
create table by_list (a varchar(5), b int) partition by list columns (a)
    (partition p0 values in ('a', 'it''s'), partition p1 values in (null));
create table by_hash (a int) partition by linear hash (a div 2) partitions 3;
create table by_key (a int primary key) partition by key () partitions 2;
create table by_columns (a int, b date) partition by range columns (a, b)
    (partition p0 values less than (1, '2020-01-01'), partition p1 values less than (maxvalue, maxvalue));
set sql_mode = '';
create table ancient (day date not null default '0000-00-00', at datetime default '0000-00-00 00:00:00');
set sql_mode = default;
delimiter //
create function tax(price decimal(10,2), `rate%` int, word varchar(5) character set latin1 collate latin1_bin)
returns varchar(20) character set utf8mb4 deterministic comment 'With ''tax'''
begin
    -- Comments stay; even with a semicolon.
    return price * (1 + `rate%` / 100);
end//
create procedure both_kinds(a int) begin end//
create function both_kinds(a int) returns int no sql sql security invoker return a//
create procedure later(IN days int, INOUT more text, OUT gone int) modifies sql data
begin
    call nowhere.nothing();
    select count(*) into gone from not_there;
end//
set sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT'//
create function modern() returns varchar(20) deterministic return 'a' || "both_kinds"(1)//
set sql_mode = default//
create trigger z_first before insert on kinds for each row set new.name = trim(new.name)//
create trigger a_second before insert on kinds for each row
begin
    set new.name = concat(new.name, '//');
    set new.price = new.price + 1;
end//
create trigger after_all after delete on kinds for each row insert into old values (old.id, 'x')//
create event nightly on schedule every 1 day starts '2030-01-01 00:00:00' disable
    comment 'At night' do begin delete from old where a = 1; delete from quick; end//
create event once on schedule at '2037-01-01 10:00:00' on completion preserve do delete from old//
create event often on schedule every '1:30' hour_minute starts '2036-01-01 00:00:00'
    ends '2037-01-01 00:00:00' do delete from old//
delimiter ;
create view z_view (id, `the name`, `x,y`) as
    select id, name, tax(price, 1, 'x') from kinds where name <> 'it''s';
create algorithm = merge sql security invoker view a_view as select * from z_view where id > 1
    with local check option;
create view m_view as with picked as (select a, b from old) select a, b as b2 from picked
    union all select id, cast(id as char) from `otter ddl``2`.far;
create definer = `otter ddl`@`%` view theirs as select 1 as `one`;
use `otter ddl``2`;
create view near as select a_view.id from otter_ddl.a_view;
grant select, insert on otter_ddl.* to otter_ddl_reader@localhost;
grant update on otter_ddl.kinds to otter_ddl_reader@localhost with grant option;
grant select (a, b), update (b) on otter_ddl.old to `otter ddl`@`%`;

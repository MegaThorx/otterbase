Pairs of definitions for tests/mysql/alter.rs, in the form of alter.sql. All of
it runs in the database otter_alter, and `only` says for which server it is.

--- columns come and go
-- both
create table other (id int primary key);
-- from
create table t (id int primary key, a int, b varchar(20) not null default 'x', c int);
insert into t values (1, 2, 'y', 3), (2, 3, 'z', 4);
-- to
create table t (d int, id int primary key, b varchar(20) not null default 'x', e int not null default 5, c int, f text);
-- check select id, b, c from t order by id
-- check select e from t order by id => 5;5
-- has ADD COLUMN `d` int
-- lacks MODIFY
--- a column takes the name of one that goes
-- from
create table t (id int primary key, title int, heading varchar(20), key k (title), key h (heading));
insert into t values (1, 5, 'kept');
create view v as select title, heading from t;
-- to
create table t (id int primary key, title varchar(20), key k (title));
create view v as select title from t;
-- rename column|otter_alter.t|heading|title
-- check select title from v => kept
--- a referring column takes the name of one that goes
-- both
create table other (id int primary key);
insert into other values (7);
-- from
create table t (id int primary key, a int, b int, constraint far foreign key (b) references other (id));
insert into t values (1, 5, 7);
-- to
create table t (id int primary key, a int, constraint far foreign key (a) references other (id));
-- rename column|otter_alter.t|b|a
-- check select a from t => 7
--- a column that others need gets another name while a view shows it
-- from
create table t (id int primary key, a int, j json, twice int generated always as (a * 2) virtual, check (a > 0));
insert into t (id, a, j) values (1, 5, '[1]');
create view v as select x.a as c0, x.j as c1 from t x;
create view w as select count(c0) as n, count(c1) as m from v;
-- to
create table t (id int primary key, b int, k json, twice int generated always as (b * 2) virtual, more int, check (b > 0));
create view v as select x.b as c0, x.k as c1 from t x;
create view w as select count(c0) as n, count(c1) as m from v;
-- rename column|otter_alter.t|a|b
-- rename column|otter_alter.t|j|k
-- check select c0, twice, c1 from v join t => 5,10,[1]
--- the order of columns
-- from
create table t (a int, b int, c int, d int, e int);
insert into t values (1, 2, 3, 4, 5);
-- to
create table t (e int, a int, c int, b int, d int);
-- check select a, b, c, d, e from t => 1,2,3,4,5
--- one statement for everything
-- both
create table other (id int primary key);
-- from
create table t (id int not null, a int, b varchar(20), c int, primary key (id), key ka (a), key kb (b), constraint positive check (c > 0)) comment 'Old';
insert into t values (1, 2, 'x', 3);
-- to
create table t (id int not null, x bigint not null default 1, a bigint, c int, d int, primary key (id), key kc (a, c), unique key kb (c), constraint positive check (c > 1), constraint far foreign key (d) references other (id)) comment 'It''s \\ new';
-- check select id, a, c from t => 1,2,3
-- steps 1
--- types
-- from
create table t (a int, b varchar(20), c decimal(10,2), d datetime(6), e enum('a','b'), f set('x','y'), g text, h tinyint(1), i int unsigned, j float, k char(3), l varbinary(20), m bit(3), n year);
insert into t values (1, 'b', 1.5, '2024-01-02 03:04:05.6', 'a', 'x,y', 'g', 1, 7, 1.5, 'k', 'l', b'101', 2024);
-- to
create table t (a bigint unsigned, b varchar(300), c decimal(12,4), d datetime(6), e enum('a','b','c'), f set('x','y','z'), g mediumtext, h smallint, i bigint, j double, k varchar(3), l varbinary(300), m bit(8), n smallint);
-- check select a, b, c + 0.0000, e, f, g, h, i, j, k, cast(l as char), n from t => 1,b,1.5000,a,x,y,g,1,7,1.5,k,l,2024
--- narrower types
-- from
create table t (a decimal(10,4), b datetime(6), c bigint, d varchar(300), e double, f datetime);
insert into t values (1.2345, '2024-01-02 03:04:05.6', 5, 'd', 1.6, '2024-01-02 03:04:05');
-- to
create table t (a decimal(10,2), b datetime, c int, d varchar(10), e int, f date);
-- check select a, c, d, e, f from t => 1.23,5,d,2,2024-01-02
-- warns The values of a are rounded.
-- warns The times in f are lost.
-- warns Fails if c has values that don't fit into int
--- defaults and the like
-- from
create table t (a int default 1, b int not null, c timestamp null, d varchar(20) default 'a''b', e int comment 'Old', f datetime default current_timestamp, g varchar(40) default 'x');
insert into t (b, c) values (1, '2024-01-02 03:04:05');
-- to
create table t (a int, b int default null, c timestamp not null default current_timestamp on update current_timestamp, d varchar(20) default '\\"', e int comment 'New; it''s', f datetime default null, g varchar(40) default (concat('a', 'b')));
-- one-way
--- numbers that count
-- from
create table t (a int, b int, key (a));
insert into t values (3, 1), (4, 1);
create table u (id int auto_increment primary key, a int);
insert into u (a) values (1), (2);
-- to
create table t (a int not null auto_increment, b int, key (a));
create table u (id int primary key, a int, n int not null auto_increment, key (n));
-- check select * from t order by a => 3,1;4,1
-- check select count(distinct n) from u => 2
--- computed columns
-- from
create table t (a int, b int generated always as (a + 1) virtual, c int generated always as (a * 2) stored, d int, e int generated always as (a) virtual, key (b));
insert into t (a, d) values (1, 5);
-- to
create table t (a int, b int generated always as (a + 2) virtual, c int generated always as (a * 3) stored, d int generated always as (a + 4) virtual, e int, f int generated always as (c + 1) virtual, key (b));
-- check select a, b, c, d, f from t => 1,3,3,5,4
-- warns The values of d are lost.
--- letters
-- from
create table t (a varchar(20), b varchar(20) collate utf8mb4_bin, c varchar(20) character set latin1, d int) collate utf8mb4_unicode_ci;
insert into t values ('ä', 'ö', 'ü', 1);
-- to
create table t (a varchar(20), b varchar(20), c varchar(20) character set latin1 collate latin1_german1_ci, d int) collate utf8mb4_general_ci;
-- check select a, b, c from t => ä,ö,ü
--- a table with another collation keeps its columns
-- from
create table t (a varchar(20) collate utf8mb4_bin, b int) collate utf8mb4_bin;
insert into t values ('a', 1);
-- to
create table t (a varchar(20) collate utf8mb4_bin, b int) collate utf8mb4_general_ci;
-- lacks MODIFY
--- keys
-- from
create table t (a int not null, b int not null, c varchar(100), d text, primary key (a), unique key u (b), key k (c), key long_one (c(10), b desc), key same (a, b), fulltext key words (d));
insert into t values (1, 2, 'c', 'd');
-- to
create table t (a int not null, b int not null, c varchar(100), d text, primary key (b, a), unique key u (a, b), key k (c) comment 'It''s', key long_one (c(20), b), key renamed (a, b), fulltext key others (c, d));
-- check select * from t => 1,2,c,d
-- has RENAME INDEX `same` TO `renamed`
--- a table without a primary key
-- from
create table t (a int not null, b int);
insert into t values (1, 2);
-- to
create table t (a int not null primary key, b int);
--- keys that aren't used
-- only mysql
-- from
create table t (a int, b int, key ka (a), key kb (b) invisible, key made ((a + b)), c int invisible, d int);
-- to
create table t (a int, b int, key ka (a) invisible, key kb (b), key made ((a - b)), c int, d int invisible);
-- has ALTER INDEX `ka` INVISIBLE
-- has ALTER INDEX `kb` VISIBLE
--- keys that are ignored
-- only maria
-- from
create table t (a int, b int, key ka (a), key kb (b) ignored, c int invisible, d int);
-- to
create table t (a int, b int, key ka (a) ignored, key kb (b), c int, d int invisible);
-- has ALTER INDEX `ka` IGNORED
-- has ALTER INDEX `kb` NOT IGNORED
--- spatial keys
-- from
create table t (a int, place point not null);
insert into t values (1, point(1, 2));
-- to
create table t (a int, place point not null, spatial key (place));
--- checks
-- from
create table t (a int, b int, constraint one check (a > 0), constraint two check (b > 0), constraint three check (a < b));
insert into t values (2, 3);
-- to
create table t (a int, b int, constraint one check (a > 1), constraint three check (a < b), constraint `fo``ur` check (a <> 7 or b in (1, 2, 3)));
--- checks that rest
-- only mysql
-- from
create table t (a int, b int, constraint one check (a > 0), constraint two check (b > 0) not enforced);
insert into t values (2, 3);
-- to
create table t (a int, b int, constraint one check (a > 0) not enforced, constraint two check (b > 0));
-- has ALTER CHECK `one` NOT ENFORCED
--- checks of a column
-- only maria
-- from
create table t (a int check (a > 0), b int check (b > 0), c int);
insert into t values (2, 3, 4);
-- to
create table t (a int check (a > 1), b int, c int check (c > 1));
--- foreign keys
-- both
create table p (id int primary key, x int, unique key (x));
insert into p values (1, 1), (2, 2);
-- from
create table t (id int primary key, a int, b int, c int, constraint fa foreign key (a) references p (id), constraint fb foreign key (b) references p (id) on delete cascade);
insert into t values (1, 1, 2, 2);
-- to
create table t (id int primary key, a int, b int, c int, constraint fa foreign key (a) references p (id) on delete set null on update cascade, constraint fc foreign key (c) references p (x));
-- check select * from t => 1,1,2,2
--- the type of both ends of a foreign key
-- from
create table p (id int primary key);
create table t (id int primary key, a int, constraint f foreign key (a) references p (id));
insert into p values (1);
insert into t values (1, 1);
-- to
create table p (id bigint primary key);
create table t (id int primary key, a bigint, constraint f foreign key (a) references p (id));
-- check select a from t => 1
--- tables that refer to each other
-- both
create table keep (a int);
-- from
-- to
create table a (id int primary key, b int);
create table b (id int primary key, a int, constraint ba foreign key (a) references a (id));
alter table a add constraint ab foreign key (b) references b (id), add constraint aa foreign key (b) references a (id);
create table c (id int primary key, constraint ca foreign key (id) references b (id));
--- a name of a key goes to another table
-- both
create table p (id int primary key);
-- from
create table a (x int, constraint f foreign key (x) references p (id));
create table b (x int);
create table gone (x int, constraint g foreign key (x) references p (id));
-- to
create table a (x int, constraint g foreign key (x) references p (id));
create table b (x int, constraint f foreign key (x) references p (id));
--- a column gets another name
-- from
create table t (id int primary key, a int, b varchar(20), key ka (a, b), constraint ca check (a > 0), g int generated always as (a + 1) virtual);
insert into t (id, a, b) values (1, 2, 'x');
create view v as select a, b, a + 1 as c from t where a > 0;
create trigger tr before insert on t for each row set new.a = new.a + 1, new.b = 'a';
-- to
create table t (id int primary key, `new a` int, b varchar(20), key ka (`new a`, b), constraint ca check (`new a` > 0), g int generated always as (`new a` + 1) virtual);
create view v as select `new a` as a, b, `new a` + 1 as c from t where `new a` > 0;
create trigger tr before insert on t for each row set new.`new a` = new.`new a` + 1, new.b = 'a';
-- rename column|otter_alter.t|a|new a
-- check select * from v => 2,x,3
-- check select g from t => 3
--- names of columns change places
-- from
create table t (a int, b varchar(20), c int);
insert into t values (1, 'x', 2);
-- to
create table t (b int, a varchar(20), c bigint);
-- rename column|otter_alter.t|a|b
-- rename column|otter_alter.t|b|a
-- check select c from t => 2
--- a renamed column that also changes
-- from
create table t (a int, b varchar(20), c int, key (a));
insert into t values (1, 'x', 2);
-- to
create table t (c int, x bigint not null default 7, b varchar(20), y int, key a (x));
-- rename column|otter_alter.t|a|x
-- check select b, c from t => x,2
-- steps 1
--- a renamed column in foreign keys
-- from
create table p (id int primary key, n int);
create table t (id int primary key, a int, b int, constraint f foreign key (a) references p (id));
insert into p values (1, 1);
insert into t values (1, 1, 1);
-- to
create table p (`key` int primary key, n bigint);
create table t (id int primary key, x int, b bigint, constraint f foreign key (x) references p (`key`));
-- rename column|otter_alter.p|id|key
-- rename column|otter_alter.t|a|x
-- check select n from p => 1
--- a renamed column in a foreign key and a check
-- from
create table p (id int primary key);
create table t (id int primary key, a int, constraint c check (a > 0), constraint f foreign key (a) references p (id));
insert into p values (1);
insert into t values (1, 1);
-- to
create table p (id int primary key);
create table t (id int primary key, x int, constraint c check (x > 0), constraint f foreign key (x) references p (id));
-- rename column|otter_alter.t|a|x
-- check select id from t => 1
--- a table gets another name
-- from
create table t (id int primary key, a int, foreign key (a) references t (id), check (a > 0));
insert into t values (1, 1);
create table c (a int, constraint f foreign key (a) references t (id));
create view v as select t.id, t.a from t;
create view w as select x.id from v x join t on t.id = x.id;
create trigger tr before insert on t for each row set new.a = 1;
-- to
create table `t 2` (id int primary key, a int, foreign key (a) references `t 2` (id), check (a > 0));
create table c (a int, constraint f foreign key (a) references `t 2` (id));
create view v as select `t 2`.id, `t 2`.a from `t 2`;
create view w as select x.id from v x join `t 2` on `t 2`.id = x.id;
create trigger tr before insert on `t 2` for each row set new.a = 1;
-- rename table|otter_alter.t|otter_alter.t 2
-- check select id from w => 1
--- a table gets another name and more
-- only mysql
-- from
create table t (id int primary key, a int);
insert into t values (1, 1);
-- to
create table u (id int primary key, a bigint, b int) comment 'x';
-- rename table|otter_alter.t|otter_alter.u
-- steps 1
--- a table gets another name and more on MariaDB, which would keep the old one
-- only maria
-- from
create table `t 1` (id int primary key, a int);
insert into `t 1` values (1, 1);
-- to
create table u (id int primary key, a bigint, b int) comment 'x';
-- rename table|otter_alter.t 1|otter_alter.u
-- steps 2
--- tables change places
-- from
create table a (x int);
create table b (y int);
create table c (z int);
insert into a values (1);
-- to
create table b (x int);
create table c (y int, more int);
create table a (z int);
-- rename table|otter_alter.a|otter_alter.b
-- rename table|otter_alter.b|otter_alter.c
-- rename table|otter_alter.c|otter_alter.a
--- a table takes the name of one that goes
-- from
create table a (x int);
create table b (y int);
insert into a values (1);
-- to
create table b (x int);
-- rename table|otter_alter.a|otter_alter.b
-- one-way
--- a view becomes a table
-- from
create view v as select 1 as a;
-- to
create table v (a int);
--- views
-- both
create table t (a int, b int);
insert into t values (1, 2);
-- from
create view v as select a from t;
create view w as select a from v;
create view x as select b from t;
create view gone as select 1 as `one`;
-- to
create view v as select a, b from t where b > 0;
create algorithm = merge sql security invoker view w as select a, b from v with local check option;
create view x as select b from t;
create view y (`a b`, c) as select a, b from w;
-- check select b from x => 2
-- lacks `otter_alter`.`x`
--- a view gets another name
-- both
create table t (a int, b int);
-- from
create view v as select a, b from t;
create view w as select v.a from v;
-- to
create view `v 2` as select a, b from t;
create view w as select `v 2`.a from `v 2`;
-- rename view|otter_alter.v|otter_alter.v 2
--- routines
-- from
create function f(a int) returns int deterministic return a + 1;
create procedure p(in a int, out b int) begin set b = a; end;
create procedure said() comment 'Old' select 1;
create procedure stays() select ';';
create function gone() returns int no sql return 1;
-- to
create function f(a bigint, b int) returns varchar(20) deterministic return concat(a, b);
create procedure p(in a int, out b int) sql security invoker begin declare c int; set c = a; set b = c + 1; end;
create procedure said() comment 'It''s new' select 1;
create procedure stays() select ';';
create function made() returns int no sql return 1;
-- lacks `stays`
-- has ALTER PROCEDURE `otter_alter`.`said` COMMENT 'It''s new'
--- the mode of a routine stays its own
-- from
create procedure p() select 1;
create function f() returns int deterministic return 1;
-- to
set sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT';
create procedure p() select "a" || 'b' from (select 1 as a) x;
set sql_mode = '';
create function f() returns int deterministic return 2;
set sql_mode = default;
--- a routine gets another name
-- from
create function f(a int) returns int deterministic return a + 1;
create view v as select otter_alter.f(1) as a;
-- to
create function `f 2`(a int) returns int deterministic return a + 1;
create view v as select otter_alter.`f 2`(1) as a;
-- rename function|otter_alter.f|otter_alter.f 2|int
-- check select a from v => 2
--- triggers and their order
-- from
create table t (a int, b varchar(100) default '');
create trigger one before insert on t for each row set new.b = concat(new.b, '1');
create trigger two before insert on t for each row set new.b = concat(new.b, '2');
create trigger three before insert on t for each row set new.b = concat(new.b, '3');
create trigger later after insert on t for each row set @a = 1;
create trigger gone before delete on t for each row set @a = 1;
-- to
create table t (a int, b varchar(100) default '');
create trigger one before insert on t for each row set new.b = concat(new.b, 'one');
create trigger three before insert on t for each row set new.b = concat(new.b, '3');
create trigger middle before insert on t for each row set new.b = concat(new.b, '-');
create trigger two before insert on t for each row set new.b = concat(new.b, '2');
create trigger later before update on t for each row set @a = 2;
--- a trigger for a new column
-- from
create table t (a int);
create trigger tr before insert on t for each row set new.a = 1;
-- to
create table t (b int);
create trigger tr before insert on t for each row set new.b = 1;
--- events
-- from
create event e on schedule every 1 day starts '2030-01-01 00:00:00' disable comment 'Old' do set @a = 1;
create event said on schedule every 1 day starts '2030-01-01 00:00:00' comment 'Old' do set @a = 1;
create event gone on schedule at '2037-01-01 00:00:00' do set @a = 1;
-- to
create event e on schedule every 2 hour starts '2031-01-01 00:00:00' ends '2032-01-01 00:00:00' on completion preserve do begin set @a = 1; set @b = 2; end;
create event said on schedule every 1 day starts '2030-01-01 00:00:00' comment 'It''s new' do set @a = 1;
create event made on schedule at '2037-01-01 00:00:00' do set @a = 1;
--- an event gets another name
-- from
create event e on schedule every 1 day starts '2030-01-01 00:00:00' do set @a = 1;
-- to
create event `e 2` on schedule every 1 day starts '2030-01-01 00:00:00' do set @a = 1;
-- rename event|otter_alter.e|otter_alter.e 2
--- options of a table
-- from
create table t (a int, b varchar(50)) engine = InnoDB row_format = compact stats_persistent = 1 max_rows = 100 comment 'Old';
create table m (a int, b varchar(5), key (a)) engine = MyISAM checksum = 1 pack_keys = 1 delay_key_write = 1;
insert into m values (1, 'x');
-- to
create table t (a int, b varchar(50)) engine = InnoDB row_format = dynamic stats_auto_recalc = 0;
create table m (a int, b varchar(5), key (a)) engine = InnoDB;
-- check select * from m => 1,x
--- partitions
-- from
create table a (id int not null, d date) partition by range (id) (partition p0 values less than (10), partition p1 values less than (20));
create table b (id int, d date) partition by hash (id) partitions 3;
create table c (id int);
create table d (id int, x int) partition by list (id) (partition p0 values in (1, 2), partition p1 values in (3));
insert into a values (1, null), (11, null);
insert into b values (1, null);
insert into c values (1);
insert into d values (1, 1);
-- to
create table a (id int not null, d date) partition by range (id) (partition p0 values less than (10), partition p1 values less than (20), partition p2 values less than maxvalue);
create table b (id int, d date);
create table c (id int) partition by key (id) partitions 2;
create table d (id int, x int, y int) partition by list (id) (partition p0 values in (1, 2, 3), partition p1 values in (4));
-- check select count(*) from a => 2
-- check select id from d => 1
-- has ADD PARTITION
--- a renamed column that partitions go by
-- from
create table t (a int not null, b int) partition by range (a) (partition a values less than (10), partition b values less than maxvalue);
insert into t values (1, 2);
-- to
create table t (`x y` int not null, b int) partition by range (`x y`) (partition a values less than (10), partition b values less than maxvalue);
-- rename column|otter_alter.t|a|x y
-- check select b from t => 2
--- sequences
-- only maria
-- from
create sequence s start with 5 increment by 2 comment 'Old';
create sequence old_name;
create sequence gone;
create table t (a int default nextval(otter_alter.old_name), b int);
-- to
create sequence s start with 5 increment by 3 maxvalue 1000 cache 5 cycle comment 'New';
create sequence `new name`;
create sequence made as smallint;
create table t (a int default nextval(otter_alter.`new name`), b int);
-- rename sequence|otter_alter.old_name|otter_alter.new name
--- history of rows
-- only maria
-- from
create table t (a int, b int);
create table u (a int, b int) with system versioning;
create table w (a int, b int) with system versioning;
insert into t values (1, 2);
-- to
create table t (a int, b int) with system versioning;
create table u (a int, b bigint, c int) with system versioning;
create table w (a int, b int);
-- check select a, b from t => 1,2
--- names that try to break out
-- from
create table `a``b; --` (`x'y` int, `/* z` int, `sel"ect` varchar(20), key `x'y` (`x'y`), constraint `it's` check (`x'y` > 0));
create trigger `t``r` before insert on `a``b; --` for each row set new.`/* z` = 1;
-- to
create table `a``b; --` (`y'x` int, `/* z` bigint comment '*/ '';', `sel"ect` varchar(20) default 'a\\''b', key `x'y` (`y'x`), constraint `it's` check (`y'x` > 1));
create trigger `t``r` before insert on `a``b; --` for each row set new.`/* z` = 2;
-- rename column|otter_alter.a`b; --|x'y|y'x
--- a virtual column moves another one over
-- from
create table t (a int, b bigint, c bigint generated always as (b + 1) virtual);
insert into t (a, b) values (1, 2);
-- to
create table t (d bigint generated always as (b + 1) virtual, a int, b bigint, c bigint generated always as (b + 1) virtual);
-- check select c, d from t => 3,3
-- warns Copies the whole table

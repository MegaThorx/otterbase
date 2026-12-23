create table shop.virtual (
  a int constraint "a is set" not null,
  b int generated always as (a * 2) virtual,
  c int,
  d int not null no inherit,
  during daterange,
  constraint relaxed check (a > 0) not enforced,
  primary key (a, during without overlaps)
);
alter table shop.virtual add constraint "c is set" not null c not valid;
create table shop.during (a int, during daterange,
  foreign key (a, period during) references shop.virtual);
create table shop.base (x int constraint base_x not null, y int);
create table shop.derived (y int constraint "own y" not null) inherits (shop.base);

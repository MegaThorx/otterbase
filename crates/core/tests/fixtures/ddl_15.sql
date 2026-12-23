create table shop.nulls (a int, b int, unique nulls not distinct (a));
create unique index nulls_b on shop.nulls (b) nulls not distinct;
create view shop.invoker with (security_invoker = true, check_option = cascaded) as
  select * from shop.nulls;
create publication parts for table shop.customers (id, name) where (id > 5);
create publication schemas for tables in schema "Odd ""Names""", table shop.nulls;
create unlogged sequence shop.unlogged;
create table shop.pairs_of (a int, b int, primary key (a, b));
create table shop.sets (a int, b int, foreign key (a, b) references shop.pairs_of
  on delete set null (b));

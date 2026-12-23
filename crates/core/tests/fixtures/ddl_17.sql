grant maintain on shop.legacy to otterbase_ddl_reader;
create table shop.numbered (id int generated always as identity, day date) partition by range (day);
create table shop.numbered_1 partition of shop.numbered for values from (minvalue) to (maxvalue);

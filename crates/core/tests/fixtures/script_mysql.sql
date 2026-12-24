-- A script as people and tools write them. No statement has a mistake.
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
/*M!100616 SET @OLD_NOTE_VERBOSITY=@@NOTE_VERBOSITY, NOTE_VERBOSITY=0 */;
DROP TABLE IF EXISTS `stock`;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `stock` (
  `id` int NOT NULL AUTO_INCREMENT,
  `from` varchar(10) DEFAULT ',)',
  `price` decimal(10,2) /*!80016 CHECK (`price` > 0) */,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='it''s "all"; here';
LOCK TABLES `stock` WRITE;
/*!40000 ALTER TABLE `stock` DISABLE KEYS */;
INSERT INTO `stock` VALUES (1,'a\'b;',1.50),(2,"say \"x\"",NULL),(3,'C:\\',.5);
INSERT INTO stock (id, `from`) VALUES (4, _binary 'ab\0'), (5, 0x4142), (6, X'41');
/*!40000 ALTER TABLE `stock` ENABLE KEYS */;
UNLOCK TABLES;
REPLACE INTO `stock` (`id`, `price`) SELECT id, price * 2 FROM stock WHERE id < 3;
select /*!80000 id, */ price from stock;
select SQL_NO_CACHE s.price + /*!50000 1 + */ 2 from stock s;

DELIMITER $$
DROP PROCEDURE IF EXISTS fill $$
CREATE DEFINER=`root`@`%` PROCEDURE fill(IN how_many INT, OUT done INT)
    MODIFIES SQL DATA
    COMMENT 'fills; it'
BEGIN
    DECLARE i INT DEFAULT 0;
    DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET done = -1;
    again: WHILE i < how_many DO
        SET i = i + 1;
        IF i MOD 7 = 0 THEN ITERATE again; ELSEIF i > 100 THEN LEAVE again; END IF;
        INSERT INTO stock (price) VALUES (i);
    END WHILE again;
    SELECT count(*) INTO done FROM stock;
END $$
CREATE FUNCTION dearest() RETURNS decimal(10,2) READS SQL DATA
BEGIN
    DECLARE result decimal(10,2);
    SELECT max(price) INTO result FROM stock;
    RETURN ifnull(result, 0);
END$$
CREATE TRIGGER stock_checked BEFORE INSERT ON stock FOR EACH ROW
BEGIN
    IF NEW.price < 0 THEN
        SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'too cheap';
    END IF;
    SET NEW.`from` = coalesce(NEW.`from`, 'x');
END$$
CREATE EVENT IF NOT EXISTS clean_up ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00'
    ON COMPLETION PRESERVE DISABLE DO
BEGIN
    DELETE FROM stock WHERE price IS NULL;
END$$
DELIMITER ;

DELIMITER //
create procedure quoted() select ";", '//', `from` from stock //
delimiter ;
CALL fill(10, @done);
SELECT @done, dearest(), upper(`from`) as `from` from stock;
start transaction read only;
savepoint a;
rollback to savepoint a;
commit and chain;
prepare again from 'select ? + 1';
execute again using @done;
deallocate prepare again;
rename table stock to old_stock, old_stock to stock;
truncate table stock;
create index by_price on stock (price desc);
create unique index one on stock ((price + 1));
grant select, insert (id) on otter.* to 'somebody'@'localhost';
flush privileges;
analyze table stock;
check table stock extended;
show full columns from stock where Field like 'p%';
show variables like 'sql_mode';
explain stock;
desc stock price;
handler stock open;
kill query 1;
set names utf8mb4 collate utf8mb4_bin;
set session transaction isolation level read committed;
set @@session.group_concat_max_len = 10000, @x = (select count(*) from stock);
set password = 'x';
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
source other.sql

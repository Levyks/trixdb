-- A procedure and a trigger, written as for the mysql client.
DROP TABLE IF EXISTS stock, stock_log;
DROP PROCEDURE IF EXISTS sell;

CREATE TABLE stock (item VARCHAR(30) PRIMARY KEY, left_over INT NOT NULL);
CREATE TABLE stock_log (id INT AUTO_INCREMENT PRIMARY KEY, item VARCHAR(30), was INT, now_is INT);
INSERT INTO stock VALUES ('lamp', 3), ('chair', 12);

DELIMITER //
CREATE TRIGGER remember AFTER UPDATE ON stock FOR EACH ROW
BEGIN
    INSERT INTO stock_log (item, was, now_is) VALUES (OLD.item, OLD.left_over, NEW.left_over);
END //

CREATE PROCEDURE sell(IN what VARCHAR(30), IN amount INT)
BEGIN
    IF (SELECT left_over FROM stock WHERE item = what) < amount THEN
        SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'Not enough left';
    END IF;
    UPDATE stock SET left_over = left_over - amount WHERE item = what;
END //
DELIMITER ;

CALL sell('lamp', 2);
CALL sell('chair', 5);
SELECT * FROM stock_log;

-- This one fails, with MySQL's error.
CALL sell('lamp', 2);

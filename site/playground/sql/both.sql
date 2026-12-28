-- One database, two dialects: this table is made in MySQL's SQL.
-- Then switch to Oracle above the editor and run:
--     SELECT name, NVL(price, 0) AS price FROM products WHERE ROWNUM <= 2;
DROP TABLE IF EXISTS products;
CREATE TABLE products (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40), price DECIMAL(8, 2));
INSERT INTO products (name, price) VALUES ('Tea', 4.50), ('Coffee', NULL), ('Cocoa', 6.00);
SELECT * FROM products;

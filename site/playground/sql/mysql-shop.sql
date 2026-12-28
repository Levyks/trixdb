-- A small shop, in MySQL's SQL. Change anything and run it again.
DROP TABLE IF EXISTS orders, customers;

CREATE TABLE customers (
    id      INT AUTO_INCREMENT PRIMARY KEY,
    name    VARCHAR(80) NOT NULL,
    country CHAR(2) NOT NULL DEFAULT 'BR'
);

CREATE TABLE orders (
    id          BIGINT AUTO_INCREMENT PRIMARY KEY,
    customer_id INT NOT NULL,
    total       DECIMAL(10, 2) NOT NULL,
    placed_on   DATE NOT NULL,
    FOREIGN KEY (customer_id) REFERENCES customers (id),
    KEY by_customer (customer_id, placed_on)
);

INSERT INTO customers (name, country) VALUES ('Ana', 'BR'), ('Bruno', 'BR'), ('Chloé', 'FR');
INSERT INTO orders (customer_id, total, placed_on) VALUES
    (1, 120.50, '2026-01-10'), (1, 80.00, '2026-02-03'),
    (2, 15.90, '2026-02-11'), (3, 310.00, '2026-02-20'), (3, 45.25, '2026-03-01');

SELECT c.name, COUNT(*) AS orders, SUM(o.total) AS spent,
       GROUP_CONCAT(DATE_FORMAT(o.placed_on, '%d %b') ORDER BY o.placed_on SEPARATOR ', ') AS days
FROM customers c
JOIN orders o ON o.customer_id = c.id
GROUP BY c.id, c.name
ORDER BY spent DESC;

SELECT placed_on, total,
       SUM(total) OVER (ORDER BY placed_on) AS so_far
FROM orders;

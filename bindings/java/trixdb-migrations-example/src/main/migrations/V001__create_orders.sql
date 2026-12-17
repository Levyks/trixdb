CREATE TABLE orders (
    id BIGINT PRIMARY KEY,
    customer VARCHAR(64) NOT NULL,
    total DECIMAL(12,2) NOT NULL
);

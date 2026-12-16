CREATE TABLE orders (
    id NUMBER(19) PRIMARY KEY,
    customer VARCHAR2(64) NOT NULL,
    total NUMBER(12,2) NOT NULL
);

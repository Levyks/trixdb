# Ported from dbsaci tests/corpus/hr_schema.sql by review/oracle/tools/port_corpus.py.

-- fixture: CREATE TABLE hr_regions (region_id NUMBER(10) PRIMARY KEY, region_name VARCHAR2(25) NOT NULL)
-- fixture: CREATE TABLE hr_countries (country_id CHAR(2) PRIMARY KEY, country_name VARCHAR2(40), region_id NUMBER(10) REFERENCES hr_regions(region_id))
-- fixture: CREATE TABLE hr_departments (department_id NUMBER(10) PRIMARY KEY, department_name VARCHAR2(30) NOT NULL, manager_id NUMBER(10))
-- fixture: CREATE TABLE hr_employees (employee_id NUMBER(10) PRIMARY KEY, first_name VARCHAR2(20), last_name VARCHAR2(25) NOT NULL, email VARCHAR2(25) NOT NULL, hire_date DATE NOT NULL, job_id VARCHAR2(10) NOT NULL, salary NUMBER(8,2), department_id NUMBER(10) REFERENCES hr_departments(department_id))
-- fixture: INSERT INTO hr_regions VALUES (1, 'Europe')
-- fixture: INSERT INTO hr_regions VALUES (2, 'Americas')
-- fixture: INSERT INTO hr_countries VALUES ('DE', 'Germany', 1)
-- fixture: INSERT INTO hr_countries VALUES ('US', 'United States of America', 2)
-- fixture: INSERT INTO hr_departments VALUES (10, 'Administration', 200)
-- fixture: INSERT INTO hr_departments VALUES (50, 'Shipping', 121)
-- fixture: INSERT INTO hr_departments VALUES (80, 'Sales', 145)
-- fixture: INSERT INTO hr_employees VALUES (100, 'Steven', 'King', 'SKING', DATE '2003-06-17', 'AD_PRES', 24000, 10)
-- fixture: INSERT INTO hr_employees VALUES (101, 'Neena', 'Kochhar', 'NKOCHHAR', DATE '2005-09-21', 'AD_VP', 17000, 10)
-- fixture: INSERT INTO hr_employees VALUES (121, 'Adam', 'Fripp', 'AFRIPP', DATE '2005-04-10', 'ST_MAN', 8200, 50)
-- fixture: INSERT INTO hr_employees VALUES (145, 'John', 'Russell', 'JRUSSEL', DATE '2004-10-01', 'SA_MAN', 14000, 80)

-- case: hr_employee_count
-- source: hr_schema::hr_employee_count
SELECT COUNT(*) FROM hr_employees
-- expect:
4
-- end

-- case: hr_president_salary
-- source: hr_schema::hr_president_salary
SELECT salary FROM hr_employees WHERE last_name = 'King'
-- expect:
24000
-- end

-- case: hr_join_department
-- source: hr_schema::hr_join_department
SELECT e.last_name, d.department_name FROM hr_employees e JOIN hr_departments d ON d.department_id = e.department_id WHERE e.employee_id = 100
-- expect:
King | Administration
-- end

-- case: hr_nvl_commission_style
-- source: hr_schema::hr_nvl_commission_style
SELECT NVL(salary, 0) FROM hr_employees WHERE employee_id = 100
-- expect:
24000
-- end

-- case: hr_decode_job
-- source: hr_schema::hr_decode_job
SELECT DECODE(job_id, 'AD_PRES', 'President', 'Other') FROM hr_employees WHERE employee_id = 100
-- expect:
President
-- end

-- case: hr_insert_and_rollback
-- source: hr_schema::hr_insert_and_rollback
INSERT INTO hr_employees (employee_id, first_name, last_name, email, hire_date, job_id, salary, department_id) VALUES (200, 'Jennifer', 'Whalen', 'JWHALEN', DATE '2003-09-17', 'AD_ASST', 4400, 10)
-- rowcount: 1
-- end

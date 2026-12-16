# Shared baseline fixture for the ported sybil corpus.
# Logical user/schema: corpus (Oracle-visible CORPUS). Execute once before all groups.
CREATE TABLE teams (id NUMBER PRIMARY KEY, name VARCHAR2(255) NOT NULL);
CREATE TABLE people (
  id NUMBER PRIMARY KEY,
  name VARCHAR2(255) NOT NULL,
  team_id NUMBER REFERENCES teams(id)
);
INSERT INTO teams (id, name) VALUES (1, 'Engineering');
INSERT INTO teams (id, name) VALUES (2, 'Sales');
INSERT INTO teams (id, name) VALUES (3, 'Marketing');
INSERT INTO people (id, name, team_id) VALUES (1, 'Ada', 1);
INSERT INTO people (id, name, team_id) VALUES (2, 'Grace', 1);
INSERT INTO people (id, name, team_id) VALUES (3, 'Linus', 2);
INSERT INTO people (id, name, team_id) VALUES (4, 'Margaret', NULL);
COMMIT;

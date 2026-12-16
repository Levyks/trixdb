# MySQL 8.4 corpus: bulk LOAD DATA and SELECT INTO OUTFILE paths.

-- case: load_data_infile_missing_file
LOAD DATA INFILE '/nonexistent/trixdb-load.txt' INTO TABLE teams
-- differential
-- end

-- case: load_data_infile_fields_options
LOAD DATA INFILE '/nonexistent/trixdb-load.txt' INTO TABLE teams FIELDS TERMINATED BY ',' OPTIONALLY ENCLOSED BY '"' LINES TERMINATED BY '\n' IGNORE 1 LINES
-- differential
-- end

-- case: load_data_infile_replace
LOAD DATA INFILE '/nonexistent/trixdb-load.txt' REPLACE INTO TABLE teams
-- differential
-- end

-- case: load_data_infile_ignore
LOAD DATA INFILE '/nonexistent/trixdb-load.txt' IGNORE INTO TABLE teams
-- differential
-- end

-- case: load_data_infile_character_set
LOAD DATA INFILE '/nonexistent/trixdb-load.txt' CHARACTER SET utf8mb4 INTO TABLE teams (id, name)
-- differential
-- end

-- case: load_data_infile_escaped_by
LOAD DATA INFILE '/nonexistent/trixdb-load.txt' INTO TABLE teams FIELDS ESCAPED BY '\\'
-- differential
-- end

-- case: load_data_xml_missing_file
LOAD XML INFILE '/nonexistent/trixdb-load.xml' INTO TABLE teams
-- differential
-- end

-- case: select_into_outfile_rejected
SELECT id, name FROM teams INTO OUTFILE '/nonexistent/trixdb-out.txt'
-- differential
-- end

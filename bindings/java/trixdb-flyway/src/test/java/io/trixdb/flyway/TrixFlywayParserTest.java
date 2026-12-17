package io.trixdb.flyway;

import java.io.Reader;
import java.io.StringReader;
import java.util.ArrayList;
import java.util.List;
import org.flywaydb.core.api.configuration.ClassicConfiguration;
import org.flywaydb.core.api.resource.LoadableResource;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParsingContext;
import org.flywaydb.core.internal.sqlscript.SqlStatement;
import org.flywaydb.core.internal.sqlscript.SqlStatementIterator;
import org.flywaydb.database.mysql.MySQLParser;
import org.flywaydb.database.oracle.OracleParser;
import org.junit.jupiter.api.Test;

import static org.junit.jupiter.api.Assertions.*;

/**
 * Parser-boundary tests for the Flyway integration. These assert vendor parser
 * delegation and statement splitting independently of whether the TrixDB
 * engine supports the parsed object kind.
 */
class TrixFlywayParserTest {

    private static LoadableResource resource(String filename, String sql) {
        return new LoadableResource() {
            @Override
            public Reader read() {
                return new StringReader(sql);
            }

            @Override
            public String getAbsolutePath() {
                return filename;
            }

            @Override
            public String getAbsolutePathOnDisk() {
                return filename;
            }

            @Override
            public String getFilename() {
                return filename;
            }

            @Override
            public String getRelativePath() {
                return filename;
            }
        };
    }

    private static List<String> parse(Parser parser, String filename, String sql) {
        List<String> statements = new ArrayList<>();
        try (SqlStatementIterator iterator = parser.parse(resource(filename, sql))) {
            SqlStatement statement;
            while ((statement = iterator.next()) != null) {
                statements.add(statement.getSql().trim());
            }
        }
        return statements;
    }

    @Test
    void delegatesProfilesToVendorParsers() {
        TrixDatabaseType type = new TrixDatabaseType();
        ClassicConfiguration mysql = new ClassicConfiguration();
        mysql.setUrl("jdbc:trixdb:mem:?dialect=mysql");
        assertInstanceOf(MySQLParser.class,
                type.createParser(mysql, null, new ParsingContext()));

        ClassicConfiguration oracle = new ClassicConfiguration();
        oracle.setUrl("jdbc:trixdb:mem:?dialect=oracle");
        assertInstanceOf(OracleParser.class,
                type.createParser(oracle, null, new ParsingContext()));
    }

    @Test
    void mysqlParserHonorsDelimiterChangesAndBoundaries() {
        TrixDatabaseType type = new TrixDatabaseType();
        ClassicConfiguration config = new ClassicConfiguration();
        config.setUrl("jdbc:trixdb:mem:?dialect=mysql");
        Parser parser = type.createParser(config, null, new ParsingContext());
        String script = """
                CREATE TABLE before_delim (id BIGINT);
                DELIMITER $$
                CREATE PROCEDURE p_delim()
                BEGIN
                  INSERT INTO x VALUES (';');
                  /* internal comment ; */
                  SELECT '$$';
                END$$
                DELIMITER ;
                INSERT INTO after_delim VALUES (1);
                """;
        List<String> statements = parse(parser, "V1__delimiter.sql", script);
        assertEquals(3, statements.size(), statements.toString());
        assertTrue(statements.get(0).toLowerCase().startsWith("create table before_delim"));
        String procedure = statements.get(1).toLowerCase();
        assertTrue(procedure.contains("create procedure p_delim"), procedure);
        assertTrue(procedure.contains("insert into x values (';')"), procedure);
        assertTrue(procedure.contains("/* internal comment ; */"), procedure);
        assertTrue(procedure.contains("end"), procedure);
        assertFalse(statements.get(2).toLowerCase().contains("delimiter"), statements.get(2));
        assertTrue(statements.get(2).toLowerCase().startsWith("insert into after_delim"));
    }

    @Test
    void oracleParserHonorsSlashTerminatedPlsqlBlocks() {
        TrixDatabaseType type = new TrixDatabaseType();
        ClassicConfiguration config = new ClassicConfiguration();
        config.setUrl("jdbc:trixdb:mem:?dialect=oracle");
        Parser parser = type.createParser(config, null, new ParsingContext());
        String script = """
                CREATE TABLE before_plsql (id NUMBER);
                CREATE OR REPLACE PROCEDURE p_plsql AS
                BEGIN
                  INSERT INTO x VALUES (1);
                  -- internal comment ;
                  INSERT INTO x VALUES (2);
                END;
                /
                INSERT INTO after_plsql VALUES (1);
                """;
        List<String> statements = parse(parser, "V1__plsql.sql", script);
        assertEquals(3, statements.size(), statements.toString());
        assertTrue(statements.get(0).toLowerCase().startsWith("create table before_plsql"));
        String block = statements.get(1).toLowerCase();
        assertTrue(block.contains("create or replace procedure p_plsql"), block);
        assertTrue(block.contains("insert into x values (1);"), block);
        assertTrue(block.contains("-- internal comment ;"), block);
        assertTrue(block.contains("insert into x values (2);"), block);
        assertFalse(statements.get(2).contains("/"), statements.get(2));
        assertTrue(statements.get(2).toLowerCase().startsWith("insert into after_plsql"));
    }
}

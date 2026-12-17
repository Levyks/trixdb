package io.trixdb.springtest;

import io.trixdb.jdbc.TrixDataSource;
import java.nio.file.Path;
import org.flywaydb.core.Flyway;
import org.flywaydb.core.api.FlywayException;
import org.flywaydb.core.api.output.MigrateResult;

/**
 * External-process helper for the file-backed Flyway restart test. Runs one
 * independent JVM operation against the same file store.
 */
public final class FlywayFileProcessMain {
    public static void main(String[] args) {
        if (args.length != 3) {
            System.err.println("usage: <migrate|repair-migrate|validate|migrate-expect-fail> <url> <dir>");
            System.exit(2);
        }
        String mode = args[0];
        String url = args[1];
        Path dir = Path.of(args[2]).toAbsolutePath();
        try (TrixDataSource ds = new TrixDataSource(url)) {
            Flyway fw = Flyway.configure()
                    .dataSource(ds)
                    .locations("filesystem:" + dir)
                    .load();
            switch (mode) {
                case "migrate" -> {
                    MigrateResult result = fw.migrate();
                    System.out.println("migrated=" + result.migrationsExecuted
                            + " target=" + result.targetSchemaVersion);
                }
                case "repair-migrate" -> {
                    fw.repair();
                    MigrateResult result = fw.migrate();
                    System.out.println("migrated=" + result.migrationsExecuted
                            + " target=" + result.targetSchemaVersion);
                }
                case "validate" -> {
                    fw.validate();
                    System.out.println("validated");
                }
                case "migrate-expect-fail" -> {
                    try {
                        fw.migrate();
                        System.out.println("unexpected-success");
                        System.exit(3);
                    } catch (FlywayException expected) {
                        System.out.println("failed=" + expected.getMessage());
                    }
                }
                default -> {
                    System.err.println("unknown mode: " + mode);
                    System.exit(2);
                }
            }
        } catch (Throwable t) {
            System.err.println("error=" + t);
            t.printStackTrace(System.err);
            System.exit(1);
        }
    }
}

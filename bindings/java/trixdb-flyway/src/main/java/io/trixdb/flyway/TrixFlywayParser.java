package io.trixdb.flyway;

import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParsingContext;

/**
 * Standard SQL script parser for TrixDB Flyway migrations.
 */
final class TrixFlywayParser extends Parser {
    TrixFlywayParser(Configuration configuration, ParsingContext parsingContext) {
        super(configuration, parsingContext, 2);
    }
}

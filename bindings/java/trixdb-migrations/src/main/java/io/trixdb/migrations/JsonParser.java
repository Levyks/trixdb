package io.trixdb.migrations;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Small strict JSON parser for the migration manifest. It accepts objects,
 * arrays, strings, integers, booleans and null, rejects duplicate object keys
 * and limits nesting depth. No external dependency is required.
 */
final class JsonParser {
    private static final int MAX_DEPTH = 32;

    private final String input;
    private int position;

    private JsonParser(String input) {
        this.input = input;
    }

    static Object parse(String input) throws MigrationResourceException {
        JsonParser parser = new JsonParser(input);
        parser.skipWhitespace();
        Object value = parser.parseValue(0);
        parser.skipWhitespace();
        if (parser.position != input.length()) {
            throw parser.error("unexpected trailing content");
        }
        return value;
    }

    private Object parseValue(int depth) throws MigrationResourceException {
        if (depth > MAX_DEPTH) {
            throw error("JSON nesting exceeds " + MAX_DEPTH);
        }
        if (position >= input.length()) {
            throw error("unexpected end of JSON input");
        }
        char ch = input.charAt(position);
        return switch (ch) {
            case '{' -> parseObject(depth);
            case '[' -> parseArray(depth);
            case '"' -> parseString();
            case 't' -> parseLiteral("true", Boolean.TRUE);
            case 'f' -> parseLiteral("false", Boolean.FALSE);
            case 'n' -> parseLiteral("null", null);
            default -> {
                if (ch == '-' || (ch >= '0' && ch <= '9')) {
                    yield parseInteger();
                }
                throw error("unexpected character '" + ch + "'");
            }
        };
    }

    private Map<String, Object> parseObject(int depth) throws MigrationResourceException {
        expect('{');
        skipWhitespace();
        Map<String, Object> values = new LinkedHashMap<>();
        if (peek('}')) {
            position++;
            return values;
        }
        while (true) {
            skipWhitespace();
            if (!peek('"')) {
                throw error("expected object key string");
            }
            String key = parseString();
            if (values.containsKey(key)) {
                throw error("duplicate object key \"" + key + "\"");
            }
            skipWhitespace();
            expect(':');
            skipWhitespace();
            Object value = parseValue(depth + 1);
            values.put(key, value);
            skipWhitespace();
            if (peek(',')) {
                position++;
                continue;
            }
            if (peek('}')) {
                position++;
                return values;
            }
            throw error("expected ',' or '}' in object");
        }
    }

    private List<Object> parseArray(int depth) throws MigrationResourceException {
        expect('[');
        skipWhitespace();
        List<Object> values = new ArrayList<>();
        if (peek(']')) {
            position++;
            return values;
        }
        while (true) {
            skipWhitespace();
            values.add(parseValue(depth + 1));
            skipWhitespace();
            if (peek(',')) {
                position++;
                continue;
            }
            if (peek(']')) {
                position++;
                return values;
            }
            throw error("expected ',' or ']' in array");
        }
    }

    private String parseString() throws MigrationResourceException {
        expect('"');
        StringBuilder result = new StringBuilder();
        while (position < input.length()) {
            char ch = input.charAt(position++);
            if (ch == '"') {
                return result.toString();
            }
            if (ch == '\\') {
                if (position >= input.length()) {
                    throw error("unterminated string escape");
                }
                char escape = input.charAt(position++);
                switch (escape) {
                    case '"' -> result.append('"');
                    case '\\' -> result.append('\\');
                    case '/' -> result.append('/');
                    case 'b' -> result.append('\b');
                    case 'f' -> result.append('\f');
                    case 'n' -> result.append('\n');
                    case 'r' -> result.append('\r');
                    case 't' -> result.append('\t');
                    case 'u' -> {
                        if (position + 4 > input.length()) {
                            throw error("incomplete unicode escape");
                        }
                        int codeUnit = 0;
                        for (int i = 0; i < 4; i++) {
                            int digit = Character.digit(input.charAt(position++), 16);
                            if (digit < 0) {
                                throw error("invalid unicode escape");
                            }
                            codeUnit = (codeUnit << 4) | digit;
                        }
                        result.append((char) codeUnit);
                    }
                    default -> throw error("invalid string escape '\\" + escape + "'");
                }
            } else if (ch < 0x20) {
                throw error("unescaped control character in string");
            } else {
                result.append(ch);
            }
        }
        throw error("unterminated string");
    }

    private Object parseLiteral(String literal, Object value) throws MigrationResourceException {
        if (!input.startsWith(literal, position)) {
            throw error("invalid literal");
        }
        position += literal.length();
        return value;
    }

    private Long parseInteger() throws MigrationResourceException {
        int start = position;
        if (peek('-')) {
            position++;
        }
        if (position >= input.length() || !Character.isDigit(input.charAt(position))) {
            throw error("invalid integer");
        }
        int digitsStart = position;
        if (input.charAt(position) == '0') {
            position++;
            if (position < input.length() && Character.isDigit(input.charAt(position))) {
                throw error("leading zero in integer");
            }
        } else {
            while (position < input.length() && Character.isDigit(input.charAt(position))) {
                position++;
            }
        }
        if (position < input.length()) {
            char next = input.charAt(position);
            if (next == '.' || next == 'e' || next == 'E') {
                throw error("fractional or exponent numbers are not supported");
            }
        }
        String raw = input.substring(start, position);
        try {
            return Long.parseLong(raw);
        } catch (NumberFormatException exception) {
            throw error("integer out of range");
        }
    }

    private void skipWhitespace() {
        while (position < input.length()) {
            char ch = input.charAt(position);
            if (ch == ' ' || ch == '\t' || ch == '\n' || ch == '\r') {
                position++;
            } else {
                break;
            }
        }
    }

    private boolean peek(char expected) {
        return position < input.length() && input.charAt(position) == expected;
    }

    private void expect(char expected) throws MigrationResourceException {
        if (!peek(expected)) {
            throw error("expected '" + expected + "'");
        }
        position++;
    }

    private MigrationResourceException error(String message) {
        return new MigrationResourceException(
                "malformed manifest JSON at character " + position + ": " + message);
    }
}

# Ported from dbsaci tests/corpus/ansi_select.sql by review/oracle/tools/port_corpus.py.


-- case: integer_literal
-- source: ansi_select::integer_literal
SELECT 1 FROM DUAL
-- expect:
1
-- end

-- case: string_literal
-- source: ansi_select::string_literal
SELECT 'Oracle' FROM DUAL
-- expect:
Oracle
-- end

-- case: quoted_apostrophe_literal
-- source: ansi_select::quoted_apostrophe_literal
SELECT 'O''Reilly' FROM DUAL
-- expect:
O'Reilly
-- end

-- case: null_literal
-- source: ansi_select::null_literal
SELECT NULL FROM DUAL
-- expect:
NULL
-- end

-- case: addition
-- source: ansi_select::addition
SELECT 1 + 2 FROM DUAL
-- expect:
3
-- end

-- case: subtraction
-- source: ansi_select::subtraction
SELECT 9 - 4 FROM DUAL
-- expect:
5
-- end

-- case: multiplication
-- source: ansi_select::multiplication
SELECT 3 * 7 FROM DUAL
-- expect:
21
-- end

-- case: exact_division
-- source: ansi_select::exact_division
SELECT 20 / 5 FROM DUAL
-- expect:
4
-- end

-- case: fractional_division
-- source: ansi_select::fractional_division
SELECT 7 / 2.0 FROM DUAL
-- expect:
3.5
-- end

-- case: parenthesised_precedence
-- source: ansi_select::parenthesised_precedence
SELECT (2 + 3) * 4 FROM DUAL
-- expect:
20
-- end

-- case: string_concat_operator
-- source: ansi_select::string_concat_operator
SELECT 'ora' || 'cle' FROM DUAL
-- expect:
oracle
-- end

-- case: multi_column_projection
-- source: ansi_select::multi_column_projection
SELECT 'x', 2 + 3, 'y' FROM DUAL
-- expect:
x | 5 | y
-- end

-- case: where_true
-- source: ansi_select::where_true
SELECT 1 FROM DUAL WHERE 1 = 1
-- expect:
1
-- end

-- case: where_false_returns_no_rows
-- source: ansi_select::where_false_returns_no_rows
SELECT 1 FROM DUAL WHERE 1 = 0
-- expect:
-- end

-- case: order_by_desc
-- source: ansi_select::order_by_desc
SELECT name FROM people ORDER BY id DESC
-- expect:
Margaret
Linus
Grace
Ada
-- end

-- case: where_and
-- source: ansi_select::where_and
SELECT name FROM people WHERE id >= 1 AND id <= 2 ORDER BY id
-- expect:
Ada
Grace
-- end

-- case: where_or
-- source: ansi_select::where_or
SELECT name FROM people WHERE id = 1 OR id = 3 ORDER BY id
-- expect:
Ada
Linus
-- end

-- case: where_in_list
-- source: ansi_select::where_in_list
SELECT name FROM people WHERE id IN (2, 4) ORDER BY id
-- expect:
Grace
Margaret
-- end

-- case: where_between
-- source: ansi_select::where_between
SELECT name FROM people WHERE id BETWEEN 2 AND 3 ORDER BY id
-- expect:
Grace
Linus
-- end

-- case: where_like_prefix
-- source: ansi_select::where_like_prefix
SELECT name FROM people WHERE name LIKE 'A%' ORDER BY id
-- expect:
Ada
-- end

-- case: where_is_null
-- source: ansi_select::where_is_null
SELECT name FROM people WHERE team_id IS NULL
-- expect:
Margaret
-- end

-- case: where_is_not_null
-- source: ansi_select::where_is_not_null
SELECT COUNT(*) FROM people WHERE team_id IS NOT NULL
-- expect:
3
-- end

-- case: distinct_values
-- source: ansi_select::distinct_values
SELECT DISTINCT team_id FROM people WHERE team_id IS NOT NULL ORDER BY team_id
-- expect:
1
2
-- end

-- case: column_alias
-- source: ansi_select::column_alias
SELECT name AS who FROM people WHERE id = 1
-- expect:
Ada
-- end

# Oracle (pre-23c) has no boolean in the projection list; DbSaci follows its
# PostgreSQL backend and renders bool as NUMBER 1/0.

-- case: not_in_list
-- source: ansi_select::not_in_list
SELECT name FROM people WHERE id NOT IN (1, 2, 3) ORDER BY id
-- expect:
Margaret
-- end

-- case: concat_number_coerces_to_text
-- source: ansi_select::concat_number_coerces_to_text
SELECT 'id=' || id FROM people WHERE id = 3
-- expect:
id=3
-- end

# Oracle resolves a SELECT-list alias inside an ORDER BY expression; PostgreSQL
# only resolves a bare alias term. The translator substitutes the alias.

-- case: order_by_alias_inside_expression
-- source: ansi_select::order_by_alias_inside_expression
SELECT name nm FROM people ORDER BY LENGTH(nm) DESC, nm
-- expect:
Margaret
Grace
Linus
Ada
-- end

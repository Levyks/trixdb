//! Oracle PL/SQL: the parser and interpreter of anonymous blocks and stored
//! program units, which run against
//! a [`ProceduralHost`], which supplies SQL execution, `DBMS_OUTPUT` and
//! statistics. Constructs outside the implemented grammar fail with an error;
//! nothing is silently skipped. Catalog, data and
//! cursors are reached only through the host.

pub use trixdb_compiler_port::procedure::{
    MaterializedCursor, OutputBuffer, ProceduralHost, StoredCode, UnitIdentity,
};
pub use trixdb_compiler_port::{
    HostCursor, PlsqlOutBind, TriggerEvent, TriggerHeader, TriggerTiming, VarValue,
};

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte == b'#'
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else if first >= 0xC0 {
        2
    } else {
        1
    }
}

pub use staged::{
    CompiledTrigger, call_function_with_host, compile_package_body, compile_subprogram,
    compile_trigger, parse_trigger, run_compiled_trigger, run_trigger, stored_return_type,
    unit_invoker_rights, validate_package_body, with_definition_cause,
};

pub use staged::{execute_block_with_host, try_dbms_metadata_get_ddl};

mod staged {
    use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

    use sqlparser::ast::{
        Expr as AstExpr, FunctionArg, FunctionArgExpr, FunctionArguments, ObjectNamePart,
        SelectItem, SetExpr, Statement as AstStatement, TableFactor, Value as AstValue,
    };
    use sqlparser::dialect::OracleDialect;
    use sqlparser::parser::Parser as SqlParser;
    use trixdb_core::{ColumnMeta, DbError, Decimal, Row, Value};

    use super::{
        HostCursor, PlsqlOutBind, ProceduralHost, TriggerEvent, TriggerHeader, TriggerTiming,
        VarValue, is_word_byte, utf8_len,
    };

    // ------------------------------------------------------------------------
    // Public Host Trait & DBMS_OUTPUT Buffer
    // ------------------------------------------------------------------------

    /// Reconstruct Oracle DDL for `TABLE`, `VIEW`, or `SEQUENCE` using
    /// dictionary views queried through `host` (supports `DBMS_METADATA.GET_DDL`).
    pub fn try_dbms_metadata_get_ddl(
        host: &mut dyn ProceduralHost,
        object_type: &str,
        name: &str,
        schema: Option<&str>,
    ) -> Result<String, DbError> {
        let obj_type = object_type.trim().to_ascii_uppercase();
        let target_schema = schema
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| host.schema_name().to_ascii_uppercase());
        let target_name = name.trim().to_string();

        match obj_type.as_str() {
            "TABLE" => {
                let (_, rows) = host.query_rows(
                    "SELECT column_name, data_type, data_length, data_precision, data_scale, nullable \
                     FROM all_tab_columns \
                     WHERE owner = :1 AND table_name = :2 \
                     ORDER BY column_id",
                    &[
                        Value::Varchar(target_schema.clone()),
                        Value::Varchar(target_name.clone()),
                    ],
                )?;
                if rows.is_empty() {
                    return Err(crate::dialect::oracle::raise::metadata_object_not_found(
                        "TABLE",
                        &target_schema,
                        &target_name,
                    ));
                }
                let mut col_defs = Vec::with_capacity(rows.len());
                for row in &rows {
                    let col_name = value_to_plain_string(&row.values[0]).unwrap_or_default();
                    let data_type = value_to_plain_string(&row.values[1]).unwrap_or_default();
                    let data_len = row.values[2].as_i64_lossless();
                    let prec = row.values[3].as_i64_lossless();
                    let scale = row.values[4].as_i64_lossless();
                    let nullable = value_to_plain_string(&row.values[5]).unwrap_or_default();

                    let type_sql = match data_type.as_str() {
                        "NUMBER" => match (prec, scale) {
                            (Some(p), Some(s)) => format!("NUMBER({p},{s})"),
                            (Some(p), None) => format!("NUMBER({p})"),
                            _ => "NUMBER".to_string(),
                        },
                        "VARCHAR2" | "CHAR" | "NVARCHAR2" | "NCHAR" => match data_len {
                            Some(len) if len > 0 => format!("{data_type}({len})"),
                            _ => data_type,
                        },
                        _ => data_type,
                    };
                    let nn = if nullable == "N" { " NOT NULL" } else { "" };
                    col_defs.push(format!("  \"{col_name}\" {type_sql}{nn}"));
                }
                Ok(format!(
                    "CREATE TABLE \"{target_schema}\".\"{target_name}\" (\n{}\n)",
                    col_defs.join(",\n")
                ))
            }
            "VIEW" => {
                let (_, rows) = host.query_rows(
                    "SELECT text FROM all_views WHERE owner = :1 AND view_name = :2",
                    &[
                        Value::Varchar(target_schema.clone()),
                        Value::Varchar(target_name.clone()),
                    ],
                )?;
                let Some(row) = rows.first() else {
                    return Err(crate::dialect::oracle::raise::metadata_object_not_found(
                        "VIEW",
                        &target_schema,
                        &target_name,
                    ));
                };
                let text = value_to_plain_string(&row.values[0]).unwrap_or_default();
                Ok(format!(
                    "CREATE OR REPLACE VIEW \"{target_schema}\".\"{target_name}\" AS {text}"
                ))
            }
            "SEQUENCE" => {
                let (_, rows) = host.query_rows(
                    "SELECT min_value, max_value, increment_by FROM all_sequences \
                     WHERE sequence_owner = :1 AND sequence_name = :2",
                    &[
                        Value::Varchar(target_schema.clone()),
                        Value::Varchar(target_name.clone()),
                    ],
                )?;
                let Some(row) = rows.first() else {
                    return Err(crate::dialect::oracle::raise::metadata_object_not_found(
                        "SEQUENCE",
                        &target_schema,
                        &target_name,
                    ));
                };
                let min_v = value_to_plain_string(&row.values[0]).unwrap_or_else(|| "1".into());
                let max_v = value_to_plain_string(&row.values[1])
                    .unwrap_or_else(|| "9999999999999999999999999999".into());
                let inc = value_to_plain_string(&row.values[2]).unwrap_or_else(|| "1".into());
                Ok(format!(
                    "CREATE SEQUENCE \"{target_schema}\".\"{target_name}\" INCREMENT BY {inc} MINVALUE {min_v} MAXVALUE {max_v}"
                ))
            }
            other => Err(DbError::Unsupported(format!(
                "DBMS_METADATA.GET_DDL for object type `{other}` is not supported"
            ))),
        }
    }

    // ------------------------------------------------------------------------
    // Staged Lexer (Span-preserving)
    // ------------------------------------------------------------------------

    #[derive(Debug, Clone, PartialEq)]
    enum STokKind {
        Word { upper: String, raw: String },
        QuotedIdent(String),
        Bind(String),
        Str(String),
        Number(String),
        Assign,    // :=
        Arrow,     // =>
        Concat,    // ||
        DotDot,    // ..
        Dot,       // .
        Comma,     // ,
        Semicolon, // ;
        LParen,    // (
        RParen,    // )
        Percent,   // %
        LShift,    // <<
        RShift,    // >>
        Eq,        // =
        Neq,       // <> | != | ^=
        Lt,        // <
        Le,        // <=
        Gt,        // >
        Ge,        // >=
        Plus,      // +
        Minus,     // -
        Star,      // *
        Slash,     // /
        Other(char),
    }

    #[derive(Debug, Clone)]
    struct STok {
        kind: STokKind,
        start: usize,
        end: usize,
    }

    fn q_quote_closer(open: u8) -> u8 {
        match open {
            b'[' => b']',
            b'{' => b'}',
            b'(' => b')',
            b'<' => b'>',
            other => other,
        }
    }

    fn s_lex(sql: &str) -> Result<Vec<STok>, DbError> {
        let bytes = sql.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => i += 1,
                b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                    i += 2;
                    let mut closed = false;
                    while i + 1 < bytes.len() {
                        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            i += 2;
                            closed = true;
                            break;
                        }
                        i += 1;
                    }
                    if !closed {
                        return Err(DbError::Syntax(
                            "unterminated block comment in PL/SQL block".into(),
                        ));
                    }
                }
                // Oracle Q-quote string literal: q'<delim>...<close_delim>'
                b'q' | b'Q' if i + 2 < bytes.len() && bytes[i + 1] == b'\'' => {
                    let start = i;
                    let delim = bytes[i + 2];
                    let closer = q_quote_closer(delim);
                    i += 3;
                    let mut text = String::new();
                    let mut closed = false;
                    while i < bytes.len() {
                        if bytes[i] == closer && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                            i += 2;
                            closed = true;
                            break;
                        }
                        let ch_len = utf8_len(bytes[i]);
                        text.push_str(&sql[i..(i + ch_len).min(sql.len())]);
                        i += ch_len;
                    }
                    if !closed {
                        return Err(DbError::Syntax(
                            "unterminated Q-quoted string in PL/SQL block".into(),
                        ));
                    }
                    out.push(STok {
                        kind: STokKind::Str(text),
                        start,
                        end: i,
                    });
                }
                b'\'' => {
                    let start = i;
                    i += 1;
                    let mut text = String::new();
                    loop {
                        if i >= bytes.len() {
                            return Err(DbError::Syntax(
                                "unterminated string in PL/SQL block".into(),
                            ));
                        }
                        if bytes[i] == b'\'' {
                            if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                                text.push('\'');
                                i += 2;
                            } else {
                                i += 1;
                                break;
                            }
                        } else {
                            let ch_len = utf8_len(bytes[i]);
                            text.push_str(&sql[i..(i + ch_len).min(sql.len())]);
                            i += ch_len;
                        }
                    }
                    out.push(STok {
                        kind: STokKind::Str(text),
                        start,
                        end: i,
                    });
                }
                b'"' => {
                    let start = i;
                    i += 1;
                    let mut ident = String::new();
                    loop {
                        if i >= bytes.len() {
                            return Err(DbError::Syntax(
                                "unterminated quoted identifier in PL/SQL block".into(),
                            ));
                        }
                        if bytes[i] == b'"' {
                            if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                                ident.push('"');
                                i += 2;
                            } else {
                                i += 1;
                                break;
                            }
                        } else {
                            let ch_len = utf8_len(bytes[i]);
                            ident.push_str(&sql[i..(i + ch_len).min(sql.len())]);
                            i += ch_len;
                        }
                    }
                    out.push(STok {
                        kind: STokKind::QuotedIdent(ident),
                        start,
                        end: i,
                    });
                }
                b':' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                    out.push(STok {
                        kind: STokKind::Assign,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b':' => {
                    let start = i;
                    let name_start = i + 1;
                    let mut end = name_start;
                    while end < bytes.len() && is_word_byte(bytes[end]) {
                        end += 1;
                    }
                    if end == name_start {
                        return Err(DbError::Syntax("lone `:` in PL/SQL block".into()));
                    }
                    out.push(STok {
                        kind: STokKind::Bind(sql[name_start..end].to_uppercase()),
                        start,
                        end,
                    });
                    i = end;
                }
                b'=' if i + 1 < bytes.len() && bytes[i + 1] == b'>' => {
                    out.push(STok {
                        kind: STokKind::Arrow,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'|' if i + 1 < bytes.len() && bytes[i + 1] == b'|' => {
                    out.push(STok {
                        kind: STokKind::Concat,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'.' if i + 1 < bytes.len() && bytes[i + 1] == b'.' => {
                    out.push(STok {
                        kind: STokKind::DotDot,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'.' => {
                    out.push(STok {
                        kind: STokKind::Dot,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'<' if i + 1 < bytes.len() && bytes[i + 1] == b'<' => {
                    out.push(STok {
                        kind: STokKind::LShift,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'>' if i + 1 < bytes.len() && bytes[i + 1] == b'>' => {
                    out.push(STok {
                        kind: STokKind::RShift,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'<' if i + 1 < bytes.len() && bytes[i + 1] == b'>' => {
                    out.push(STok {
                        kind: STokKind::Neq,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'!' | b'^' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                    out.push(STok {
                        kind: STokKind::Neq,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'<' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                    out.push(STok {
                        kind: STokKind::Le,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'>' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                    out.push(STok {
                        kind: STokKind::Ge,
                        start: i,
                        end: i + 2,
                    });
                    i += 2;
                }
                b'<' => {
                    out.push(STok {
                        kind: STokKind::Lt,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'>' => {
                    out.push(STok {
                        kind: STokKind::Gt,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'=' => {
                    out.push(STok {
                        kind: STokKind::Eq,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'+' => {
                    out.push(STok {
                        kind: STokKind::Plus,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'-' => {
                    out.push(STok {
                        kind: STokKind::Minus,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'*' => {
                    out.push(STok {
                        kind: STokKind::Star,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'/' => {
                    out.push(STok {
                        kind: STokKind::Slash,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'%' => {
                    out.push(STok {
                        kind: STokKind::Percent,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b';' => {
                    out.push(STok {
                        kind: STokKind::Semicolon,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b'(' => {
                    out.push(STok {
                        kind: STokKind::LParen,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b')' => {
                    out.push(STok {
                        kind: STokKind::RParen,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                b',' => {
                    out.push(STok {
                        kind: STokKind::Comma,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
                _ if b.is_ascii_digit() => {
                    let start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    // Consume decimal point only if NOT `..` and followed by digit
                    if i < bytes.len()
                        && bytes[i] == b'.'
                        && bytes.get(i + 1) != Some(&b'.')
                        && bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit())
                    {
                        i += 1;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                        let exp_pos = i;
                        let mut j = i + 1;
                        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
                            j += 1;
                        }
                        if j < bytes.len() && bytes[j].is_ascii_digit() {
                            while j < bytes.len() && bytes[j].is_ascii_digit() {
                                j += 1;
                            }
                            i = j;
                        } else {
                            i = exp_pos;
                        }
                    }
                    out.push(STok {
                        kind: STokKind::Number(sql[start..i].to_string()),
                        start,
                        end: i,
                    });
                }
                _ if is_word_byte(b) => {
                    let start = i;
                    while i < bytes.len() && is_word_byte(bytes[i]) {
                        i += 1;
                    }
                    let raw = sql[start..i].to_string();
                    let upper = raw.to_uppercase();
                    out.push(STok {
                        kind: STokKind::Word { upper, raw },
                        start,
                        end: i,
                    });
                }
                other => {
                    out.push(STok {
                        kind: STokKind::Other(other as char),
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------------
    // Staged AST
    // ------------------------------------------------------------------------

    /// How a stored subprogram parameter passes its value.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ParamMode {
        In,
        Out,
        InOut,
    }

    #[derive(Debug, Clone)]
    struct ParamDef {
        name: String,
        mode: ParamMode,
        default: Option<PlsqlExpr>,
    }

    /// A parsed stored procedure or function.
    #[derive(Debug, Clone)]
    struct StoredSub {
        name: String,
        is_function: bool,
        params: Vec<ParamDef>,
        return_type: Option<String>,
        block: StagedBlock,
        /// The package qualifier of a package member.
        package: Option<String>,
        /// The stored unit it was loaded from, which decides whose rights it
        /// runs with. `None` for a subprogram that was never loaded from the
        /// catalog.
        unit: Option<super::UnitIdentity>,
    }

    #[derive(Debug, Clone)]
    struct StagedBlock {
        declarations: Vec<StagedDecl>,
        statements: Vec<StagedStmt>,
        /// Where each statement sits in the source that was parsed.
        spans: Vec<trixdb_core::Span>,
        handlers: Vec<ExceptionHandler>,
    }

    #[derive(Debug, Clone)]
    struct ParsedPackage {
        name: String,
        declarations: Vec<StagedDecl>,
        init: Option<StagedBlock>,
        subs: Vec<StoredSub>,
    }

    #[derive(Debug, Clone)]
    struct ParsedPackageSpec {
        name: String,
        declarations: Vec<StagedDecl>,
    }

    #[derive(Debug, Clone)]
    struct CompoundSection {
        timing: TriggerTiming,
        for_each_row: bool,
        block: StagedBlock,
    }

    #[derive(Debug, Clone)]
    struct CompoundProgram {
        declarations: Vec<StagedDecl>,
        sections: Vec<CompoundSection>,
    }

    /// Bound on the definition names a diagnostic carries for the outer
    /// caller (G13.C). The error variant and vendor code are preserved; only
    /// the message gains them.
    const MAX_DEFINITION_CAUSE_CHAIN: usize = 8;

    pub fn with_definition_cause(error: DbError, owner: &str, name: &str) -> DbError {
        let label = format!("{owner}.{name}");
        match error {
            DbError::PlsqlCompile(message)
                if message.matches(" in definition ").count() < MAX_DEFINITION_CAUSE_CHAIN =>
            {
                DbError::PlsqlCompile(format!("{message} in definition {label}"))
            }
            DbError::InvalidObject(message)
                if message.matches(" in definition ").count() < MAX_DEFINITION_CAUSE_CHAIN =>
            {
                DbError::InvalidObject(format!("{message} in definition {label}"))
            }
            other => crate::dialect::oracle::raise::in_definition(other, &label, MAX_DEFINITION_CAUSE_CHAIN),
        }
    }

    #[derive(Debug, Clone)]
    struct CursorParam {
        name: String,
        default: Option<PlsqlExpr>,
    }

    #[derive(Debug, Clone)]
    enum StagedType {
        Scalar,
        RefCursor,
        AnchoredCol { parts: Vec<String> },
        AnchoredRow { parts: Vec<String> },
        CustomType(String),
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CollectionKind {
        Associative,
        Nested,
        Varray,
    }

    #[derive(Debug, Clone)]
    enum StagedDecl {
        Var {
            name: String,
            type_spec: StagedType,
            is_constant: bool,
            not_null: bool,
            default: Option<PlsqlExpr>,
        },
        Cursor {
            name: String,
            params: Vec<CursorParam>,
            select_sql: String,
            for_update: bool,
        },
        Exception {
            name: String,
        },
        PragmaExceptionInit {
            exception_name: String,
            error_code: i64,
        },
        PragmaAutonomousTransaction,
        RecordType {
            name: String,
            fields: Vec<(String, StagedType)>,
        },
        CollectionType {
            name: String,
            kind: CollectionKind,
            max_len: Option<usize>,
        },
    }

    #[derive(Debug, Clone)]
    enum StagedTarget {
        Var(String),
        Field(String, String),
        Index(String, PlsqlExpr),
        Bind(String),
    }

    #[derive(Debug, Clone)]
    struct CallArg {
        name: Option<String>,
        expr: PlsqlExpr,
    }

    #[derive(Debug, Clone)]
    enum CursorSourceSpec {
        InlineQuery(String),
        Named { name: String, args: Vec<PlsqlExpr> },
    }

    #[derive(Debug, Clone)]
    enum TxnOp {
        Commit,
        Rollback(Option<String>),
        Savepoint(String),
    }

    #[derive(Debug, Clone)]
    enum StagedStmt {
        Null,
        Return,
        /// `RETURN expr;` inside a stored function.
        ReturnValue(PlsqlExpr),
        Block(Box<StagedBlock>),
        Assign {
            target: StagedTarget,
            expr: PlsqlExpr,
        },
        If {
            branches: Vec<(PlsqlExpr, Vec<StagedStmt>)>,
            else_branch: Option<Vec<StagedStmt>>,
        },
        Case {
            selector: Option<PlsqlExpr>,
            whens: Vec<(PlsqlExpr, Vec<StagedStmt>)>,
            else_branch: Option<Vec<StagedStmt>>,
        },
        Loop {
            label: Option<String>,
            body: Vec<StagedStmt>,
        },
        While {
            label: Option<String>,
            cond: PlsqlExpr,
            body: Vec<StagedStmt>,
        },
        ForNumeric {
            label: Option<String>,
            var: String,
            reverse: bool,
            low: PlsqlExpr,
            high: PlsqlExpr,
            body: Vec<StagedStmt>,
        },
        ForCursor {
            label: Option<String>,
            var: String,
            cursor: CursorSourceSpec,
            body: Vec<StagedStmt>,
        },
        Exit {
            label: Option<String>,
            when: Option<PlsqlExpr>,
        },
        Continue {
            label: Option<String>,
            when: Option<PlsqlExpr>,
        },
        SelectInto {
            select_sql: String,
            targets: Vec<StagedTarget>,
            bulk_collect: bool,
        },
        OpenFor {
            var: String,
            select_sql: String,
            using_args: Vec<PlsqlExpr>,
            is_dynamic: bool,
        },
        OpenCursor {
            name: String,
            args: Vec<PlsqlExpr>,
        },
        Fetch {
            cursor: String,
            targets: Vec<StagedTarget>,
            bulk_collect: bool,
        },
        Close {
            cursor: String,
        },
        /// DML with `RETURNING ... INTO`; `sql` keeps the `RETURNING` items.
        SqlDmlReturning {
            sql: String,
            targets: Vec<StagedTarget>,
        },
        SqlDml {
            sql: String,
            where_current_of: Option<String>,
        },
        ExecuteImmediate {
            sql_expr: PlsqlExpr,
            into_targets: Vec<StagedTarget>,
            using_args: Vec<PlsqlExpr>,
        },
        Raise {
            exception_name: Option<String>,
        },
        RaiseApplicationError {
            code: PlsqlExpr,
            message: PlsqlExpr,
        },
        ProcCall {
            name: String,
            args: Vec<CallArg>,
        },
        Forall {
            var: String,
            range: ForallRange,
            body: Box<StagedStmt>,
        },
        TxnControl(TxnOp),
    }

    #[derive(Debug, Clone)]
    enum ForallRange {
        Range {
            low: PlsqlExpr,
            high: PlsqlExpr,
            reverse: bool,
        },
        Indices(String),
        Values(String),
    }

    #[derive(Debug, Clone)]
    struct ExceptionHandler {
        names: Vec<String>,
        body: Vec<StagedStmt>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum BinOp {
        Or,
        And,
        Eq,
        Neq,
        Lt,
        Le,
        Gt,
        Ge,
        Add,
        Sub,
        Concat,
        Mul,
        Div,
        Mod,
        Pow,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum UnOp {
        Neg,
        Pos,
        Not,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CursorAttrKind {
        Found,
        NotFound,
        IsOpen,
        RowCount,
    }

    #[derive(Debug, Clone)]
    enum PlsqlExpr {
        Null,
        BoolLit(bool),
        StrLit(String),
        NumLit(String),
        Var(String),
        Field(String, String),
        Bind(String),
        SqlCode,
        SqlErrm(Option<Box<PlsqlExpr>>),
        CursorAttr {
            cursor: String,
            attr: CursorAttrKind,
        },
        Unary(UnOp, Box<PlsqlExpr>),
        Binary(BinOp, Box<PlsqlExpr>, Box<PlsqlExpr>),
        IsNull {
            expr: Box<PlsqlExpr>,
            negated: bool,
        },
        Between {
            expr: Box<PlsqlExpr>,
            low: Box<PlsqlExpr>,
            high: Box<PlsqlExpr>,
            negated: bool,
        },
        InList {
            expr: Box<PlsqlExpr>,
            list: Vec<PlsqlExpr>,
            negated: bool,
        },
        Like {
            expr: Box<PlsqlExpr>,
            pattern: Box<PlsqlExpr>,
            escape: Option<Box<PlsqlExpr>>,
            negated: bool,
        },
        Case {
            selector: Option<Box<PlsqlExpr>>,
            whens: Vec<(PlsqlExpr, PlsqlExpr)>,
            else_expr: Option<Box<PlsqlExpr>>,
        },
        FuncCall {
            name: String,
            args: Vec<PlsqlExpr>,
            raw_sql: String,
        },
        SqlFallback {
            raw_sql: String,
        },
    }

    // ------------------------------------------------------------------------
    // Staged Recursive-Descent Parser
    // ------------------------------------------------------------------------

    struct StagedParser<'a> {
        sql: &'a str,
        tokens: Vec<STok>,
        pos: usize,
        /// Set while parsing a stored function body, where `RETURN` carries a value.
        in_function: bool,
        /// Statements open around the current position.
        open_statements: usize,
        /// Operators and nested expressions read for the outermost expression
        /// open now, which its tree cannot be deeper than.
        expression_size: usize,
        open_expressions: usize,
    }

    /// Operations of one expression.
    const MAX_EXPRESSION_SIZE: usize = 2 * crate::frontend::shape::MAX_DEPTH;

    /// Statements nested in each other, where Oracle allows 255 blocks.
    const MAX_OPEN_STATEMENTS: usize = 64;

    impl<'a> StagedParser<'a> {
        fn new(sql: &'a str) -> Result<Self, DbError> {
            let tokens = s_lex(sql)?;
            Ok(Self {
                sql,
                tokens,
                pos: 0,
                in_function: false,
                open_statements: 0,
                expression_size: 0,
                open_expressions: 0,
            })
        }

        fn peek(&self) -> Option<&STok> {
            self.tokens.get(self.pos)
        }

        fn peek_at(&self, offset: usize) -> Option<&STok> {
            self.tokens.get(self.pos + offset)
        }

        fn peek_word(&self) -> Option<&str> {
            match self.peek().map(|t| &t.kind) {
                Some(STokKind::Word { upper, .. }) => Some(upper.as_str()),
                _ => None,
            }
        }

        fn is_word(&self, kw: &str) -> bool {
            self.peek_word() == Some(kw)
        }

        fn eat_word(&mut self, kw: &str) -> bool {
            if self.is_word(kw) {
                self.pos += 1;
                true
            } else {
                false
            }
        }

        fn expect_word(&mut self, kw: &str) -> Result<(), DbError> {
            if self.eat_word(kw) {
                Ok(())
            } else {
                Err(DbError::Syntax(format!(
                    "expected `{kw}`, found {:?}",
                    self.peek().map(|t| &t.kind)
                )))
            }
        }

        fn expect_semi(&mut self) -> Result<(), DbError> {
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                self.pos += 1;
                Ok(())
            } else {
                Err(DbError::Syntax(format!(
                    "expected `;` in PL/SQL block, found {:?}",
                    self.peek().map(|t| &t.kind)
                )))
            }
        }

        fn next_ident(&mut self) -> Result<String, DbError> {
            let tok = self
                .tokens
                .get(self.pos)
                .ok_or_else(|| DbError::Syntax("unexpected end of PL/SQL block".into()))?;
            match &tok.kind {
                STokKind::Word { upper, .. } => {
                    let s = upper.clone();
                    self.pos += 1;
                    Ok(s)
                }
                STokKind::QuotedIdent(q) => {
                    let s = q.clone();
                    self.pos += 1;
                    Ok(s)
                }
                other => Err(DbError::Syntax(format!(
                    "expected identifier, found {other:?}"
                ))),
            }
        }

        fn slice_sql(&self, start_tok: usize, end_tok_exclusive: usize) -> String {
            if start_tok >= end_tok_exclusive || start_tok >= self.tokens.len() {
                return String::new();
            }
            let s = self.tokens[start_tok].start;
            let e = self.tokens[end_tok_exclusive - 1].end;
            self.sql[s..e].trim().to_string()
        }

        fn try_eat_label(&mut self) -> Result<Option<String>, DbError> {
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LShift)) {
                self.pos += 1;
                let lbl = self.next_ident()?;
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RShift)) {
                    return Err(DbError::Syntax("expected `>>` closing label".into()));
                }
                self.pos += 1;
                Ok(Some(lbl))
            } else {
                Ok(None)
            }
        }

        fn parse_top_block(&mut self) -> Result<StagedBlock, DbError> {
            let top_label = self.try_eat_label()?;
            let block = self.parse_block(top_label.as_deref(), false)?;
            // Optional trailing semicolon at top-level
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                self.pos += 1;
            }
            if let Some(tok) = self.peek() {
                return Err(DbError::Syntax(format!(
                    "unexpected tokens after END of PL/SQL block: {:?}",
                    tok.kind
                )));
            }
            Ok(block)
        }

        fn parse_block(
            &mut self,
            expected_label: Option<&str>,
            require_semi: bool,
        ) -> Result<StagedBlock, DbError> {
            self.parse_block_impl(expected_label, require_semi, false)
        }

        /// `implicit_declare`: the declarations follow `IS`/`AS` directly, with
        /// no `DECLARE` keyword, as in a stored subprogram.
        fn parse_block_impl(
            &mut self,
            expected_label: Option<&str>,
            require_semi: bool,
            implicit_declare: bool,
        ) -> Result<StagedBlock, DbError> {
            let mut declarations = Vec::new();
            if implicit_declare || self.eat_word("DECLARE") {
                declarations = self.parse_declare_section()?;
            }
            self.expect_word("BEGIN")?;
            let (statements, spans) = self.parse_block_body()?;
            let handlers = if self.eat_word("EXCEPTION") {
                self.parse_exception_section()?
            } else {
                Vec::new()
            };
            self.expect_word("END")?;
            // Optional closing block label
            if let Some(STokKind::Word { upper, .. }) = self.peek().map(|t| &t.kind) {
                if let Some(lbl) = expected_label
                    && upper != lbl
                {
                    return Err(DbError::Syntax(format!(
                        "block END label `{upper}` does not match `{lbl}`"
                    )));
                }
                self.pos += 1;
            }
            if require_semi {
                self.expect_semi()?;
            }
            Ok(StagedBlock {
                declarations,
                statements,
                spans,
                handlers,
            })
        }

        /// Parse `CREATE [OR REPLACE] PROCEDURE|FUNCTION name ...` as stored.
        fn parse_stored_sub(&mut self) -> Result<StoredSub, DbError> {
            self.expect_word("CREATE")?;
            if self.eat_word("OR") {
                self.expect_word("REPLACE")?;
            }
            if !self.eat_word("EDITIONABLE") {
                self.eat_word("NONEDITIONABLE");
            }
            let is_function = if self.eat_word("FUNCTION") {
                true
            } else {
                self.expect_word("PROCEDURE")?;
                false
            };
            let sub = self.parse_subprogram(is_function)?;
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                self.pos += 1;
            }
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Slash)) {
                self.pos += 1;
            }
            if let Some(tok) = self.peek() {
                return Err(DbError::Syntax(format!(
                    "unexpected tokens after the end of the subprogram: {:?}",
                    tok.kind
                )));
            }
            Ok(sub)
        }

        /// Parse a subprogram after its `PROCEDURE`/`FUNCTION` keyword: name,
        /// parameters, `RETURN type`, and `IS|AS` declarations `BEGIN ... END`.
        fn parse_subprogram(&mut self, is_function: bool) -> Result<StoredSub, DbError> {
            let mut name = self.next_ident()?;
            while matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                self.pos += 1;
                name = self.next_ident()?;
            }
            let params = if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                self.parse_param_list()?
            } else {
                Vec::new()
            };
            let mut return_type = None;
            if is_function {
                self.expect_word("RETURN")?;
                let start = self.pos;
                while !self.is_word("IS")
                    && !self.is_word("AS")
                    && !self.is_word("DETERMINISTIC")
                    && !self.is_word("PIPELINED")
                    && !self.is_word("RESULT_CACHE")
                    && !self.is_word("AUTHID")
                {
                    if self.peek().is_none() {
                        return Err(DbError::Syntax("expected IS or AS".into()));
                    }
                    self.pos += 1;
                }
                return_type = Some(self.slice_sql(start, self.pos));
            }
            // Skip characteristics such as DETERMINISTIC or AUTHID CURRENT_USER.
            while !self.is_word("IS") && !self.is_word("AS") {
                if self.peek().is_none() {
                    return Err(DbError::Syntax("expected IS or AS".into()));
                }
                self.pos += 1;
            }
            self.pos += 1;
            let outer = std::mem::replace(&mut self.in_function, is_function);
            let block = self.parse_block_impl(None, false, true);
            self.in_function = outer;
            Ok(StoredSub {
                name,
                is_function,
                params,
                return_type,
                block: block?,
                package: None,
                unit: None,
            })
        }

        fn parse_param_list(&mut self) -> Result<Vec<ParamDef>, DbError> {
            self.pos += 1; // (
            let mut params = Vec::new();
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                self.pos += 1;
                return Ok(params);
            }
            loop {
                let name = self.next_ident()?;
                let mut mode = ParamMode::In;
                if self.eat_word("IN") {
                    if self.eat_word("OUT") {
                        mode = ParamMode::InOut;
                    }
                } else if self.eat_word("OUT") {
                    mode = ParamMode::Out;
                }
                self.eat_word("NOCOPY");
                // The type is not enforced; skip to the default, `,` or `)`.
                let mut depth = 0usize;
                while let Some(tok) = self.peek() {
                    match &tok.kind {
                        STokKind::LParen => depth += 1,
                        STokKind::RParen if depth == 0 => break,
                        STokKind::RParen => depth -= 1,
                        STokKind::Comma if depth == 0 => break,
                        STokKind::Assign if depth == 0 => break,
                        STokKind::Word { upper, .. } if depth == 0 && upper == "DEFAULT" => break,
                        _ => {}
                    }
                    self.pos += 1;
                }
                let mut default = None;
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Assign))
                    || self.is_word("DEFAULT")
                {
                    self.pos += 1;
                    default = Some(self.parse_expr()?);
                }
                params.push(ParamDef {
                    name,
                    mode,
                    default,
                });
                match self.peek().map(|t| &t.kind) {
                    Some(STokKind::Comma) => self.pos += 1,
                    Some(STokKind::RParen) => {
                        self.pos += 1;
                        return Ok(params);
                    }
                    _ => {
                        return Err(DbError::Syntax(
                            "expected `,` or `)` in the parameter list".into(),
                        ));
                    }
                }
            }
        }

        fn parse_declare_section(&mut self) -> Result<Vec<StagedDecl>, DbError> {
            let mut decls = Vec::new();
            while !self.is_word("BEGIN") {
                if self.peek().is_none() {
                    return Err(DbError::Syntax(
                        "unexpected end of PL/SQL DECLARE section before BEGIN".into(),
                    ));
                }
                self.parse_declaration_item(&mut decls)?;
            }
            Ok(decls)
        }

        fn parse_declaration_item(&mut self, decls: &mut Vec<StagedDecl>) -> Result<(), DbError> {
            {
                if self.eat_word("PRAGMA") {
                    let pragma_name = self.next_ident()?;
                    match pragma_name.as_str() {
                        "AUTONOMOUS_TRANSACTION" => {
                            self.expect_semi()?;
                            decls.push(StagedDecl::PragmaAutonomousTransaction);
                        }
                        "EXCEPTION_INIT" => {
                            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                                return Err(DbError::Syntax(
                                    "expected `(` after PRAGMA EXCEPTION_INIT".into(),
                                ));
                            }
                            self.pos += 1;
                            let exception_name = self.next_ident()?;
                            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                                return Err(DbError::Syntax(
                                    "expected `,` in PRAGMA EXCEPTION_INIT".into(),
                                ));
                            }
                            self.pos += 1;
                            let neg =
                                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Minus)) {
                                    self.pos += 1;
                                    true
                                } else {
                                    if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Plus))
                                    {
                                        self.pos += 1;
                                    }
                                    false
                                };
                            let num_str = match self.peek().map(|t| &t.kind) {
                                Some(STokKind::Number(n)) => {
                                    let s = n.clone();
                                    self.pos += 1;
                                    s
                                }
                                other => {
                                    return Err(DbError::Syntax(format!(
                                        "expected error code integer in PRAGMA EXCEPTION_INIT, found {other:?}"
                                    )));
                                }
                            };
                            let code_val = num_str.parse::<i64>().map_err(|_| {
                                DbError::Syntax(format!("invalid EXCEPTION_INIT code `{num_str}`"))
                            })?;
                            let error_code = if neg { -code_val } else { code_val };
                            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                                return Err(DbError::Syntax(
                                    "expected `)` closing PRAGMA EXCEPTION_INIT".into(),
                                ));
                            }
                            self.pos += 1;
                            self.expect_semi()?;
                            decls.push(StagedDecl::PragmaExceptionInit {
                                exception_name,
                                error_code,
                            });
                        }
                        other => {
                            return Err(DbError::Unsupported(format!(
                                "PRAGMA {other} is not supported"
                            )));
                        }
                    }
                    return Ok(());
                }

                if self.eat_word("CURSOR") {
                    let name = self.next_ident()?;
                    let mut params = Vec::new();
                    if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                        self.pos += 1;
                        while !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                            let p_name = self.next_ident()?;
                            let _ = self.eat_word("IN");
                            // Consume parameter type until `,`, `)`, `:=`, `DEFAULT`
                            while !matches!(
                                self.peek().map(|t| &t.kind),
                                Some(STokKind::Comma | STokKind::RParen | STokKind::Assign)
                            ) && !self.is_word("DEFAULT")
                            {
                                if self.peek().is_none() {
                                    return Err(DbError::Syntax(
                                        "unterminated cursor parameter list".into(),
                                    ));
                                }
                                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                                    self.skip_balanced_parens()?;
                                } else {
                                    self.pos += 1;
                                }
                            }
                            let default =
                                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Assign))
                                    || self.is_word("DEFAULT")
                                {
                                    self.pos += 1;
                                    Some(self.parse_expr()?)
                                } else {
                                    None
                                };
                            params.push(CursorParam {
                                name: p_name,
                                default,
                            });
                            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                        if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                            return Err(DbError::Syntax(
                                "expected `)` closing cursor parameters".into(),
                            ));
                        }
                        self.pos += 1;
                    }
                    // Optional RETURN <type>
                    if self.eat_word("RETURN") {
                        while !self.is_word("IS") && !self.is_word("AS") {
                            if self.peek().is_none() {
                                return Err(DbError::Syntax(
                                    "unexpected end of CURSOR RETURN clause".into(),
                                ));
                            }
                            self.pos += 1;
                        }
                    }
                    if !self.eat_word("IS") && !self.eat_word("AS") {
                        return Err(DbError::Syntax(format!(
                            "expected `IS` in CURSOR `{name}` declaration"
                        )));
                    }
                    let sql_start = self.pos;
                    let sql_end = self.consume_until_top_semi("CURSOR query")?;
                    let select_sql = self.slice_sql(sql_start, sql_end);
                    let for_update = has_top_level_for_update(&self.tokens[sql_start..sql_end]);
                    self.expect_semi()?;
                    decls.push(StagedDecl::Cursor {
                        name,
                        params,
                        select_sql,
                        for_update,
                    });
                    return Ok(());
                }

                if self.eat_word("TYPE") {
                    let name = self.next_ident()?;
                    self.expect_word("IS")?;
                    if self.eat_word("RECORD") {
                        if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                            return Err(DbError::Syntax(
                                "expected `(` after TYPE ... IS RECORD".into(),
                            ));
                        }
                        self.pos += 1;
                        let mut fields = Vec::new();
                        while !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                            let fname = self.next_ident()?;
                            let ftype = self.parse_type_spec()?;
                            fields.push((fname, ftype));
                            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                        if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                            return Err(DbError::Syntax(
                                "expected `)` closing RECORD type fields".into(),
                            ));
                        }
                        self.pos += 1;
                        self.expect_semi()?;
                        decls.push(StagedDecl::RecordType { name, fields });
                        return Ok(());
                    }
                    if self.eat_word("TABLE") {
                        self.expect_word("OF")?;
                        let _element = self.parse_type_spec_stopping(&["INDEX"])?;
                        let (kind, max_len) = if self.eat_word("INDEX") {
                            self.expect_word("BY")?;
                            // The associative index type does not change the
                            // stored values; skip it through the semicolon.
                            let mut depth = 0i32;
                            while let Some(tok) = self.peek() {
                                match tok.kind {
                                    STokKind::LParen => depth += 1,
                                    STokKind::RParen => depth -= 1,
                                    STokKind::Semicolon if depth == 0 => break,
                                    _ => {}
                                }
                                self.pos += 1;
                            }
                            (CollectionKind::Associative, None)
                        } else {
                            (CollectionKind::Nested, None)
                        };
                        self.expect_semi()?;
                        decls.push(StagedDecl::CollectionType {
                            name,
                            kind,
                            max_len,
                        });
                        return Ok(());
                    }
                    if self.eat_word("VARRAY") || self.eat_word("VARYING") {
                        if self.is_word("ARRAY") {
                            self.pos += 1;
                        }
                        let mut max_len = None;
                        if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                            self.pos += 1;
                            if let Some(STokKind::Number(n)) = self.peek().map(|t| &t.kind) {
                                max_len = n.parse::<usize>().ok();
                                self.pos += 1;
                            } else {
                                return Err(DbError::Syntax(
                                    "expected integer size in VARRAY declaration".into(),
                                ));
                            }
                            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                                return Err(DbError::Syntax(
                                    "expected `)` closing VARRAY size".into(),
                                ));
                            }
                            self.pos += 1;
                        }
                        self.expect_word("OF")?;
                        let _element = self.parse_type_spec_stopping(&["NOT"])?;
                        self.expect_semi()?;
                        decls.push(StagedDecl::CollectionType {
                            name,
                            kind: CollectionKind::Varray,
                            max_len,
                        });
                        return Ok(());
                    }
                    return Err(DbError::Unsupported(format!(
                        "PL/SQL TYPE `{name}` form is not supported"
                    )));
                }

                // Variable / constant / exception declaration
                let name = self.next_ident()?;
                if self.eat_word("EXCEPTION") {
                    self.expect_semi()?;
                    decls.push(StagedDecl::Exception { name });
                    return Ok(());
                }
                let is_constant = self.eat_word("CONSTANT");
                let type_spec = self.parse_type_spec()?;
                let not_null = if self.eat_word("NOT") {
                    self.expect_word("NULL")?;
                    true
                } else {
                    false
                };
                let default = if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Assign))
                    || self.is_word("DEFAULT")
                {
                    self.pos += 1;
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                self.expect_semi()?;
                decls.push(StagedDecl::Var {
                    name,
                    type_spec,
                    is_constant,
                    not_null,
                    default,
                });
            }
            Ok(())
        }

        fn parse_type_spec(&mut self) -> Result<StagedType, DbError> {
            self.parse_type_spec_stopping(&[])
        }

        fn parse_type_spec_stopping(
            &mut self,
            extra_stops: &[&str],
        ) -> Result<StagedType, DbError> {
            // Check for %TYPE / %ROWTYPE by looking ahead across dotted idents
            let save = self.pos;
            if let Ok(first) = self.next_ident() {
                let mut parts = vec![first];
                while matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                    self.pos += 1;
                    parts.push(self.next_ident()?);
                }
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Percent)) {
                    self.pos += 1;
                    let attr = self.next_ident()?;
                    return match attr.as_str() {
                        "TYPE" => Ok(StagedType::AnchoredCol { parts }),
                        "ROWTYPE" => Ok(StagedType::AnchoredRow { parts }),
                        other => Err(DbError::Unsupported(format!(
                            "unsupported type attribute `%{other}`"
                        ))),
                    };
                }
            }
            self.pos = save;

            let start = self.pos;
            let mut is_refcursor = false;
            let mut words = Vec::new();
            let mut depth = 0i32;
            while let Some(tok) = self.peek() {
                if depth == 0 {
                    match &tok.kind {
                        STokKind::Assign
                        | STokKind::Semicolon
                        | STokKind::Comma
                        | STokKind::RParen => {
                            break;
                        }
                        STokKind::Word { upper, .. }
                            if upper == "DEFAULT"
                                || upper == "NOT"
                                || extra_stops
                                    .iter()
                                    .any(|stop| upper.eq_ignore_ascii_case(stop)) =>
                        {
                            break;
                        }
                        _ => {}
                    }
                }
                match &tok.kind {
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => depth -= 1,
                    STokKind::Word { upper, .. } => {
                        if upper == "SYS_REFCURSOR" || upper == "REFCURSOR" {
                            is_refcursor = true;
                        }
                        words.push(upper.clone());
                    }
                    _ => {}
                }
                self.pos += 1;
            }
            if self.pos == start {
                return Err(DbError::Syntax(
                    "expected type specification in DECLARE".into(),
                ));
            }
            if is_refcursor || (words.len() >= 2 && words[0] == "REF" && words[1] == "CURSOR") {
                return Ok(StagedType::RefCursor);
            }
            // If it's a single identifier not matching built-in scalar types,
            // remember it could be a user-defined RECORD type; runtime checks
            // record_types first and falls back to scalar.
            if words.len() == 1 && !is_builtin_scalar_type(&words[0]) {
                return Ok(StagedType::CustomType(words[0].clone()));
            }
            Ok(StagedType::Scalar)
        }

        fn skip_balanced_parens(&mut self) -> Result<(), DbError> {
            let mut depth = 0i32;
            while let Some(tok) = self.peek() {
                match tok.kind {
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => {
                        depth -= 1;
                        self.pos += 1;
                        if depth == 0 {
                            return Ok(());
                        }
                        continue;
                    }
                    _ => {}
                }
                self.pos += 1;
            }
            Err(DbError::Syntax("unterminated parenthesized list".into()))
        }

        fn consume_until_top_semi(&mut self, ctx: &str) -> Result<usize, DbError> {
            let mut depth = 0i32;
            while let Some(tok) = self.peek() {
                match tok.kind {
                    STokKind::Semicolon if depth == 0 => return Ok(self.pos),
                    STokKind::Semicolon => {
                        return Err(DbError::Syntax(format!("unexpected `;` inside {ctx}")));
                    }
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => depth -= 1,
                    _ => {}
                }
                self.pos += 1;
            }
            Err(DbError::Syntax(format!(
                "unterminated {ctx} in PL/SQL block"
            )))
        }

        fn parse_stmt_list(&mut self, terminators: &[&str]) -> Result<Vec<StagedStmt>, DbError> {
            let mut stmts = Vec::new();
            loop {
                let Some(word) = self.peek_word() else {
                    if self.peek().is_none() {
                        return Err(DbError::Syntax(
                            "unexpected end of PL/SQL statement list".into(),
                        ));
                    }
                    stmts.push(self.parse_stmt()?);
                    continue;
                };
                if terminators.contains(&word) {
                    break;
                }
                stmts.push(self.parse_stmt()?);
            }
            Ok(stmts)
        }

        /// The statements of a block body with their source ranges.
        fn parse_block_body(
            &mut self,
        ) -> Result<(Vec<StagedStmt>, Vec<trixdb_core::Span>), DbError> {
            let mut statements = Vec::new();
            let mut spans = Vec::new();
            while !matches!(self.peek_word(), Some("EXCEPTION" | "END")) {
                let Some(start) = self.peek().map(|token| token.start) else {
                    return Err(DbError::Syntax(
                        "unexpected end of PL/SQL statement list".into(),
                    ));
                };
                statements.push(self.parse_stmt()?);
                let end = self.tokens[self.pos - 1].end;
                spans.push(trixdb_core::Span {
                    start: u32::try_from(start).unwrap_or(u32::MAX),
                    end: u32::try_from(end).unwrap_or(u32::MAX),
                });
            }
            Ok((statements, spans))
        }

        fn parse_stmt(&mut self) -> Result<StagedStmt, DbError> {
            if self.open_statements == MAX_OPEN_STATEMENTS {
                return Err(DbError::ResourceExceeded(format!(
                    "more than {MAX_OPEN_STATEMENTS} nested PL/SQL statements"
                )));
            }
            self.open_statements += 1;
            let parsed = self.parse_open_stmt();
            self.open_statements -= 1;
            parsed
        }

        fn parse_open_stmt(&mut self) -> Result<StagedStmt, DbError> {
            let label = self.try_eat_label()?;
            if let Some(lbl) = label {
                return match self.peek_word() {
                    Some("DECLARE" | "BEGIN") => {
                        let block = self.parse_block(Some(&lbl), true)?;
                        Ok(StagedStmt::Block(Box::new(block)))
                    }
                    Some("LOOP") => self.parse_loop(Some(lbl)),
                    Some("WHILE") => self.parse_while(Some(lbl)),
                    Some("FOR") => self.parse_for(Some(lbl)),
                    other => Err(DbError::Syntax(format!(
                        "label `<<{lbl}>>` must precede a block or loop, found {other:?}"
                    ))),
                };
            }

            if self.is_word("DECLARE") || self.is_word("BEGIN") {
                let block = self.parse_block(None, true)?;
                return Ok(StagedStmt::Block(Box::new(block)));
            }

            if self.eat_word("NULL") {
                self.expect_semi()?;
                return Ok(StagedStmt::Null);
            }

            if self.eat_word("RETURN") {
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                    if !self.in_function {
                        return Err(DbError::Unsupported(
                            "RETURN with expression is only valid in stored functions".into(),
                        ));
                    }
                    let value = self.parse_expr()?;
                    self.expect_semi()?;
                    return Ok(StagedStmt::ReturnValue(value));
                }
                self.pos += 1;
                return Ok(StagedStmt::Return);
            }

            if self.is_word("IF") {
                return self.parse_if();
            }
            if self.is_word("CASE") {
                return self.parse_case_stmt();
            }
            if self.is_word("LOOP") {
                return self.parse_loop(None);
            }
            if self.is_word("WHILE") {
                return self.parse_while(None);
            }
            if self.is_word("FORALL") {
                return self.parse_forall();
            }
            if self.is_word("FOR") {
                return self.parse_for(None);
            }

            if self.eat_word("EXIT") {
                let target_label = if !self.is_word("WHEN")
                    && !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon))
                {
                    Some(self.next_ident()?)
                } else {
                    None
                };
                let when = if self.eat_word("WHEN") {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                self.expect_semi()?;
                return Ok(StagedStmt::Exit {
                    label: target_label,
                    when,
                });
            }

            if self.eat_word("CONTINUE") {
                let target_label = if !self.is_word("WHEN")
                    && !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon))
                {
                    Some(self.next_ident()?)
                } else {
                    None
                };
                let when = if self.eat_word("WHEN") {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                self.expect_semi()?;
                return Ok(StagedStmt::Continue {
                    label: target_label,
                    when,
                });
            }

            if self.eat_word("OPEN") {
                let var = self.next_ident()?;
                if self.eat_word("FOR") {
                    // Static query (SELECT / WITH / '(') vs dynamic SQL expr [USING ...]
                    let is_static = self.is_word("SELECT")
                        || self.is_word("WITH")
                        || matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen));
                    if is_static {
                        let start = self.pos;
                        let end = self.consume_until_top_semi("OPEN FOR query")?;
                        let select_sql = self.slice_sql(start, end);
                        self.expect_semi()?;
                        return Ok(StagedStmt::OpenFor {
                            var,
                            select_sql,
                            using_args: Vec::new(),
                            is_dynamic: false,
                        });
                    }
                    let sql_expr = self.parse_expr()?;
                    let using_args = self.parse_optional_using()?;
                    self.expect_semi()?;
                    // Render sql_expr raw if needed; runtime evaluates it.
                    let _ = sql_expr;
                    // Actually store dynamic SQL expr by wrapping in Select or re-using ExecuteImmediate-like handling:
                    // To keep AST clean, encode dynamic OpenFor via a synthetic single-expr representation:
                    return Ok(StagedStmt::OpenFor {
                        var,
                        select_sql: self.render_expr_source(&sql_expr),
                        using_args,
                        is_dynamic: true,
                    });
                }
                let args = if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                    self.parse_paren_expr_list()?
                } else {
                    Vec::new()
                };
                self.expect_semi()?;
                return Ok(StagedStmt::OpenCursor { name: var, args });
            }

            if self.eat_word("FETCH") {
                let cursor = self.next_ident()?;
                let bulk_collect = self.eat_word("BULK");
                if bulk_collect {
                    self.expect_word("COLLECT")?;
                }
                self.expect_word("INTO")?;
                let targets = self.parse_target_list()?;
                self.expect_semi()?;
                return Ok(StagedStmt::Fetch {
                    cursor,
                    targets,
                    bulk_collect,
                });
            }

            if self.eat_word("CLOSE") {
                let cursor = self.next_ident()?;
                self.expect_semi()?;
                return Ok(StagedStmt::Close { cursor });
            }

            if self.is_word("SELECT") || self.is_word("WITH") {
                return self.parse_select_into();
            }

            if self.is_word("INSERT")
                || self.is_word("UPDATE")
                || self.is_word("DELETE")
                || self.is_word("MERGE")
            {
                return self.parse_dml_stmt();
            }

            if self.eat_word("EXECUTE") {
                self.expect_word("IMMEDIATE")?;
                let sql_expr = self.parse_expr()?;
                let into_targets = if self.eat_word("INTO") {
                    self.parse_target_list()?
                } else {
                    Vec::new()
                };
                let using_args = self.parse_optional_using()?;
                self.expect_semi()?;
                return Ok(StagedStmt::ExecuteImmediate {
                    sql_expr,
                    into_targets,
                    using_args,
                });
            }

            if self.eat_word("COMMIT") {
                let _ = self.eat_word("WORK");
                self.expect_semi()?;
                return Ok(StagedStmt::TxnControl(TxnOp::Commit));
            }

            if self.eat_word("ROLLBACK") {
                let _ = self.eat_word("WORK");
                let sp = if self.eat_word("TO") {
                    let _ = self.eat_word("SAVEPOINT");
                    Some(self.next_ident()?)
                } else {
                    None
                };
                self.expect_semi()?;
                return Ok(StagedStmt::TxnControl(TxnOp::Rollback(sp)));
            }

            if self.eat_word("SAVEPOINT") {
                let sp = self.next_ident()?;
                self.expect_semi()?;
                return Ok(StagedStmt::TxnControl(TxnOp::Savepoint(sp)));
            }

            if self.eat_word("RAISE_APPLICATION_ERROR") {
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                    return Err(DbError::Syntax(
                        "expected `(` after RAISE_APPLICATION_ERROR".into(),
                    ));
                }
                self.pos += 1;
                let code = self.parse_expr()?;
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                    return Err(DbError::Syntax(
                        "expected `,` in RAISE_APPLICATION_ERROR".into(),
                    ));
                }
                self.pos += 1;
                let message = self.parse_expr()?;
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                    return Err(DbError::Syntax(
                        "expected `)` closing RAISE_APPLICATION_ERROR".into(),
                    ));
                }
                self.pos += 1;
                self.expect_semi()?;
                return Ok(StagedStmt::RaiseApplicationError { code, message });
            }

            if self.eat_word("RAISE") {
                let exception_name =
                    if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                        None
                    } else {
                        Some(self.next_ident()?)
                    };
                self.expect_semi()?;
                return Ok(StagedStmt::Raise { exception_name });
            }

            // `:bind := expr;`
            if let Some(STokKind::Bind(b)) = self.peek().map(|t| t.kind.clone()) {
                self.pos += 1;
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Assign)) {
                    return Err(DbError::Syntax(
                        "expected `:=` after PL/SQL out-bind target".into(),
                    ));
                }
                self.pos += 1;
                let expr = self.parse_expr()?;
                self.expect_semi()?;
                return Ok(StagedStmt::Assign {
                    target: StagedTarget::Bind(b),
                    expr,
                });
            }

            // Assignment (`x := expr;` / `r.col := expr;`) or ProcedureCall (`pkg.proc(args);` / `pkg.proc;`)
            if matches!(
                self.peek().map(|t| &t.kind),
                Some(STokKind::Word { .. } | STokKind::QuotedIdent(_))
            ) {
                let first = self.next_ident()?;
                // `rec.col := expr;`
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot))
                    && matches!(self.peek_at(2).map(|t| &t.kind), Some(STokKind::Assign))
                {
                    self.pos += 1;
                    let col = self.next_ident()?;
                    self.pos += 1; // `:=`
                    let expr = self.parse_expr()?;
                    self.expect_semi()?;
                    return Ok(StagedStmt::Assign {
                        target: StagedTarget::Field(first, col),
                        expr,
                    });
                }
                // `coll(index) := expr;` — only when the closing parenthesis
                // is followed by `:=`; otherwise this is a procedure call.
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                    let mut depth = 0i32;
                    let mut after = self.pos;
                    let mut is_assign = false;
                    while let Some(tok) = self.tokens.get(after) {
                        match tok.kind {
                            STokKind::LParen => depth += 1,
                            STokKind::RParen => {
                                depth -= 1;
                                if depth == 0 {
                                    is_assign = matches!(
                                        self.tokens.get(after + 1).map(|t| &t.kind),
                                        Some(STokKind::Assign)
                                    );
                                    break;
                                }
                            }
                            _ => {}
                        }
                        after += 1;
                    }
                    if is_assign {
                        let indices = self.parse_paren_expr_list()?;
                        if indices.len() != 1 {
                            return Err(DbError::Syntax(
                                "collection subscript assignment expects one index".into(),
                            ));
                        }
                        if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::Assign)) {
                            return Err(DbError::Syntax(
                                "expected `:=` after collection subscript".into(),
                            ));
                        }
                        self.pos += 1;
                        let expr = self.parse_expr()?;
                        self.expect_semi()?;
                        return Ok(StagedStmt::Assign {
                            target: StagedTarget::Index(first, indices[0].clone()),
                            expr,
                        });
                    }
                }
                // `var := expr;`
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Assign)) {
                    self.pos += 1;
                    let expr = self.parse_expr()?;
                    self.expect_semi()?;
                    return Ok(StagedStmt::Assign {
                        target: StagedTarget::Var(first),
                        expr,
                    });
                }
                // Procedure call `name[.part...][(args)];`
                let mut name = first;
                while matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                    self.pos += 1;
                    let part = self.next_ident()?;
                    name.push('.');
                    name.push_str(&part);
                }
                let args = if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                    self.parse_call_args()?
                } else {
                    Vec::new()
                };
                self.expect_semi()?;
                return Ok(StagedStmt::ProcCall { name, args });
            }

            Err(DbError::Unsupported(format!(
                "unsupported PL/SQL statement token {:?}",
                self.peek().map(|t| &t.kind)
            )))
        }

        fn render_expr_source(&self, expr: &PlsqlExpr) -> String {
            match expr {
                PlsqlExpr::StrLit(s) => format!("'{}'", s.replace('\'', "''")),
                PlsqlExpr::Var(v) => v.clone(),
                PlsqlExpr::Bind(b) => format!(":{b}"),
                PlsqlExpr::SqlFallback { raw_sql } => raw_sql.clone(),
                _ => String::new(),
            }
        }

        fn parse_optional_using(&mut self) -> Result<Vec<PlsqlExpr>, DbError> {
            let mut args = Vec::new();
            if self.eat_word("USING") {
                loop {
                    let _ = self.eat_word("IN");
                    let _ = self.eat_word("OUT");
                    args.push(self.parse_expr()?);
                    if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            Ok(args)
        }

        fn parse_if(&mut self) -> Result<StagedStmt, DbError> {
            self.expect_word("IF")?;
            let mut branches = Vec::new();
            let cond = self.parse_expr()?;
            self.expect_word("THEN")?;
            let body = self.parse_stmt_list(&["ELSIF", "ELSE", "END"])?;
            branches.push((cond, body));

            while self.eat_word("ELSIF") {
                let c = self.parse_expr()?;
                self.expect_word("THEN")?;
                let b = self.parse_stmt_list(&["ELSIF", "ELSE", "END"])?;
                branches.push((c, b));
            }
            let else_branch = if self.eat_word("ELSE") {
                Some(self.parse_stmt_list(&["END"])?)
            } else {
                None
            };
            self.expect_word("END")?;
            self.expect_word("IF")?;
            self.expect_semi()?;
            Ok(StagedStmt::If {
                branches,
                else_branch,
            })
        }

        fn parse_case_stmt(&mut self) -> Result<StagedStmt, DbError> {
            self.expect_word("CASE")?;
            let selector = if self.is_word("WHEN") {
                None
            } else {
                Some(self.parse_expr()?)
            };
            let mut whens = Vec::new();
            while self.eat_word("WHEN") {
                let val = self.parse_expr()?;
                self.expect_word("THEN")?;
                let body = self.parse_stmt_list(&["WHEN", "ELSE", "END"])?;
                whens.push((val, body));
            }
            if whens.is_empty() {
                return Err(DbError::Syntax(
                    "CASE statement requires at least one WHEN branch".into(),
                ));
            }
            let else_branch = if self.eat_word("ELSE") {
                Some(self.parse_stmt_list(&["END"])?)
            } else {
                None
            };
            self.expect_word("END")?;
            self.expect_word("CASE")?;
            self.expect_semi()?;
            Ok(StagedStmt::Case {
                selector,
                whens,
                else_branch,
            })
        }

        fn parse_loop(&mut self, label: Option<String>) -> Result<StagedStmt, DbError> {
            self.expect_word("LOOP")?;
            let body = self.parse_stmt_list(&["END"])?;
            self.expect_end_loop(label.as_deref())?;
            Ok(StagedStmt::Loop { label, body })
        }

        fn parse_while(&mut self, label: Option<String>) -> Result<StagedStmt, DbError> {
            self.expect_word("WHILE")?;
            let cond = self.parse_expr()?;
            self.expect_word("LOOP")?;
            let body = self.parse_stmt_list(&["END"])?;
            self.expect_end_loop(label.as_deref())?;
            Ok(StagedStmt::While { label, cond, body })
        }

        fn is_timing_point_start(&self) -> bool {
            if !(self.is_word("BEFORE") || self.is_word("AFTER")) {
                return false;
            }
            matches!(
                self.peek_at(1).map(|t| &t.kind),
                Some(STokKind::Word { upper, .. }) if upper == "STATEMENT" || upper == "EACH"
            )
        }

        fn parse_compound_body(&mut self) -> Result<CompoundProgram, DbError> {
            self.expect_word("COMPOUND")?;
            self.expect_word("TRIGGER")?;
            let mut declarations = Vec::new();
            while !self.is_word("END") && !self.is_timing_point_start() {
                if self.peek().is_none() {
                    return Err(DbError::Syntax(
                        "unexpected end of compound trigger declarations".into(),
                    ));
                }
                self.parse_declaration_item(&mut declarations)?;
            }
            let mut sections = Vec::new();
            while self.is_timing_point_start() {
                let timing = if self.eat_word("BEFORE") {
                    TriggerTiming::Before
                } else {
                    self.expect_word("AFTER")?;
                    TriggerTiming::After
                };
                let for_each_row = if self.eat_word("EACH") {
                    self.expect_word("ROW")?;
                    true
                } else {
                    self.expect_word("STATEMENT")?;
                    false
                };
                if !self.eat_word("IS") {
                    self.expect_word("AS")?;
                }
                let mut section_declarations = Vec::new();
                while !self.is_word("BEGIN") {
                    if self.peek().is_none() {
                        return Err(DbError::Syntax(
                            "unexpected end of compound trigger timing declaration".into(),
                        ));
                    }
                    self.parse_declaration_item(&mut section_declarations)?;
                }
                self.expect_word("BEGIN")?;
                let (statements, spans) = self.parse_block_body()?;
                let handlers = if self.eat_word("EXCEPTION") {
                    self.parse_exception_section()?
                } else {
                    Vec::new()
                };
                self.expect_word("END")?;
                if self.is_word("BEFORE") || self.is_word("AFTER") {
                    self.pos += 1;
                    if self.eat_word("EACH") {
                        self.expect_word("ROW")?;
                    } else {
                        let _ = self.eat_word("STATEMENT");
                    }
                }
                self.expect_semi()?;
                sections.push(CompoundSection {
                    timing,
                    for_each_row,
                    block: StagedBlock {
                        declarations: section_declarations,
                        statements,
                        spans,
                        handlers,
                    },
                });
            }
            if sections.is_empty() {
                return Err(DbError::Syntax(
                    "compound trigger requires a timing point".into(),
                ));
            }
            self.expect_word("END")?;
            if matches!(
                self.peek().map(|t| &t.kind),
                Some(STokKind::Word { .. } | STokKind::QuotedIdent(_))
            ) {
                self.pos += 1;
            }
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                self.pos += 1;
            }
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Slash)) {
                self.pos += 1;
            }
            if let Some(tok) = self.peek() {
                return Err(DbError::Syntax(format!(
                    "unexpected tokens after compound trigger: {:?}",
                    tok.kind
                )));
            }
            Ok(CompoundProgram {
                declarations,
                sections,
            })
        }

        fn parse_forall(&mut self) -> Result<StagedStmt, DbError> {
            self.expect_word("FORALL")?;
            let var = self.next_ident()?;
            self.expect_word("IN")?;
            let range = if self.eat_word("INDICES") {
                self.expect_word("OF")?;
                ForallRange::Indices(self.next_ident()?)
            } else if self.eat_word("VALUES") {
                self.expect_word("OF")?;
                ForallRange::Values(self.next_ident()?)
            } else {
                let reverse = self.eat_word("REVERSE");
                let low = self.parse_expr()?;
                if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::DotDot)) {
                    return Err(DbError::Syntax("expected `..` in FORALL range".into()));
                }
                self.pos += 1;
                let high = self.parse_expr()?;
                ForallRange::Range { low, high, reverse }
            };
            let body = self.parse_stmt()?;
            Ok(StagedStmt::Forall {
                var,
                range,
                body: Box::new(body),
            })
        }

        fn parse_for(&mut self, label: Option<String>) -> Result<StagedStmt, DbError> {
            self.expect_word("FOR")?;
            let var = self.next_ident()?;
            self.expect_word("IN")?;
            let reverse = self.eat_word("REVERSE");

            // Case 1: Inline cursor query `FOR rec IN (SELECT ...) LOOP`
            if !reverse && matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                // Check if `(SELECT ...)` / `(WITH ...)` / `((SELECT ...))` closed right before `LOOP`
                if let Some((q_start, q_end, after_rparen)) = self.try_detect_inline_cursor_paren()
                {
                    let query_sql = self.slice_sql(q_start, q_end);
                    self.pos = after_rparen;
                    self.expect_word("LOOP")?;
                    let body = self.parse_stmt_list(&["END"])?;
                    self.expect_end_loop(label.as_deref())?;
                    return Ok(StagedStmt::ForCursor {
                        label,
                        var,
                        cursor: CursorSourceSpec::InlineQuery(query_sql),
                        body,
                    });
                }
            }

            // Case 2: Named cursor `FOR rec IN cname[(args)] LOOP` vs numeric `lo..hi`
            if !reverse && !self.has_top_level_dotdot_before_loop() {
                let cname = self.next_ident()?;
                let args = if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                    self.parse_paren_expr_list()?
                } else {
                    Vec::new()
                };
                self.expect_word("LOOP")?;
                let body = self.parse_stmt_list(&["END"])?;
                self.expect_end_loop(label.as_deref())?;
                return Ok(StagedStmt::ForCursor {
                    label,
                    var,
                    cursor: CursorSourceSpec::Named { name: cname, args },
                    body,
                });
            }

            // Case 3: Numeric `FOR i IN [REVERSE] lo..hi LOOP`
            let low = self.parse_expr()?;
            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::DotDot)) {
                return Err(DbError::Syntax(
                    "expected `..` in numeric FOR loop range".into(),
                ));
            }
            self.pos += 1;
            let high = self.parse_expr()?;
            self.expect_word("LOOP")?;
            let body = self.parse_stmt_list(&["END"])?;
            self.expect_end_loop(label.as_deref())?;
            Ok(StagedStmt::ForNumeric {
                label,
                var,
                reverse,
                low,
                high,
                body,
            })
        }

        fn try_detect_inline_cursor_paren(&self) -> Option<(usize, usize, usize)> {
            let mut p = self.pos;
            if !matches!(self.tokens.get(p).map(|t| &t.kind), Some(STokKind::LParen)) {
                return None;
            }
            let inner_start = p + 1;
            // Skip extra opening parens to check leading SELECT/WITH
            let mut probe = inner_start;
            while matches!(
                self.tokens.get(probe).map(|t| &t.kind),
                Some(STokKind::LParen)
            ) {
                probe += 1;
            }
            let is_query = matches!(
                self.tokens.get(probe).map(|t| &t.kind),
                Some(STokKind::Word { upper, .. }) if upper == "SELECT" || upper == "WITH"
            );
            if !is_query {
                return None;
            }
            let mut depth = 0i32;
            while let Some(tok) = self.tokens.get(p) {
                match tok.kind {
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            let inner_end = p;
                            let after = p + 1;
                            if matches!(
                                self.tokens.get(after).map(|t| &t.kind),
                                Some(STokKind::Word { upper, .. }) if upper == "LOOP"
                            ) {
                                return Some((inner_start, inner_end, after));
                            }
                            return None;
                        }
                    }
                    _ => {}
                }
                p += 1;
            }
            None
        }

        fn has_top_level_dotdot_before_loop(&self) -> bool {
            let mut p = self.pos;
            let mut depth = 0i32;
            while let Some(tok) = self.tokens.get(p) {
                match &tok.kind {
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => depth -= 1,
                    STokKind::DotDot if depth == 0 => return true,
                    STokKind::Word { upper, .. } if depth == 0 && upper == "LOOP" => {
                        return false;
                    }
                    STokKind::Semicolon if depth == 0 => return false,
                    _ => {}
                }
                p += 1;
            }
            false
        }

        fn expect_end_loop(&mut self, expected_label: Option<&str>) -> Result<(), DbError> {
            self.expect_word("END")?;
            self.expect_word("LOOP")?;
            if let Some(STokKind::Word { upper, .. }) = self.peek().map(|t| &t.kind) {
                if let Some(lbl) = expected_label
                    && upper != lbl
                {
                    return Err(DbError::Syntax(format!(
                        "END LOOP label `{upper}` does not match `{lbl}`"
                    )));
                }
                self.pos += 1;
            }
            self.expect_semi()?;
            Ok(())
        }

        fn parse_select_into(&mut self) -> Result<StagedStmt, DbError> {
            let start = self.pos;
            let end = self.consume_until_top_semi("SELECT INTO")?;
            self.expect_semi()?;

            // Scan depth-0 tokens in [start..end) for `INTO` before `FROM` (or `WHERE`/`ORDER`/`GROUP`/`HAVING`/EOF)
            let mut depth = 0i32;
            let mut into_tok = None;
            let mut after_into_tok = None;
            for i in start..end {
                match &self.tokens[i].kind {
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => depth -= 1,
                    STokKind::Word { upper, .. } if depth == 0 => {
                        if upper == "INTO" && into_tok.is_none() {
                            into_tok = Some(i);
                        } else if into_tok.is_some()
                            && matches!(
                                upper.as_str(),
                                "FROM"
                                    | "WHERE"
                                    | "GROUP"
                                    | "HAVING"
                                    | "ORDER"
                                    | "UNION"
                                    | "INTERSECT"
                                    | "MINUS"
                                    | "EXCEPT"
                                    | "CONNECT"
                                    | "START"
                                    | "FOR"
                            )
                        {
                            after_into_tok = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(into_idx) = into_tok else {
                return Err(DbError::PlsqlCompile(
                    "PLS-00428: an INTO clause is expected in this SELECT statement".into(),
                ));
            };
            let targets_end = after_into_tok.unwrap_or(end);
            if into_idx + 1 >= targets_end {
                return Err(DbError::Syntax(
                    "expected target variable after INTO in SELECT".into(),
                ));
            }
            let bulk_collect = into_idx >= start + 2
                && matches!(
                    (
                        &self.tokens[into_idx - 2].kind,
                        &self.tokens[into_idx - 1].kind
                    ),
                    (
                        STokKind::Word { upper: first, .. },
                        STokKind::Word { upper: second, .. }
                    ) if first == "BULK" && second == "COLLECT"
                );
            let query_end = if bulk_collect { into_idx - 2 } else { into_idx };
            let targets = parse_target_slice(&self.tokens[into_idx + 1..targets_end])?;
            let before_into = self.slice_sql(start, query_end);
            let after_into = self.slice_sql(targets_end, end);
            let select_sql = if after_into.is_empty() {
                before_into
            } else {
                format!("{before_into} {after_into}")
            };
            Ok(StagedStmt::SelectInto {
                select_sql,
                targets,
                bulk_collect,
            })
        }

        fn parse_dml_stmt(&mut self) -> Result<StagedStmt, DbError> {
            let start = self.pos;
            let end = self.consume_until_top_semi("SQL DML")?;
            self.expect_semi()?;

            // Detect trailing `WHERE CURRENT OF <cursor_name>`
            let slice = &self.tokens[start..end];
            if slice.len() >= 4 {
                let n = slice.len();
                let is_wco = matches!(
                    (
                        &slice[n - 4].kind,
                        &slice[n - 3].kind,
                        &slice[n - 2].kind,
                        &slice[n - 1].kind
                    ),
                    (
                        STokKind::Word { upper: w1, .. },
                        STokKind::Word { upper: w2, .. },
                        STokKind::Word { upper: w3, .. },
                        STokKind::Word { .. } | STokKind::QuotedIdent(_)
                    ) if w1 == "WHERE" && w2 == "CURRENT" && w3 == "OF"
                );
                if is_wco {
                    let cursor_name = match &slice[n - 1].kind {
                        STokKind::Word { upper, .. } => upper.clone(),
                        STokKind::QuotedIdent(q) => q.clone(),
                        _ => unreachable!(),
                    };
                    let sql = self.slice_sql(start, end - 4);
                    return Ok(StagedStmt::SqlDml {
                        sql,
                        where_current_of: Some(cursor_name),
                    });
                }
            }

            if let Some((returning, into)) = self.returning_into(start, end)? {
                let write = self.slice_sql(start, returning);
                let items = self.slice_sql(returning + 1, into);
                return Ok(StagedStmt::SqlDmlReturning {
                    sql: format!("{write} RETURNING {items}"),
                    targets: parse_target_slice(&self.tokens[into + 1..end])?,
                });
            }

            let sql = self.slice_sql(start, end);
            Ok(StagedStmt::SqlDml {
                sql,
                where_current_of: None,
            })
        }

        /// The `RETURNING` (or `RETURN`) and `INTO` tokens of a DML statement.
        fn returning_into(
            &self,
            start: usize,
            end: usize,
        ) -> Result<Option<(usize, usize)>, DbError> {
            let mut depth = 0i32;
            let mut returning = None;
            for i in start..end {
                match &self.tokens[i].kind {
                    STokKind::LParen => depth += 1,
                    STokKind::RParen => depth -= 1,
                    STokKind::Word { upper, .. } if depth == 0 => match upper.as_str() {
                        "RETURNING" | "RETURN" => returning = Some(i),
                        "BULK" if returning.is_some() => {
                            return Err(DbError::Unsupported(
                                "RETURNING ... BULK COLLECT INTO".into(),
                            ));
                        }
                        "INTO" if returning.is_some() => {
                            return Ok(returning.map(|at| (at, i)));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            Ok(None)
        }

        fn parse_exception_section(&mut self) -> Result<Vec<ExceptionHandler>, DbError> {
            let mut handlers = Vec::new();
            while self.eat_word("WHEN") {
                let mut names = Vec::new();
                loop {
                    names.push(self.next_ident()?);
                    if !self.eat_word("OR") {
                        break;
                    }
                }
                self.expect_word("THEN")?;
                let body = self.parse_stmt_list(&["WHEN", "END"])?;
                handlers.push(ExceptionHandler { names, body });
            }
            if handlers.is_empty() {
                return Err(DbError::Syntax(
                    "EXCEPTION section requires at least one WHEN handler".into(),
                ));
            }
            Ok(handlers)
        }

        fn parse_target_list(&mut self) -> Result<Vec<StagedTarget>, DbError> {
            let mut targets = Vec::new();
            loop {
                targets.push(self.parse_one_target()?);
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            Ok(targets)
        }

        fn parse_one_target(&mut self) -> Result<StagedTarget, DbError> {
            match self.peek().map(|t| t.kind.clone()) {
                Some(STokKind::Bind(b)) => {
                    self.pos += 1;
                    Ok(StagedTarget::Bind(b))
                }
                Some(STokKind::Word { .. } | STokKind::QuotedIdent(_)) => {
                    let first = self.next_ident()?;
                    if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                        self.pos += 1;
                        let col = self.next_ident()?;
                        Ok(StagedTarget::Field(first, col))
                    } else {
                        Ok(StagedTarget::Var(first))
                    }
                }
                other => Err(DbError::Syntax(format!(
                    "expected variable or bind target, found {other:?}"
                ))),
            }
        }

        fn parse_paren_expr_list(&mut self) -> Result<Vec<PlsqlExpr>, DbError> {
            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                return Err(DbError::Syntax("expected `(`".into()));
            }
            self.pos += 1;
            let mut args = Vec::new();
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                self.pos += 1;
                return Ok(args);
            }
            loop {
                args.push(self.parse_expr()?);
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                return Err(DbError::Syntax("expected `)` closing argument list".into()));
            }
            self.pos += 1;
            Ok(args)
        }

        fn parse_call_args(&mut self) -> Result<Vec<CallArg>, DbError> {
            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                return Err(DbError::Syntax("expected `(`".into()));
            }
            self.pos += 1;
            let mut args = Vec::new();
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                self.pos += 1;
                return Ok(args);
            }
            loop {
                let arg_name =
                    if matches!(
                        self.peek().map(|t| &t.kind),
                        Some(STokKind::Word { .. } | STokKind::QuotedIdent(_))
                    ) && matches!(self.peek_at(1).map(|t| &t.kind), Some(STokKind::Arrow))
                    {
                        let n = self.next_ident()?;
                        self.pos += 1; // `=>`
                        Some(n)
                    } else {
                        None
                    };
                let expr = self.parse_expr()?;
                args.push(CallArg {
                    name: arg_name,
                    expr,
                });
                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                return Err(DbError::Syntax(
                    "expected `)` closing procedure call".into(),
                ));
            }
            self.pos += 1;
            Ok(args)
        }

        // ---- Expression parser ----

        fn parse_expr(&mut self) -> Result<PlsqlExpr, DbError> {
            if self.open_expressions == 0 {
                self.expression_size = 0;
            }
            self.open_expressions += 1;
            let parsed = self.grow_expression().and_then(|()| self.parse_or());
            self.open_expressions -= 1;
            parsed
        }

        /// Count one more operation of the current expression. Parsing, running
        /// and dropping the tree recurse as deep as it is.
        fn grow_expression(&mut self) -> Result<(), DbError> {
            self.expression_size += 1;
            if self.expression_size > MAX_EXPRESSION_SIZE {
                return Err(crate::frontend::shape::too_deep());
            }
            Ok(())
        }

        fn parse_or(&mut self) -> Result<PlsqlExpr, DbError> {
            let mut lhs = self.parse_and()?;
            while self.eat_word("OR") {
                self.grow_expression()?;
                let rhs = self.parse_and()?;
                lhs = PlsqlExpr::Binary(BinOp::Or, Box::new(lhs), Box::new(rhs));
            }
            Ok(lhs)
        }

        fn parse_and(&mut self) -> Result<PlsqlExpr, DbError> {
            let mut lhs = self.parse_not()?;
            while self.eat_word("AND") {
                self.grow_expression()?;
                let rhs = self.parse_not()?;
                lhs = PlsqlExpr::Binary(BinOp::And, Box::new(lhs), Box::new(rhs));
            }
            Ok(lhs)
        }

        fn parse_not(&mut self) -> Result<PlsqlExpr, DbError> {
            if self.eat_word("NOT") {
                self.grow_expression()?;
                let inner = self.parse_not()?;
                return Ok(PlsqlExpr::Unary(UnOp::Not, Box::new(inner)));
            }
            self.parse_cmp()
        }

        fn parse_cmp(&mut self) -> Result<PlsqlExpr, DbError> {
            let mut lhs = self.parse_add()?;
            let mut chained = false;
            loop {
                if std::mem::replace(&mut chained, true) {
                    self.grow_expression()?;
                }
                match self.peek().map(|t| &t.kind) {
                    Some(STokKind::Eq) => {
                        self.pos += 1;
                        let rhs = self.parse_add()?;
                        lhs = PlsqlExpr::Binary(BinOp::Eq, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Neq) => {
                        self.pos += 1;
                        let rhs = self.parse_add()?;
                        lhs = PlsqlExpr::Binary(BinOp::Neq, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Lt) => {
                        self.pos += 1;
                        let rhs = self.parse_add()?;
                        lhs = PlsqlExpr::Binary(BinOp::Lt, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Le) => {
                        self.pos += 1;
                        let rhs = self.parse_add()?;
                        lhs = PlsqlExpr::Binary(BinOp::Le, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Gt) => {
                        self.pos += 1;
                        let rhs = self.parse_add()?;
                        lhs = PlsqlExpr::Binary(BinOp::Gt, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Ge) => {
                        self.pos += 1;
                        let rhs = self.parse_add()?;
                        lhs = PlsqlExpr::Binary(BinOp::Ge, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Word { upper, .. }) if upper == "IS" => {
                        self.pos += 1;
                        let negated = self.eat_word("NOT");
                        self.expect_word("NULL")?;
                        lhs = PlsqlExpr::IsNull {
                            expr: Box::new(lhs),
                            negated,
                        };
                    }
                    Some(STokKind::Word { upper, .. }) if upper == "NOT" => {
                        let save = self.pos;
                        self.pos += 1;
                        if self.eat_word("BETWEEN") {
                            let low = self.parse_add()?;
                            self.expect_word("AND")?;
                            let high = self.parse_add()?;
                            lhs = PlsqlExpr::Between {
                                expr: Box::new(lhs),
                                low: Box::new(low),
                                high: Box::new(high),
                                negated: true,
                            };
                        } else if self.eat_word("IN") {
                            let list = self.parse_paren_expr_list()?;
                            lhs = PlsqlExpr::InList {
                                expr: Box::new(lhs),
                                list,
                                negated: true,
                            };
                        } else if self.eat_word("LIKE") {
                            let pattern = self.parse_add()?;
                            let escape = if self.eat_word("ESCAPE") {
                                Some(Box::new(self.parse_add()?))
                            } else {
                                None
                            };
                            lhs = PlsqlExpr::Like {
                                expr: Box::new(lhs),
                                pattern: Box::new(pattern),
                                escape,
                                negated: true,
                            };
                        } else {
                            self.pos = save;
                            break;
                        }
                    }
                    Some(STokKind::Word { upper, .. }) if upper == "BETWEEN" => {
                        self.pos += 1;
                        let low = self.parse_add()?;
                        self.expect_word("AND")?;
                        let high = self.parse_add()?;
                        lhs = PlsqlExpr::Between {
                            expr: Box::new(lhs),
                            low: Box::new(low),
                            high: Box::new(high),
                            negated: false,
                        };
                    }
                    Some(STokKind::Word { upper, .. }) if upper == "IN" => {
                        self.pos += 1;
                        let list = self.parse_paren_expr_list()?;
                        lhs = PlsqlExpr::InList {
                            expr: Box::new(lhs),
                            list,
                            negated: false,
                        };
                    }
                    Some(STokKind::Word { upper, .. }) if upper == "LIKE" => {
                        self.pos += 1;
                        let pattern = self.parse_add()?;
                        let escape = if self.eat_word("ESCAPE") {
                            Some(Box::new(self.parse_add()?))
                        } else {
                            None
                        };
                        lhs = PlsqlExpr::Like {
                            expr: Box::new(lhs),
                            pattern: Box::new(pattern),
                            escape,
                            negated: false,
                        };
                    }
                    _ => break,
                }
            }
            Ok(lhs)
        }

        fn parse_add(&mut self) -> Result<PlsqlExpr, DbError> {
            let mut lhs = self.parse_mul()?;
            loop {
                match self.peek().map(|t| &t.kind) {
                    Some(STokKind::Plus) => {
                        self.pos += 1;
                        self.grow_expression()?;
                        let rhs = self.parse_mul()?;
                        lhs = PlsqlExpr::Binary(BinOp::Add, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Minus) => {
                        self.pos += 1;
                        self.grow_expression()?;
                        let rhs = self.parse_mul()?;
                        lhs = PlsqlExpr::Binary(BinOp::Sub, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Concat) => {
                        self.pos += 1;
                        self.grow_expression()?;
                        let rhs = self.parse_mul()?;
                        lhs = PlsqlExpr::Binary(BinOp::Concat, Box::new(lhs), Box::new(rhs));
                    }
                    _ => break,
                }
            }
            Ok(lhs)
        }

        fn parse_mul(&mut self) -> Result<PlsqlExpr, DbError> {
            let mut lhs = self.parse_pow()?;
            loop {
                match self.peek().map(|t| &t.kind) {
                    Some(STokKind::Star) => {
                        // `**` is exponentiation (handled in parse_pow); single `*` is mul
                        if matches!(self.peek_at(1).map(|t| &t.kind), Some(STokKind::Star)) {
                            break;
                        }
                        self.pos += 1;
                        self.grow_expression()?;
                        let rhs = self.parse_pow()?;
                        lhs = PlsqlExpr::Binary(BinOp::Mul, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Slash) => {
                        self.pos += 1;
                        self.grow_expression()?;
                        let rhs = self.parse_pow()?;
                        lhs = PlsqlExpr::Binary(BinOp::Div, Box::new(lhs), Box::new(rhs));
                    }
                    Some(STokKind::Word { upper, .. }) if upper == "MOD" => {
                        self.pos += 1;
                        self.grow_expression()?;
                        let rhs = self.parse_pow()?;
                        lhs = PlsqlExpr::Binary(BinOp::Mod, Box::new(lhs), Box::new(rhs));
                    }
                    _ => break,
                }
            }
            Ok(lhs)
        }

        fn parse_pow(&mut self) -> Result<PlsqlExpr, DbError> {
            let lhs = self.parse_unary()?;
            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Star))
                && matches!(self.peek_at(1).map(|t| &t.kind), Some(STokKind::Star))
            {
                self.pos += 2;
                self.grow_expression()?;
                let rhs = self.parse_pow()?;
                return Ok(PlsqlExpr::Binary(BinOp::Pow, Box::new(lhs), Box::new(rhs)));
            }
            Ok(lhs)
        }

        fn parse_unary(&mut self) -> Result<PlsqlExpr, DbError> {
            match self.peek().map(|t| &t.kind) {
                Some(STokKind::Minus) => {
                    self.pos += 1;
                    self.grow_expression()?;
                    Ok(PlsqlExpr::Unary(UnOp::Neg, Box::new(self.parse_unary()?)))
                }
                Some(STokKind::Plus) => {
                    self.pos += 1;
                    self.grow_expression()?;
                    Ok(PlsqlExpr::Unary(UnOp::Pos, Box::new(self.parse_unary()?)))
                }
                _ => self.parse_primary(),
            }
        }

        fn parse_primary(&mut self) -> Result<PlsqlExpr, DbError> {
            let start = self.pos;
            let tok = self
                .peek()
                .cloned()
                .ok_or_else(|| DbError::Syntax("unexpected end of PL/SQL expression".into()))?;
            match &tok.kind {
                STokKind::LParen => {
                    // Subquery `(SELECT ...)` / `(WITH ...)` -> SQL fallback
                    if matches!(
                        self.peek_at(1).map(|t| &t.kind),
                        Some(STokKind::Word { upper, .. }) if upper == "SELECT" || upper == "WITH"
                    ) {
                        self.skip_balanced_parens()?;
                        return Ok(PlsqlExpr::SqlFallback {
                            raw_sql: self.slice_sql(start, self.pos),
                        });
                    }
                    self.pos += 1;
                    let inner = self.parse_expr()?;
                    if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                        return Err(DbError::Syntax("expected `)` in PL/SQL expression".into()));
                    }
                    self.pos += 1;
                    Ok(inner)
                }
                STokKind::Str(s) => {
                    self.pos += 1;
                    Ok(PlsqlExpr::StrLit(s.clone()))
                }
                STokKind::Number(n) => {
                    self.pos += 1;
                    Ok(PlsqlExpr::NumLit(n.clone()))
                }
                STokKind::Bind(b) => {
                    self.pos += 1;
                    Ok(PlsqlExpr::Bind(b.clone()))
                }
                STokKind::Word { upper, .. } => match upper.as_str() {
                    "NULL" => {
                        self.pos += 1;
                        Ok(PlsqlExpr::Null)
                    }
                    "TRUE" => {
                        self.pos += 1;
                        Ok(PlsqlExpr::BoolLit(true))
                    }
                    "FALSE" => {
                        self.pos += 1;
                        Ok(PlsqlExpr::BoolLit(false))
                    }
                    "SQLCODE" => {
                        self.pos += 1;
                        Ok(PlsqlExpr::SqlCode)
                    }
                    "SQLERRM" => {
                        self.pos += 1;
                        if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                            self.pos += 1;
                            let arg = self.parse_expr()?;
                            if !matches!(self.peek().map(|t| &t.kind), Some(STokKind::RParen)) {
                                return Err(DbError::Syntax("expected `)` closing SQLERRM".into()));
                            }
                            self.pos += 1;
                            Ok(PlsqlExpr::SqlErrm(Some(Box::new(arg))))
                        } else {
                            Ok(PlsqlExpr::SqlErrm(None))
                        }
                    }
                    "CASE" => self.parse_case_expr(),
                    // Typed SQL literals: DATE '...', TIMESTAMP '...', INTERVAL '...' ...
                    "DATE" | "TIMESTAMP" | "INTERVAL"
                        if matches!(self.peek_at(1).map(|t| &t.kind), Some(STokKind::Str(_))) =>
                    {
                        self.pos += 2;
                        // For INTERVAL '...' UNIT [TO UNIT], consume trailing words/parens if any
                        if upper == "INTERVAL" {
                            while matches!(
                                self.peek().map(|t| &t.kind),
                                Some(STokKind::Word { upper: w, .. })
                                    if matches!(w.as_str(), "YEAR" | "MONTH" | "DAY" | "HOUR" | "MINUTE" | "SECOND" | "TO")
                            ) {
                                self.pos += 1;
                                if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                                    self.skip_balanced_parens()?;
                                }
                            }
                        }
                        Ok(PlsqlExpr::SqlFallback {
                            raw_sql: self.slice_sql(start, self.pos),
                        })
                    }
                    // CAST(expr AS type) or EXTRACT(field FROM expr) -> SQL fallback
                    "CAST" | "EXTRACT"
                        if matches!(self.peek_at(1).map(|t| &t.kind), Some(STokKind::LParen)) =>
                    {
                        self.pos += 1;
                        self.skip_balanced_parens()?;
                        Ok(PlsqlExpr::SqlFallback {
                            raw_sql: self.slice_sql(start, self.pos),
                        })
                    }
                    _ => {
                        let first = self.next_ident()?;
                        // Cursor attribute: `c%FOUND`, `SQL%ROWCOUNT`, etc.
                        if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Percent)) {
                            self.pos += 1;
                            let attr_name = self.next_ident()?;
                            let attr = match attr_name.as_str() {
                                "FOUND" => CursorAttrKind::Found,
                                "NOTFOUND" => CursorAttrKind::NotFound,
                                "ISOPEN" => CursorAttrKind::IsOpen,
                                "ROWCOUNT" => CursorAttrKind::RowCount,
                                other => {
                                    return Err(DbError::Unsupported(format!(
                                        "cursor attribute `%{other}` is not supported"
                                    )));
                                }
                            };
                            return Ok(PlsqlExpr::CursorAttr {
                                cursor: first,
                                attr,
                            });
                        }
                        // Dotted name: `rec.col` or `pkg.func(args)`
                        if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                            let mut parts = vec![first];
                            while matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                                self.pos += 1;
                                parts.push(self.next_ident()?);
                            }
                            if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                                let args = self.parse_paren_expr_list()?;
                                return Ok(PlsqlExpr::FuncCall {
                                    name: parts.join("."),
                                    args,
                                    raw_sql: self.slice_sql(start, self.pos),
                                });
                            }
                            if parts.len() == 2 {
                                return Ok(PlsqlExpr::Field(parts[0].clone(), parts[1].clone()));
                            }
                            return Ok(PlsqlExpr::SqlFallback {
                                raw_sql: self.slice_sql(start, self.pos),
                            });
                        }
                        // Function call `func(args)`
                        if matches!(self.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                            let args = self.parse_paren_expr_list()?;
                            return Ok(PlsqlExpr::FuncCall {
                                name: first,
                                args,
                                raw_sql: self.slice_sql(start, self.pos),
                            });
                        }
                        Ok(PlsqlExpr::Var(first))
                    }
                },
                STokKind::QuotedIdent(q) => {
                    let s = q.clone();
                    self.pos += 1;
                    if matches!(self.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
                        self.pos += 1;
                        let col = self.next_ident()?;
                        return Ok(PlsqlExpr::Field(s, col));
                    }
                    Ok(PlsqlExpr::Var(s))
                }
                other => Err(DbError::Syntax(format!(
                    "unexpected token in PL/SQL expression: {other:?}"
                ))),
            }
        }

        fn parse_case_expr(&mut self) -> Result<PlsqlExpr, DbError> {
            self.expect_word("CASE")?;
            let selector = if self.is_word("WHEN") {
                None
            } else {
                Some(Box::new(self.parse_expr()?))
            };
            let mut whens = Vec::new();
            while self.eat_word("WHEN") {
                let cond = self.parse_expr()?;
                self.expect_word("THEN")?;
                let val = self.parse_expr()?;
                whens.push((cond, val));
            }
            let else_expr = if self.eat_word("ELSE") {
                Some(Box::new(self.parse_expr()?))
            } else {
                None
            };
            self.expect_word("END")?;
            Ok(PlsqlExpr::Case {
                selector,
                whens,
                else_expr,
            })
        }
    }

    fn parse_target_slice(tokens: &[STok]) -> Result<Vec<StagedTarget>, DbError> {
        let mut p = 0usize;
        let mut out = Vec::new();
        while p < tokens.len() {
            match &tokens[p].kind {
                STokKind::Bind(b) => {
                    out.push(StagedTarget::Bind(b.clone()));
                    p += 1;
                }
                STokKind::Word { upper, .. } => {
                    let first = upper.clone();
                    p += 1;
                    if matches!(tokens.get(p).map(|t| &t.kind), Some(STokKind::Dot)) {
                        p += 1;
                        let col = match tokens.get(p).map(|t| &t.kind) {
                            Some(STokKind::Word { upper: c, .. }) => c.clone(),
                            Some(STokKind::QuotedIdent(q)) => q.clone(),
                            other => {
                                return Err(DbError::Syntax(format!(
                                    "expected field name after `.` in INTO target, found {other:?}"
                                )));
                            }
                        };
                        p += 1;
                        out.push(StagedTarget::Field(first, col));
                    } else {
                        out.push(StagedTarget::Var(first));
                    }
                }
                STokKind::QuotedIdent(q) => {
                    let first = q.clone();
                    p += 1;
                    if matches!(tokens.get(p).map(|t| &t.kind), Some(STokKind::Dot)) {
                        p += 1;
                        let col = match tokens.get(p).map(|t| &t.kind) {
                            Some(STokKind::Word { upper: c, .. }) => c.clone(),
                            Some(STokKind::QuotedIdent(q2)) => q2.clone(),
                            other => {
                                return Err(DbError::Syntax(format!(
                                    "expected field name after `.` in INTO target, found {other:?}"
                                )));
                            }
                        };
                        p += 1;
                        out.push(StagedTarget::Field(first, col));
                    } else {
                        out.push(StagedTarget::Var(first));
                    }
                }
                other => {
                    return Err(DbError::Syntax(format!(
                        "expected variable target in INTO, found {other:?}"
                    )));
                }
            }
            if p < tokens.len() {
                if matches!(tokens[p].kind, STokKind::Comma) {
                    p += 1;
                    if p == tokens.len() {
                        return Err(DbError::Syntax("trailing `,` in INTO target list".into()));
                    }
                } else {
                    return Err(DbError::Syntax(format!(
                        "expected `,` in INTO target list, found {:?}",
                        tokens[p].kind
                    )));
                }
            }
        }
        Ok(out)
    }

    fn has_top_level_for_update(tokens: &[STok]) -> bool {
        let mut depth = 0i32;
        for i in 0..tokens.len().saturating_sub(1) {
            match &tokens[i].kind {
                STokKind::LParen => depth += 1,
                STokKind::RParen => depth -= 1,
                STokKind::Word { upper, .. } if depth == 0 && upper == "FOR" => {
                    if matches!(
                        &tokens[i + 1].kind,
                        STokKind::Word { upper: next, .. } if next == "UPDATE"
                    ) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn is_builtin_scalar_type(word: &str) -> bool {
        matches!(
            word,
            "NUMBER"
                | "INT"
                | "INTEGER"
                | "SMALLINT"
                | "BIGINT"
                | "TINYINT"
                | "DECIMAL"
                | "NUMERIC"
                | "FLOAT"
                | "REAL"
                | "DOUBLE"
                | "BINARY_FLOAT"
                | "BINARY_DOUBLE"
                | "PLS_INTEGER"
                | "BINARY_INTEGER"
                | "NATURAL"
                | "POSITIVE"
                | "SIGNTYPE"
                | "VARCHAR2"
                | "VARCHAR"
                | "NVARCHAR2"
                | "NVARCHAR"
                | "CHAR"
                | "NCHAR"
                | "CLOB"
                | "NCLOB"
                | "TEXT"
                | "STRING"
                | "BOOLEAN"
                | "BOOL"
                | "DATE"
                | "TIMESTAMP"
                | "RAW"
                | "BLOB"
                | "LONG"
                | "INTERVAL"
        )
    }

    // ------------------------------------------------------------------------
    // Pre-scan for WHERE CURRENT OF cursors
    // ------------------------------------------------------------------------

    fn collect_wco_cursors(stmts: &[StagedStmt], out: &mut HashSet<String>) {
        for stmt in stmts {
            match stmt {
                StagedStmt::SqlDml {
                    where_current_of: Some(c),
                    ..
                } => {
                    out.insert(c.clone());
                }
                StagedStmt::Block(block) => {
                    collect_wco_cursors(&block.statements, out);
                    for h in &block.handlers {
                        collect_wco_cursors(&h.body, out);
                    }
                }
                StagedStmt::If {
                    branches,
                    else_branch,
                } => {
                    for (_, b) in branches {
                        collect_wco_cursors(b, out);
                    }
                    if let Some(eb) = else_branch {
                        collect_wco_cursors(eb, out);
                    }
                }
                StagedStmt::Case {
                    whens, else_branch, ..
                } => {
                    for (_, b) in whens {
                        collect_wco_cursors(b, out);
                    }
                    if let Some(eb) = else_branch {
                        collect_wco_cursors(eb, out);
                    }
                }
                StagedStmt::Loop { body, .. }
                | StagedStmt::While { body, .. }
                | StagedStmt::ForNumeric { body, .. }
                | StagedStmt::ForCursor { body, .. } => {
                    collect_wco_cursors(body, out);
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------------
    // Runtime Values, Scope Frames & Exceptions
    // ------------------------------------------------------------------------

    #[derive(Debug, Clone)]
    struct RecordVal {
        /// Ordered field names (uppercased) so positional SELECT * INTO / FETCH works.
        field_order: Vec<String>,
        fields: HashMap<String, Value>,
    }

    impl RecordVal {
        fn new(field_order: Vec<String>) -> Self {
            let mut fields = HashMap::with_capacity(field_order.len());
            for name in &field_order {
                fields.insert(name.clone(), Value::Null);
            }
            Self {
                field_order,
                fields,
            }
        }

        fn from_row(schema: &[ColumnMeta], row: &Row) -> Self {
            let mut field_order = Vec::with_capacity(schema.len());
            let mut fields = HashMap::with_capacity(schema.len());
            for (col, val) in schema.iter().zip(&row.values) {
                let key = col.name.to_uppercase();
                field_order.push(key.clone());
                fields.insert(key, val.clone());
            }
            Self {
                field_order,
                fields,
            }
        }

        fn get(&self, field: &str) -> Result<&Value, DbError> {
            self.fields.get(field).ok_or_else(|| {
                DbError::PlsqlCompile(format!("component `{field}` must be declared"))
            })
        }

        fn set(&mut self, field: &str, value: Value) -> Result<(), DbError> {
            if !self.fields.contains_key(field) {
                return Err(DbError::PlsqlCompile(format!(
                    "component `{field}` must be declared"
                )));
            }
            self.fields.insert(field.to_string(), value);
            Ok(())
        }

        fn assign_row(&mut self, schema: &[ColumnMeta], row: &Row) -> Result<(), DbError> {
            if self.field_order.is_empty() {
                // Without declared fields the source must name every value.
                if schema.len() != row.values.len() {
                    return Err(DbError::PlsqlCompile(
                        "record has no declared fields to receive these values".into(),
                    ));
                }
                *self = Self::from_row(schema, row);
                return Ok(());
            }
            if row.values.len() != self.field_order.len() {
                return Err(DbError::PlsqlCompile(format!(
                    "wrong number of values in INTO list: expected {}, got {}",
                    self.field_order.len(),
                    row.values.len()
                )));
            }
            for (key, val) in self.field_order.iter().zip(&row.values) {
                self.fields.insert(key.clone(), val.clone());
            }
            Ok(())
        }
    }

    fn too_many_rows_signal() -> ExecSignal {
        ExecSignal::RuntimeErr(ActiveException {
            error: crate::dialect::oracle::raise::too_many_rows(),
            user_exc_id: None,
        })
    }

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    enum CollectionKey {
        Int(i64),
        Str(String),
    }

    #[derive(Debug, Clone)]
    struct CollectionVal {
        kind: CollectionKind,
        values: BTreeMap<CollectionKey, Value>,
    }

    impl CollectionVal {
        fn new(kind: CollectionKind) -> Self {
            Self {
                kind,
                values: BTreeMap::new(),
            }
        }

        fn from_values(kind: CollectionKind, values: Vec<Value>) -> Result<Self, ExecSignal> {
            let mut coll = Self::new(kind);
            for (index, value) in values.into_iter().enumerate() {
                coll.values
                    .insert(CollectionKey::Int(index as i64 + 1), value);
            }
            Ok(coll)
        }

        fn count(&self) -> i64 {
            self.values.len() as i64
        }

        fn first_key(&self) -> Option<CollectionKey> {
            self.values.keys().next().cloned()
        }

        fn last_key(&self) -> Option<CollectionKey> {
            self.values.keys().next_back().cloned()
        }

        fn next_key(&self, key: &CollectionKey) -> Option<CollectionKey> {
            self.values
                .keys()
                .find(|candidate| *candidate > key)
                .cloned()
        }

        fn prior_key(&self, key: &CollectionKey) -> Option<CollectionKey> {
            self.values
                .keys()
                .rev()
                .find(|candidate| *candidate < key)
                .cloned()
        }
    }

    fn collection_key_to_value(key: &CollectionKey) -> Value {
        match key {
            CollectionKey::Int(value) => Value::Int64(*value),
            CollectionKey::Str(value) => Value::Varchar(value.clone()),
        }
    }

    #[derive(Debug, Clone)]
    struct CollectionTypeDef {
        kind: CollectionKind,
        max_len: Option<usize>,
    }

    struct PackageRuntime {
        declarations: Vec<StagedDecl>,
        init: Option<StagedBlock>,
        subs: Vec<std::sync::Arc<StoredSub>>,
        state_key: String,
    }

    enum RuntimeVal {
        Scalar(Value),
        Record(RecordVal),
        Collection(CollectionVal),
        RefCursor(Option<RefCursorState>),
    }

    struct RefCursorState {
        cursor: Box<dyn HostCursor>,
        found: Option<bool>,
        rowcount: u64,
    }

    struct VarSlot {
        val: RuntimeVal,
        is_constant: bool,
        not_null: bool,
    }

    #[derive(Debug, Clone)]
    enum RowLocator {
        Rowid(Value),
        Keys(Vec<(String, Value)>),
    }

    #[derive(Debug, Clone)]
    enum LocatorPlan {
        None,
        HiddenRowid(usize),
        KeyCols(Vec<(String, usize)>),
    }

    struct ExplicitCursorState {
        params: Vec<CursorParam>,
        select_sql: String,
        for_update: bool,
        is_open: bool,
        schema: Vec<ColumnMeta>,
        rows: VecDeque<Row>,
        found: Option<bool>,
        rowcount: u64,
        locator_plan: LocatorPlan,
        current_locator: Option<RowLocator>,
    }

    #[derive(Debug, Clone)]
    struct ExceptionDecl {
        id: u64,
        init_code: Option<u32>,
    }

    #[derive(Default)]
    struct ScopeFrame {
        vars: HashMap<String, VarSlot>,
        cursors: HashMap<String, ExplicitCursorState>,
        exceptions: HashMap<String, ExceptionDecl>,
        record_types: HashMap<String, Vec<String>>,
        collection_types: HashMap<String, CollectionTypeDef>,
    }

    #[derive(Debug, Clone)]
    struct ActiveException {
        error: DbError,
        user_exc_id: Option<u64>,
    }

    enum ExecSignal {
        RuntimeErr(ActiveException),
        CompileErr(DbError),
    }

    #[derive(Debug, Clone)]
    enum ExecFlow {
        Normal,
        Exit(Option<String>),
        Continue(Option<String>),
        Return,
    }

    impl From<DbError> for ExecSignal {
        fn from(err: DbError) -> Self {
            match err {
                // No handler may swallow these.
                DbError::PlsqlCompile(_)
                | DbError::Syntax(_)
                | DbError::Unsupported(_)
                | DbError::Cancelled => ExecSignal::CompileErr(err),
                other => ExecSignal::RuntimeErr(ActiveException {
                    error: other,
                    user_exc_id: None,
                }),
            }
        }
    }

    fn sql_runtime_err(err: DbError) -> ExecSignal {
        ExecSignal::RuntimeErr(ActiveException {
            error: err,
            user_exc_id: None,
        })
    }

    // ------------------------------------------------------------------------
    // Public Entry Point
    // ------------------------------------------------------------------------

    /// Execute an anonymous PL/SQL block against a [`ProceduralHost`], returning
    /// any assigned `:N` out-binds in assignment order.
    pub fn execute_block_with_host(
        host: &mut dyn ProceduralHost,
        sql: &str,
        binds: &[Value],
    ) -> Result<Vec<PlsqlOutBind>, DbError> {
        let mut parser = StagedParser::new(sql)?;
        let block = parser.parse_top_block()?;
        let mut wco_cursors = HashSet::new();
        collect_wco_cursors(&block.statements, &mut wco_cursors);
        for h in &block.handlers {
            collect_wco_cursors(&h.body, &mut wco_cursors);
        }

        let mut rt = PlsqlRuntime {
            host,
            binds,
            scopes: Vec::new(),
            out_binds: Vec::new(),
            active_exception: None,
            last_sql_rowcount: None,
            next_user_exc_id: 1,
            wco_cursors,
            return_value: None,
            call_depth: 0,
            subprograms: HashMap::new(),
            packages: HashMap::new(),
            package_frames: HashMap::new(),
            current_package: None,
            causes: Vec::new(),
            fault_span: None,
        };

        match rt.exec_block(&block) {
            Ok(ExecFlow::Normal | ExecFlow::Return) => Ok(rt.out_binds),
            Ok(ExecFlow::Exit(_) | ExecFlow::Continue(_)) => Err(DbError::PlsqlCompile(
                "EXIT or CONTINUE cannot be used outside a loop".into(),
            )),
            Err(ExecSignal::CompileErr(e)) => {
                rt.report_origin();
                Err(e)
            }
            Err(ExecSignal::RuntimeErr(active)) => {
                rt.report_origin();
                Err(with_causes(active.error, &rt.causes))
            }
        }
    }

    fn with_causes(
        error: DbError,
        causes: &[(super::UnitIdentity, Option<trixdb_core::Span>)],
    ) -> DbError {
        causes.iter().fold(error, |error, (unit, _)| {
            with_definition_cause(error, &unit.owner, &unit.name)
        })
    }

    pub fn parse_trigger(source: &str) -> Result<TriggerHeader, DbError> {
        let mut p = StagedParser::new(source)?;
        p.expect_word("CREATE")?;
        if p.eat_word("OR") {
            p.expect_word("REPLACE")?;
        }
        if !p.eat_word("EDITIONABLE") {
            p.eat_word("NONEDITIONABLE");
        }
        p.expect_word("TRIGGER")?;
        p.next_ident()?;
        while matches!(p.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
            p.pos += 1;
            p.next_ident()?;
        }
        let for_form = p.eat_word("FOR");
        let timing = if for_form {
            TriggerTiming::After
        } else if p.eat_word("BEFORE") {
            TriggerTiming::Before
        } else if p.eat_word("AFTER") {
            TriggerTiming::After
        } else {
            p.expect_word("INSTEAD")?;
            p.expect_word("OF")?;
            TriggerTiming::InsteadOf
        };
        let mut events = Vec::new();
        loop {
            let event = if p.eat_word("INSERT") {
                TriggerEvent::Insert
            } else if p.eat_word("DELETE") {
                TriggerEvent::Delete
            } else {
                p.expect_word("UPDATE")?;
                TriggerEvent::Update
            };
            let mut columns = Vec::new();
            if event == TriggerEvent::Update && p.eat_word("OF") {
                loop {
                    columns.push(p.next_ident()?);
                    if matches!(p.peek().map(|t| &t.kind), Some(STokKind::Comma)) {
                        p.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            events.push((event, columns));
            if !p.eat_word("OR") {
                break;
            }
        }
        p.expect_word("ON")?;
        let mut table = vec![p.next_ident()?];
        while matches!(p.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
            p.pos += 1;
            table.push(p.next_ident()?);
        }
        let mut old_alias = "OLD".to_string();
        let mut new_alias = "NEW".to_string();
        let mut for_each_row = false;
        let mut when = None;
        let mut disabled = false;
        loop {
            if p.eat_word("REFERENCING") {
                while p.is_word("OLD") || p.is_word("NEW") || p.is_word("PARENT") {
                    let which = p.next_ident()?;
                    p.eat_word("AS");
                    let alias = p.next_ident()?;
                    match which.as_str() {
                        "OLD" => old_alias = alias,
                        "NEW" => new_alias = alias,
                        _ => {}
                    }
                }
            } else if p.eat_word("FOR") {
                p.expect_word("EACH")?;
                p.expect_word("ROW")?;
                for_each_row = true;
            } else if p.eat_word("WHEN") {
                if !matches!(p.peek().map(|t| &t.kind), Some(STokKind::LParen)) {
                    return Err(DbError::Syntax("expected `(` after WHEN".into()));
                }
                p.pos += 1;
                let start = p.pos;
                let mut depth = 1usize;
                while let Some(tok) = p.peek() {
                    match tok.kind {
                        STokKind::LParen => depth += 1,
                        STokKind::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    p.pos += 1;
                }
                when = Some(p.slice_sql(start, p.pos));
                p.pos += 1;
            } else if p.eat_word("ENABLE") {
                disabled = false;
            } else if p.eat_word("DISABLE") {
                disabled = true;
            } else if p.eat_word("FOLLOWS") || p.eat_word("PRECEDES") {
                p.next_ident()?;
            } else if p.is_word("COMPOUND") {
                let index = p.pos;
                p.expect_word("COMPOUND")?;
                p.expect_word("TRIGGER")?;
                let start = p.tokens[index].start;
                let body = source[start..]
                    .trim()
                    .trim_end_matches('/')
                    .trim()
                    .to_string();
                let mut checker = StagedParser::new(&body)?;
                let program = checker.parse_compound_body()?;
                let mut sections = trixdb_compiler_port::CompoundTriggerSections::default();
                for section in &program.sections {
                    match (section.timing, section.for_each_row) {
                        (TriggerTiming::Before, false) => sections.before_statement = true,
                        (TriggerTiming::After, false) => sections.after_statement = true,
                        (TriggerTiming::Before, true) => sections.before_each_row = true,
                        (TriggerTiming::After, true) => sections.after_each_row = true,
                        (TriggerTiming::InsteadOf, _) => unreachable!(),
                    }
                }
                return Ok(TriggerHeader {
                    timing,
                    events,
                    table,
                    old_alias,
                    new_alias,
                    for_each_row: false,
                    compound: Some(sections),
                    when,
                    body,
                    order: 0,
                    disabled,
                    rules: trixdb_compiler_port::TriggerRules {
                        reads_own_table: false,
                        fires_on_cascade: true,
                        sees_generated_key: true,
                    },
                });
            } else {
                break;
            }
        }
        if for_form {
            return Err(DbError::Syntax(
                "expected COMPOUND TRIGGER after FOR trigger event".into(),
            ));
        }
        let Some(start) = p.peek().map(|t| t.start) else {
            return Err(DbError::Syntax("trigger has no body".into()));
        };
        Ok(TriggerHeader {
            timing,
            events,
            table,
            old_alias,
            new_alias,
            for_each_row,
            compound: None,
            when,
            body: source[start..].trim().to_string(),
            order: 0,
            disabled,
            rules: trixdb_compiler_port::TriggerRules {
                reads_own_table: false,
                fires_on_cascade: true,
                sees_generated_key: true,
            },
        })
    }

    /// `:alias.` references to the row become plain record references.
    fn strip_row_colons(body: &str, aliases: &[&str]) -> String {
        let bytes = body.as_bytes();
        let mut out = String::with_capacity(body.len());
        let mut i = 0;
        while i < bytes.len() {
            let ch = bytes[i];
            match ch {
                b'\'' => {
                    let start = i;
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\'' {
                            if bytes.get(i + 1) == Some(&b'\'') {
                                i += 2;
                                continue;
                            }
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                    out.push_str(&body[start..i]);
                }
                b'-' if bytes.get(i + 1) == Some(&b'-') => {
                    let start = i;
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    out.push_str(&body[start..i]);
                }
                b':' => {
                    let rest = &body[i + 1..];
                    let word_len = rest
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
                        .count();
                    let word = &rest[..word_len];
                    if word_len > 0
                        && rest.as_bytes().get(word_len) == Some(&b'.')
                        && aliases.iter().any(|alias| alias.eq_ignore_ascii_case(word))
                    {
                        // Blank the sigil, so offsets still match the source.
                        out.push(' ');
                        i += 1;
                    } else {
                        out.push(':');
                        i += 1;
                    }
                }
                _ => {
                    let width = utf8_len(ch);
                    out.push_str(&body[i..i + width]);
                    i += width;
                }
            }
        }
        out
    }

    /// A trigger body compiled once at definition time. The parsed block and
    /// cursor analysis travel with the header; execution never re-parses.
    pub struct CompiledTrigger {
        header: TriggerHeader,
        block: Option<StagedBlock>,
        compound: Option<std::sync::Arc<CompoundProgram>>,
        wco_cursors: HashSet<String>,
        prefix_len: usize,
        source_body: String,
    }

    impl CompiledTrigger {
        pub fn header(&self) -> &TriggerHeader {
            &self.header
        }
    }

    /// Compile a trigger body at creation time.
    pub fn compile_trigger(header: &TriggerHeader) -> Result<CompiledTrigger, DbError> {
        let aliases = [header.old_alias.as_str(), header.new_alias.as_str()];
        let stripped = strip_row_colons(&header.body, &aliases);
        if header.compound.is_some() {
            let mut parser = StagedParser::new(&stripped)?;
            let program = parser.parse_compound_body()?;
            let mut wco_cursors = HashSet::new();
            for section in &program.sections {
                collect_wco_cursors(&section.block.statements, &mut wco_cursors);
                for handler in &section.block.handlers {
                    collect_wco_cursors(&handler.body, &mut wco_cursors);
                }
            }
            return Ok(CompiledTrigger {
                header: header.clone(),
                block: None,
                compound: Some(std::sync::Arc::new(program)),
                wco_cursors,
                prefix_len: 0,
                source_body: header.body.clone(),
            });
        }
        let body = stripped.trim_end().trim_end_matches(';');
        let prefix_len = header
            .when
            .as_ref()
            .map_or(0, |when| format!("BEGIN IF ({when}) THEN ").len());
        let text = match &header.when {
            Some(when) => format!("BEGIN IF ({when}) THEN {body}; END IF; END;"),
            None => format!("{body};"),
        };
        let mut parser = StagedParser::new(&text)?;
        let block = parser.parse_top_block()?;
        let mut wco_cursors = HashSet::new();
        collect_wco_cursors(&block.statements, &mut wco_cursors);
        Ok(CompiledTrigger {
            header: header.clone(),
            block: Some(block),
            compound: None,
            wco_cursors,
            prefix_len,
            source_body: header.body.clone(),
        })
    }

    /// Run a trigger body compiled at creation time. `old` and `new` are the
    /// row images as `(COLUMN, value)` pairs; the possibly modified `new`
    /// image comes back.
    pub fn run_compiled_trigger(
        host: &mut dyn ProceduralHost,
        compiled: &CompiledTrigger,
        event: TriggerEvent,
        phase: trixdb_compiler_port::TriggerPhase,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
        (definition, source): (&str, &str),
    ) -> Result<Option<Vec<(String, Value)>>, DbError> {
        let header = &compiled.header;
        let compound_program = compiled.compound.as_deref();
        let section_block = if let Some(program) = compound_program {
            Some(
                &program
                    .sections
                    .iter()
                    .find(|section| {
                        section.timing == phase.timing()
                            && section.for_each_row == phase.for_each_row()
                    })
                    .ok_or_else(|| {
                        DbError::Internal(format!("compound trigger has no section for {phase:?}"))
                    })?
                    .block,
            )
        } else {
            None
        };
        let frame_key = definition.to_string();
        let saved_frame = if compound_program.is_some() {
            host.trigger_frame(&frame_key)
        } else {
            None
        };
        let mut rt = PlsqlRuntime {
            host,
            binds: &[],
            scopes: vec![ScopeFrame::default()],
            out_binds: Vec::new(),
            active_exception: None,
            last_sql_rowcount: None,
            next_user_exc_id: 1,
            wco_cursors: compiled.wco_cursors.clone(),
            return_value: None,
            call_depth: 0,
            subprograms: HashMap::new(),
            packages: HashMap::new(),
            package_frames: HashMap::new(),
            current_package: None,
            causes: Vec::new(),
            fault_span: None,
        };
        if let Some(program) = compound_program {
            if let Err(signal) = rt.register_declarations(&program.declarations) {
                return Err(match signal {
                    ExecSignal::CompileErr(error) => error,
                    ExecSignal::RuntimeErr(active) => with_causes(active.error, &rt.causes),
                });
            }
            if let Some(saved) = saved_frame {
                for (name, value) in saved {
                    if let Some(slot) = rt.scopes[0].vars.get_mut(&name)
                        && matches!(slot.val, RuntimeVal::Scalar(_))
                    {
                        slot.val = RuntimeVal::Scalar(value);
                    }
                }
            }
        }
        {
            let root = &mut rt.scopes[0];
            let record =
                |root: &mut ScopeFrame, alias: &str, image: Option<Vec<(String, Value)>>| {
                    if let Some(image) = image {
                        let mut rec =
                            RecordVal::new(image.iter().map(|(name, _)| name.clone()).collect());
                        for (name, value) in image {
                            rec.fields.insert(name, value);
                        }
                        root.vars.insert(
                            alias.to_string(),
                            VarSlot {
                                val: RuntimeVal::Record(rec),
                                is_constant: false,
                                not_null: false,
                            },
                        );
                    }
                };
            record(root, &header.old_alias, old);
            record(root, &header.new_alias, new);
            for (name, wanted) in [
                ("INSERTING", TriggerEvent::Insert),
                ("UPDATING", TriggerEvent::Update),
                ("DELETING", TriggerEvent::Delete),
            ] {
                root.vars.insert(
                    name.to_string(),
                    VarSlot {
                        val: RuntimeVal::Scalar(Value::Bool(event == wanted)),
                        is_constant: true,
                        not_null: false,
                    },
                );
            }
        }
        let block = if let Some(block) = section_block {
            block
        } else if let Some(block) = &compiled.block {
            block
        } else {
            return Err(DbError::Internal("compiled trigger has no body".into()));
        };
        let exec_result = rt.exec_block(block);
        if compound_program.is_some() {
            let values: Vec<(String, Value)> = rt.scopes[0]
                .vars
                .iter()
                .filter_map(|(name, slot)| match &slot.val {
                    RuntimeVal::Scalar(value) => Some((name.clone(), value.clone())),
                    _ => None,
                })
                .collect();
            rt.host.store_trigger_frame(&frame_key, values);
        }
        let failed = match exec_result {
            Ok(_) => None,
            Err(ExecSignal::CompileErr(e)) => Some(e),
            Err(ExecSignal::RuntimeErr(active)) => Some(with_causes(active.error, &rt.causes)),
        };
        if let Some(error) = failed {
            rt.report_origin();
            // The body runs inside an optional `WHEN` wrapper; take its
            // length off and place the range back in the stored text.
            let prefix = compiled.prefix_len;
            let span = source
                .find(compiled.source_body.as_str())
                .zip(rt.fault_span)
                .and_then(|(base, span)| {
                    let shift = |at: u32| -> Option<u32> {
                        u32::try_from((at as usize).checked_sub(prefix)? + base).ok()
                    };
                    Some(trixdb_core::Span {
                        start: shift(span.start)?,
                        end: shift(span.end)?,
                    })
                });
            rt.host.note_origin(trixdb_core::DefinitionFrame {
                definition: definition.to_string(),
                span,
            });
            return Err(error);
        }
        let new_image = rt
            .scopes
            .first()
            .and_then(|frame| frame.vars.get(&header.new_alias))
            .and_then(|slot| match &slot.val {
                RuntimeVal::Record(rec) => Some(
                    rec.field_order
                        .iter()
                        .map(|name| (name.clone(), rec.fields[name].clone()))
                        .collect(),
                ),
                _ => None,
            });
        Ok(new_image)
    }

    /// Run a trigger body. `old` and `new` are the row images as
    /// `(COLUMN, value)` pairs; the possibly modified `new` image comes back.
    pub fn run_trigger(
        host: &mut dyn ProceduralHost,
        header: &TriggerHeader,
        event: TriggerEvent,
        old: Option<Vec<(String, Value)>>,
        new: Option<Vec<(String, Value)>>,
        definition: (&str, &str),
    ) -> Result<Option<Vec<(String, Value)>>, DbError> {
        let compiled = compile_trigger(header)?;
        let phase = if header.for_each_row {
            if header.timing == TriggerTiming::Before {
                trixdb_compiler_port::TriggerPhase::BeforeRow
            } else {
                trixdb_compiler_port::TriggerPhase::AfterRow
            }
        } else if header.timing == TriggerTiming::Before {
            trixdb_compiler_port::TriggerPhase::BeforeStatement
        } else {
            trixdb_compiler_port::TriggerPhase::AfterStatement
        };
        run_compiled_trigger(host, &compiled, event, phase, old, new, definition)
    }

    /// A stored procedure or function, parsed once per definition.
    fn parsed_subprogram(
        definition: &trixdb_catalog::ProgramUnitDef,
    ) -> Result<std::sync::Arc<StoredSub>, DbError> {
        definition
            .compiled
            .get_or_try_init(|| StagedParser::new(&definition.source)?.parse_stored_sub())
    }

    /// The declarations and members of a package body, parsed once per
    /// definition. Each use sets the qualifier it resolved the package by.
    fn parsed_package(
        definition: &trixdb_catalog::ProgramUnitDef,
    ) -> Result<std::sync::Arc<ParsedPackage>, DbError> {
        definition
            .compiled
            .get_or_try_init(|| parse_package_body(&definition.source, ""))
    }

    fn parsed_package_spec(
        definition: &trixdb_catalog::ProgramUnitDef,
    ) -> Result<std::sync::Arc<ParsedPackageSpec>, DbError> {
        definition
            .compiled
            .get_or_try_init(|| parse_package_spec(&definition.source))
    }

    pub fn compile_subprogram(definition: &trixdb_catalog::ProgramUnitDef) -> Result<(), DbError> {
        parsed_subprogram(definition).map(|_| ())
    }

    pub fn compile_package_body(
        definition: &trixdb_catalog::ProgramUnitDef,
    ) -> Result<(), DbError> {
        parsed_package(definition).map(|_| ())
    }

    /// The `RETURN` type text of the function `name` of `code`.
    pub fn stored_return_type(code: &super::StoredCode, name: &str) -> Result<String, DbError> {
        let return_type = match code {
            super::StoredCode::Sub { definition, .. } => {
                parsed_subprogram(definition)?.return_type.clone()
            }
            super::StoredCode::Package { definition, .. } => {
                let member = name.rsplit('.').next().unwrap_or(name);
                parsed_package(definition)?
                    .subs
                    .iter()
                    .find(|sub| sub.name == member)
                    .ok_or_else(|| DbError::Syntax(format!("`{name}` is not in the package")))?
                    .return_type
                    .clone()
            }
        };
        return_type.ok_or_else(|| DbError::Syntax("a procedure has no return type".into()))
    }

    /// Check that a package body parses into subprograms the interpreter runs.
    pub fn validate_package_body(source: &str) -> Result<(), DbError> {
        parse_package_body(source, "").map(|_| ())
    }

    /// Parse a `CREATE PACKAGE SPECIFICATION` into its package-level
    /// declarations. Subprogram specifications are validated structurally but
    /// their bodies live in the package body.
    fn parse_package_spec(source: &str) -> Result<ParsedPackageSpec, DbError> {
        let mut p = StagedParser::new(source)?;
        p.expect_word("CREATE")?;
        if p.eat_word("OR") {
            p.expect_word("REPLACE")?;
        }
        if !p.eat_word("EDITIONABLE") {
            p.eat_word("NONEDITIONABLE");
        }
        p.expect_word("PACKAGE")?;
        let mut name = p.next_ident()?;
        while matches!(p.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
            p.pos += 1;
            name = p.next_ident()?;
        }
        // Optional AUTHID clause before IS/AS.
        while !p.is_word("IS") && !p.is_word("AS") {
            if p.peek().is_none() {
                return Err(DbError::Syntax(
                    "expected IS or AS in package specification".into(),
                ));
            }
            p.pos += 1;
        }
        p.pos += 1;
        let mut declarations = Vec::new();
        loop {
            if p.is_word("END") {
                break;
            }
            if p.is_word("FUNCTION") || p.is_word("PROCEDURE") {
                // Skip the subprogram specification through its semicolon.
                p.pos += 1;
                let mut depth = 0usize;
                while let Some(tok) = p.tokens.get(p.pos) {
                    match &tok.kind {
                        STokKind::LParen => depth += 1,
                        STokKind::RParen => depth = depth.saturating_sub(1),
                        STokKind::Semicolon if depth == 0 => {
                            p.pos += 1;
                            break;
                        }
                        _ => {}
                    }
                    p.pos += 1;
                }
                continue;
            }
            p.parse_declaration_item(&mut declarations)?;
        }
        p.expect_word("END")?;
        if matches!(
            p.peek().map(|t| &t.kind),
            Some(STokKind::Word { .. } | STokKind::QuotedIdent(_))
        ) {
            p.pos += 1;
        }
        if matches!(p.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
            p.pos += 1;
        }
        Ok(ParsedPackageSpec { name, declarations })
    }

    /// Parse a `CREATE PACKAGE BODY` into its package-level declarations,
    /// optional initialization block and subprograms.
    fn parse_package_body(source: &str, qualifier: &str) -> Result<ParsedPackage, DbError> {
        let mut p = StagedParser::new(source)?;
        p.expect_word("CREATE")?;
        if p.eat_word("OR") {
            p.expect_word("REPLACE")?;
        }
        if !p.eat_word("EDITIONABLE") {
            p.eat_word("NONEDITIONABLE");
        }
        p.expect_word("PACKAGE")?;
        p.expect_word("BODY")?;
        let mut name = p.next_ident()?;
        while matches!(p.peek().map(|t| &t.kind), Some(STokKind::Dot)) {
            p.pos += 1;
            name = p.next_ident()?;
        }
        if !p.eat_word("IS") {
            p.expect_word("AS")?;
        }
        let mut declarations = Vec::new();
        let mut subs = Vec::new();
        let mut init = None;
        loop {
            if p.is_word("END") {
                break;
            }
            if p.is_word("FUNCTION") || p.is_word("PROCEDURE") {
                let is_function = p.is_word("FUNCTION");
                p.pos += 1;
                // A forward declaration ends in `;` before any `IS`/`AS`.
                let mut ahead = p.pos;
                let mut depth = 0usize;
                let mut forward = false;
                while let Some(tok) = p.tokens.get(ahead) {
                    match &tok.kind {
                        STokKind::LParen => depth += 1,
                        STokKind::RParen => depth = depth.saturating_sub(1),
                        STokKind::Semicolon if depth == 0 => {
                            forward = true;
                            break;
                        }
                        STokKind::Word { upper, .. }
                            if depth == 0 && (upper == "IS" || upper == "AS") =>
                        {
                            break;
                        }
                        _ => {}
                    }
                    ahead += 1;
                }
                if forward {
                    p.pos = ahead + 1;
                    continue;
                }
                let mut sub = p.parse_subprogram(is_function)?;
                sub.package = Some(qualifier.to_string());
                subs.push(sub);
                if matches!(p.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
                    p.pos += 1;
                }
                continue;
            }
            if p.is_word("BEGIN") {
                p.pos += 1;
                let (statements, spans) = p.parse_block_body()?;
                let handlers = if p.eat_word("EXCEPTION") {
                    p.parse_exception_section()?
                } else {
                    Vec::new()
                };
                init = Some(StagedBlock {
                    declarations: Vec::new(),
                    statements,
                    spans,
                    handlers,
                });
                continue;
            }
            p.parse_declaration_item(&mut declarations)?;
        }
        p.expect_word("END")?;
        if matches!(
            p.peek().map(|t| &t.kind),
            Some(STokKind::Word { .. } | STokKind::QuotedIdent(_))
        ) {
            p.pos += 1;
        }
        if matches!(p.peek().map(|t| &t.kind), Some(STokKind::Semicolon)) {
            p.pos += 1;
        }
        if matches!(p.peek().map(|t| &t.kind), Some(STokKind::Slash)) {
            p.pos += 1;
        }
        if let Some(tok) = p.peek() {
            return Err(DbError::Syntax(format!(
                "unexpected tokens after package body: {:?}",
                tok.kind
            )));
        }
        Ok(ParsedPackage {
            name,
            declarations,
            init,
            subs,
        })
    }

    /// Whether the header of a stored unit (the text before its first `IS` or
    /// `AS`) says `AUTHID CURRENT_USER`. `AUTHID DEFINER` and no clause mean
    /// definer rights; any other `AUTHID` is a syntax error rather than a
    /// silent fallback to definer rights.
    pub fn unit_invoker_rights(source: &str) -> Result<bool, DbError> {
        let tokens = s_lex(source)?;
        let mut index = 0;
        while let Some(token) = tokens.get(index) {
            if let STokKind::Word { upper, .. } = &token.kind {
                match upper.as_str() {
                    "IS" | "AS" => break,
                    "AUTHID" => {
                        return match tokens.get(index + 1).map(|token| &token.kind) {
                            Some(STokKind::Word { upper, .. }) if upper == "CURRENT_USER" => {
                                Ok(true)
                            }
                            Some(STokKind::Word { upper, .. }) if upper == "DEFINER" => Ok(false),
                            _ => Err(DbError::Syntax(
                                "AUTHID must be followed by CURRENT_USER or DEFINER".into(),
                            )),
                        };
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        Ok(false)
    }

    pub fn call_function_with_host(
        host: &mut dyn ProceduralHost,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Value, DbError> {
        let mut frame = ScopeFrame::default();
        let mut call_args = Vec::with_capacity(args.len());
        for (index, value) in args.into_iter().enumerate() {
            let var = format!("TRIXDB$ARG{index}");
            frame.vars.insert(
                var.clone(),
                VarSlot {
                    val: RuntimeVal::Scalar(value),
                    is_constant: true,
                    not_null: false,
                },
            );
            call_args.push(CallArg {
                name: None,
                expr: PlsqlExpr::Var(var),
            });
        }
        let mut rt = PlsqlRuntime {
            host,
            binds: &[],
            scopes: vec![frame],
            out_binds: Vec::new(),
            active_exception: None,
            last_sql_rowcount: None,
            next_user_exc_id: 1,
            wco_cursors: HashSet::new(),
            return_value: None,
            call_depth: 0,
            subprograms: HashMap::new(),
            packages: HashMap::new(),
            package_frames: HashMap::new(),
            current_package: None,
            causes: Vec::new(),
            fault_span: None,
        };
        match rt.call_stored(name, &call_args, true) {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(crate::dialect::oracle::raise::not_a_valid_subprogram(name)),
            Err(ExecSignal::CompileErr(e)) => {
                rt.report_origin();
                Err(e)
            }
            Err(ExecSignal::RuntimeErr(active)) => {
                rt.report_origin();
                Err(with_causes(active.error, &rt.causes))
            }
        }
    }

    // ------------------------------------------------------------------------
    // Interpreter Runtime
    // ------------------------------------------------------------------------

    struct PlsqlRuntime<'a> {
        host: &'a mut dyn ProceduralHost,
        binds: &'a [Value],
        scopes: Vec<ScopeFrame>,
        out_binds: Vec<PlsqlOutBind>,
        active_exception: Option<ActiveException>,
        last_sql_rowcount: Option<u64>,
        next_user_exc_id: u64,
        wco_cursors: HashSet<String>,
        /// Value of the `RETURN expr` that ended the running stored function.
        return_value: Option<Value>,
        /// Nesting of stored subprogram calls.
        call_depth: usize,
        /// Parsed stored subprograms by call name; `None` records a miss.
        subprograms: HashMap<String, Option<std::sync::Arc<StoredSub>>>,
        /// Loaded packages by qualifier.
        packages: HashMap<String, std::sync::Arc<PackageRuntime>>,
        /// Package frames not currently active on the scope stack.
        package_frames: HashMap<String, ScopeFrame>,
        /// The package whose member is running, for sibling calls.
        current_package: Option<String>,
        /// Units the unhandled error has left, innermost first, each with the
        /// statement of its source that failed.
        causes: Vec<(super::UnitIdentity, Option<trixdb_core::Span>)>,
        /// The failing statement of the innermost block not yet attributed to
        /// a unit.
        fault_span: Option<trixdb_core::Span>,
    }

    impl<'a> PlsqlRuntime<'a> {
        fn exec_block(&mut self, block: &StagedBlock) -> Result<ExecFlow, ExecSignal> {
            self.scopes.push(ScopeFrame::default());
            let res = self.exec_block_inner(block);
            self.scopes.pop();
            res
        }

        fn exec_block_inner(&mut self, block: &StagedBlock) -> Result<ExecFlow, ExecSignal> {
            // 1. Register declarations in order
            self.register_declarations(&block.declarations)?;

            // 2. Execute body statements; catch runtime errors if handlers exist
            let body_res = self.exec_block_statements(block);
            match body_res {
                Ok(flow) => Ok(flow),
                Err(ExecSignal::RuntimeErr(active)) if !block.handlers.is_empty() => {
                    for handler in &block.handlers {
                        if self.handler_matches(&handler.names, &active) {
                            // Handled: the units it left are no longer part
                            // of any diagnostic.
                            self.causes.clear();
                            self.fault_span = None;
                            self.host.clear_origin();
                            let prev_active = self.active_exception.replace(active);
                            let h_res = self.exec_stmt_list(&handler.body);
                            self.active_exception = prev_active;
                            return h_res;
                        }
                    }
                    Err(ExecSignal::RuntimeErr(active))
                }
                Err(other) => Err(other),
            }
        }

        fn register_declarations(&mut self, declarations: &[StagedDecl]) -> Result<(), ExecSignal> {
            for decl in declarations {
                match decl {
                    StagedDecl::PragmaAutonomousTransaction => {}
                    StagedDecl::Exception { name } => {
                        let id = self.next_user_exc_id;
                        self.next_user_exc_id += 1;
                        self.current_frame_mut().exceptions.insert(
                            name.clone(),
                            ExceptionDecl {
                                id,
                                init_code: None,
                            },
                        );
                    }
                    StagedDecl::PragmaExceptionInit {
                        exception_name,
                        error_code,
                    } => {
                        let abs_code = error_code.unsigned_abs() as u32;
                        let mapped_code = if *error_code == 100 { 1403 } else { abs_code };
                        if let Some(exc) =
                            self.current_frame_mut().exceptions.get_mut(exception_name)
                        {
                            exc.init_code = Some(mapped_code);
                        } else {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                                "identifier `{exception_name}` must be declared before PRAGMA EXCEPTION_INIT"
                            ))));
                        }
                    }
                    StagedDecl::RecordType { name, fields } => {
                        let field_names: Vec<String> =
                            fields.iter().map(|(f, _)| f.clone()).collect();
                        self.current_frame_mut()
                            .record_types
                            .insert(name.clone(), field_names);
                    }
                    StagedDecl::CollectionType {
                        name,
                        kind,
                        max_len,
                        ..
                    } => {
                        self.current_frame_mut().collection_types.insert(
                            name.clone(),
                            CollectionTypeDef {
                                kind: *kind,
                                max_len: *max_len,
                            },
                        );
                    }
                    StagedDecl::Cursor {
                        name,
                        params,
                        select_sql,
                        for_update,
                    } => {
                        self.current_frame_mut().cursors.insert(
                            name.clone(),
                            ExplicitCursorState {
                                params: params.clone(),
                                select_sql: select_sql.clone(),
                                for_update: *for_update,
                                is_open: false,
                                schema: Vec::new(),
                                rows: VecDeque::new(),
                                found: None,
                                rowcount: 0,
                                locator_plan: LocatorPlan::None,
                                current_locator: None,
                            },
                        );
                    }
                    StagedDecl::Var {
                        name,
                        type_spec,
                        is_constant,
                        not_null,
                        default,
                    } => {
                        let init_val = self.init_declared_var(type_spec, default.as_ref())?;
                        if *not_null && is_runtime_val_null(&init_val) {
                            return Err(ExecSignal::RuntimeErr(ActiveException {
                                error: crate::dialect::oracle::raise::plsql_null_assigned_to_not_null(),
                                user_exc_id: None,
                            }));
                        }
                        self.current_frame_mut().vars.insert(
                            name.clone(),
                            VarSlot {
                                val: init_val,
                                is_constant: *is_constant,
                                not_null: *not_null,
                            },
                        );
                    }
                }
            }
            Ok(())
        }

        fn current_frame_mut(&mut self) -> &mut ScopeFrame {
            self.scopes.last_mut().expect("scope frame present")
        }

        fn init_declared_var(
            &mut self,
            type_spec: &StagedType,
            default: Option<&PlsqlExpr>,
        ) -> Result<RuntimeVal, ExecSignal> {
            match type_spec {
                StagedType::RefCursor => Ok(RuntimeVal::RefCursor(None)),
                StagedType::AnchoredRow { parts } => {
                    let rec = self.resolve_rowtype(parts)?;
                    Ok(RuntimeVal::Record(rec))
                }
                StagedType::CustomType(type_name) => {
                    if let Some(fields) = self.lookup_record_type(type_name) {
                        Ok(RuntimeVal::Record(RecordVal::new(fields)))
                    } else if let Some(def) = self.lookup_collection_type(type_name) {
                        let coll = match default {
                            Some(e) => match self.eval_runtime_expr(e)? {
                                RuntimeVal::Collection(coll) => coll,
                                RuntimeVal::Scalar(v) if v.is_null() => {
                                    CollectionVal::new(def.kind)
                                }
                                _ => {
                                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                        format!(
                                            "collection variable of type `{type_name}` requires a collection value"
                                        ),
                                    )));
                                }
                            },
                            None => CollectionVal::new(def.kind),
                        };
                        if let Some(max_len) = def.max_len
                            && coll.values.len() > max_len
                        {
                            return Err(ExecSignal::RuntimeErr(ActiveException {
                                error: crate::dialect::oracle::raise::plsql_value_error(format!(
                                    ": VARRAY index exceeds limit {max_len}"
                                )),
                                user_exc_id: None,
                            }));
                        }
                        Ok(RuntimeVal::Collection(coll))
                    } else {
                        let v = match default {
                            Some(e) => self.eval_expr(e)?,
                            None => Value::Null,
                        };
                        Ok(RuntimeVal::Scalar(v))
                    }
                }
                StagedType::AnchoredCol { parts } => {
                    if parts.len() == 1 {
                        // `other_var%TYPE`
                        if self.lookup_var(&parts[0]).is_none() {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                                "identifier `{}` must be declared",
                                parts[0]
                            ))));
                        }
                    }
                    let v = match default {
                        Some(e) => self.eval_expr(e)?,
                        None => Value::Null,
                    };
                    Ok(RuntimeVal::Scalar(v))
                }
                StagedType::Scalar => {
                    let v = match default {
                        Some(e) => self.eval_expr(e)?,
                        None => Value::Null,
                    };
                    Ok(RuntimeVal::Scalar(v))
                }
            }
        }

        fn resolve_rowtype(&mut self, parts: &[String]) -> Result<RecordVal, ExecSignal> {
            // Check if single part refers to a declared cursor (`c%ROWTYPE`)
            if parts.len() == 1
                && let Some(c) = self.lookup_cursor(&parts[0])
            {
                let select_sql = c.select_sql.clone();
                let (schema, _) = self
                    .host
                    .query_rows(&format!("SELECT * FROM ({select_sql}) WHERE 1 = 0"), &[])
                    .map_err(ExecSignal::CompileErr)?;
                let order = schema.iter().map(|col| col.name.to_uppercase()).collect();
                return Ok(RecordVal::new(order));
            }
            let table_ref = parts.join(".");
            let (schema, _) = self
                .host
                .query_rows(&format!("SELECT * FROM {table_ref} WHERE 1 = 0"), &[])
                .map_err(ExecSignal::CompileErr)?;
            let order = schema.iter().map(|col| col.name.to_uppercase()).collect();
            Ok(RecordVal::new(order))
        }

        fn lookup_record_type(&self, name: &str) -> Option<Vec<String>> {
            self.scopes
                .iter()
                .rev()
                .find_map(|f| f.record_types.get(name).cloned())
        }

        fn lookup_collection_type(&self, name: &str) -> Option<CollectionTypeDef> {
            self.scopes
                .iter()
                .rev()
                .find_map(|f| f.collection_types.get(name).cloned())
        }

        fn collection_key(
            &self,
            kind: CollectionKind,
            index: &Value,
        ) -> Result<CollectionKey, ExecSignal> {
            match index {
                Value::Null => Err(ExecSignal::RuntimeErr(ActiveException {
                    error: crate::dialect::oracle::raise::no_data_found(),
                    user_exc_id: None,
                })),
                Value::Varchar(text) => Ok(CollectionKey::Str(text.clone())),
                other => {
                    if kind != CollectionKind::Associative && matches!(other, Value::Varchar(_)) {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::plsql_value_error(
                                ": invalid collection index type",
                            ),
                            user_exc_id: None,
                        }));
                    }
                    let n = value_to_plsql_i64(other)?;
                    if kind != CollectionKind::Associative && n < 1 {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::plsql_value_error(format!(
                                ": collection index {n} is out of range"
                            )),
                            user_exc_id: None,
                        }));
                    }
                    Ok(CollectionKey::Int(n))
                }
            }
        }

        fn collection_get(&mut self, name: &str, index: Value) -> Result<Value, ExecSignal> {
            let (kind, value) = {
                let Some(slot) = self.lookup_var(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{name}` must be declared"
                    ))));
                };
                let RuntimeVal::Collection(coll) = &slot.val else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "`{name}` is not a collection"
                    ))));
                };
                let key = self.collection_key(coll.kind, &index)?;
                let value = coll.values.get(&key).cloned().ok_or_else(|| {
                    ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::no_data_found(),
                        user_exc_id: None,
                    })
                })?;
                (coll.kind, value)
            };
            let _ = kind;
            Ok(value)
        }

        fn collection_set(
            &mut self,
            name: &str,
            index: Value,
            value: Value,
        ) -> Result<(), ExecSignal> {
            let key = {
                let Some(slot) = self.lookup_var(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{name}` must be declared"
                    ))));
                };
                let RuntimeVal::Collection(coll) = &slot.val else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "`{name}` is not a collection"
                    ))));
                };
                self.collection_key(coll.kind, &index)?
            };
            let Some(slot) = self.lookup_var_mut(name) else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "identifier `{name}` must be declared"
                ))));
            };
            if slot.is_constant {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "expression `{name}` cannot be used as an assignment target"
                ))));
            }
            let RuntimeVal::Collection(coll) = &mut slot.val else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "`{name}` is not a collection"
                ))));
            };
            if coll.kind == CollectionKind::Varray
                && matches!(key, CollectionKey::Int(n) if n > coll.values.len() as i64 + 1)
            {
                return Err(ExecSignal::RuntimeErr(ActiveException {
                    error: crate::dialect::oracle::raise::plsql_value_error(": VARRAY subscript beyond count"),
                    user_exc_id: None,
                }));
            }
            coll.values.insert(key, value);
            Ok(())
        }

        fn eval_runtime_expr(&mut self, expr: &PlsqlExpr) -> Result<RuntimeVal, ExecSignal> {
            match expr {
                PlsqlExpr::FuncCall {
                    name,
                    args,
                    raw_sql: _,
                } if self.lookup_collection_type(name).is_some() => {
                    let Some(def) = self.lookup_collection_type(name) else {
                        unreachable!()
                    };
                    let mut values = Vec::with_capacity(args.len());
                    for arg in args {
                        values.push(self.eval_expr(arg)?);
                    }
                    if let Some(max_len) = def.max_len
                        && values.len() > max_len
                    {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::plsql_value_error(format!(
                                ": VARRAY index exceeds limit {max_len}"
                            )),
                            user_exc_id: None,
                        }));
                    }
                    Ok(RuntimeVal::Collection(CollectionVal::from_values(
                        def.kind, values,
                    )?))
                }
                PlsqlExpr::Var(name) => {
                    if let Some(slot) = self.lookup_var(name)
                        && let RuntimeVal::Collection(coll) = &slot.val
                    {
                        return Ok(RuntimeVal::Collection(coll.clone()));
                    }
                    Ok(RuntimeVal::Scalar(self.eval_expr(expr)?))
                }
                _ => Ok(RuntimeVal::Scalar(self.eval_expr(expr)?)),
            }
        }

        fn lookup_var(&self, name: &str) -> Option<&VarSlot> {
            self.scopes.iter().rev().find_map(|f| f.vars.get(name))
        }

        fn lookup_var_mut(&mut self, name: &str) -> Option<&mut VarSlot> {
            self.scopes
                .iter_mut()
                .rev()
                .find_map(|f| f.vars.get_mut(name))
        }

        fn lookup_cursor(&self, name: &str) -> Option<&ExplicitCursorState> {
            self.scopes.iter().rev().find_map(|f| f.cursors.get(name))
        }

        fn lookup_cursor_mut(&mut self, name: &str) -> Option<&mut ExplicitCursorState> {
            self.scopes
                .iter_mut()
                .rev()
                .find_map(|f| f.cursors.get_mut(name))
        }

        fn lookup_exception(&self, name: &str) -> Option<&ExceptionDecl> {
            self.scopes
                .iter()
                .rev()
                .find_map(|f| f.exceptions.get(name))
        }

        fn handler_matches(&self, names: &[String], active: &ActiveException) -> bool {
            for name in names {
                if name == "OTHERS" {
                    return true;
                }
                if let Some(decl) = self.lookup_exception(name) {
                    if active.user_exc_id == Some(decl.id) {
                        return true;
                    }
                    if let Some(init_code) = decl.init_code
                        && error_matches_oracle_code(&active.error, init_code)
                    {
                        return true;
                    }
                    continue;
                }
                let matched = match name.as_str() {
                    "NO_DATA_FOUND" => error_matches_oracle_code(&active.error, 1403),
                    "TOO_MANY_ROWS" => error_matches_oracle_code(&active.error, 1422),
                    "DUP_VAL_ON_INDEX" => error_matches_oracle_code(&active.error, 1),
                    "ZERO_DIVIDE" => error_matches_oracle_code(&active.error, 1476),
                    "VALUE_ERROR" => error_matches_oracle_code(&active.error, 6502),
                    "INVALID_NUMBER" => error_matches_oracle_code(&active.error, 1722),
                    "CURSOR_ALREADY_OPEN" => error_matches_oracle_code(&active.error, 6511),
                    "INVALID_CURSOR" => error_matches_oracle_code(&active.error, 1001),
                    "CASE_NOT_FOUND" => error_matches_oracle_code(&active.error, 6592),
                    _ => false,
                };
                if matched {
                    return true;
                }
            }
            false
        }

        fn exec_block_statements(&mut self, block: &StagedBlock) -> Result<ExecFlow, ExecSignal> {
            for (index, stmt) in block.statements.iter().enumerate() {
                match self.exec_stmt(stmt) {
                    Ok(ExecFlow::Normal) => {}
                    Ok(flow) => return Ok(flow),
                    Err(signal) => {
                        if self.fault_span.is_none() {
                            self.fault_span = block.spans.get(index).copied();
                        }
                        return Err(signal);
                    }
                }
            }
            Ok(ExecFlow::Normal)
        }

        /// Tell the host which definitions the unhandled failure left.
        fn report_origin(&mut self) {
            for (unit, span) in &self.causes {
                self.host.note_origin(trixdb_core::DefinitionFrame {
                    definition: format!("{}.{}", unit.owner, unit.name),
                    span: *span,
                });
            }
        }

        fn exec_stmt_list(&mut self, stmts: &[StagedStmt]) -> Result<ExecFlow, ExecSignal> {
            for stmt in stmts {
                match self.exec_stmt(stmt)? {
                    ExecFlow::Normal => {}
                    flow => return Ok(flow),
                }
            }
            Ok(ExecFlow::Normal)
        }

        fn exec_stmt(&mut self, stmt: &StagedStmt) -> Result<ExecFlow, ExecSignal> {
            self.host.check_cancel()?;
            match stmt {
                StagedStmt::Null => Ok(ExecFlow::Normal),
                StagedStmt::Return => Ok(ExecFlow::Return),
                StagedStmt::ReturnValue(expr) => {
                    let value = self.eval_expr(expr)?;
                    self.return_value = Some(value);
                    Ok(ExecFlow::Return)
                }
                StagedStmt::Block(block) => self.exec_block(block),
                StagedStmt::Assign { target, expr } => {
                    self.exec_assign(target, expr)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::If {
                    branches,
                    else_branch,
                } => {
                    for (cond, body) in branches {
                        let v = self.eval_expr(cond)?;
                        if v.truthy() == Some(true) {
                            return self.exec_stmt_list(body);
                        }
                    }
                    if let Some(eb) = else_branch {
                        return self.exec_stmt_list(eb);
                    }
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::Case {
                    selector,
                    whens,
                    else_branch,
                } => {
                    if let Some(sel_expr) = selector {
                        let sel_val = self.eval_expr(sel_expr)?;
                        for (w_expr, body) in whens {
                            let w_val = self.eval_expr(w_expr)?;
                            if sel_val.cmp_sql(&w_val) == Some(std::cmp::Ordering::Equal) {
                                return self.exec_stmt_list(body);
                            }
                        }
                    } else {
                        for (w_expr, body) in whens {
                            let cond = self.eval_expr(w_expr)?;
                            if cond.truthy() == Some(true) {
                                return self.exec_stmt_list(body);
                            }
                        }
                    }
                    if let Some(eb) = else_branch {
                        return self.exec_stmt_list(eb);
                    }
                    Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::case_not_found(),
                        user_exc_id: None,
                    }))
                }
                StagedStmt::Loop { label, body } => loop {
                    match self.exec_stmt_list(body)? {
                        ExecFlow::Normal => {}
                        ExecFlow::Continue(None) => continue,
                        ExecFlow::Continue(Some(l)) if label.as_deref() == Some(l.as_str()) => {
                            continue;
                        }
                        ExecFlow::Continue(Some(l)) => return Ok(ExecFlow::Continue(Some(l))),
                        ExecFlow::Exit(None) => return Ok(ExecFlow::Normal),
                        ExecFlow::Exit(Some(l)) if label.as_deref() == Some(l.as_str()) => {
                            return Ok(ExecFlow::Normal);
                        }
                        ExecFlow::Exit(Some(l)) => return Ok(ExecFlow::Exit(Some(l))),
                        ExecFlow::Return => return Ok(ExecFlow::Return),
                    }
                },
                StagedStmt::While { label, cond, body } => loop {
                    let c = self.eval_expr(cond)?;
                    if c.truthy() != Some(true) {
                        return Ok(ExecFlow::Normal);
                    }
                    match self.exec_stmt_list(body)? {
                        ExecFlow::Normal => {}
                        ExecFlow::Continue(None) => continue,
                        ExecFlow::Continue(Some(l)) if label.as_deref() == Some(l.as_str()) => {
                            continue;
                        }
                        ExecFlow::Continue(Some(l)) => return Ok(ExecFlow::Continue(Some(l))),
                        ExecFlow::Exit(None) => return Ok(ExecFlow::Normal),
                        ExecFlow::Exit(Some(l)) if label.as_deref() == Some(l.as_str()) => {
                            return Ok(ExecFlow::Normal);
                        }
                        ExecFlow::Exit(Some(l)) => return Ok(ExecFlow::Exit(Some(l))),
                        ExecFlow::Return => return Ok(ExecFlow::Return),
                    }
                },
                StagedStmt::ForNumeric {
                    label,
                    var,
                    reverse,
                    low,
                    high,
                    body,
                } => {
                    let lo_val = self.eval_expr(low)?;
                    let hi_val = self.eval_expr(high)?;
                    let lo = value_to_plsql_i64(&lo_val)?;
                    let hi = value_to_plsql_i64(&hi_val)?;
                    if lo > hi {
                        return Ok(ExecFlow::Normal);
                    }
                    let mut frame = ScopeFrame::default();
                    frame.vars.insert(
                        var.clone(),
                        VarSlot {
                            val: RuntimeVal::Scalar(Value::Int64(lo)),
                            is_constant: true,
                            not_null: true,
                        },
                    );
                    self.scopes.push(frame);
                    let loop_res =
                        self.run_numeric_for(label.as_deref(), var, *reverse, lo, hi, body);
                    self.scopes.pop();
                    loop_res
                }
                StagedStmt::ForCursor {
                    label,
                    var,
                    cursor,
                    body,
                } => self.exec_for_cursor(label.as_deref(), var, cursor, body),
                StagedStmt::Exit { label, when } => {
                    let fire = match when {
                        Some(cond) => self.eval_expr(cond)?.truthy() == Some(true),
                        None => true,
                    };
                    Ok(if fire {
                        ExecFlow::Exit(label.clone())
                    } else {
                        ExecFlow::Normal
                    })
                }
                StagedStmt::Continue { label, when } => {
                    let fire = match when {
                        Some(cond) => self.eval_expr(cond)?.truthy() == Some(true),
                        None => true,
                    };
                    Ok(if fire {
                        ExecFlow::Continue(label.clone())
                    } else {
                        ExecFlow::Normal
                    })
                }
                StagedStmt::SelectInto {
                    select_sql,
                    targets,
                    bulk_collect,
                } => {
                    self.exec_select_into(select_sql, targets, *bulk_collect)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::OpenFor {
                    var,
                    select_sql,
                    using_args,
                    is_dynamic,
                } => {
                    self.exec_open_for(var, select_sql, using_args, *is_dynamic)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::OpenCursor { name, args } => {
                    self.exec_open_cursor(name, args)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::Fetch {
                    cursor,
                    targets,
                    bulk_collect,
                } => {
                    self.exec_fetch(cursor, targets, *bulk_collect)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::Close { cursor } => {
                    self.exec_close(cursor)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::SqlDmlReturning { sql, targets } => {
                    self.exec_dml_returning(sql, targets)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::SqlDml {
                    sql,
                    where_current_of,
                } => {
                    self.exec_dml(sql, where_current_of.as_deref())?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::ExecuteImmediate {
                    sql_expr,
                    into_targets,
                    using_args,
                } => {
                    self.exec_execute_immediate(sql_expr, into_targets, using_args)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::Raise { exception_name } => self.exec_raise(exception_name.as_deref()),
                StagedStmt::RaiseApplicationError { code, message } => {
                    let code_val = self.eval_expr(code)?;
                    let msg_val = self.eval_expr(message)?;
                    let code_num = value_to_plsql_i64(&code_val)?;
                    if !(-20999..=-20000).contains(&code_num) {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::application_error_out_of_range(code_num),
                            user_exc_id: None,
                        }));
                    }
                    let msg = value_to_plain_string(&msg_val).unwrap_or_default();
                    Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::application_error(code_num.unsigned_abs() as u32, msg),
                        user_exc_id: None,
                    }))
                }
                StagedStmt::ProcCall { name, args } => {
                    self.exec_proc_call(name, args)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::Forall { var, range, body } => {
                    self.exec_forall(var, range, body)?;
                    Ok(ExecFlow::Normal)
                }
                StagedStmt::TxnControl(op) => {
                    let sql = match op {
                        TxnOp::Commit => "COMMIT".to_string(),
                        TxnOp::Rollback(None) => "ROLLBACK".to_string(),
                        TxnOp::Rollback(Some(sp)) => format!("ROLLBACK TO SAVEPOINT {sp}"),
                        TxnOp::Savepoint(sp) => format!("SAVEPOINT {sp}"),
                    };
                    self.host.execute_sql(&sql, &[]).map_err(sql_runtime_err)?;
                    Ok(ExecFlow::Normal)
                }
            }
        }

        fn exec_forall(
            &mut self,
            var: &str,
            range: &ForallRange,
            body: &StagedStmt,
        ) -> Result<(), ExecSignal> {
            let indices: Vec<i64> = match range {
                ForallRange::Range { low, high, reverse } => {
                    let lo = value_to_plsql_i64(&self.eval_expr(low)?)?;
                    let hi = value_to_plsql_i64(&self.eval_expr(high)?)?;
                    if lo > hi {
                        Vec::new()
                    } else if *reverse {
                        (lo..=hi).rev().collect()
                    } else {
                        (lo..=hi).collect()
                    }
                }
                ForallRange::Indices(coll_name) => {
                    let keys = self.collection_keys(coll_name)?;
                    let mut indices = Vec::with_capacity(keys.len());
                    for key in keys {
                        match key {
                            CollectionKey::Int(n) => indices.push(n),
                            CollectionKey::Str(s) => {
                                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                    format!(
                                        "FORALL index over VARCHAR2 collection `{coll_name}` (key `{s}`) is not supported"
                                    ),
                                )));
                            }
                        }
                    }
                    indices
                }
                ForallRange::Values(coll_name) => {
                    let values = self.collection_values(coll_name)?;
                    let mut indices = Vec::with_capacity(values.len());
                    for value in values {
                        indices.push(value_to_plsql_i64(&value)?);
                    }
                    indices
                }
            };
            if indices.is_empty() {
                self.last_sql_rowcount = Some(0);
                return Ok(());
            }
            let mut frame = ScopeFrame::default();
            frame.vars.insert(
                var.to_string(),
                VarSlot {
                    val: RuntimeVal::Scalar(Value::Int64(indices[0])),
                    is_constant: true,
                    not_null: true,
                },
            );
            self.scopes.push(frame);
            let mut total = 0u64;
            let mut failure = None;
            for index in indices {
                if let Some(slot) = self.scopes.last_mut().and_then(|f| f.vars.get_mut(var)) {
                    slot.val = RuntimeVal::Scalar(Value::Int64(index));
                }
                self.last_sql_rowcount = Some(0);
                match self.exec_stmt(body) {
                    Ok(_) => {
                        total += self.last_sql_rowcount.unwrap_or(0);
                    }
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            self.scopes.pop();
            if let Some(error) = failure {
                return Err(error);
            }
            self.last_sql_rowcount = Some(total);
            Ok(())
        }

        fn collection_keys(&self, name: &str) -> Result<Vec<CollectionKey>, ExecSignal> {
            let Some(slot) = self.lookup_var(name) else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "identifier `{name}` must be declared"
                ))));
            };
            let RuntimeVal::Collection(coll) = &slot.val else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "`{name}` is not a collection"
                ))));
            };
            Ok(coll.values.keys().cloned().collect())
        }

        fn collection_values(&self, name: &str) -> Result<Vec<Value>, ExecSignal> {
            let Some(slot) = self.lookup_var(name) else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "identifier `{name}` must be declared"
                ))));
            };
            let RuntimeVal::Collection(coll) = &slot.val else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "`{name}` is not a collection"
                ))));
            };
            Ok(coll.values.values().cloned().collect())
        }

        fn run_numeric_for(
            &mut self,
            label: Option<&str>,
            var: &str,
            reverse: bool,
            lo: i64,
            hi: i64,
            body: &[StagedStmt],
        ) -> Result<ExecFlow, ExecSignal> {
            let mut cur = if reverse { hi } else { lo };
            loop {
                if let Some(slot) = self.scopes.last_mut().and_then(|f| f.vars.get_mut(var)) {
                    slot.val = RuntimeVal::Scalar(Value::Int64(cur));
                }
                match self.exec_stmt_list(body)? {
                    ExecFlow::Normal => {}
                    ExecFlow::Continue(None) => {}
                    ExecFlow::Continue(Some(l)) if label == Some(l.as_str()) => {}
                    ExecFlow::Continue(Some(l)) => return Ok(ExecFlow::Continue(Some(l))),
                    ExecFlow::Exit(None) => return Ok(ExecFlow::Normal),
                    ExecFlow::Exit(Some(l)) if label == Some(l.as_str()) => {
                        return Ok(ExecFlow::Normal);
                    }
                    ExecFlow::Exit(Some(l)) => return Ok(ExecFlow::Exit(Some(l))),
                    ExecFlow::Return => return Ok(ExecFlow::Return),
                }
                if reverse {
                    if cur == lo {
                        break;
                    }
                    cur -= 1;
                } else {
                    if cur == hi {
                        break;
                    }
                    cur += 1;
                }
            }
            Ok(ExecFlow::Normal)
        }

        fn exec_assign(
            &mut self,
            target: &StagedTarget,
            expr: &PlsqlExpr,
        ) -> Result<(), ExecSignal> {
            if let StagedTarget::Bind(label) = target {
                // Cursor-to-out-bind capture (`:2 := xyzzy;`)
                if let PlsqlExpr::Var(var_name) = expr
                    && let Some(slot) = self.lookup_var_mut(var_name)
                    && let RuntimeVal::RefCursor(ref mut opt_rc) = slot.val
                {
                    let Some(rc_state) = opt_rc.take() else {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::invalid_cursor(format!(
                                "cursor variable `{var_name}` is not open"
                            )),
                            user_exc_id: None,
                        }));
                    };
                    self.record_out_bind(label, VarValue::Cursor(rc_state.cursor));
                    return Ok(());
                }
                let val = self.eval_expr(expr)?;
                let out_val = if val.is_null() {
                    VarValue::Null
                } else {
                    VarValue::Scalar(val)
                };
                self.record_out_bind(label, out_val);
                return Ok(());
            }

            let val = self.eval_runtime_expr(expr)?;
            self.assign_target_runtime(target, val)
        }

        fn record_out_bind(&mut self, label: &str, value: VarValue) {
            if let Some(existing) = self.out_binds.iter_mut().find(|b| b.label == label) {
                existing.value = value;
            } else {
                self.out_binds.push(PlsqlOutBind {
                    label: label.to_string(),
                    value,
                });
            }
        }

        fn assign_target_value(
            &mut self,
            target: &StagedTarget,
            val: Value,
        ) -> Result<(), ExecSignal> {
            self.assign_target_runtime(target, RuntimeVal::Scalar(val))
        }

        fn assign_target_runtime(
            &mut self,
            target: &StagedTarget,
            val: RuntimeVal,
        ) -> Result<(), ExecSignal> {
            match target {
                StagedTarget::Bind(label) => {
                    let val = match val {
                        RuntimeVal::Scalar(val) => val,
                        _ => {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                "a collection cannot be bound to an OUT bind".into(),
                            )));
                        }
                    };
                    let out_val = if val.is_null() {
                        VarValue::Null
                    } else {
                        VarValue::Scalar(val)
                    };
                    self.record_out_bind(label, out_val);
                    Ok(())
                }
                StagedTarget::Var(name) => {
                    let Some(slot) = self.lookup_var_mut(name) else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "identifier `{name}` must be declared"
                        ))));
                    };
                    if slot.is_constant {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "expression `{name}` cannot be used as an assignment target"
                        ))));
                    }
                    if slot.not_null && is_runtime_val_null(&val) {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::plsql_null_assigned_to_not_null(),
                            user_exc_id: None,
                        }));
                    }
                    match (&mut slot.val, val) {
                        (RuntimeVal::Scalar(slot_val), RuntimeVal::Scalar(value)) => {
                            *slot_val = value;
                            Ok(())
                        }
                        (RuntimeVal::Collection(slot_val), RuntimeVal::Collection(value)) => {
                            *slot_val = value;
                            Ok(())
                        }
                        (RuntimeVal::Record(_), RuntimeVal::Scalar(Value::Null))
                        | (RuntimeVal::RefCursor(_), RuntimeVal::Scalar(Value::Null)) => Ok(()),
                        _ => Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "cannot assign this value to `{name}`"
                        )))),
                    }
                }
                StagedTarget::Field(rec_name, col_name) => {
                    let value = match val {
                        RuntimeVal::Scalar(value) => value,
                        _ => {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                                "cannot assign a collection to `{rec_name}.{col_name}`"
                            ))));
                        }
                    };
                    if self.lookup_var(rec_name).is_none() {
                        let qualifier = rec_name.to_uppercase();
                        if !self.packages.contains_key(&qualifier) {
                            self.load_package(&qualifier)?;
                        }
                        if self.packages.contains_key(&qualifier) {
                            self.ensure_package_frame(&qualifier)?;
                            let short = {
                                let Some(frame) = self.package_frames.get_mut(&qualifier) else {
                                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                        format!("package `{qualifier}` is not available"),
                                    )));
                                };
                                let Some(slot) = frame.vars.get_mut(col_name) else {
                                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                        format!("component `{col_name}` must be declared"),
                                    )));
                                };
                                if slot.is_constant {
                                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                        format!(
                                            "expression `{qualifier}.{col_name}` cannot be used as an assignment target"
                                        ),
                                    )));
                                }
                                let not_null = slot.not_null;
                                if not_null && value.is_null() {
                                    return Err(ExecSignal::RuntimeErr(ActiveException {
                                        error: crate::dialect::oracle::raise::plsql_null_assigned_to_not_null(),
                                        user_exc_id: None,
                                    }));
                                }
                                match &mut slot.val {
                                    RuntimeVal::Scalar(slot_value) => {
                                        *slot_value = value.clone();
                                        true
                                    }
                                    _ => false,
                                }
                            };
                            if short {
                                if let Some(values) = self
                                    .package_frames
                                    .get(&qualifier)
                                    .map(Self::package_frame_scalars)
                                {
                                    self.persist_package_values(&qualifier, values);
                                }
                                return Ok(());
                            }
                        }
                    }
                    let Some(slot) = self.lookup_var_mut(rec_name) else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "identifier `{rec_name}` must be declared"
                        ))));
                    };
                    if slot.is_constant {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "expression `{rec_name}` cannot be used as an assignment target"
                        ))));
                    }
                    match &mut slot.val {
                        RuntimeVal::Record(rec) => {
                            rec.set(col_name, value).map_err(ExecSignal::CompileErr)
                        }
                        _ => Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "`{rec_name}` is not a record variable"
                        )))),
                    }
                }
                StagedTarget::Index(name, index_expr) => {
                    let index = self.eval_expr(index_expr)?;
                    let value = match val {
                        RuntimeVal::Scalar(value) => value,
                        _ => {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                "collection elements must be scalar values".into(),
                            )));
                        }
                    };
                    self.collection_set(name, index, value)
                }
            }
        }

        fn assign_row_to_targets(
            &mut self,
            targets: &[StagedTarget],
            schema: &[ColumnMeta],
            row: &Row,
        ) -> Result<(), ExecSignal> {
            // Single record target (`SELECT * INTO r` / `FETCH c INTO r`)
            if targets.len() == 1
                && let StagedTarget::Var(name) = &targets[0]
            {
                let Some(slot) = self.lookup_var_mut(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{name}` must be declared"
                    ))));
                };
                if let RuntimeVal::Record(rec) = &mut slot.val {
                    return rec.assign_row(schema, row).map_err(ExecSignal::CompileErr);
                }
            }

            if targets.len() != row.values.len() {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "wrong number of values in INTO list: expected {}, got {}",
                    targets.len(),
                    row.values.len()
                ))));
            }
            for (t, v) in targets.iter().zip(&row.values) {
                self.assign_target_value(t, v.clone())?;
            }
            Ok(())
        }

        fn exec_select_into(
            &mut self,
            select_sql: &str,
            targets: &[StagedTarget],
            bulk_collect: bool,
        ) -> Result<(), ExecSignal> {
            // Validate targets are declared before executing SQL
            self.validate_targets_declared(targets)?;
            let (rendered, sql_binds) = self.prepare_sql_with_vars(select_sql)?;
            let (schema, rows) = self
                .host
                .query_rows(&rendered, &sql_binds)
                .map_err(sql_runtime_err)?;
            if bulk_collect {
                self.last_sql_rowcount = Some(rows.len() as u64);
                return self.fill_collection_targets(targets, &schema, &rows);
            }
            if rows.is_empty() {
                self.last_sql_rowcount = Some(0);
                return Err(ExecSignal::RuntimeErr(ActiveException {
                    error: crate::dialect::oracle::raise::no_data_found(),
                    user_exc_id: None,
                }));
            }
            if rows.len() > 1 {
                self.last_sql_rowcount = Some(rows.len() as u64);
                return Err(too_many_rows_signal());
            }
            self.last_sql_rowcount = Some(1);
            self.assign_row_to_targets(targets, &schema, &rows[0])
        }

        fn fill_collection_targets(
            &mut self,
            targets: &[StagedTarget],
            schema: &[ColumnMeta],
            rows: &[Row],
        ) -> Result<(), ExecSignal> {
            let fill =
                |slot: &mut VarSlot, name: &str, values: Vec<Value>| -> Result<(), ExecSignal> {
                    if slot.is_constant {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "expression `{name}` cannot be used as an assignment target"
                        ))));
                    }
                    let RuntimeVal::Collection(coll) = &mut slot.val else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "BULK COLLECT target `{name}` must be a collection"
                        ))));
                    };
                    coll.values.clear();
                    for (index, value) in values.into_iter().enumerate() {
                        coll.values
                            .insert(CollectionKey::Int(index as i64 + 1), value);
                    }
                    Ok(())
                };
            if targets.len() == 1 && schema.len() == 1 {
                let StagedTarget::Var(name) = &targets[0] else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                        "BULK COLLECT INTO requires a collection variable".into(),
                    )));
                };
                let values: Vec<Value> = rows
                    .iter()
                    .map(|row| row.values.first().cloned().unwrap_or(Value::Null))
                    .collect();
                let Some(slot) = self.lookup_var_mut(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{name}` must be declared"
                    ))));
                };
                fill(slot, name, values)?;
                return Ok(());
            }
            if targets.len() != schema.len() {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "wrong number of targets in BULK COLLECT INTO: expected {}, got {}",
                    schema.len(),
                    targets.len()
                ))));
            }
            for (column, target) in targets.iter().enumerate() {
                let StagedTarget::Var(name) = target else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                        "BULK COLLECT INTO requires collection variables".into(),
                    )));
                };
                let values: Vec<Value> = rows
                    .iter()
                    .map(|row| row.values.get(column).cloned().unwrap_or(Value::Null))
                    .collect();
                let Some(slot) = self.lookup_var_mut(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{name}` must be declared"
                    ))));
                };
                fill(slot, name, values)?;
            }
            Ok(())
        }

        fn validate_targets_declared(&self, targets: &[StagedTarget]) -> Result<(), ExecSignal> {
            for t in targets {
                match t {
                    StagedTarget::Bind(_) => {}
                    StagedTarget::Var(name)
                    | StagedTarget::Field(name, _)
                    | StagedTarget::Index(name, _) => {
                        if self.lookup_var(name).is_none() {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                                "identifier `{name}` must be declared"
                            ))));
                        }
                    }
                }
            }
            Ok(())
        }

        fn exec_open_for(
            &mut self,
            var: &str,
            select_sql: &str,
            using_args: &[PlsqlExpr],
            is_dynamic: bool,
        ) -> Result<(), ExecSignal> {
            let Some(slot) = self.lookup_var(var) else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "PL/SQL cursor variable `{var}` is not declared"
                ))));
            };
            if !matches!(slot.val, RuntimeVal::RefCursor(_)) {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "`{var}` is not a cursor variable"
                ))));
            }
            let (final_sql, sql_binds) = if is_dynamic {
                let expr = StagedParser::new(select_sql)
                    .and_then(|mut p| p.parse_expr())
                    .map_err(ExecSignal::CompileErr)?;
                let dyn_sql_val = self.eval_expr(&expr)?;
                let dyn_sql = value_to_plain_string(&dyn_sql_val).ok_or_else(|| {
                    ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::plsql_null_dynamic_sql(
                            "dynamic SQL string in OPEN FOR",
                        ),
                        user_exc_id: None,
                    })
                })?;
                let mut binds = Vec::with_capacity(using_args.len());
                for arg in using_args {
                    binds.push(self.eval_expr(arg)?);
                }
                let rewritten = rewrite_positional_placeholders(&dyn_sql, binds.len());
                (rewritten, binds)
            } else {
                self.prepare_sql_with_vars(select_sql)?
            };

            let cursor = self
                .host
                .open_cursor(&final_sql, &sql_binds)
                .map_err(sql_runtime_err)?;
            let slot_mut = self.lookup_var_mut(var).expect("cursor var exists");
            slot_mut.val = RuntimeVal::RefCursor(Some(RefCursorState {
                cursor,
                found: None,
                rowcount: 0,
            }));
            Ok(())
        }

        fn exec_open_cursor(&mut self, name: &str, args: &[PlsqlExpr]) -> Result<(), ExecSignal> {
            let (params, select_sql, for_update, is_open) = {
                let Some(c) = self.lookup_cursor(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "cursor `{name}` must be declared"
                    ))));
                };
                (
                    c.params.clone(),
                    c.select_sql.clone(),
                    c.for_update,
                    c.is_open,
                )
            };
            if is_open {
                return Err(ExecSignal::RuntimeErr(ActiveException {
                    error: crate::dialect::oracle::raise::cursor_already_open(format!(
                        "PL/SQL: cursor `{name}` already open"
                    )),
                    user_exc_id: None,
                }));
            }

            // Evaluate cursor arguments and push parameter frame
            let mut param_frame = ScopeFrame::default();
            for (idx, param) in params.iter().enumerate() {
                let val = if let Some(arg_expr) = args.get(idx) {
                    self.eval_expr(arg_expr)?
                } else if let Some(def_expr) = &param.default {
                    self.eval_expr(def_expr)?
                } else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "wrong number of arguments in call to cursor `{name}`"
                    ))));
                };
                param_frame.vars.insert(
                    param.name.clone(),
                    VarSlot {
                        val: RuntimeVal::Scalar(val),
                        is_constant: true,
                        not_null: false,
                    },
                );
            }

            self.scopes.push(param_frame);
            let prep_res = self.prepare_cursor_query(&select_sql, name, for_update);
            self.scopes.pop();
            let (schema, rows, locator_plan) = prep_res?;

            let c_mut = self.lookup_cursor_mut(name).expect("cursor present");
            c_mut.is_open = true;
            c_mut.schema = schema;
            c_mut.rows = rows.into();
            c_mut.found = None;
            c_mut.rowcount = 0;
            c_mut.locator_plan = locator_plan;
            c_mut.current_locator = None;
            Ok(())
        }

        fn prepare_cursor_query(
            &mut self,
            select_sql: &str,
            cursor_name: &str,
            for_update: bool,
        ) -> Result<(Vec<ColumnMeta>, Vec<Row>, LocatorPlan), ExecSignal> {
            let needs_locator = for_update || self.wco_cursors.contains(cursor_name);
            if needs_locator
                && let Some((aug_sql, plan)) = self.try_augment_cursor_for_locator(select_sql)
            {
                let (rendered, sql_binds) = self.prepare_sql_with_vars(&aug_sql)?;
                let (mut schema, rows) = self
                    .host
                    .query_rows(&rendered, &sql_binds)
                    .map_err(sql_runtime_err)?;
                // Strip injected hidden locator columns from the visible schema
                // while keeping the row values intact for locator extraction!
                let visible_count = match &plan {
                    LocatorPlan::None => schema.len(),
                    LocatorPlan::HiddenRowid(idx) => *idx,
                    LocatorPlan::KeyCols(cols) => cols.first().map_or(schema.len(), |(_, i)| *i),
                };
                schema.truncate(visible_count);
                return Ok((schema, rows, plan));
            }
            let (rendered, sql_binds) = self.prepare_sql_with_vars(select_sql)?;
            let (schema, rows) = self
                .host
                .query_rows(&rendered, &sql_binds)
                .map_err(sql_runtime_err)?;
            Ok((schema, rows, LocatorPlan::None))
        }

        fn try_augment_cursor_for_locator(
            &mut self,
            select_sql: &str,
        ) -> Option<(String, LocatorPlan)> {
            let pre = preprocess_rowid_word(select_sql);
            let stmts = SqlParser::parse_sql(&OracleDialect {}, &pre).ok()?;
            if stmts.len() != 1 {
                return None;
            }
            let AstStatement::Query(query) = &stmts[0] else {
                return None;
            };
            let SetExpr::Select(select) = query.body.as_ref() else {
                return None;
            };
            if select.from.len() != 1 {
                return None;
            }
            let TableFactor::Table { name, alias, .. } = &select.from[0].relation else {
                return None;
            };
            let table_sql = name.to_string();
            let qualifier = alias
                .as_ref()
                .map(|a| a.name.to_string())
                .unwrap_or_else(|| table_sql.clone());
            let base_col_count = select.projection.len();

            // 1. Probe hidden `_ROWID`
            if self
                .host
                .query_rows(
                    &format!("SELECT \"_ROWID\" FROM {table_sql} WHERE 1 = 0"),
                    &[],
                )
                .is_ok()
            {
                let item = format!("{qualifier}.\"_ROWID\" AS \"__PLSQL_ROWID\"");
                // A bare `*` cannot be followed by another item.
                let starred = matches!(select.projection.first(), Some(SelectItem::Wildcard(_)));
                let has_wildcard = select.projection.iter().any(|p| {
                    matches!(
                        p,
                        SelectItem::QualifiedWildcard(_, _) | SelectItem::Wildcard(_)
                    )
                });
                let visible_len = if has_wildcard || starred {
                    let (w_schema, _) = self
                        .host
                        .query_rows(&format!("SELECT * FROM {table_sql} WHERE 1 = 0"), &[])
                        .ok()?;
                    w_schema.len() + (base_col_count - 1)
                } else {
                    base_col_count
                };
                let star = starred.then(|| format!("{qualifier}.*"));
                let augmented = add_projection_items(select_sql, star.as_deref(), &[item])?;
                return Some((augmented, LocatorPlan::HiddenRowid(visible_len)));
            }

            // 2. Fall back to Primary Key columns from USER_CONS_COLUMNS
            let raw_tbl = name
                .0
                .last()
                .map(|p| p.to_string().replace('"', "").to_uppercase())?;
            if let Ok((_, pk_rows)) = self.host.query_rows(
                "SELECT cols.column_name \
                 FROM user_constraints c \
                 JOIN user_cons_columns cols ON c.constraint_name = cols.constraint_name \
                 WHERE c.table_name = :1 AND c.constraint_type = 'P' \
                 ORDER BY cols.position",
                &[Value::Varchar(raw_tbl)],
            ) && !pk_rows.is_empty()
            {
                let mut key_cols = Vec::with_capacity(pk_rows.len());
                let mut visible_len = base_col_count;
                let mut star = None;
                if select
                    .projection
                    .iter()
                    .any(|p| matches!(p, SelectItem::Wildcard(_)))
                    && let Ok((w_schema, _)) = self
                        .host
                        .query_rows(&format!("SELECT * FROM {table_sql} WHERE 1 = 0"), &[])
                {
                    visible_len = w_schema.len() + (base_col_count - 1);
                    star = Some(format!("{qualifier}.*"));
                }
                let mut items = Vec::with_capacity(pk_rows.len());
                for (i, r) in pk_rows.iter().enumerate() {
                    let col = value_to_plain_string(&r.values[0])?;
                    items.push(format!("{qualifier}.\"{col}\" AS \"__PLSQL_PK_{i}\""));
                    key_cols.push((col, visible_len + i));
                }
                let augmented = add_projection_items(select_sql, star.as_deref(), &items)?;
                return Some((augmented, LocatorPlan::KeyCols(key_cols)));
            }

            None
        }

        fn exec_fetch(
            &mut self,
            cursor_name: &str,
            targets: &[StagedTarget],
            bulk_collect: bool,
        ) -> Result<(), ExecSignal> {
            self.validate_targets_declared(targets)?;

            // Check explicit declared cursor first, then SYS_REFCURSOR variable
            if self.lookup_cursor(cursor_name).is_some() {
                if bulk_collect {
                    let (schema, rows) = {
                        let c = self.lookup_cursor_mut(cursor_name).expect("cursor present");
                        if !c.is_open {
                            return Err(ExecSignal::RuntimeErr(ActiveException {
                                error: crate::dialect::oracle::raise::invalid_cursor(format!(
                                    "invalid cursor `{cursor_name}`"
                                )),
                                user_exc_id: None,
                            }));
                        }
                        let mut rows = Vec::new();
                        while let Some(mut full_row) = c.rows.pop_front() {
                            full_row.values.truncate(c.schema.len());
                            rows.push(full_row);
                        }
                        let found = !rows.is_empty();
                        c.found = Some(found);
                        c.rowcount += rows.len() as u64;
                        c.current_locator = None;
                        (c.schema.clone(), rows)
                    };
                    self.last_sql_rowcount = Some(rows.len() as u64);
                    return self.fill_collection_targets(targets, &schema, &rows);
                }
                let (schema, next_row, locator) = {
                    let c = self.lookup_cursor_mut(cursor_name).expect("cursor present");
                    if !c.is_open {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::invalid_cursor(format!(
                                "invalid cursor `{cursor_name}`"
                            )),
                            user_exc_id: None,
                        }));
                    }
                    match c.rows.pop_front() {
                        Some(mut full_row) => {
                            let loc = extract_locator(&c.locator_plan, &full_row);
                            full_row.values.truncate(c.schema.len());
                            c.found = Some(true);
                            c.rowcount += 1;
                            c.current_locator = loc.clone();
                            (c.schema.clone(), Some(full_row), loc)
                        }
                        None => {
                            c.found = Some(false);
                            c.current_locator = None;
                            (c.schema.clone(), None, None)
                        }
                    }
                };
                let _ = locator;
                if let Some(row) = next_row {
                    self.assign_row_to_targets(targets, &schema, &row)?;
                }
                return Ok(());
            }

            // RefCursor variable (`FETCH rc INTO ...`)
            if bulk_collect {
                let (schema, rows) = {
                    let Some(slot) = self.lookup_var_mut(cursor_name) else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "cursor `{cursor_name}` must be declared"
                        ))));
                    };
                    let RuntimeVal::RefCursor(opt_rc) = &mut slot.val else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "cursor `{cursor_name}` must be declared"
                        ))));
                    };
                    let Some(rc) = opt_rc.as_mut() else {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::invalid_cursor(format!(
                                "invalid cursor `{cursor_name}`"
                            )),
                            user_exc_id: None,
                        }));
                    };
                    let schema = rc.cursor.schema().to_vec();
                    let mut rows_rows = Vec::new();
                    while let Some(row) = rc.cursor.next_row().map_err(sql_runtime_err)? {
                        rows_rows.push(row);
                    }
                    rc.found = Some(!rows_rows.is_empty());
                    rc.rowcount += rows_rows.len() as u64;
                    (schema, rows_rows)
                };
                self.last_sql_rowcount = Some(rows.len() as u64);
                return self.fill_collection_targets(targets, &schema, &rows);
            }
            if let Some(slot) = self.lookup_var_mut(cursor_name)
                && let RuntimeVal::RefCursor(opt_rc) = &mut slot.val
            {
                let Some(rc) = opt_rc.as_mut() else {
                    return Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::invalid_cursor(format!(
                            "invalid cursor `{cursor_name}`"
                        )),
                        user_exc_id: None,
                    }));
                };
                let schema = rc.cursor.schema().to_vec();
                let next_row = rc.cursor.next_row().map_err(sql_runtime_err)?;
                match next_row {
                    Some(row) => {
                        rc.found = Some(true);
                        rc.rowcount += 1;
                        self.assign_row_to_targets(targets, &schema, &row)?;
                    }
                    None => {
                        rc.found = Some(false);
                    }
                }
                return Ok(());
            }

            Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                "cursor `{cursor_name}` must be declared"
            ))))
        }

        fn exec_close(&mut self, cursor_name: &str) -> Result<(), ExecSignal> {
            if let Some(c) = self.lookup_cursor_mut(cursor_name) {
                if !c.is_open {
                    return Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::invalid_cursor(format!(
                            "invalid cursor `{cursor_name}`"
                        )),
                        user_exc_id: None,
                    }));
                }
                c.is_open = false;
                c.rows.clear();
                c.current_locator = None;
                return Ok(());
            }
            if let Some(slot) = self.lookup_var_mut(cursor_name)
                && let RuntimeVal::RefCursor(opt_rc) = &mut slot.val
            {
                // Closing a result set is releasing it.
                let Some(_released) = opt_rc.take() else {
                    return Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::invalid_cursor(format!(
                            "invalid cursor `{cursor_name}`"
                        )),
                        user_exc_id: None,
                    }));
                };
                return Ok(());
            }
            Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                "cursor `{cursor_name}` must be declared"
            ))))
        }

        fn exec_for_cursor(
            &mut self,
            label: Option<&str>,
            var: &str,
            source: &CursorSourceSpec,
            body: &[StagedStmt],
        ) -> Result<ExecFlow, ExecSignal> {
            match source {
                CursorSourceSpec::InlineQuery(sql) => {
                    let (rendered, sql_binds) = self.prepare_sql_with_vars(sql)?;
                    let (schema, rows) = self
                        .host
                        .query_rows(&rendered, &sql_binds)
                        .map_err(sql_runtime_err)?;
                    let mut frame = ScopeFrame::default();
                    frame.vars.insert(
                        var.to_string(),
                        VarSlot {
                            val: RuntimeVal::Record(RecordVal::new(Vec::new())),
                            is_constant: false,
                            not_null: false,
                        },
                    );
                    self.scopes.push(frame);
                    let res = self.run_cursor_rows_loop(label, var, &schema, rows, body);
                    self.scopes.pop();
                    res
                }
                CursorSourceSpec::Named { name, args } => {
                    self.exec_open_cursor(name, args)?;
                    let mut frame = ScopeFrame::default();
                    frame.vars.insert(
                        var.to_string(),
                        VarSlot {
                            val: RuntimeVal::Record(RecordVal::new(Vec::new())),
                            is_constant: false,
                            not_null: false,
                        },
                    );
                    self.scopes.push(frame);
                    let res = self.run_named_cursor_loop(label, var, name, body);
                    self.scopes.pop();
                    // Close cursor automatically on loop completion or unwinding
                    if let Some(c) = self.lookup_cursor_mut(name) {
                        c.is_open = false;
                        c.rows.clear();
                        c.current_locator = None;
                    }
                    res
                }
            }
        }

        fn run_cursor_rows_loop(
            &mut self,
            label: Option<&str>,
            var: &str,
            schema: &[ColumnMeta],
            rows: Vec<Row>,
            body: &[StagedStmt],
        ) -> Result<ExecFlow, ExecSignal> {
            for row in rows {
                let rec = RecordVal::from_row(schema, &row);
                if let Some(slot) = self.scopes.last_mut().and_then(|f| f.vars.get_mut(var)) {
                    slot.val = RuntimeVal::Record(rec);
                }
                match self.exec_stmt_list(body)? {
                    ExecFlow::Normal => {}
                    ExecFlow::Continue(None) => continue,
                    ExecFlow::Continue(Some(l)) if label == Some(l.as_str()) => continue,
                    ExecFlow::Continue(Some(l)) => return Ok(ExecFlow::Continue(Some(l))),
                    ExecFlow::Exit(None) => return Ok(ExecFlow::Normal),
                    ExecFlow::Exit(Some(l)) if label == Some(l.as_str()) => {
                        return Ok(ExecFlow::Normal);
                    }
                    ExecFlow::Exit(Some(l)) => return Ok(ExecFlow::Exit(Some(l))),
                    ExecFlow::Return => return Ok(ExecFlow::Return),
                }
            }
            Ok(ExecFlow::Normal)
        }

        fn run_named_cursor_loop(
            &mut self,
            label: Option<&str>,
            var: &str,
            cursor_name: &str,
            body: &[StagedStmt],
        ) -> Result<ExecFlow, ExecSignal> {
            loop {
                let next = {
                    let c = self.lookup_cursor_mut(cursor_name).expect("cursor present");
                    match c.rows.pop_front() {
                        Some(mut full_row) => {
                            let loc = extract_locator(&c.locator_plan, &full_row);
                            full_row.values.truncate(c.schema.len());
                            c.found = Some(true);
                            c.rowcount += 1;
                            c.current_locator = loc;
                            Some((c.schema.clone(), full_row))
                        }
                        None => {
                            c.found = Some(false);
                            c.current_locator = None;
                            None
                        }
                    }
                };
                let Some((schema, row)) = next else {
                    break;
                };
                let rec = RecordVal::from_row(&schema, &row);
                if let Some(slot) = self.scopes.last_mut().and_then(|f| f.vars.get_mut(var)) {
                    slot.val = RuntimeVal::Record(rec);
                }
                match self.exec_stmt_list(body)? {
                    ExecFlow::Normal => {}
                    ExecFlow::Continue(None) => continue,
                    ExecFlow::Continue(Some(l)) if label == Some(l.as_str()) => continue,
                    ExecFlow::Continue(Some(l)) => return Ok(ExecFlow::Continue(Some(l))),
                    ExecFlow::Exit(None) => return Ok(ExecFlow::Normal),
                    ExecFlow::Exit(Some(l)) if label == Some(l.as_str()) => {
                        return Ok(ExecFlow::Normal);
                    }
                    ExecFlow::Exit(Some(l)) => return Ok(ExecFlow::Exit(Some(l))),
                    ExecFlow::Return => return Ok(ExecFlow::Return),
                }
            }
            Ok(ExecFlow::Normal)
        }

        fn exec_dml_returning(
            &mut self,
            sql: &str,
            targets: &[StagedTarget],
        ) -> Result<(), ExecSignal> {
            self.validate_targets_declared(targets)?;
            let (rendered, sql_binds) = self.prepare_sql_with_vars(sql)?;
            let rows = self
                .host
                .execute_returning(&rendered, &sql_binds)
                .map_err(sql_runtime_err)?;
            self.last_sql_rowcount = Some(rows.len() as u64);
            match rows.as_slice() {
                [] => Ok(()),
                [row] => self.assign_row_to_targets(targets, &[], row),
                _ => Err(too_many_rows_signal()),
            }
        }

        fn exec_dml(
            &mut self,
            sql: &str,
            where_current_of: Option<&str>,
        ) -> Result<(), ExecSignal> {
            let (mut rendered, mut sql_binds) = self.prepare_sql_with_vars(sql)?;
            if let Some(cursor_name) = where_current_of {
                let loc = {
                    let Some(c) = self.lookup_cursor(cursor_name) else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "cursor `{cursor_name}` must be declared"
                        ))));
                    };
                    if !c.is_open {
                        return Err(ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::invalid_cursor(format!(
                                "invalid cursor `{cursor_name}`"
                            )),
                            user_exc_id: None,
                        }));
                    }
                    c.current_locator.clone().ok_or_else(|| {
                        ExecSignal::RuntimeErr(ActiveException {
                            error: crate::dialect::oracle::raise::invalid_current_row(),
                            user_exc_id: None,
                        })
                    })?
                };
                match loc {
                    RowLocator::Rowid(val) => {
                        sql_binds.push(val);
                        let idx = sql_binds.len();
                        rendered.push_str(&format!(" WHERE \"_ROWID\" = :{idx}"));
                    }
                    RowLocator::Keys(pairs) => {
                        let mut preds = Vec::with_capacity(pairs.len());
                        for (col, val) in pairs {
                            sql_binds.push(val);
                            let idx = sql_binds.len();
                            preds.push(format!("\"{col}\" = :{idx}"));
                        }
                        rendered.push_str(&format!(" WHERE {}", preds.join(" AND ")));
                    }
                }
            }
            let affected = self
                .host
                .execute_sql(&rendered, &sql_binds)
                .map_err(sql_runtime_err)?;
            self.last_sql_rowcount = Some(affected);
            Ok(())
        }

        fn exec_execute_immediate(
            &mut self,
            sql_expr: &PlsqlExpr,
            into_targets: &[StagedTarget],
            using_args: &[PlsqlExpr],
        ) -> Result<(), ExecSignal> {
            self.validate_targets_declared(into_targets)?;
            let dyn_sql_val = self.eval_expr(sql_expr)?;
            let dyn_sql = value_to_plain_string(&dyn_sql_val).ok_or_else(|| {
                ExecSignal::RuntimeErr(ActiveException {
                    error: crate::dialect::oracle::raise::plsql_null_dynamic_sql("EXECUTE IMMEDIATE string"),
                    user_exc_id: None,
                })
            })?;
            let mut dyn_binds = Vec::with_capacity(using_args.len());
            for arg in using_args {
                dyn_binds.push(self.eval_expr(arg)?);
            }
            let final_sql = if dyn_binds.is_empty() {
                dyn_sql
            } else {
                rewrite_positional_placeholders(&dyn_sql, dyn_binds.len())
            };

            if !into_targets.is_empty() {
                let (schema, rows) = self
                    .host
                    .query_rows(&final_sql, &dyn_binds)
                    .map_err(sql_runtime_err)?;
                if rows.is_empty() {
                    self.last_sql_rowcount = Some(0);
                    return Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::no_data_found(),
                        user_exc_id: None,
                    }));
                }
                if rows.len() > 1 {
                    self.last_sql_rowcount = Some(rows.len() as u64);
                    return Err(too_many_rows_signal());
                }
                self.last_sql_rowcount = Some(1);
                self.assign_row_to_targets(into_targets, &schema, &rows[0])
            } else {
                let affected = self
                    .host
                    .execute_sql(&final_sql, &dyn_binds)
                    .map_err(sql_runtime_err)?;
                self.last_sql_rowcount = Some(affected);
                Ok(())
            }
        }

        fn exec_raise(&self, name: Option<&str>) -> Result<ExecFlow, ExecSignal> {
            let Some(exc_name) = name else {
                let Some(active) = &self.active_exception else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                        "RAISE without exception name can only be used in an exception handler"
                            .into(),
                    )));
                };
                return Err(ExecSignal::RuntimeErr(active.clone()));
            };

            if let Some(decl) = self.lookup_exception(exc_name) {
                let error = if let Some(code) = decl.init_code {
                    crate::dialect::oracle::raise::user_exception_with_code(code, exc_name)
                } else {
                    crate::dialect::oracle::raise::unhandled_user_exception(exc_name)
                };
                return Err(ExecSignal::RuntimeErr(ActiveException {
                    error,
                    user_exc_id: Some(decl.id),
                }));
            }

            let error = match exc_name {
                "NO_DATA_FOUND" => crate::dialect::oracle::raise::no_data_found(),
                "TOO_MANY_ROWS" => crate::dialect::oracle::raise::too_many_rows(),
                "DUP_VAL_ON_INDEX" => DbError::UniqueViolation("unique constraint violated".into()),
                "ZERO_DIVIDE" => DbError::DivisionByZero,
                "VALUE_ERROR" => crate::dialect::oracle::raise::plsql_value_error(""),
                "INVALID_NUMBER" => crate::dialect::oracle::raise::invalid_number_exception(),
                "CURSOR_ALREADY_OPEN" => {
                    crate::dialect::oracle::raise::cursor_already_open("PL/SQL: cursor already open")
                }
                "INVALID_CURSOR" => crate::dialect::oracle::raise::invalid_cursor("invalid cursor"),
                "CASE_NOT_FOUND" => crate::dialect::oracle::raise::case_not_found(),
                other => {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{other}` must be declared"
                    ))));
                }
            };
            Err(ExecSignal::RuntimeErr(ActiveException {
                error,
                user_exc_id: None,
            }))
        }

        fn exec_proc_call(&mut self, name: &str, args: &[CallArg]) -> Result<(), ExecSignal> {
            if let Some((base, method)) = name.split_once('.')
                && self
                    .lookup_var(base)
                    .is_some_and(|slot| matches!(slot.val, RuntimeVal::Collection(_)))
            {
                return self.exec_collection_method_call(base, method, args);
            }
            match name {
                "DBMS_OUTPUT.ENABLE" => {
                    let size = if let Some(arg) = find_call_arg(args, 0, "BUFFER_SIZE") {
                        let v = self.eval_expr(&arg.expr)?;
                        if v.is_null() {
                            None
                        } else {
                            let n = value_to_plsql_i64(&v)?;
                            Some(n.max(0) as usize)
                        }
                    } else {
                        Some(20_000)
                    };
                    self.host.output().enable(size);
                    Ok(())
                }
                "DBMS_OUTPUT.DISABLE" => {
                    self.host.output().disable();
                    Ok(())
                }
                "DBMS_OUTPUT.PUT" => {
                    let arg = find_call_arg(args, 0, "A").ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_OUTPUT.PUT requires 1 argument".into(),
                        ))
                    })?;
                    let v = self.eval_expr(&arg.expr)?;
                    if let Some(text) = value_to_output_string(&v) {
                        self.host.output().try_put(&text).map_err(sql_runtime_err)?;
                    }
                    Ok(())
                }
                "DBMS_OUTPUT.PUT_LINE" => {
                    let arg = find_call_arg(args, 0, "A").ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_OUTPUT.PUT_LINE requires 1 argument".into(),
                        ))
                    })?;
                    let v = self.eval_expr(&arg.expr)?;
                    let text = value_to_output_string(&v).unwrap_or_default();
                    self.host
                        .output()
                        .try_put_line(&text)
                        .map_err(sql_runtime_err)?;
                    Ok(())
                }
                "DBMS_OUTPUT.NEW_LINE" => {
                    self.host.output().try_new_line().map_err(sql_runtime_err)?;
                    Ok(())
                }
                "DBMS_OUTPUT.GET_LINE" => {
                    let line_arg = find_call_arg(args, 0, "LINE").ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_OUTPUT.GET_LINE requires LINE and STATUS arguments".into(),
                        ))
                    })?;
                    let status_arg = find_call_arg(args, 1, "STATUS").ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_OUTPUT.GET_LINE requires LINE and STATUS arguments".into(),
                        ))
                    })?;
                    let line_target = expr_to_target(&line_arg.expr)?;
                    let status_target = expr_to_target(&status_arg.expr)?;
                    let (line_opt, status) = self.host.output().get_line();
                    let line_val = match line_opt {
                        Some(s) => Value::Varchar(s),
                        None => Value::Null,
                    };
                    self.assign_target_value(&line_target, line_val)?;
                    self.assign_target_value(&status_target, Value::Int64(i64::from(status)))?;
                    Ok(())
                }
                "DBMS_OUTPUT.GET_LINES" => {
                    let _lines_arg = find_call_arg(args, 0, "LINES").ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_OUTPUT.GET_LINES requires LINES and NUMLINES arguments".into(),
                        ))
                    })?;
                    let num_arg = find_call_arg(args, 1, "NUMLINES").ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_OUTPUT.GET_LINES requires LINES and NUMLINES arguments".into(),
                        ))
                    })?;
                    let num_val = self.eval_expr(&num_arg.expr)?;
                    let max_lines = value_to_plsql_i64(&num_val)?.max(0) as usize;
                    let fetched = self.host.output().get_lines(max_lines);
                    let num_target = expr_to_target(&num_arg.expr)?;
                    self.assign_target_value(&num_target, Value::Int64(fetched.len() as i64))?;
                    if let Ok(lines_target) = expr_to_target(&_lines_arg.expr) {
                        self.assign_target_value(
                            &lines_target,
                            Value::Varchar(fetched.join("\n")),
                        )?;
                    }
                    Ok(())
                }
                // Gathers through the host, which admits it exactly as it admits
                // ANALYZE: the owner or ANALYZE ANY, and no session or
                // transaction restriction applies.
                "DBMS_STATS.GATHER_TABLE_STATS" => {
                    let owner = match find_call_arg(args, 0, "OWNNAME") {
                        Some(arg) => value_to_plain_string(&self.eval_expr(&arg.expr)?),
                        None => None,
                    };
                    let table = match find_call_arg(args, 1, "TABNAME") {
                        Some(arg) => value_to_plain_string(&self.eval_expr(&arg.expr)?),
                        None => None,
                    };
                    let Some(table) = table else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_STATS.GATHER_TABLE_STATS requires TABNAME".into(),
                        )));
                    };
                    let owner = owner.unwrap_or_else(|| self.host.schema_name().to_string());
                    self.host
                        .gather_table_stats(&owner, &table)
                        .map_err(sql_runtime_err)
                }
                "DBMS_STATS.GATHER_SCHEMA_STATS" | "DBMS_STATS.GATHER_INDEX_STATS" => {
                    for arg in args {
                        let _ = self.eval_expr(&arg.expr)?;
                    }
                    Ok(())
                }
                "DBMS_MVIEW.REFRESH" | "DBMS_SNAPSHOT.REFRESH" => {
                    let first = args.first().ok_or_else(|| {
                        ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "DBMS_MVIEW.REFRESH requires the view name".into(),
                        ))
                    })?;
                    let list = self.eval_expr(&first.expr)?;
                    let list = trixdb_ir::value::value_to_display_string(&list);
                    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                        let (table, query) =
                            self.host.materialized_view(name).map_err(|error| {
                                ExecSignal::CompileErr(match error {
                                    DbError::DropTargetMissing { name, .. } => {
                                        let (schema, object) =
                                            name.split_once('.').unwrap_or(("", &name));
                                        crate::dialect::oracle::raise::materialized_view_missing(schema, object)
                                    }
                                    other => other,
                                })
                            })?;
                        self.host
                            .execute_sql(&format!("DELETE FROM {table}"), &[])
                            .map_err(ExecSignal::CompileErr)?;
                        self.host
                            .execute_sql(&format!("INSERT INTO {table} {query}"), &[])
                            .map_err(ExecSignal::CompileErr)?;
                    }
                    Ok(())
                }
                other => {
                    if self.call_stored(other, args, false)?.is_some() {
                        return Ok(());
                    }
                    Err(ExecSignal::CompileErr(DbError::Unsupported(format!(
                        "PL/SQL procedure `{other}` is not implemented"
                    ))))
                }
            }
        }

        fn install_package(
            &mut self,
            qualifier: &str,
            unit: &super::UnitIdentity,
            definition: &std::sync::Arc<trixdb_catalog::ProgramUnitDef>,
            spec_definition: Option<&std::sync::Arc<trixdb_catalog::ProgramUnitDef>>,
            state_key: String,
        ) -> Result<std::sync::Arc<PackageRuntime>, ExecSignal> {
            if let Some(runtime) = self.packages.get(qualifier) {
                return Ok(std::sync::Arc::clone(runtime));
            }
            let parsed_body = parsed_package(definition).map_err(|error| {
                self.host.note_origin(trixdb_core::DefinitionFrame {
                    definition: format!("{}.{}", unit.owner, unit.name),
                    span: None,
                });
                ExecSignal::CompileErr(with_definition_cause(error, &unit.owner, &unit.name))
            })?;
            let mut declarations = Vec::new();
            if let Some(spec) = spec_definition {
                let parsed_spec = parsed_package_spec(spec).map_err(|error| {
                    self.host.note_origin(trixdb_core::DefinitionFrame {
                        definition: format!("{}.{}", unit.owner, unit.name),
                        span: None,
                    });
                    ExecSignal::CompileErr(with_definition_cause(error, &unit.owner, &unit.name))
                })?;
                if !parsed_spec.name.eq_ignore_ascii_case(&parsed_body.name) {
                    return Err(ExecSignal::CompileErr(DbError::Syntax(format!(
                        "package body name `{}` does not match specification `{}`",
                        parsed_body.name, parsed_spec.name
                    ))));
                }
                declarations.extend(parsed_spec.declarations.iter().cloned());
            }
            declarations.extend(parsed_body.declarations.iter().cloned());
            let subs: Vec<_> = parsed_body
                .subs
                .iter()
                .map(|sub| {
                    let mut sub = sub.clone();
                    sub.package = Some(qualifier.to_string());
                    sub.unit = Some(unit.clone());
                    std::sync::Arc::new(sub)
                })
                .collect();
            let runtime = std::sync::Arc::new(PackageRuntime {
                declarations,
                init: parsed_body.init.clone(),
                subs,
                state_key,
            });
            self.packages
                .insert(qualifier.to_string(), std::sync::Arc::clone(&runtime));
            Ok(runtime)
        }

        fn load_package(&mut self, qualifier: &str) -> Result<(), ExecSignal> {
            if self.packages.contains_key(qualifier) {
                return Ok(());
            }
            let probe = format!("{qualifier}.__TRIXDB_PACKAGE_LOAD");
            let Some(super::StoredCode::Package {
                qualifier: package,
                unit,
                definition,
                spec_definition,
                state_key,
                ..
            }) = self
                .host
                .stored_subprogram(&probe)
                .map_err(ExecSignal::CompileErr)?
            else {
                return Ok(());
            };
            self.install_package(
                &package,
                &unit,
                &definition,
                spec_definition.as_ref(),
                state_key,
            )?;
            if package != qualifier {
                let runtime = self.packages[&package].clone();
                self.packages.insert(qualifier.to_string(), runtime);
            }
            Ok(())
        }

        fn ensure_package_frame(&mut self, qualifier: &str) -> Result<(), ExecSignal> {
            if self.package_frames.contains_key(qualifier) {
                return Ok(());
            }
            if self.current_package.as_deref() == Some(qualifier) && !self.scopes.is_empty() {
                // The package frame is active on the scope stack of the
                // running member; nothing to instantiate.
                return Ok(());
            }
            let Some(runtime) = self.packages.get(qualifier).cloned() else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "package `{qualifier}` is not loaded"
                ))));
            };
            let state_key = runtime.state_key.clone();
            let declarations = runtime.declarations.clone();
            let init = runtime.init.clone();
            let saved_state = self
                .host
                .package_state()
                .and_then(|state| state.get(&state_key));
            let already_initialized = saved_state.is_some();
            self.scopes.push(ScopeFrame::default());
            let init_result = (|| -> Result<(), ExecSignal> {
                self.register_declarations(&declarations)?;
                if let Some(saved) = saved_state {
                    let frame = self.current_frame_mut();
                    for (name, value) in saved {
                        if let Some(slot) = frame.vars.get_mut(&name)
                            && matches!(slot.val, RuntimeVal::Scalar(_))
                        {
                            slot.val = RuntimeVal::Scalar(value);
                        }
                    }
                }
                if !already_initialized && let Some(block) = &init {
                    match self.exec_block_inner(block)? {
                        ExecFlow::Normal | ExecFlow::Return => {}
                        ExecFlow::Exit(_) | ExecFlow::Continue(_) => {
                            return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                "EXIT or CONTINUE cannot be used outside a loop".into(),
                            )));
                        }
                    }
                }
                Ok(())
            })();
            let frame = self.scopes.pop().expect("package frame present");
            init_result?;
            self.persist_package_frame(qualifier, &frame);
            self.package_frames.insert(qualifier.to_string(), frame);
            Ok(())
        }

        fn package_frame_scalars(frame: &ScopeFrame) -> Vec<(String, Value)> {
            frame
                .vars
                .iter()
                .filter_map(|(name, slot)| match &slot.val {
                    RuntimeVal::Scalar(value) => Some((name.clone(), value.clone())),
                    _ => None,
                })
                .collect()
        }

        fn persist_package_values(&mut self, qualifier: &str, values: Vec<(String, Value)>) {
            let state_key = self
                .packages
                .get(qualifier)
                .map(|runtime| runtime.state_key.clone());
            let Some(state_key) = state_key else {
                return;
            };
            if let Some(state) = self.host.package_state() {
                state.set(&state_key, values);
            }
        }

        fn persist_package_frame(&mut self, qualifier: &str, frame: &ScopeFrame) {
            let values = Self::package_frame_scalars(frame);
            self.persist_package_values(qualifier, values);
        }

        /// Find, parse and cache the stored subprogram a call names.
        fn load_subprogram(
            &mut self,
            name: &str,
        ) -> Result<Option<std::sync::Arc<StoredSub>>, ExecSignal> {
            // Inside a package a bare name means a sibling member first.
            if let Some(package) = self.current_package.clone()
                && !name.contains('.')
                && let Some(sibling) = self.load_subprogram_exact(&format!("{package}.{name}"))?
            {
                return Ok(Some(sibling));
            }
            self.load_subprogram_exact(name)
        }

        fn load_subprogram_exact(
            &mut self,
            name: &str,
        ) -> Result<Option<std::sync::Arc<StoredSub>>, ExecSignal> {
            if let Some(cached) = self.subprograms.get(name) {
                return Ok(cached.clone());
            }
            let code = self
                .host
                .stored_subprogram(name)
                .map_err(ExecSignal::CompileErr)?;
            let parsed = match code {
                None => None,
                Some(super::StoredCode::Sub {
                    unit, definition, ..
                }) => {
                    let parsed = parsed_subprogram(&definition).map_err(|error| {
                        self.host.note_origin(trixdb_core::DefinitionFrame {
                            definition: format!("{}.{}", unit.owner, unit.name),
                            span: None,
                        });
                        ExecSignal::CompileErr(with_definition_cause(
                            error,
                            &unit.owner,
                            &unit.name,
                        ))
                    })?;
                    let mut sub = StoredSub::clone(&parsed);
                    sub.unit = Some(unit);
                    Some(std::sync::Arc::new(sub))
                }
                Some(super::StoredCode::Package {
                    qualifier,
                    unit,
                    definition,
                    spec_definition,
                    state_key,
                    ..
                }) => {
                    let runtime = self.install_package(
                        &qualifier,
                        &unit,
                        &definition,
                        spec_definition.as_ref(),
                        state_key,
                    )?;
                    let member = name.rsplit('.').next().unwrap_or(name);
                    runtime.subs.iter().find(|sub| sub.name == member).cloned()
                }
            };
            self.subprograms.insert(name.to_string(), parsed.clone());
            Ok(parsed)
        }

        /// Run the stored subprogram `name`, binding `args` to its parameters
        /// and copying `OUT` values back. `Ok(None)` means no such subprogram.
        /// A function yields `Some(value)`; a procedure `Some(Null)`.
        fn call_stored(
            &mut self,
            name: &str,
            args: &[CallArg],
            want_value: bool,
        ) -> Result<Option<Value>, ExecSignal> {
            let Some(sub) = self.load_subprogram(name)? else {
                return Ok(None);
            };
            if sub.is_function != want_value {
                return Err(ExecSignal::CompileErr(crate::dialect::oracle::raise::pls_error(format!(
                    "PLS-00221: '{}' is not a {}",
                    sub.name,
                    if want_value { "function" } else { "procedure" }
                ))));
            }
            if self.call_depth >= 64 {
                return Err(ExecSignal::CompileErr(
                    crate::dialect::oracle::raise::subprogram_nesting_depth(),
                ));
            }
            // Bind arguments: positional first, then by name.
            let wrong_args = || {
                ExecSignal::CompileErr(crate::dialect::oracle::raise::pls_error(format!(
                    "PLS-00306: wrong number or types of arguments in call to '{}'",
                    sub.name
                )))
            };
            let mut supplied: Vec<Option<&PlsqlExpr>> = vec![None; sub.params.len()];
            let mut positional = 0usize;
            for arg in args {
                let index = match &arg.name {
                    None => {
                        let index = positional;
                        positional += 1;
                        index
                    }
                    Some(name) => sub
                        .params
                        .iter()
                        .position(|p| &p.name == name)
                        .ok_or_else(wrong_args)?,
                };
                *supplied.get_mut(index).ok_or_else(wrong_args)? = Some(&arg.expr);
            }
            let mut frame = ScopeFrame::default();
            let mut copy_back: Vec<(String, StagedTarget)> = Vec::new();
            for (param, expr) in sub.params.iter().zip(&supplied) {
                let value = match (param.mode, expr) {
                    (ParamMode::Out, _) => Value::Null,
                    (_, Some(expr)) => self.eval_expr(expr)?,
                    (_, None) => match &param.default {
                        Some(default) => self.eval_expr(default)?,
                        None => return Err(wrong_args()),
                    },
                };
                if param.mode != ParamMode::In {
                    let target = match expr {
                        Some(PlsqlExpr::Var(var)) => StagedTarget::Var(var.clone()),
                        Some(PlsqlExpr::Field(rec, col)) => {
                            StagedTarget::Field(rec.clone(), col.clone())
                        }
                        Some(PlsqlExpr::Bind(label)) => StagedTarget::Bind(label.clone()),
                        _ => {
                            return Err(ExecSignal::CompileErr(crate::dialect::oracle::raise::pls_error(format!(
                                "PLS-00363: expression is not a valid target for the OUT parameter `{}`",
                                param.name
                            ))));
                        }
                    };
                    copy_back.push((param.name.clone(), target));
                }
                frame.vars.insert(
                    param.name.clone(),
                    VarSlot {
                        val: RuntimeVal::Scalar(value),
                        is_constant: param.mode == ParamMode::In,
                        not_null: false,
                    },
                );
            }
            let mut callee_wco = HashSet::new();
            collect_wco_cursors(&sub.block.statements, &mut callee_wco);
            self.wco_cursors.extend(callee_wco);
            let package_for_call = sub.package.clone();
            let active_same_package = package_for_call
                .as_deref()
                .is_some_and(|package| self.current_package.as_deref() == Some(package));
            if let Some(package) = &package_for_call
                && !active_same_package
            {
                self.ensure_package_frame(package)?;
            }
            // The callee sees only its own scope and its package frame:
            // no dynamic access to the caller's locals.
            let mut saved_scopes = std::mem::take(&mut self.scopes);
            let mut package_from_saved = false;
            let package_frame = match &package_for_call {
                Some(_) if active_same_package && !saved_scopes.is_empty() => {
                    package_from_saved = true;
                    Some(saved_scopes.remove(0))
                }
                Some(package) => self.package_frames.remove(package),
                None => None,
            };
            self.scopes = match package_frame {
                Some(package_frame) => vec![package_frame, frame],
                None => vec![frame],
            };
            let saved_exception = self.active_exception.take();
            let saved_return = self.return_value.take();
            let saved_package = std::mem::replace(&mut self.current_package, sub.package.clone());
            // The host checks EXECUTE and switches to the rights the unit runs
            // with before its first statement. A denial is not an exception
            // the callee's own handlers could swallow.
            if let Some(unit) = &sub.unit
                && let Err(error) = self.host.enter_routine(unit)
            {
                let call_scopes = std::mem::replace(&mut self.scopes, saved_scopes);
                if let Some(package) = &package_for_call {
                    let mut call_scopes = call_scopes.into_iter();
                    let package_frame = call_scopes.next().unwrap_or_default();
                    if package_from_saved {
                        self.scopes.insert(0, package_frame);
                    } else {
                        self.persist_package_frame(package, &package_frame);
                        self.package_frames.insert(package.clone(), package_frame);
                    }
                }
                self.active_exception = saved_exception;
                self.return_value = saved_return;
                self.current_package = saved_package;
                return Err(ExecSignal::CompileErr(error));
            }
            let host_package = self.host.enter_package(sub.package.clone());
            self.call_depth += 1;
            let flow = self.exec_block(&sub.block);
            self.call_depth -= 1;
            if flow.is_err()
                && let Some(unit) = &sub.unit
                && self.causes.len() < MAX_DEFINITION_CAUSE_CHAIN
            {
                let span = self.fault_span.take();
                self.causes.push((unit.clone(), span));
            }
            self.host.enter_package(host_package);
            if sub.unit.is_some() {
                self.host.leave_routine();
            }
            self.current_package = saved_package;
            let mut executed_scopes = std::mem::replace(&mut self.scopes, saved_scopes);
            let param_index = usize::from(package_for_call.is_some());
            let param_frame = executed_scopes.get(param_index);
            let outs: Vec<Value> = copy_back
                .iter()
                .map(
                    |(param, _)| match param_frame.and_then(|f| f.vars.get(param)) {
                        Some(VarSlot {
                            val: RuntimeVal::Scalar(v),
                            ..
                        }) => v.clone(),
                        _ => Value::Null,
                    },
                )
                .collect();
            let returned = std::mem::replace(&mut self.return_value, saved_return);
            self.active_exception = saved_exception;
            if let Some(package) = &package_for_call {
                let package_frame = executed_scopes.drain(..).next().unwrap_or_default();
                if package_from_saved {
                    self.scopes.insert(0, package_frame);
                } else {
                    self.persist_package_frame(package, &package_frame);
                    self.package_frames.insert(package.clone(), package_frame);
                }
            }
            match flow? {
                ExecFlow::Normal | ExecFlow::Return => {}
                ExecFlow::Exit(_) | ExecFlow::Continue(_) => {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                        "EXIT or CONTINUE cannot be used outside a loop".into(),
                    )));
                }
            }
            for ((_, target), value) in copy_back.iter().zip(outs) {
                self.assign_target_value(target, value)?;
            }
            if want_value {
                match returned {
                    Some(value) => Ok(Some(value)),
                    None => Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::function_returned_without_value(),
                        user_exc_id: None,
                    })),
                }
            } else {
                Ok(Some(Value::Null))
            }
        }

        // --------------------------------------------------------------------
        // Expression Evaluation
        // --------------------------------------------------------------------

        fn eval_expr(&mut self, expr: &PlsqlExpr) -> Result<Value, ExecSignal> {
            match expr {
                PlsqlExpr::Null => Ok(Value::Null),
                PlsqlExpr::BoolLit(b) => Ok(Value::Bool(*b)),
                PlsqlExpr::StrLit(s) => {
                    if s.is_empty() {
                        Ok(Value::Null)
                    } else {
                        Ok(Value::Varchar(s.clone()))
                    }
                }
                PlsqlExpr::NumLit(n) => parse_plsql_number(n).map_err(ExecSignal::CompileErr),
                PlsqlExpr::Bind(label) => {
                    eval_bind_value(label, self.binds).map_err(ExecSignal::from)
                }
                PlsqlExpr::Var(name) => {
                    let Some(slot) = self.lookup_var(name) else {
                        if let Some(value) = self.call_stored(name, &[], true)? {
                            return Ok(value);
                        }
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "identifier `{name}` must be declared"
                        ))));
                    };
                    match &slot.val {
                        RuntimeVal::Scalar(v) => Ok(v.clone()),
                        RuntimeVal::Record(_)
                        | RuntimeVal::RefCursor(_)
                        | RuntimeVal::Collection(_) => {
                            Err(ExecSignal::CompileErr(DbError::Unsupported(format!(
                                "composite/cursor variable `{name}` cannot be read as a scalar value"
                            ))))
                        }
                    }
                }
                PlsqlExpr::Field(rec_name, col_name) => {
                    let Some(slot) = self.lookup_var(rec_name) else {
                        // A sequence is read in an expression as in a query.
                        if matches!(col_name.as_str(), "NEXTVAL" | "CURRVAL") {
                            let sequence = rec_name.replace('"', "\"\"");
                            return self.eval_sql_fallback(&format!("\"{sequence}\".{col_name}"));
                        }
                        if let Some(value) = self.eval_package_field(rec_name, col_name)? {
                            return Ok(value);
                        }
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "identifier `{rec_name}` must be declared"
                        ))));
                    };
                    match &slot.val {
                        RuntimeVal::Record(rec) => {
                            rec.get(col_name).cloned().map_err(ExecSignal::CompileErr)
                        }
                        RuntimeVal::Collection(coll) => match col_name.as_str() {
                            "COUNT" => Ok(Value::Int64(coll.count())),
                            "FIRST" => Ok(coll
                                .first_key()
                                .map(|key| collection_key_to_value(&key))
                                .unwrap_or(Value::Null)),
                            "LAST" => Ok(coll
                                .last_key()
                                .map(|key| collection_key_to_value(&key))
                                .unwrap_or(Value::Null)),
                            other => Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                                "unknown collection attribute `{other}` on `{rec_name}`"
                            )))),
                        },
                        _ => Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "`{rec_name}` is not a record variable"
                        )))),
                    }
                }
                PlsqlExpr::SqlCode => Ok(Value::Int64(self.current_sqlcode())),
                PlsqlExpr::SqlErrm(arg) => match arg {
                    None => Ok(Value::Varchar(self.current_sqlerrm())),
                    Some(e) => {
                        let v = self.eval_expr(e)?;
                        if v.is_null() {
                            return Ok(Value::Null);
                        }
                        let c = value_to_plsql_i64(&v)?;
                        Ok(Value::Varchar(format_sqlerrm_for_code(c)))
                    }
                },
                PlsqlExpr::CursorAttr { cursor, attr } => self.eval_cursor_attr(cursor, *attr),
                PlsqlExpr::Unary(op, inner) => {
                    let v = self.eval_expr(inner)?;
                    match op {
                        UnOp::Pos => {
                            if v.is_null() {
                                Ok(Value::Null)
                            } else {
                                // Validate numeric
                                let _ = to_plsql_num(&v)?;
                                Ok(v)
                            }
                        }
                        UnOp::Neg => negate_value(v),
                        UnOp::Not => Ok(match v.truthy() {
                            Some(b) => Value::Bool(!b),
                            None => Value::Null,
                        }),
                    }
                }
                PlsqlExpr::Binary(op, lhs, rhs) => self.eval_binary(*op, lhs, rhs),
                PlsqlExpr::IsNull { expr, negated } => {
                    let v = self.eval_expr(expr)?;
                    let is_null = v.is_null();
                    Ok(Value::Bool(if *negated { !is_null } else { is_null }))
                }
                PlsqlExpr::Between {
                    expr,
                    low,
                    high,
                    negated,
                } => {
                    let v = self.eval_expr(expr)?;
                    let lo = self.eval_expr(low)?;
                    let hi = self.eval_expr(high)?;
                    let ge_lo = cmp_values_bool(&v, &lo, BinOp::Ge);
                    let le_hi = cmp_values_bool(&v, &hi, BinOp::Le);
                    let between = three_valued_and(ge_lo, le_hi);
                    Ok(if *negated {
                        three_valued_not(between)
                    } else {
                        between
                    })
                }
                PlsqlExpr::InList {
                    expr,
                    list,
                    negated,
                } => {
                    let v = self.eval_expr(expr)?;
                    if v.is_null() {
                        return Ok(Value::Null);
                    }
                    let mut saw_null = false;
                    for item in list {
                        let iv = self.eval_expr(item)?;
                        if iv.is_null() {
                            saw_null = true;
                        } else if v.cmp_sql(&iv) == Some(std::cmp::Ordering::Equal) {
                            return Ok(Value::Bool(!*negated));
                        }
                    }
                    if saw_null {
                        Ok(Value::Null)
                    } else {
                        Ok(Value::Bool(*negated))
                    }
                }
                PlsqlExpr::Like {
                    expr,
                    pattern,
                    escape,
                    negated,
                } => {
                    let v = self.eval_expr(expr)?;
                    let p = self.eval_expr(pattern)?;
                    let esc = match escape {
                        Some(e) => Some(self.eval_expr(e)?),
                        None => None,
                    };
                    if v.is_null() || p.is_null() || esc.as_ref().is_some_and(Value::is_null) {
                        return Ok(Value::Null);
                    }
                    let text = value_to_plain_string(&v).unwrap_or_default();
                    let pat = value_to_plain_string(&p).unwrap_or_default();
                    let esc_ch = esc
                        .as_ref()
                        .and_then(value_to_plain_string)
                        .and_then(|s| s.chars().next());
                    let matched = oracle_like_match(&text, &pat, esc_ch);
                    Ok(Value::Bool(if *negated { !matched } else { matched }))
                }
                PlsqlExpr::Case {
                    selector,
                    whens,
                    else_expr,
                } => {
                    if let Some(sel) = selector {
                        let sv = self.eval_expr(sel)?;
                        for (w, res) in whens {
                            let wv = self.eval_expr(w)?;
                            if sv.cmp_sql(&wv) == Some(std::cmp::Ordering::Equal) {
                                return self.eval_expr(res);
                            }
                        }
                    } else {
                        for (w, res) in whens {
                            let wv = self.eval_expr(w)?;
                            if wv.truthy() == Some(true) {
                                return self.eval_expr(res);
                            }
                        }
                    }
                    match else_expr {
                        Some(e) => self.eval_expr(e),
                        None => Ok(Value::Null),
                    }
                }
                PlsqlExpr::FuncCall {
                    name,
                    args,
                    raw_sql,
                } => self.eval_func(name, args, raw_sql),
                PlsqlExpr::SqlFallback { raw_sql } => self.eval_sql_fallback(raw_sql),
            }
        }

        fn current_sqlcode(&self) -> i64 {
            let Some(active) = &self.active_exception else {
                return 0;
            };
            let code = crate::dialect::oracle::code(&active.error);
            if code == 1403 { 100 } else { -(code as i64) }
        }

        fn current_sqlerrm(&self) -> String {
            let Some(active) = &self.active_exception else {
                return "ORA-0000: normal, successful completion".to_string();
            };
            crate::dialect::oracle::sqlerrm(&active.error)
        }

        fn eval_cursor_attr(
            &self,
            cursor: &str,
            attr: CursorAttrKind,
        ) -> Result<Value, ExecSignal> {
            if cursor == "SQL" {
                return Ok(match attr {
                    CursorAttrKind::IsOpen => Value::Bool(false),
                    CursorAttrKind::RowCount => match self.last_sql_rowcount {
                        Some(n) => Value::Int64(n as i64),
                        None => Value::Null,
                    },
                    CursorAttrKind::Found => match self.last_sql_rowcount {
                        Some(n) => Value::Bool(n > 0),
                        None => Value::Null,
                    },
                    CursorAttrKind::NotFound => match self.last_sql_rowcount {
                        Some(n) => Value::Bool(n == 0),
                        None => Value::Null,
                    },
                });
            }

            if let Some(c) = self.lookup_cursor(cursor) {
                if attr == CursorAttrKind::IsOpen {
                    return Ok(Value::Bool(c.is_open));
                }
                if !c.is_open {
                    return Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::invalid_cursor(format!("invalid cursor `{cursor}`")),
                        user_exc_id: None,
                    }));
                }
                return Ok(match attr {
                    CursorAttrKind::IsOpen => unreachable!(),
                    CursorAttrKind::Found => c.found.map(Value::Bool).unwrap_or(Value::Null),
                    CursorAttrKind::NotFound => {
                        c.found.map(|f| Value::Bool(!f)).unwrap_or(Value::Null)
                    }
                    CursorAttrKind::RowCount => Value::Int64(c.rowcount as i64),
                });
            }

            if let Some(slot) = self.lookup_var(cursor)
                && let RuntimeVal::RefCursor(opt_rc) = &slot.val
            {
                if attr == CursorAttrKind::IsOpen {
                    return Ok(Value::Bool(opt_rc.is_some()));
                }
                let Some(rc) = opt_rc.as_ref() else {
                    return Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::invalid_cursor(format!("invalid cursor `{cursor}`")),
                        user_exc_id: None,
                    }));
                };
                return Ok(match attr {
                    CursorAttrKind::IsOpen => unreachable!(),
                    CursorAttrKind::Found => rc.found.map(Value::Bool).unwrap_or(Value::Null),
                    CursorAttrKind::NotFound => {
                        rc.found.map(|f| Value::Bool(!f)).unwrap_or(Value::Null)
                    }
                    CursorAttrKind::RowCount => Value::Int64(rc.rowcount as i64),
                });
            }

            Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                "cursor `{cursor}` must be declared"
            ))))
        }

        fn eval_collection_method(
            &mut self,
            name: &str,
            method: &str,
            args: &[PlsqlExpr],
        ) -> Result<Value, ExecSignal> {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(self.eval_expr(arg)?);
            }
            let Some(slot) = self.lookup_var(name) else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "identifier `{name}` must be declared"
                ))));
            };
            let RuntimeVal::Collection(coll) = &slot.val else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "`{name}` is not a collection"
                ))));
            };
            match method {
                "EXISTS" => {
                    let Some(index) = values.first() else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                            "EXISTS requires one index".into(),
                        )));
                    };
                    let key = self.collection_key(coll.kind, index)?;
                    Ok(Value::Bool(coll.values.contains_key(&key)))
                }
                "NEXT" | "PRIOR" => {
                    let Some(index) = values.first() else {
                        return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                            "{method} requires one index"
                        ))));
                    };
                    let key = self.collection_key(coll.kind, index)?;
                    let next = if method == "NEXT" {
                        coll.next_key(&key)
                    } else {
                        coll.prior_key(&key)
                    };
                    Ok(next
                        .map(|key| collection_key_to_value(&key))
                        .unwrap_or(Value::Null))
                }
                "COUNT" => Ok(Value::Int64(coll.count())),
                "FIRST" => Ok(coll
                    .first_key()
                    .map(|key| collection_key_to_value(&key))
                    .unwrap_or(Value::Null)),
                "LAST" => Ok(coll
                    .last_key()
                    .map(|key| collection_key_to_value(&key))
                    .unwrap_or(Value::Null)),
                other => Err(ExecSignal::CompileErr(DbError::Unsupported(format!(
                    "collection method `{other}` is not supported in an expression"
                )))),
            }
        }

        fn exec_collection_method_call(
            &mut self,
            name: &str,
            method: &str,
            args: &[CallArg],
        ) -> Result<(), ExecSignal> {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(self.eval_expr(&arg.expr)?);
            }
            let kind = {
                let Some(slot) = self.lookup_var(name) else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "identifier `{name}` must be declared"
                    ))));
                };
                let RuntimeVal::Collection(coll) = &slot.val else {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "`{name}` is not a collection"
                    ))));
                };
                coll.kind
            };
            let keys = match method {
                "DELETE" if values.len() == 1 => Some(vec![self.collection_key(kind, &values[0])?]),
                "DELETE" if values.len() >= 2 => Some(vec![
                    self.collection_key(kind, &values[0])?,
                    self.collection_key(kind, &values[1])?,
                ]),
                _ => None,
            };
            let slot = self.lookup_var_mut(name).ok_or_else(|| {
                ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "identifier `{name}` must be declared"
                )))
            })?;
            if slot.is_constant {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "expression `{name}` cannot be used as an assignment target"
                ))));
            }
            let RuntimeVal::Collection(coll) = &mut slot.val else {
                return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "`{name}` is not a collection"
                ))));
            };
            match method {
                "EXTEND" => {
                    let count = match values.first() {
                        Some(value) => value_to_plsql_i64(value)?.max(0) as usize,
                        None => 1,
                    };
                    let next = match coll.last_key() {
                        Some(CollectionKey::Int(n)) => n + 1,
                        _ => 1,
                    };
                    for key in (next..).take(count) {
                        coll.values.insert(CollectionKey::Int(key), Value::Null);
                    }
                    Ok(())
                }
                "TRIM" => {
                    let count = match values.first() {
                        Some(value) => value_to_plsql_i64(value)?.max(0) as usize,
                        None => 1,
                    };
                    for _ in 0..count {
                        let Some(last) = coll.last_key() else {
                            break;
                        };
                        coll.values.remove(&last);
                    }
                    Ok(())
                }
                "DELETE" => {
                    if values.is_empty() {
                        coll.values.clear();
                    } else if let Some(keys) = keys {
                        if keys.len() == 1 {
                            coll.values.remove(&keys[0]);
                        } else {
                            let (low, high) = (&keys[0], &keys[1]);
                            coll.values.retain(|key, _| key < low || key > high);
                        }
                    }
                    Ok(())
                }
                other => Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                    "collection method `{other}` is not supported"
                )))),
            }
        }

        fn eval_package_field(
            &mut self,
            package: &str,
            field: &str,
        ) -> Result<Option<Value>, ExecSignal> {
            let qualifier = package.to_uppercase();
            if !self.packages.contains_key(&qualifier) {
                self.load_package(&qualifier)?;
            }
            if !self.packages.contains_key(&qualifier) {
                return Ok(None);
            }
            self.ensure_package_frame(&qualifier)?;
            let value = self
                .package_frames
                .get(&qualifier)
                .and_then(|frame| frame.vars.get(field))
                .and_then(|slot| match &slot.val {
                    RuntimeVal::Scalar(value) => Some(value.clone()),
                    _ => None,
                });
            Ok(value)
        }

        fn eval_binary(
            &mut self,
            op: BinOp,
            lhs: &PlsqlExpr,
            rhs: &PlsqlExpr,
        ) -> Result<Value, ExecSignal> {
            // Short-circuit 3-valued boolean logic
            if op == BinOp::And {
                let lv = self.eval_expr(lhs)?;
                if lv.truthy() == Some(false) {
                    return Ok(Value::Bool(false));
                }
                let rv = self.eval_expr(rhs)?;
                return Ok(three_valued_and(lv, rv));
            }
            if op == BinOp::Or {
                let lv = self.eval_expr(lhs)?;
                if lv.truthy() == Some(true) {
                    return Ok(Value::Bool(true));
                }
                let rv = self.eval_expr(rhs)?;
                return Ok(three_valued_or(lv, rv));
            }

            let lv = self.eval_expr(lhs)?;
            let rv = self.eval_expr(rhs)?;

            match op {
                BinOp::Concat => {
                    let ls = value_to_output_string(&lv);
                    let rs = value_to_output_string(&rv);
                    let mut s = String::new();
                    if let Some(a) = ls {
                        s.push_str(&a);
                    }
                    if let Some(b) = rs {
                        s.push_str(&b);
                    }
                    Ok(if s.is_empty() {
                        Value::Null
                    } else {
                        Value::Varchar(s)
                    })
                }
                BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    Ok(cmp_values_bool(&lv, &rv, op))
                }
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                    eval_arith(op, lv, rv)
                }
                BinOp::And | BinOp::Or => unreachable!(),
            }
        }

        fn eval_func(
            &mut self,
            name: &str,
            args: &[PlsqlExpr],
            raw_sql: &str,
        ) -> Result<Value, ExecSignal> {
            if let Some((base, method)) = name.split_once('.')
                && self
                    .lookup_var(base)
                    .is_some_and(|slot| matches!(slot.val, RuntimeVal::Collection(_)))
            {
                return self.eval_collection_method(base, method, args);
            }
            if self
                .lookup_var(name)
                .is_some_and(|slot| matches!(slot.val, RuntimeVal::Collection(_)))
            {
                if args.len() != 1 {
                    return Err(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                        "collection `{name}` index requires one argument"
                    ))));
                }
                let index = self.eval_expr(&args[0])?;
                return self.collection_get(name, index);
            }
            if self.lookup_collection_type(name).is_some() {
                return Err(ExecSignal::CompileErr(DbError::Unsupported(format!(
                    "collection constructor `{name}` cannot be used as a scalar value"
                ))));
            }
            match name {
                "NVL" if args.len() == 2 => {
                    let a = self.eval_expr(&args[0])?;
                    if a.is_null() {
                        self.eval_expr(&args[1])
                    } else {
                        Ok(a)
                    }
                }
                "NVL2" if args.len() == 3 => {
                    let a = self.eval_expr(&args[0])?;
                    if a.is_null() {
                        self.eval_expr(&args[2])
                    } else {
                        self.eval_expr(&args[1])
                    }
                }
                "COALESCE" if !args.is_empty() => {
                    for a in args {
                        let v = self.eval_expr(a)?;
                        if !v.is_null() {
                            return Ok(v);
                        }
                    }
                    Ok(Value::Null)
                }
                "NULLIF" if args.len() == 2 => {
                    let a = self.eval_expr(&args[0])?;
                    let b = self.eval_expr(&args[1])?;
                    if a.cmp_sql(&b) == Some(std::cmp::Ordering::Equal) {
                        Ok(Value::Null)
                    } else {
                        Ok(a)
                    }
                }
                "DECODE" if args.len() >= 3 => {
                    let target = self.eval_expr(&args[0])?;
                    let mut i = 1usize;
                    while i + 1 < args.len() {
                        let cand = self.eval_expr(&args[i])?;
                        let matched = (target.is_null() && cand.is_null())
                            || target.cmp_sql(&cand) == Some(std::cmp::Ordering::Equal);
                        if matched {
                            return self.eval_expr(&args[i + 1]);
                        }
                        i += 2;
                    }
                    if i < args.len() {
                        self.eval_expr(&args[i])
                    } else {
                        Ok(Value::Null)
                    }
                }
                "TO_CLOB" if args.len() == 1 => {
                    let v = self.eval_expr(&args[0])?;
                    if v.is_null() {
                        Ok(Value::Null)
                    } else {
                        Ok(Value::Varchar(
                            value_to_output_string(&v).unwrap_or_default(),
                        ))
                    }
                }
                "DBMS_LOB.GETLENGTH" if args.len() == 1 => {
                    let v = self.eval_expr(&args[0])?;
                    match v {
                        Value::Null => Ok(Value::Null),
                        Value::Varchar(s) => Ok(Value::Int64(s.chars().count() as i64)),
                        Value::Bytes(b) => Ok(Value::Int64(b.len() as i64)),
                        other => Err(ExecSignal::RuntimeErr(ActiveException {
                            error: DbError::TypeMismatch(format!(
                                "DBMS_LOB.GETLENGTH expected LOB/string, got {other:?}"
                            )),
                            user_exc_id: None,
                        })),
                    }
                }
                "DBMS_LOB.SUBSTR" if !args.is_empty() && args.len() <= 3 => {
                    let lob = self.eval_expr(&args[0])?;
                    let amount = if let Some(a) = args.get(1) {
                        value_to_plsql_i64(&self.eval_expr(a)?)?
                    } else {
                        32767
                    };
                    let offset = if let Some(o) = args.get(2) {
                        value_to_plsql_i64(&self.eval_expr(o)?)?
                    } else {
                        1
                    };
                    if lob.is_null() {
                        return Ok(Value::Null);
                    }
                    if amount <= 0 || offset <= 0 {
                        return Ok(Value::Null);
                    }
                    let s = value_to_plain_string(&lob).unwrap_or_default();
                    let out: String = s
                        .chars()
                        .skip((offset - 1) as usize)
                        .take(amount as usize)
                        .collect();
                    if out.is_empty() {
                        Ok(Value::Null)
                    } else {
                        Ok(Value::Varchar(out))
                    }
                }
                "DBMS_LOB.INSTR" if (2..=4).contains(&args.len()) => {
                    let lob = self.eval_expr(&args[0])?;
                    let pat = self.eval_expr(&args[1])?;
                    let offset = if let Some(o) = args.get(2) {
                        value_to_plsql_i64(&self.eval_expr(o)?)?
                    } else {
                        1
                    };
                    let nth = if let Some(n) = args.get(3) {
                        value_to_plsql_i64(&self.eval_expr(n)?)?
                    } else {
                        1
                    };
                    if lob.is_null() || pat.is_null() {
                        return Ok(Value::Null);
                    }
                    if offset <= 0 || nth <= 0 {
                        return Ok(Value::Int64(0));
                    }
                    let hay: Vec<char> = value_to_plain_string(&lob)
                        .unwrap_or_default()
                        .chars()
                        .collect();
                    let needle: Vec<char> = value_to_plain_string(&pat)
                        .unwrap_or_default()
                        .chars()
                        .collect();
                    if needle.is_empty() {
                        return Ok(Value::Null);
                    }
                    let mut count = 0i64;
                    let start_idx = (offset - 1) as usize;
                    if start_idx + needle.len() <= hay.len() {
                        for pos in start_idx..=(hay.len() - needle.len()) {
                            if hay[pos..pos + needle.len()] == needle[..] {
                                count += 1;
                                if count == nth {
                                    return Ok(Value::Int64((pos + 1) as i64));
                                }
                            }
                        }
                    }
                    Ok(Value::Int64(0))
                }
                "DBMS_METADATA.GET_DDL" if (2..=3).contains(&args.len()) => {
                    let obj_type =
                        value_to_plain_string(&self.eval_expr(&args[0])?).unwrap_or_default();
                    let obj_name =
                        value_to_plain_string(&self.eval_expr(&args[1])?).unwrap_or_default();
                    let schema = if let Some(s_expr) = args.get(2) {
                        value_to_plain_string(&self.eval_expr(s_expr)?)
                    } else {
                        None
                    };
                    let ddl = try_dbms_metadata_get_ddl(
                        self.host,
                        &obj_type,
                        &obj_name,
                        schema.as_deref(),
                    )
                    .map_err(sql_runtime_err)?;
                    Ok(Value::Varchar(ddl))
                }
                "UPPER" if args.len() == 1 => {
                    let v = self.eval_expr(&args[0])?;
                    Ok(match value_to_output_string(&v) {
                        Some(s) => Value::Varchar(s.to_uppercase()),
                        None => Value::Null,
                    })
                }
                "LOWER" if args.len() == 1 => {
                    let v = self.eval_expr(&args[0])?;
                    Ok(match value_to_output_string(&v) {
                        Some(s) => Value::Varchar(s.to_lowercase()),
                        None => Value::Null,
                    })
                }
                "LENGTH" if args.len() == 1 => {
                    let v = self.eval_expr(&args[0])?;
                    Ok(match value_to_output_string(&v) {
                        Some(s) => Value::Int64(s.chars().count() as i64),
                        None => Value::Null,
                    })
                }
                "SUBSTR" if args.len() == 2 || args.len() == 3 => {
                    let s_val = self.eval_expr(&args[0])?;
                    let pos_val = self.eval_expr(&args[1])?;
                    if s_val.is_null() || pos_val.is_null() {
                        return Ok(Value::Null);
                    }
                    let chars: Vec<char> = value_to_output_string(&s_val)
                        .unwrap_or_default()
                        .chars()
                        .collect();
                    let pos = value_to_plsql_i64(&pos_val)?;
                    let start = if pos > 0 {
                        (pos - 1) as usize
                    } else if pos < 0 {
                        chars.len().saturating_sub(pos.unsigned_abs() as usize)
                    } else {
                        0
                    };
                    if start >= chars.len() {
                        return Ok(Value::Null);
                    }
                    let slice = if let Some(len_expr) = args.get(2) {
                        let len_val = self.eval_expr(len_expr)?;
                        if len_val.is_null() {
                            return Ok(Value::Null);
                        }
                        let len = value_to_plsql_i64(&len_val)?;
                        if len <= 0 {
                            return Ok(Value::Null);
                        }
                        &chars[start..(start + len as usize).min(chars.len())]
                    } else {
                        &chars[start..]
                    };
                    let out: String = slice.iter().collect();
                    if out.is_empty() {
                        Ok(Value::Null)
                    } else {
                        Ok(Value::Varchar(out))
                    }
                }
                "ABS" if args.len() == 1 => {
                    let v = self.eval_expr(&args[0])?;
                    match v {
                        Value::Null => Ok(Value::Null),
                        Value::Int64(n) => Ok(n
                            .checked_abs()
                            .map(Value::Int64)
                            .unwrap_or_else(|| Value::Decimal(Decimal::from(n).abs()))),
                        Value::Decimal(d) => Ok(Value::Decimal(d.abs())),
                        Value::Float64(f) => Ok(Value::Float64(f.abs())),
                        other => Err(ExecSignal::RuntimeErr(ActiveException {
                            error: DbError::TypeMismatch(format!(
                                "ABS expected numeric, got {other:?}"
                            )),
                            user_exc_id: None,
                        })),
                    }
                }
                "MOD" if args.len() == 2 => {
                    let a = self.eval_expr(&args[0])?;
                    let b = self.eval_expr(&args[1])?;
                    eval_arith(BinOp::Mod, a, b)
                }
                _ => {
                    // A stored function shadows nothing built in: it is tried only
                    // for names no built-in arm above claimed.
                    let call: Vec<CallArg> = args
                        .iter()
                        .map(|expr| CallArg {
                            name: None,
                            expr: expr.clone(),
                        })
                        .collect();
                    if let Some(value) = self.call_stored(name, &call, true)? {
                        return Ok(value);
                    }
                    // Any other Oracle SQL scalar function via `SELECT ... FROM DUAL`.
                    self.eval_sql_fallback(raw_sql)
                }
            }
        }

        fn eval_sql_fallback(&mut self, raw_sql: &str) -> Result<Value, ExecSignal> {
            let select_sql = format!("SELECT {raw_sql} FROM DUAL");
            let (rendered, sql_binds) = self.prepare_sql_with_vars(&select_sql)?;
            let (_, rows) = self
                .host
                .query_rows(&rendered, &sql_binds)
                .map_err(sql_runtime_err)?;
            Ok(rows
                .first()
                .and_then(|r| r.values.first())
                .cloned()
                .unwrap_or(Value::Null))
        }

        // --------------------------------------------------------------------
        // SQL Variable & Bind Substitution
        // --------------------------------------------------------------------

        fn prepare_sql_with_vars(&mut self, sql: &str) -> Result<(String, Vec<Value>), ExecSignal> {
            let pre = preprocess_rowid_word(sql);
            let parsed = SqlParser::parse_sql(&OracleDialect {}, &pre);
            let Ok(mut stmts) = parsed else {
                // Fallback token substitution if sqlparser cannot parse dialect form
                return self.prepare_sql_token_fallback(sql);
            };
            if stmts.len() != 1 {
                return Err(ExecSignal::CompileErr(DbError::Syntax(format!(
                    "expected one SQL statement in PL/SQL, got {}",
                    stmts.len()
                ))));
            }
            let stmt = stmts.remove(0);
            let lines = crate::frontend::bind::LineIndex::new(&pre);
            let offset = |location| lines.byte_offset(&pre, location);
            let mut sql_binds: Vec<Value> = Vec::new();
            // (start, end) in `pre` of each replaced reference, with its bind.
            let mut edits: Vec<(usize, usize, usize)> = Vec::new();
            let mut covered: Vec<(usize, usize)> = Vec::new();
            let mut unplaced = false;
            let mut failure: Option<ExecSignal> = None;

            let _ = crate::frontend::walk::visit_expressions(&stmt, |expr| {
                if failure.is_some() {
                    return std::ops::ControlFlow::<()>::Continue(());
                }
                // The value a reference stands for and where it is written.
                let found: Option<(Value, Option<(usize, usize)>)> = match expr {
                    AstExpr::Identifier(ident) if ident.quote_style.is_none() => {
                        let key = ident.value.to_uppercase();
                        match self.lookup_var(&key).map(|slot| &slot.val) {
                            Some(RuntimeVal::Scalar(v)) => {
                                let range = offset(ident.span.start).and_then(|start| {
                                    Some((start, written_name_end(&pre, start)?))
                                });
                                Some((v.clone(), range))
                            }
                            Some(
                                RuntimeVal::Record(_)
                                | RuntimeVal::RefCursor(_)
                                | RuntimeVal::Collection(_),
                            ) => {
                                failure = Some(ExecSignal::CompileErr(DbError::Unsupported(
                                    format!(
                                        "PL/SQL composite/cursor `{key}` cannot be substituted directly into SQL"
                                    ),
                                )));
                                None
                            }
                            None => None,
                        }
                    }
                    AstExpr::CompoundIdentifier(idents)
                        if idents.len() == 2 && idents[0].quote_style.is_none() =>
                    {
                        let rec_key = idents[0].value.to_uppercase();
                        match self.lookup_var(&rec_key).map(|slot| &slot.val) {
                            Some(RuntimeVal::Record(rec)) => {
                                let col_key = if idents[1].quote_style.is_some() {
                                    idents[1].value.clone()
                                } else {
                                    idents[1].value.to_uppercase()
                                };
                                match rec.get(&col_key) {
                                    Ok(v) => {
                                        let range =
                                            offset(idents[0].span.start).and_then(|start| {
                                                let field = offset(idents[1].span.start)?;
                                                Some((start, written_name_end(&pre, field)?))
                                            });
                                        Some((v.clone(), range))
                                    }
                                    Err(e) => {
                                        failure = Some(ExecSignal::CompileErr(e));
                                        None
                                    }
                                }
                            }
                            Some(RuntimeVal::Collection(_)) => {
                                failure = Some(ExecSignal::CompileErr(DbError::PlsqlCompile(
                                    "PL/SQL: ORA-00984: column not allowed here".into(),
                                )));
                                None
                            }
                            _ => None,
                        }
                    }
                    AstExpr::Function(function) => {
                        let mut parts = function.name.0.iter().map(|part| match part {
                            ObjectNamePart::Identifier(ident) => Some(ident.value.to_uppercase()),
                            _ => None,
                        });
                        let base = match (parts.next(), parts.next()) {
                            (Some(Some(base)), None) => base,
                            _ => return std::ops::ControlFlow::<()>::Continue(()),
                        };
                        if !self
                            .lookup_var(&base)
                            .is_some_and(|slot| matches!(slot.val, RuntimeVal::Collection(_)))
                        {
                            return std::ops::ControlFlow::<()>::Continue(());
                        }
                        let Some(first) = function.name.0.first() else {
                            return std::ops::ControlFlow::<()>::Continue(());
                        };
                        let ObjectNamePart::Identifier(ident) = first else {
                            return std::ops::ControlFlow::<()>::Continue(());
                        };
                        let Some(start) = offset(ident.span.start) else {
                            unplaced = true;
                            return std::ops::ControlFlow::<()>::Continue(());
                        };
                        let Some(end) = call_paren_end(&pre, start) else {
                            unplaced = true;
                            return std::ops::ControlFlow::<()>::Continue(());
                        };
                        let arguments = match &function.args {
                            FunctionArguments::List(list)
                                if list.args.len() == 1
                                    && matches!(
                                        list.args.first(),
                                        Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(_)))
                                    ) =>
                            {
                                list
                            }
                            _ => {
                                failure =
                                    Some(ExecSignal::CompileErr(DbError::PlsqlCompile(format!(
                                        "collection `{base}` index in SQL requires one argument"
                                    ))));
                                return std::ops::ControlFlow::<()>::Continue(());
                            }
                        };
                        let _ = arguments;
                        let Some(open) = pre[start..end].find('(').map(|at| start + at) else {
                            unplaced = true;
                            return std::ops::ControlFlow::<()>::Continue(());
                        };
                        let inner = &pre[open + 1..end - 1];
                        let index = match StagedParser::new(inner)
                            .and_then(|mut parser| parser.parse_expr())
                        {
                            Ok(expr) => match self.eval_expr(&expr) {
                                Ok(value) => value,
                                Err(ExecSignal::CompileErr(error)) => {
                                    failure = Some(ExecSignal::CompileErr(error));
                                    return std::ops::ControlFlow::<()>::Continue(());
                                }
                                Err(ExecSignal::RuntimeErr(active)) => {
                                    failure = Some(ExecSignal::RuntimeErr(active));
                                    return std::ops::ControlFlow::<()>::Continue(());
                                }
                            },
                            Err(error) => {
                                failure = Some(ExecSignal::CompileErr(error));
                                return std::ops::ControlFlow::<()>::Continue(());
                            }
                        };
                        match self.collection_get(&base, index) {
                            Ok(value) => {
                                covered.push((start, end));
                                sql_binds.push(value);
                                edits.push((start, end, sql_binds.len()));
                                None
                            }
                            Err(signal) => {
                                failure = Some(signal);
                                None
                            }
                        }
                    }
                    AstExpr::Value(v) => match &v.value {
                        AstValue::Placeholder(text) => {
                            let label = text.strip_prefix(':').unwrap_or(text.as_str());
                            match eval_bind_value(label, self.binds) {
                                Ok(value) => {
                                    let range = offset(v.span.start).and_then(|start| {
                                        let name = pre.get(start..)?.strip_prefix(':')?;
                                        let name_at = pre.len() - name.len();
                                        Some((start, written_name_end(&pre, name_at)?))
                                    });
                                    Some((value, range))
                                }
                                Err(e) => {
                                    failure = Some(ExecSignal::from(e));
                                    None
                                }
                            }
                        }
                        _ => None,
                    },
                    _ => None,
                };
                match found {
                    Some((value, Some((start, end)))) => {
                        let inside = covered.iter().any(|(outer_start, outer_end)| {
                            start >= *outer_start && end <= *outer_end
                        });
                        if !inside && !edits.iter().any(|edit| edit.0 == start) {
                            sql_binds.push(value);
                            edits.push((start, end, sql_binds.len()));
                        }
                    }
                    Some((_, None)) => unplaced = true,
                    None => {}
                }
                std::ops::ControlFlow::<()>::Continue(())
            });

            if let Some(err) = failure {
                return Err(err);
            }
            if unplaced {
                return self.prepare_sql_token_fallback(sql);
            }
            // Positions are in `pre`; the statement that runs is the written one.
            let origin = crate::frontend::origin::OriginMap::between(&pre, sql);
            edits.sort_unstable();
            // `?` reads values in text order, which need not be the order the
            // references were visited in.
            let numbered = self.host.numbered_binds();
            if !numbered {
                sql_binds = edits
                    .iter()
                    .map(|edit| sql_binds[edit.2 - 1].clone())
                    .collect();
            }
            let mut out = String::with_capacity(sql.len() + edits.len() * 4);
            let mut copied = 0usize;
            for (start, end, bind) in edits {
                let start = origin.to_original(start);
                let end = origin.to_original(end - 1) + 1;
                let Some(before) = sql.get(copied..start) else {
                    return self.prepare_sql_token_fallback(sql);
                };
                out.push_str(before);
                if numbered {
                    out.push_str(&format!(":{bind}"));
                } else {
                    out.push('?');
                }
                copied = end;
            }
            out.push_str(sql.get(copied..).unwrap_or_default());
            Ok((out, sql_binds))
        }

        fn push_marker(&self, out: &mut String, position: usize) {
            if self.host.numbered_binds() {
                out.push_str(&format!(":{position}"));
            } else {
                out.push('?');
            }
        }

        fn prepare_sql_token_fallback(
            &self,
            sql: &str,
        ) -> Result<(String, Vec<Value>), ExecSignal> {
            let tokens = s_lex(sql).map_err(ExecSignal::CompileErr)?;
            let mut out = String::new();
            let mut sql_binds = Vec::new();
            let mut cursor = 0usize;
            let mut i = 0usize;
            while i < tokens.len() {
                let tok = &tokens[i];
                out.push_str(&sql[cursor..tok.start]);
                match &tok.kind {
                    STokKind::Bind(b) => {
                        let val = eval_bind_value(b, self.binds).map_err(ExecSignal::from)?;
                        sql_binds.push(val);
                        self.push_marker(&mut out, sql_binds.len());
                        cursor = tok.end;
                        i += 1;
                    }
                    STokKind::Word { upper, .. } => {
                        if i + 2 < tokens.len()
                            && matches!(tokens[i + 1].kind, STokKind::Dot)
                            && let Some(slot) = self.lookup_var(upper)
                            && let RuntimeVal::Record(rec) = &slot.val
                        {
                            let col = match &tokens[i + 2].kind {
                                STokKind::Word { upper: c, .. } => c.as_str(),
                                STokKind::QuotedIdent(q) => q.as_str(),
                                _ => "",
                            };
                            if !col.is_empty() {
                                let v = rec.get(col).map_err(ExecSignal::CompileErr)?.clone();
                                sql_binds.push(v);
                                self.push_marker(&mut out, sql_binds.len());
                                cursor = tokens[i + 2].end;
                                i += 3;
                                continue;
                            }
                        }
                        let preceded_by_dot = i > 0 && matches!(tokens[i - 1].kind, STokKind::Dot);
                        let followed_by_paren_or_dot = i + 1 < tokens.len()
                            && matches!(tokens[i + 1].kind, STokKind::LParen | STokKind::Dot);
                        if !preceded_by_dot
                            && !followed_by_paren_or_dot
                            && let Some(slot) = self.lookup_var(upper)
                            && let RuntimeVal::Scalar(v) = &slot.val
                        {
                            sql_binds.push(v.clone());
                            self.push_marker(&mut out, sql_binds.len());
                            cursor = tok.end;
                            i += 1;
                            continue;
                        }
                        out.push_str(&sql[tok.start..tok.end]);
                        cursor = tok.end;
                        i += 1;
                    }
                    _ => {
                        out.push_str(&sql[tok.start..tok.end]);
                        cursor = tok.end;
                        i += 1;
                    }
                }
            }
            out.push_str(&sql[cursor..]);
            Ok((out, sql_binds))
        }
    }

    // ------------------------------------------------------------------------
    // Pure Helper Functions
    // ------------------------------------------------------------------------

    /// End offset (after the closing parenthesis) of the call whose name
    /// begins at `start` in `sql`.
    fn call_paren_end(sql: &str, start: usize) -> Option<usize> {
        let bytes = sql.as_bytes();
        let mut i = start;
        while i < bytes.len() && bytes[i] != b'(' {
            if is_word_byte(bytes[i]) || bytes[i].is_ascii_whitespace() {
                i += 1;
            } else {
                return None;
            }
        }
        if i >= bytes.len() {
            return None;
        }
        let mut depth = 0i32;
        let mut single = false;
        let mut double = false;
        while i < bytes.len() {
            let b = bytes[i];
            if single {
                if b == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    single = false;
                }
                i += 1;
                continue;
            }
            if double {
                if b == b'"' {
                    double = false;
                }
                i += 1;
                continue;
            }
            match b {
                b'\'' => single = true,
                b'"' => double = true,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// The end of the name or number written at `start`.
    fn written_name_end(sql: &str, start: usize) -> Option<usize> {
        let rest = sql.get(start..)?;
        let length = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.find('"')? + 2
        } else {
            rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')))
                .unwrap_or(rest.len())
        };
        (length > 0).then_some(start + length)
    }

    /// The written query with `items` added to its select list, and a bare
    /// `*` replaced by `star`.
    fn add_projection_items(sql: &str, star: Option<&str>, items: &[String]) -> Option<String> {
        let tokens = s_lex(sql).ok()?;
        let mut depth = 0usize;
        let mut star_at = None;
        let mut from_at = None;
        for token in &tokens {
            match &sql[token.start..token.end] {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                "*" if depth == 0 && star_at.is_none() => star_at = Some((token.start, token.end)),
                word if depth == 0 && word.eq_ignore_ascii_case("FROM") => {
                    from_at = Some(token.start);
                    break;
                }
                _ => {}
            }
        }
        let from = from_at?;
        let mut head = sql[..from].trim_end().to_string();
        if let Some(star) = star {
            let (start, end) = star_at?;
            head.replace_range(start..end, star);
        }
        // A new line ends a trailing line comment.
        Some(format!("{head}\n, {} {}", items.join(", "), &sql[from..]))
    }

    fn preprocess_rowid_word(sql: &str) -> String {
        let bytes = sql.as_bytes();
        let mut out = Vec::with_capacity(sql.len() + 4);
        let mut i = 0usize;
        let mut single = false;
        let mut double = false;
        while i < bytes.len() {
            let b = bytes[i];
            if single {
                out.push(b);
                if b == b'\'' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        out.push(b'\'');
                        i += 1;
                    } else {
                        single = false;
                    }
                }
                i += 1;
                continue;
            }
            if double {
                out.push(b);
                if b == b'"' {
                    double = false;
                }
                i += 1;
                continue;
            }
            match b {
                b'\'' => {
                    single = true;
                    out.push(b);
                    i += 1;
                }
                b'"' => {
                    double = true;
                    out.push(b);
                    i += 1;
                }
                b'_' if i + 6 <= bytes.len() && bytes[i..i + 6].eq_ignore_ascii_case(b"_rowid") => {
                    let before_ok = i == 0 || !is_word_byte(bytes[i - 1]);
                    let after_ok = i + 6 >= bytes.len() || !is_word_byte(bytes[i + 6]);
                    if before_ok && after_ok {
                        out.extend_from_slice(b"\"_ROWID\"");
                        i += 6;
                    } else {
                        out.push(b);
                        i += 1;
                    }
                }
                _ => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        String::from_utf8(out).unwrap_or_else(|_| sql.to_string())
    }

    fn rewrite_positional_placeholders(sql: &str, count: usize) -> String {
        if count == 0 {
            return sql.to_string();
        }
        let Ok(tokens) = s_lex(sql) else {
            return sql.to_string();
        };
        let mut out = String::new();
        let mut cursor = 0usize;
        let mut next_slot = 1usize;
        for tok in &tokens {
            out.push_str(&sql[cursor..tok.start]);
            match &tok.kind {
                STokKind::Bind(_) => {
                    out.push_str(&format!(":{next_slot}"));
                    next_slot += 1;
                }
                STokKind::Other('?') => {
                    out.push_str(&format!(":{next_slot}"));
                    next_slot += 1;
                }
                _ => {
                    out.push_str(&sql[tok.start..tok.end]);
                }
            }
            cursor = tok.end;
        }
        out.push_str(&sql[cursor..]);
        out
    }

    fn extract_locator(plan: &LocatorPlan, row: &Row) -> Option<RowLocator> {
        match plan {
            LocatorPlan::None => None,
            LocatorPlan::HiddenRowid(idx) => row.values.get(*idx).cloned().map(RowLocator::Rowid),
            LocatorPlan::KeyCols(cols) => {
                let mut pairs = Vec::with_capacity(cols.len());
                for (name, idx) in cols {
                    pairs.push((name.clone(), row.values.get(*idx)?.clone()));
                }
                Some(RowLocator::Keys(pairs))
            }
        }
    }

    fn is_runtime_val_null(val: &RuntimeVal) -> bool {
        matches!(val, RuntimeVal::Scalar(v) if v.is_null())
    }

    fn find_call_arg<'a>(args: &'a [CallArg], pos: usize, name: &str) -> Option<&'a CallArg> {
        args.iter()
            .find(|a| a.name.as_deref() == Some(name))
            .or_else(|| args.get(pos).filter(|a| a.name.is_none()))
    }

    fn expr_to_target(expr: &PlsqlExpr) -> Result<StagedTarget, ExecSignal> {
        match expr {
            PlsqlExpr::Var(v) => Ok(StagedTarget::Var(v.clone())),
            PlsqlExpr::Field(r, c) => Ok(StagedTarget::Field(r.clone(), c.clone())),
            PlsqlExpr::Bind(b) => Ok(StagedTarget::Bind(b.clone())),
            _ => Err(ExecSignal::CompileErr(DbError::PlsqlCompile(
                "expression cannot be used as an OUT procedure argument".into(),
            ))),
        }
    }

    fn eval_bind_value(label: &str, binds: &[Value]) -> Result<Value, DbError> {
        let digits = label.strip_prefix(':').unwrap_or(label);
        match digits.parse::<usize>() {
            Ok(n) if n >= 1 && n <= binds.len() => Ok(binds[n - 1].clone()),
            Ok(n) => Err(DbError::TypeMismatch(format!(
                "PL/SQL block references bind :{n} but only {} values were supplied",
                binds.len()
            ))),
            Err(_) => Err(DbError::Unsupported(format!(
                "named PL/SQL bind `{label}` is not implemented; drivers use positional binds"
            ))),
        }
    }

    fn parse_plsql_number(n: &str) -> Result<Value, DbError> {
        if let Ok(int) = n.parse::<i64>() {
            Ok(Value::Int64(int))
        } else {
            n.parse::<Decimal>()
                .map(Value::Decimal)
                .map_err(|_| DbError::Syntax(format!("invalid numeric literal `{n}` in PL/SQL")))
        }
    }

    fn error_matches_oracle_code(err: &DbError, target_code: u32) -> bool {
        match err {
            DbError::UniqueViolation(_) => target_code == 1,
            // ORA-01426 is not VALUE_ERROR; whether PL/SQL's VALUE_ERROR
            // catches a numeric overflow needs a reference run, so an
            // overflow keeps its own number whoever raised it.
            _ => {
                let code = crate::dialect::oracle::code(err);
                code == target_code || (target_code == 100 && code == 1403)
            }
        }
    }

    fn format_sqlerrm_for_code(code: i64) -> String {
        match code {
            0 => "ORA-0000: normal, successful completion".to_string(),
            100 | -1403 => "ORA-01403: no data found".to_string(),
            -1422 => {
                "ORA-01422: exact fetch returns more than requested number of rows".to_string()
            }
            -1 => "ORA-00001: unique constraint violated".to_string(),
            -1476 => "ORA-01476: divisor is equal to zero".to_string(),
            -6502 => "ORA-06502: PL/SQL: numeric or value error".to_string(),
            other => {
                let abs = other.unsigned_abs();
                format!("ORA-{abs:05}: Message {abs} not found")
            }
        }
    }

    #[derive(Clone, Copy)]
    enum PlsqlNum {
        Int(i64),
        Dec(Decimal),
        Float(f64),
    }

    fn to_plsql_num(v: &Value) -> Result<PlsqlNum, ExecSignal> {
        match v {
            Value::Int64(n) => Ok(PlsqlNum::Int(*n)),
            Value::Decimal(d) => Ok(PlsqlNum::Dec(*d)),
            Value::Float64(f) => Ok(PlsqlNum::Float(*f)),
            Value::Varchar(s) => {
                let trimmed = s.trim();
                if let Ok(i) = trimmed.parse::<i64>() {
                    Ok(PlsqlNum::Int(i))
                } else if let Ok(d) = trimmed.parse::<Decimal>() {
                    Ok(PlsqlNum::Dec(d))
                } else {
                    Err(ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::plsql_value_error(format!(
                            ": character to number conversion error (`{s}`)"
                        )),
                        user_exc_id: None,
                    }))
                }
            }
            other => Err(ExecSignal::RuntimeErr(ActiveException {
                error: crate::dialect::oracle::raise::plsql_value_error(format!(" (got {other:?})")),
                user_exc_id: None,
            })),
        }
    }

    fn value_to_plsql_i64(v: &Value) -> Result<i64, ExecSignal> {
        match to_plsql_num(v)? {
            PlsqlNum::Int(i) => Ok(i),
            PlsqlNum::Dec(d) => d
                .to_i64()
                .or_else(|| {
                    d.round_dp_with_strategy(0, trixdb_core::RoundingStrategy::MidpointAwayFromZero)
                        .to_i64()
                })
                .ok_or_else(|| {
                    ExecSignal::RuntimeErr(ActiveException {
                        error: crate::dialect::oracle::raise::plsql_value_error(": integer overflow"),
                        user_exc_id: None,
                    })
                }),
            PlsqlNum::Float(f) if f.is_finite() => Ok(f.round() as i64),
            PlsqlNum::Float(_) => Err(ExecSignal::RuntimeErr(ActiveException {
                error: crate::dialect::oracle::raise::plsql_value_error(""),
                user_exc_id: None,
            })),
        }
    }

    fn negate_value(v: Value) -> Result<Value, ExecSignal> {
        if v.is_null() {
            return Ok(Value::Null);
        }
        match to_plsql_num(&v)? {
            PlsqlNum::Int(n) => Ok(n
                .checked_neg()
                .map(Value::Int64)
                .unwrap_or_else(|| Value::Decimal(-Decimal::from(n)))),
            PlsqlNum::Dec(d) => Ok(Value::Decimal(-d)),
            PlsqlNum::Float(f) => Ok(Value::Float64(-f)),
        }
    }

    fn eval_arith(op: BinOp, lv: Value, rv: Value) -> Result<Value, ExecSignal> {
        if lv.is_null() || rv.is_null() {
            return Ok(Value::Null);
        }
        let a = to_plsql_num(&lv)?;
        let b = to_plsql_num(&rv)?;
        match (a, b) {
            (PlsqlNum::Int(x), PlsqlNum::Int(y)) => match op {
                BinOp::Add => Ok(x
                    .checked_add(y)
                    .map(Value::Int64)
                    .or_else(|| {
                        Decimal::from(x)
                            .checked_add(Decimal::from(y))
                            .map(Value::Decimal)
                    })
                    .ok_or_else(numeric_overflow)?),
                BinOp::Sub => Ok(x
                    .checked_sub(y)
                    .map(Value::Int64)
                    .or_else(|| {
                        Decimal::from(x)
                            .checked_sub(Decimal::from(y))
                            .map(Value::Decimal)
                    })
                    .ok_or_else(numeric_overflow)?),
                BinOp::Mul => Ok(x
                    .checked_mul(y)
                    .map(Value::Int64)
                    .or_else(|| {
                        Decimal::from(x)
                            .checked_mul(Decimal::from(y))
                            .map(Value::Decimal)
                    })
                    .ok_or_else(numeric_overflow)?),
                BinOp::Div => {
                    if y == 0 {
                        return Err(zero_divide());
                    }
                    if x % y == 0 {
                        Ok(x.checked_div(y)
                            .map(Value::Int64)
                            .unwrap_or_else(|| Value::Decimal(Decimal::from(x) / Decimal::from(y))))
                    } else {
                        Ok(Value::Decimal(
                            Decimal::from(x)
                                .checked_div(Decimal::from(y))
                                .ok_or_else(numeric_overflow)?,
                        ))
                    }
                }
                BinOp::Mod => {
                    if y == 0 {
                        return Ok(Value::Int64(x));
                    }
                    Ok(Value::Int64(x % y))
                }
                BinOp::Pow => {
                    if y >= 0
                        && let Ok(exp) = u32::try_from(y)
                        && let Some(p) = x.checked_pow(exp)
                    {
                        return Ok(Value::Int64(p));
                    }
                    Ok(Value::Float64((x as f64).powf(y as f64)))
                }
                _ => unreachable!(),
            },
            (lhs_n @ PlsqlNum::Float(_), rhs_n) | (lhs_n, rhs_n @ PlsqlNum::Float(_)) => {
                let to_f = |n: PlsqlNum| match n {
                    PlsqlNum::Int(i) => i as f64,
                    PlsqlNum::Dec(d) => d.to_f64(),
                    PlsqlNum::Float(f) => f,
                };
                let (lhs_f, rhs_f) = (to_f(lhs_n), to_f(rhs_n));
                match op {
                    BinOp::Add => Ok(Value::Float64(lhs_f + rhs_f)),
                    BinOp::Sub => Ok(Value::Float64(lhs_f - rhs_f)),
                    BinOp::Mul => Ok(Value::Float64(lhs_f * rhs_f)),
                    BinOp::Div => {
                        if rhs_f == 0.0 {
                            Err(zero_divide())
                        } else {
                            Ok(Value::Float64(lhs_f / rhs_f))
                        }
                    }
                    BinOp::Mod => {
                        if rhs_f == 0.0 {
                            Ok(Value::Float64(lhs_f))
                        } else {
                            Ok(Value::Float64(lhs_f % rhs_f))
                        }
                    }
                    BinOp::Pow => Ok(Value::Float64(lhs_f.powf(rhs_f))),
                    _ => unreachable!(),
                }
            }
            (lhs_n, rhs_n) => {
                let da = match lhs_n {
                    PlsqlNum::Int(i) => Decimal::from(i),
                    PlsqlNum::Dec(d) => d,
                    PlsqlNum::Float(_) => unreachable!(),
                };
                let db = match rhs_n {
                    PlsqlNum::Int(i) => Decimal::from(i),
                    PlsqlNum::Dec(d) => d,
                    PlsqlNum::Float(_) => unreachable!(),
                };
                match op {
                    BinOp::Add => da
                        .checked_add(db)
                        .map(Value::Decimal)
                        .ok_or_else(numeric_overflow),
                    BinOp::Sub => da
                        .checked_sub(db)
                        .map(Value::Decimal)
                        .ok_or_else(numeric_overflow),
                    BinOp::Mul => da
                        .checked_mul(db)
                        .map(Value::Decimal)
                        .ok_or_else(numeric_overflow),
                    BinOp::Div => {
                        if db.is_zero() {
                            return Err(zero_divide());
                        }
                        da.checked_div(db)
                            .map(Value::Decimal)
                            .ok_or_else(numeric_overflow)
                    }
                    BinOp::Mod => {
                        if db.is_zero() {
                            return Ok(Value::Decimal(da));
                        }
                        da.checked_rem(db)
                            .map(Value::Decimal)
                            .ok_or_else(numeric_overflow)
                    }
                    BinOp::Pow => Ok(Value::Float64(da.to_f64().powf(db.to_f64()))),
                    _ => unreachable!(),
                }
            }
        }
    }

    fn zero_divide() -> ExecSignal {
        ExecSignal::RuntimeErr(ActiveException {
            error: DbError::DivisionByZero,
            user_exc_id: None,
        })
    }

    fn numeric_overflow() -> ExecSignal {
        ExecSignal::RuntimeErr(ActiveException {
            error: DbError::NumericOverflow {
                operation: "PL/SQL arithmetic".into(),
            },
            user_exc_id: None,
        })
    }

    fn cmp_values_bool(a: &Value, b: &Value, op: BinOp) -> Value {
        let Some(ord) = a.cmp_sql(b) else {
            return Value::Null;
        };
        let res = match op {
            BinOp::Eq => ord == std::cmp::Ordering::Equal,
            BinOp::Neq => ord != std::cmp::Ordering::Equal,
            BinOp::Lt => ord == std::cmp::Ordering::Less,
            BinOp::Le => ord != std::cmp::Ordering::Greater,
            BinOp::Gt => ord == std::cmp::Ordering::Greater,
            BinOp::Ge => ord != std::cmp::Ordering::Less,
            _ => unreachable!(),
        };
        Value::Bool(res)
    }

    fn three_valued_and(a: Value, b: Value) -> Value {
        match (a.truthy(), b.truthy()) {
            (Some(false), _) | (_, Some(false)) => Value::Bool(false),
            (Some(true), Some(true)) => Value::Bool(true),
            _ => Value::Null,
        }
    }

    fn three_valued_or(a: Value, b: Value) -> Value {
        match (a.truthy(), b.truthy()) {
            (Some(true), _) | (_, Some(true)) => Value::Bool(true),
            (Some(false), Some(false)) => Value::Bool(false),
            _ => Value::Null,
        }
    }

    fn three_valued_not(a: Value) -> Value {
        match a.truthy() {
            Some(b) => Value::Bool(!b),
            None => Value::Null,
        }
    }

    fn value_to_plain_string(v: &Value) -> Option<String> {
        match v {
            Value::Null => None,
            Value::Varchar(s) => Some(s.clone()),
            Value::Int64(n) => Some(n.to_string()),
            Value::Decimal(d) => Some(d.normalize().to_string()),
            Value::Float64(f) => Some(f.to_string()),
            Value::Bool(b) => Some(if *b { "TRUE".into() } else { "FALSE".into() }),
            _ => None,
        }
    }

    fn value_to_output_string(v: &Value) -> Option<String> {
        match v {
            Value::Null => None,
            Value::Varchar(s) => Some(s.clone()),
            Value::Int64(n) => Some(n.to_string()),
            Value::Decimal(d) => Some(d.normalize().to_string()),
            Value::Float64(f) => Some(f.to_string()),
            Value::Bool(b) => Some(if *b { "TRUE".into() } else { "FALSE".into() }),
            // Whole seconds, without the fraction.
            Value::Timestamp(us) => Some(trixdb_core::datetime::timestamp_to_string(
                us - us.rem_euclid(1_000_000),
            )),
            other => Some(format!("{other:?}")),
        }
    }

    fn oracle_like_match(text: &str, pattern: &str, escape: Option<char>) -> bool {
        let t: Vec<char> = text.chars().collect();
        let mut p_tokens: Vec<(bool, Option<char>)> = Vec::new(); // (is_wildcard_percent, single_char_or_none_for_underscore)
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            if Some(c) == escape {
                if let Some(next) = chars.next() {
                    p_tokens.push((false, Some(next)));
                } else {
                    p_tokens.push((false, Some(c)));
                }
            } else if c == '%' {
                if !matches!(p_tokens.last(), Some((true, None))) {
                    p_tokens.push((true, None));
                }
            } else if c == '_' {
                p_tokens.push((false, None));
            } else {
                p_tokens.push((false, Some(c)));
            }
        }
        let mut dp = vec![false; p_tokens.len() + 1];
        dp[0] = true;
        for j in 0..p_tokens.len() {
            if p_tokens[j].0 {
                dp[j + 1] = dp[j];
            }
        }
        for &tc in &t {
            let mut next = vec![false; p_tokens.len() + 1];
            for j in 0..p_tokens.len() {
                if p_tokens[j].0 {
                    next[j + 1] = next[j] || dp[j + 1];
                } else if p_tokens[j].1.is_none() || p_tokens[j].1 == Some(tc) {
                    next[j + 1] = dp[j];
                }
            }
            dp = next;
        }
        dp[p_tokens.len()]
    }

    // ------------------------------------------------------------------------
    // Unit Tests (Mock Host)
    // ------------------------------------------------------------------------

    #[cfg(test)]
    mod tests {
        use super::*;
        use trixdb_compiler_port::procedure::OutputBuffer;
        use trixdb_core::DataType;

        struct MockHost {
            schema: String,
            output: OutputBuffer,
            people: Vec<(i64, String, i64)>,
            log: Vec<String>,
            executed_sql: Vec<(String, Vec<Value>)>,
        }

        impl MockHost {
            fn new() -> Self {
                Self {
                    schema: "CORPUS".into(),
                    output: OutputBuffer::new(),
                    people: vec![
                        (1, "Ada".into(), 1),
                        (2, "Grace".into(), 1),
                        (3, "Linus".into(), 2),
                        (4, "Alan".into(), 2),
                    ],
                    log: Vec::new(),
                    executed_sql: Vec::new(),
                }
            }
        }

        impl ProceduralHost for MockHost {
            fn numbered_binds(&self) -> bool {
                true
            }

            fn gather_table_stats(&mut self, _schema: &str, _table: &str) -> Result<(), DbError> {
                Ok(())
            }

            fn query_rows(
                &mut self,
                sql: &str,
                binds: &[Value],
            ) -> Result<(Vec<ColumnMeta>, Vec<Row>), DbError> {
                let up = sql.to_uppercase();
                let people_schema = vec![
                    ColumnMeta::new("ID", DataType::Int64, false),
                    ColumnMeta::new("NAME", DataType::Varchar { max_len: None }, true),
                    ColumnMeta::new("TEAM_ID", DataType::Int64, true),
                ];
                if up.contains("FROM PEOPLE") && up.contains("WHERE 1 = 0") {
                    return Ok((people_schema, vec![]));
                }
                if up.contains("FROM PEOPLE") && up.contains("COUNT(*)") {
                    return Ok((
                        vec![ColumnMeta::new("COUNT(*)", DataType::Int64, false)],
                        vec![Row::new(vec![Value::Int64(self.people.len() as i64)])],
                    ));
                }
                if up.contains("FROM PEOPLE")
                    && up.contains("SELECT *")
                    && up.contains("WHERE ID =")
                {
                    let target_id = binds.first().and_then(|v| v.as_i64_lossless()).unwrap_or(1);
                    let rows = self
                        .people
                        .iter()
                        .filter(|p| p.0 == target_id)
                        .map(|p| {
                            Row::new(vec![
                                Value::Int64(p.0),
                                Value::Varchar(p.1.clone()),
                                Value::Int64(p.2),
                            ])
                        })
                        .collect();
                    return Ok((people_schema, rows));
                }
                if up.contains("FROM PEOPLE") && up.contains("SELECT NAME") {
                    let rows = self
                        .people
                        .iter()
                        .map(|p| Row::new(vec![Value::Varchar(p.1.clone())]))
                        .collect();
                    return Ok((
                        vec![ColumnMeta::new(
                            "NAME",
                            DataType::Varchar { max_len: None },
                            true,
                        )],
                        rows,
                    ));
                }
                if up.contains("FROM PEOPLE") && up.contains("SELECT ID") {
                    let max_id = binds
                        .first()
                        .and_then(|v| v.as_i64_lossless())
                        .unwrap_or(99);
                    let rows = self
                        .people
                        .iter()
                        .filter(|p| p.0 <= max_id)
                        .map(|p| Row::new(vec![Value::Int64(p.0)]))
                        .collect();
                    return Ok((vec![ColumnMeta::new("ID", DataType::Int64, false)], rows));
                }
                if up.contains("FROM ALL_TAB_COLUMNS") {
                    let cols = vec![
                        ColumnMeta::new("COLUMN_NAME", DataType::Varchar { max_len: None }, false),
                        ColumnMeta::new("DATA_TYPE", DataType::Varchar { max_len: None }, false),
                        ColumnMeta::new("DATA_LENGTH", DataType::Int64, true),
                        ColumnMeta::new("DATA_PRECISION", DataType::Int64, true),
                        ColumnMeta::new("DATA_SCALE", DataType::Int64, true),
                        ColumnMeta::new("NULLABLE", DataType::Varchar { max_len: None }, false),
                    ];
                    let rows = vec![Row::new(vec![
                        Value::Varchar("ID".into()),
                        Value::Varchar("NUMBER".into()),
                        Value::Int64(22),
                        Value::Null,
                        Value::Null,
                        Value::Varchar("N".into()),
                    ])];
                    return Ok((cols, rows));
                }
                if up.contains("FROM PLQ_WCO")
                    && up.contains("\"_ROWID\"")
                    && up.contains("WHERE 1 = 0")
                {
                    return Ok((
                        vec![ColumnMeta::new("_ROWID", DataType::Int64, false)],
                        vec![],
                    ));
                }
                if up.contains("FROM PLQ_WCO") {
                    let schema = vec![
                        ColumnMeta::new("ID", DataType::Int64, false),
                        ColumnMeta::new("_ROWID", DataType::Int64, false),
                    ];
                    let rows = vec![
                        Row::new(vec![Value::Int64(1), Value::Int64(101)]),
                        Row::new(vec![Value::Int64(2), Value::Int64(102)]),
                    ];
                    return Ok((schema, rows));
                }
                if up.contains("FROM EMPTY_TBL") {
                    return Ok((vec![ColumnMeta::new("V", DataType::Int64, true)], vec![]));
                }
                if up.contains("FROM MULTI_TBL") {
                    return Ok((
                        vec![ColumnMeta::new("V", DataType::Int64, true)],
                        vec![
                            Row::new(vec![Value::Int64(1)]),
                            Row::new(vec![Value::Int64(2)]),
                        ],
                    ));
                }
                Ok((vec![], vec![]))
            }

            fn execute_sql(&mut self, sql: &str, binds: &[Value]) -> Result<u64, DbError> {
                self.executed_sql.push((sql.to_string(), binds.to_vec()));
                let up = sql.to_uppercase();
                if up.contains("DUP_ERR") {
                    return Err(DbError::UniqueViolation("pk".into()));
                }
                if let Some(v) = binds.first() {
                    self.log.push(format!("{sql} :: {v:?}"));
                } else {
                    self.log.push(sql.to_string());
                }
                Ok(1)
            }

            fn output(&mut self) -> &mut OutputBuffer {
                &mut self.output
            }

            fn schema_name(&self) -> &str {
                &self.schema
            }
        }

        #[test]
        fn staged_control_flow_and_arithmetic() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    v NUMBER := 1 + 2 * 3;
                    s VARCHAR2(50);
                BEGIN
                    IF v = 7 THEN
                        s := 'seven';
                    ELSIF v = 8 THEN
                        s := 'eight';
                    ELSE
                        s := 'other';
                    END IF;
                    :1 := v;
                    :2 := s;
                END;";
            let out =
                execute_block_with_host(&mut host, block, &[Value::Null, Value::Null]).unwrap();
            assert_eq!(out.len(), 2);
            assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(7))));
            assert!(matches!(&out[1].value, VarValue::Scalar(Value::Varchar(s)) if s == "seven"));
        }

        #[test]
        fn staged_loops_exit_continue_and_reverse() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    sum_for NUMBER := 0;
                    sum_while NUMBER := 0;
                    sum_loop NUMBER := 0;
                    i NUMBER := 1;
                BEGIN
                    FOR k IN REVERSE 1..4 LOOP
                        IF k = 2 THEN CONTINUE; END IF;
                        sum_for := sum_for + k;
                    END LOOP;
                    WHILE i <= 3 LOOP
                        sum_while := sum_while + i;
                        i := i + 1;
                    END LOOP;
                    i := 0;
                    LOOP
                        i := i + 1;
                        EXIT WHEN i > 3;
                        sum_loop := sum_loop + i;
                    END LOOP;
                    :1 := sum_for;
                    :2 := sum_while;
                    :3 := sum_loop;
                END;";
            let out =
                execute_block_with_host(&mut host, block, &[Value::Null, Value::Null, Value::Null])
                    .unwrap();
            // 4 + 3 + 1 = 8
            assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(8))));
            assert!(matches!(out[1].value, VarValue::Scalar(Value::Int64(6))));
            assert!(matches!(out[2].value, VarValue::Scalar(Value::Int64(6))));
        }

        #[test]
        fn staged_case_statement_and_case_not_found() {
            let mut host = MockHost::new();
            let block = "
                DECLARE n INT := 2; res VARCHAR2(20);
                BEGIN
                    CASE n
                        WHEN 1 THEN res := 'one';
                        WHEN 2 THEN res := 'two';
                        ELSE res := 'other';
                    END CASE;
                    :1 := res;
                END;";
            let out = execute_block_with_host(&mut host, block, &[Value::Null]).unwrap();
            assert!(matches!(&out[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "two"));

            let err_block = "DECLARE n INT := 9; BEGIN CASE n WHEN 1 THEN NULL; END CASE; END;";
            let err = execute_block_with_host(&mut host, err_block, &[])
                .err()
                .unwrap();
            assert_eq!(crate::dialect::oracle::code(&err), 6592);
        }

        #[test]
        fn staged_select_into_and_exceptions() {
            let mut host = MockHost::new();
            let ok = "DECLARE n NUMBER; BEGIN SELECT COUNT(*) INTO n FROM people; :1 := n; END;";
            let out = execute_block_with_host(&mut host, ok, &[Value::Null]).unwrap();
            assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(4))));

            let ndf = "
                DECLARE x INT;
                BEGIN
                    SELECT v INTO x FROM empty_tbl;
                EXCEPTION
                    WHEN NO_DATA_FOUND THEN
                        :1 := SQLCODE;
                        :2 := SQLERRM;
                END;";
            let out = execute_block_with_host(&mut host, ndf, &[Value::Null, Value::Null]).unwrap();
            assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(100))));
            assert!(
                matches!(&out[1].value, VarValue::Scalar(Value::Varchar(m)) if m.contains("01403"))
            );

            let tmr = "
                DECLARE x INT;
                BEGIN
                    SELECT v INTO x FROM multi_tbl;
                EXCEPTION
                    WHEN TOO_MANY_ROWS THEN :1 := SQLCODE;
                END;";
            let out = execute_block_with_host(&mut host, tmr, &[Value::Null]).unwrap();
            assert!(matches!(
                out[0].value,
                VarValue::Scalar(Value::Int64(-1422))
            ));
        }

        #[test]
        fn staged_rowtype_and_explicit_cursor() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    r people%ROWTYPE;
                    CURSOR c IS SELECT name FROM people;
                    nm people.name%TYPE;
                    cnt NUMBER;
                BEGIN
                    SELECT * INTO r FROM people WHERE id = 1;
                    OPEN c;
                    FETCH c INTO nm;
                    cnt := c%ROWCOUNT;
                    CLOSE c;
                    :1 := r.name;
                    :2 := nm;
                    :3 := cnt;
                END;";
            let out =
                execute_block_with_host(&mut host, block, &[Value::Null, Value::Null, Value::Null])
                    .unwrap();
            assert!(matches!(&out[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "Ada"));
            assert!(matches!(&out[1].value, VarValue::Scalar(Value::Varchar(s)) if s == "Ada"));
            assert!(matches!(out[2].value, VarValue::Scalar(Value::Int64(1))));
        }

        #[test]
        fn staged_pragma_exception_init_and_nested_scope() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    x INT := 1;
                    e_custom EXCEPTION;
                    PRAGMA EXCEPTION_INIT(e_custom, -20055);
                BEGIN
                    DECLARE
                        y INT := 10;
                    BEGIN
                        x := x + y;
                        RAISE_APPLICATION_ERROR(-20055, 'boom');
                    EXCEPTION
                        WHEN e_custom THEN
                            :1 := x;
                            :2 := SQLCODE;
                    END;
                END;";
            let out =
                execute_block_with_host(&mut host, block, &[Value::Null, Value::Null]).unwrap();
            assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(11))));
            assert!(matches!(
                out[1].value,
                VarValue::Scalar(Value::Int64(-20055))
            ));
        }

        #[test]
        fn staged_dup_val_on_index_and_zero_divide_and_reraise() {
            let mut host = MockHost::new();
            let block = "
                BEGIN
                    INSERT INTO dup_err VALUES (1);
                EXCEPTION
                    WHEN DUP_VAL_ON_INDEX THEN
                        :1 := 'caught_dup';
                END;";
            let out = execute_block_with_host(&mut host, block, &[Value::Null]).unwrap();
            assert!(
                matches!(&out[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "caught_dup")
            );

            let div0 = "
                DECLARE a NUMBER := 10; b NUMBER := 0; c NUMBER;
                BEGIN
                    BEGIN
                        c := a / b;
                    EXCEPTION
                        WHEN ZERO_DIVIDE THEN RAISE;
                    END;
                EXCEPTION
                    WHEN ZERO_DIVIDE THEN :1 := 'outer_div0';
                END;";
            let out2 = execute_block_with_host(&mut host, div0, &[Value::Null]).unwrap();
            assert!(
                matches!(&out2[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "outer_div0")
            );
        }

        #[test]
        fn staged_dbms_output_and_stats_and_metadata_and_lob() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    v_line VARCHAR2(100);
                    v_status INT;
                    ddl VARCHAR2(4000);
                    l_len INT;
                    l_sub VARCHAR2(20);
                    l_pos INT;
                BEGIN
                    DBMS_OUTPUT.PUT('hel');
                    DBMS_OUTPUT.PUT_LINE('lo');
                    DBMS_OUTPUT.PUT_LINE('world');
                    DBMS_OUTPUT.GET_LINE(v_line, v_status);
                    DBMS_STATS.GATHER_TABLE_STATS('CORPUS', 'PEOPLE');
                    ddl := DBMS_METADATA.GET_DDL('TABLE', 'DDL_PROBE', 'CORPUS');
                    l_len := DBMS_LOB.GETLENGTH(TO_CLOB('hello world'));
                    l_sub := DBMS_LOB.SUBSTR(TO_CLOB('abcdefgh'), 3, 2);
                    l_pos := DBMS_LOB.INSTR(TO_CLOB('abcdeabcde'), 'cd', 4);
                    :1 := v_line;
                    :2 := v_status;
                    :3 := ddl;
                    :4 := l_len;
                    :5 := l_sub;
                    :6 := l_pos;
                END;";
            let out = execute_block_with_host(
                &mut host,
                block,
                &[
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ],
            )
            .unwrap();
            assert!(matches!(&out[0].value, VarValue::Scalar(Value::Varchar(s)) if s == "hello"));
            assert!(matches!(out[1].value, VarValue::Scalar(Value::Int64(0))));
            assert!(
                matches!(&out[2].value, VarValue::Scalar(Value::Varchar(s)) if s.contains("\"CORPUS\".\"DDL_PROBE\""))
            );
            assert!(matches!(out[3].value, VarValue::Scalar(Value::Int64(11))));
            assert!(matches!(&out[4].value, VarValue::Scalar(Value::Varchar(s)) if s == "bcd"));
            assert!(matches!(out[5].value, VarValue::Scalar(Value::Int64(8))));
            assert_eq!(host.output().lines(), vec!["world".to_string()]);
        }

        #[test]
        fn staged_where_current_of_rewrites_to_rowid() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    CURSOR c IS SELECT id FROM plq_wco FOR UPDATE;
                BEGIN
                    FOR rec IN c LOOP
                        UPDATE plq_wco SET name = 'x' WHERE CURRENT OF c;
                    END LOOP;
                END;";
            execute_block_with_host(&mut host, block, &[]).unwrap();
            assert_eq!(host.executed_sql.len(), 2);
            assert!(host.executed_sql[0].0.contains("\"_ROWID\" = :1"));
            assert_eq!(host.executed_sql[0].1, vec![Value::Int64(101)]);
            assert_eq!(host.executed_sql[1].1, vec![Value::Int64(102)]);
        }

        #[test]
        fn staged_autonomous_pragma_and_execute_immediate_using() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    PRAGMA AUTONOMOUS_TRANSACTION;
                    cnt NUMBER;
                BEGIN
                    EXECUTE IMMEDIATE 'CREATE TABLE ei_tbl (id INT)';
                    EXECUTE IMMEDIATE 'SELECT COUNT(*) FROM people WHERE id <= :1' INTO cnt USING 2;
                    :1 := cnt;
                END;";
            let out = execute_block_with_host(&mut host, block, &[Value::Null]).unwrap();
            assert_eq!(host.executed_sql[0].0, "CREATE TABLE ei_tbl (id INT)");
            assert!(matches!(out[0].value, VarValue::Scalar(Value::Int64(4))));
        }

        #[test]
        fn staged_open_refcursor_for_select() {
            let mut host = MockHost::new();
            let block = "
                DECLARE
                    in_id NUMBER := :1;
                    rc SYS_REFCURSOR;
                BEGIN
                    OPEN rc FOR SELECT id FROM people WHERE id <= in_id;
                    :2 := rc;
                END;";
            let mut out =
                execute_block_with_host(&mut host, block, &[Value::Int64(2), Value::Null]).unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].label, "2");
            let VarValue::Cursor(mut cursor) = out.remove(0).value else {
                panic!("expected cursor");
            };
            let mut rows = Vec::new();
            while let Some(row) = cursor.next_row().unwrap() {
                rows.push(row);
            }
            assert_eq!(rows.len(), 2);
        }
    }
}

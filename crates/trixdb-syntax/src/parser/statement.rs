//! Which statement a text is, and the short ones.

use smol_str::SmolStr;
use trixdb_core::DbError;

use super::{Parser, Result};
use crate::ast::*;
use crate::keyword::Kw;
use crate::lexer::Tk;

fn parsed(count: usize) -> DbError {
    DbError::Syntax(format!("expected one statement, parsed {count}"))
}

impl Parser<'_> {
    /// One statement. A `CREATE TABLE` may end before a `PARTITION` clause;
    /// see [`Self::create_table_tail`].
    pub fn parse_statement(&mut self) -> Result<Statement> {
        let token = self.peek();
        let mysql = self.dialect.is_mysql();
        match token.kw {
            Kw::Select | Kw::With | Kw::Values => return self.query_statement(),
            Kw::Table if mysql => return self.query_statement(),
            Kw::Insert => return self.insert(),
            Kw::Replace if mysql => return self.insert(),
            Kw::Update => return self.update(),
            Kw::Delete => return self.delete(),
            Kw::Merge if !mysql => return self.merge(),
            Kw::Create => return self.create(),
            Kw::Alter => return self.alter(),
            Kw::Drop => return self.drop(),
            Kw::Rename => return self.rename(),
            Kw::Truncate => return self.truncate(),
            _ => {}
        }
        self.advance();
        Ok(match token.kw {
            Kw::Analyze => self.analyze()?,
            Kw::Explain | Kw::Describe | Kw::Desc => return self.nested(Self::explain),
            Kw::Show => self.show()?,
            Kw::Use => {
                let qualified = matches!(self.nth(1).kind, Tk::Word | Tk::QuotedName);
                let _ = qualified && (self.eat_kw(Kw::Database) || self.eat_kw(Kw::Schema));
                Statement::Use(self.parse_object_name()?)
            }
            Kw::Lock => self.lock_tables()?,
            Kw::Unlock => {
                if !self.eat_kw(Kw::Tables) {
                    self.expect_kw(Kw::Table)?;
                }
                Statement::UnlockTables
            }
            Kw::Set => self.set()?,
            Kw::Start => {
                self.expect_kw(Kw::Transaction)?;
                Statement::StartTransaction(self.transaction_modes()?)
            }
            Kw::Begin => {
                let _ = self.eat_kw(Kw::Work) || self.eat_kw(Kw::Transaction);
                Statement::StartTransaction(self.transaction_modes()?)
            }
            Kw::Commit => Statement::Commit {
                chain: self.chained()?,
            },
            Kw::Rollback => {
                let chain = self.chained()?;
                let savepoint = if self.eat_kw(Kw::To) {
                    let _ = self.eat_kw(Kw::Savepoint);
                    Some(self.parse_ident()?)
                } else {
                    None
                };
                Statement::Rollback { chain, savepoint }
            }
            Kw::Savepoint => Statement::Savepoint(self.parse_ident()?),
            Kw::Release => {
                self.expect_kw(Kw::Savepoint)?;
                Statement::ReleaseSavepoint(self.parse_ident()?)
            }
            _ if token.kind == Tk::LParen => {
                self.at -= 1;
                return self.query_statement();
            }
            _ if token.kind == Tk::End => return Err(parsed(0)),
            _ => return Err(self.expected_at("an SQL statement", token)),
        })
    }

    /// Refuse a second statement after the one that was read.
    pub fn finish_statement(&mut self) -> Result<()> {
        if self.kind() != Tk::Semicolon {
            return self.finish();
        }
        while self.eat(Tk::Semicolon) {}
        if self.at_end() {
            Ok(())
        } else {
            Err(parsed(2))
        }
    }

    fn query_statement(&mut self) -> Result<Statement> {
        Ok(Statement::Query(Box::new(self.parse_query()?)))
    }

    fn analyze(&mut self) -> Result<Statement> {
        let _ = self.eat_kw(Kw::Table);
        let table = if self.names() {
            Some(self.parse_object_name()?)
        } else {
            None
        };
        let _ = self.eat_kws(&[Kw::Compute, Kw::Statistics]);
        Ok(Statement::Analyze(table))
    }

    fn explain(&mut self) -> Result<Statement> {
        if self.dialect.is_oracle() && self.eat_kw(Kw::Plan) {
            self.expect_kw(Kw::For)?;
        }
        let analyze = self.eat_kw(Kw::Analyze);
        let verbose = self.eat_kw(Kw::Verbose);
        let format = if self.is_kw(Kw::Format)
            && (self.nth(1).kind == Tk::Eq || self.nth(1).kind == Tk::Word)
        {
            self.at += 1;
            let _ = self.eat(Tk::Eq);
            Some(SmolStr::from(self.parse_ident()?.value.to_uppercase()))
        } else {
            None
        };
        let statement = matches!(
            self.kw(),
            Kw::Select
                | Kw::With
                | Kw::Values
                | Kw::Insert
                | Kw::Replace
                | Kw::Update
                | Kw::Delete
                | Kw::Merge
                | Kw::Create
        ) || self.kind() == Tk::LParen;
        if statement || analyze || format.is_some() {
            let start = self.at;
            let statement = self.parse_statement()?;
            return Ok(Statement::Explain(Box::new(Explain {
                analyze,
                verbose,
                format,
                statement,
                span: self.span_from(start),
            })));
        }
        let _ = self.eat_kw(Kw::Table);
        Ok(Statement::ExplainTable(self.parse_object_name()?))
    }

    fn show(&mut self) -> Result<Statement> {
        let mut show = Show {
            kind: ShowKind::Tables,
            full: false,
            extended: false,
            global: false,
            object: None,
            schema: None,
            filter: None,
        };
        loop {
            if self.eat_kw(Kw::Extended) {
                show.extended = true;
            } else if self.eat_kw(Kw::Full) {
                show.full = true;
            } else if self.eat_kw(Kw::Global) {
                show.global = true;
            } else if !(self.eat_kw(Kw::Session) || self.eat_kw(Kw::Local)) {
                break;
            }
        }
        let token = self.advance();
        show.kind = match token.kw {
            Kw::Tables => ShowKind::Tables,
            Kw::Databases | Kw::Schemas => ShowKind::Databases,
            Kw::Status => ShowKind::Status,
            Kw::Variables => ShowKind::Variables,
            Kw::Collation => ShowKind::Collation,
            Kw::Charset => ShowKind::Charset,
            Kw::Character if self.eat_kw(Kw::Set) => ShowKind::Charset,
            Kw::Columns => ShowKind::Columns,
            Kw::Create => {
                let view = self.eat_kw(Kw::View);
                if !view {
                    self.expect_kw(Kw::Table)?;
                }
                show.object = Some(self.parse_object_name()?);
                show.kind = if view {
                    ShowKind::CreateView
                } else {
                    ShowKind::CreateTable
                };
                return Ok(Statement::Show(Box::new(show)));
            }
            _ if token.is_word(self.sql, "FIELDS") => ShowKind::Columns,
            _ => return Err(self.expected_at("what to SHOW", token)),
        };
        if show.kind == ShowKind::Columns {
            if !self.eat_kw(Kw::In) {
                self.expect_kw(Kw::From)?;
            }
            show.object = Some(self.parse_object_name()?);
        }
        if matches!(show.kind, ShowKind::Tables | ShowKind::Columns)
            && (self.eat_kw(Kw::From) || self.eat_kw(Kw::In))
        {
            show.schema = Some(self.parse_object_name()?);
        }
        if self.eat_kw(Kw::Like) {
            show.filter = Some(ShowFilter::Like(self.parse_string()?));
        } else if self.eat_kw(Kw::Where) {
            show.filter = Some(ShowFilter::Where(self.parse_expr()?));
        }
        Ok(Statement::Show(Box::new(show)))
    }

    fn lock_tables(&mut self) -> Result<Statement> {
        if !self.eat_kw(Kw::Tables) {
            self.expect_kw(Kw::Table)?;
        }
        self.comma_separated(|parser| {
            let table = parser.parse_object_name()?;
            let alias = if parser.eat_kw(Kw::As)
                || !matches!(parser.kw(), Kw::Read | Kw::Write | Kw::LowPriority)
            {
                Some(parser.parse_ident()?)
            } else {
                None
            };
            let write = if parser.eat_kw(Kw::Read) {
                let _ = parser.eat_kw(Kw::Local);
                false
            } else {
                let _ = parser.eat_kw(Kw::LowPriority);
                parser.expect_kw(Kw::Write)?;
                true
            };
            Ok(LockTable {
                table,
                alias,
                write,
            })
        })
        .map(Statement::LockTables)
    }

    fn set(&mut self) -> Result<Statement> {
        if self.eat_kw(Kw::Transaction) {
            return Ok(Statement::SetTransaction(self.transaction_modes()?));
        }
        self.comma_separated(|parser| {
            let scope = if parser.eat_kw(Kw::Global) {
                Some(VariableScope::Global)
            } else if parser.eat_kw(Kw::Session) || parser.eat_kw(Kw::Local) {
                Some(VariableScope::Session)
            } else {
                None
            };
            let name = parser.parse_object_name()?;
            if !parser.eat(Tk::Assign) {
                parser.expect(Tk::Eq)?;
            }
            Ok(SetVariable {
                scope,
                name,
                value: parser.parse_expr()?,
            })
        })
        .map(Statement::SetVariables)
    }

    /// `[WORK] [AND [NO] CHAIN]`
    fn chained(&mut self) -> Result<bool> {
        let _ = self.eat_kw(Kw::Work);
        if !self.eat_kw(Kw::And) {
            return Ok(false);
        }
        let chain = !self.eat_kw(Kw::No);
        self.expect_kw(Kw::Chain)?;
        Ok(chain)
    }

    pub fn transaction_modes(&mut self) -> Result<Vec<TransactionMode>> {
        let mut modes = Vec::new();
        let mut required = false;
        loop {
            modes.push(if self.eat_kws(&[Kw::Isolation, Kw::Level]) {
                if self.eat_kws(&[Kw::Read, Kw::Uncommitted]) {
                    TransactionMode::ReadUncommitted
                } else if self.eat_kws(&[Kw::Read, Kw::Committed]) {
                    TransactionMode::ReadCommitted
                } else if self.eat_kws(&[Kw::Repeatable, Kw::Read]) {
                    TransactionMode::RepeatableRead
                } else if self.eat_kw(Kw::Serializable) {
                    TransactionMode::Serializable
                } else {
                    return Err(self.expected("isolation level"));
                }
            } else if self.eat_kws(&[Kw::Read, Kw::Only]) {
                TransactionMode::ReadOnly
            } else if self.eat_kws(&[Kw::Read, Kw::Write]) {
                TransactionMode::ReadWrite
            } else if required {
                return Err(self.expected("transaction mode"));
            } else {
                return Ok(modes);
            });
            required = self.eat(Tk::Comma);
        }
    }
}

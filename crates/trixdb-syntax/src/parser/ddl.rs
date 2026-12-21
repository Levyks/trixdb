//! Statements that define objects.

use smol_str::SmolStr;
use trixdb_core::{ConstraintState, DbError};

use super::{Parser, Result};
use crate::ast::*;
use crate::keyword::Kw;
use crate::lexer::Tk;

/// Options of a MySQL table that are one word.
const TABLE_OPTIONS: [&str; 23] = [
    "ENGINE",
    "AUTO_INCREMENT",
    "KEY_BLOCK_SIZE",
    "ROW_FORMAT",
    "PACK_KEYS",
    "STATS_AUTO_RECALC",
    "STATS_PERSISTENT",
    "STATS_SAMPLE_PAGES",
    "DELAY_KEY_WRITE",
    "COMPRESSION",
    "ENCRYPTION",
    "MAX_ROWS",
    "MIN_ROWS",
    "AUTOEXTEND_SIZE",
    "AVG_ROW_LENGTH",
    "CHECKSUM",
    "CONNECTION",
    "ENGINE_ATTRIBUTE",
    "PASSWORD",
    "SECONDARY_ENGINE_ATTRIBUTE",
    "INSERT_METHOD",
    "TABLESPACE",
    "UNION",
];

impl Parser<'_> {
    pub(super) fn create(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Create)?;
        let or_replace = self.eat_kws(&[Kw::Or, Kw::Replace]);
        let mysql = self.dialect.is_mysql();
        let mut params = None;
        if mysql {
            params = self.view_params()?;
        } else if self.eat_word("FORCE") || self.eat_word("NOFORCE") {
            // Whether the view may refer to what does not exist yet: it never
            // may here.
        } else if self.eat_word("EDITIONABLE") || self.eat_word("NONEDITIONABLE") {
        }
        let materialized = self.eat_kw(Kw::Materialized);
        if params.is_some() || materialized || self.is_kw(Kw::View) {
            return self.create_view(or_replace, materialized, params);
        }
        if or_replace {
            return Err(self.expected("VIEW after CREATE OR REPLACE"));
        }
        let temporary = if self.eat_kws(&[Kw::Global, Kw::Temporary]) {
            Some(Temporary::Global(OnCommit::Unspecified))
        } else if self.eat_kw(Kw::Temporary) {
            Some(Temporary::Session)
        } else {
            None
        };
        if temporary.is_some() || self.is_kw(Kw::Table) {
            return self.create_table(temporary);
        }
        let kind = match self.kw() {
            Kw::Unique => CreateIndexKind::Unique,
            Kw::Fulltext if mysql => CreateIndexKind::Fulltext,
            Kw::Spatial if mysql => CreateIndexKind::Spatial,
            _ => CreateIndexKind::Plain,
        };
        if kind != CreateIndexKind::Plain {
            self.at += 1;
        }
        if kind != CreateIndexKind::Plain || self.is_kw(Kw::Index) {
            return self.create_index(kind);
        }
        if self.eat_kw(Kw::Sequence) {
            let if_not_exists = self.if_not_exists();
            return Ok(Statement::CreateSequence(Box::new(CreateSequence {
                if_not_exists,
                name: self.parse_object_name()?,
                options: self.sequence_options()?,
            })));
        }
        if self.eat_kw(Kw::Database) || self.eat_kw(Kw::Schema) {
            let if_not_exists = self.if_not_exists();
            let name = self.parse_object_name()?;
            // The character set of a database has no meaning here.
            while mysql && self.table_option()?.is_some() {}
            return Ok(Statement::CreateDatabase {
                name,
                if_not_exists,
            });
        }
        Err(self.expected("an object type after CREATE"))
    }

    fn if_not_exists(&mut self) -> bool {
        self.eat_kws(&[Kw::If, Kw::Not, Kw::Exists])
    }

    fn if_exists(&mut self) -> bool {
        self.eat_kws(&[Kw::If, Kw::Exists])
    }

    // Views.

    fn view_params(&mut self) -> Result<Option<ViewParams>> {
        let mut params = ViewParams::default();
        let mut found = false;
        loop {
            if self.eat_kw(Kw::Algorithm) {
                self.expect(Tk::Eq)?;
                params.algorithm = Some(if self.eat_kw(Kw::Undefined) {
                    ViewAlgorithm::Undefined
                } else if self.eat_kw(Kw::Merge) {
                    ViewAlgorithm::Merge
                } else {
                    self.expect_kw(Kw::Temptable)?;
                    ViewAlgorithm::TempTable
                });
            } else if self.is_kw(Kw::Definer) {
                params.definer = Some(self.definer()?);
            } else if self.eat_kws(&[Kw::Sql, Kw::Security]) {
                let invoker = self.eat_kw(Kw::Invoker);
                if !invoker {
                    self.expect_kw(Kw::Definer)?;
                }
                params.invoker = Some(invoker);
            } else {
                return Ok(found.then_some(params));
            }
            found = true;
        }
    }

    /// `DEFINER = user[@host]`
    pub fn definer(&mut self) -> Result<Account> {
        self.expect_kw(Kw::Definer)?;
        self.expect(Tk::Eq)?;
        self.parse_account()
    }

    /// `user[@host]`, either part a name or a string, or `CURRENT_USER[()]`.
    pub fn parse_account(&mut self) -> Result<Account> {
        let current = self.is_kw(Kw::CurrentUser);
        let mut user = self.account_part()?;
        if current && self.kind() == Tk::LParen {
            self.at += 1;
            self.expect(Tk::RParen)?;
        }
        // An unquoted name runs into the `@` and what follows it.
        if user.quote_style.is_none()
            && let Some((name, host)) = user.value.split_once('@')
        {
            let host = if host.is_empty() {
                self.account_part()?
            } else {
                Ident::new(self.dotted(host)?)
            };
            user = Ident::new(name);
            return Ok(Account {
                user,
                host: Some(host),
            });
        }
        let host = if self.eat(Tk::At) {
            Some(self.account_part()?)
        } else if self.kind() == Tk::Word && self.text(self.peek()).starts_with('@') {
            let token = self.advance();
            let host = &self.text(token)[1..];
            Some(if host.is_empty() {
                self.account_part()?
            } else {
                Ident::new(self.dotted(host)?)
            })
        } else {
            None
        };
        Ok(Account { user, host })
    }

    /// The rest of an unquoted host name that starts with `first`.
    fn dotted(&mut self, first: &str) -> Result<SmolStr> {
        let mut host = String::from(first);
        while self.eat(Tk::Period) {
            host.push('.');
            host.push_str(&self.parse_ident()?.value);
        }
        Ok(host.into())
    }

    fn account_part(&mut self) -> Result<Ident> {
        if self.kind() == Tk::String {
            return Ok(Ident::with_quote('\'', self.parse_string()?));
        }
        self.parse_ident()
    }

    fn create_view(
        &mut self,
        or_replace: bool,
        materialized: bool,
        params: Option<ViewParams>,
    ) -> Result<Statement> {
        self.expect_kw(Kw::View)?;
        let if_not_exists = self.if_not_exists();
        let name = self.parse_object_name()?;
        let columns = self.optional_names()?;
        self.expect_kw(Kw::As)?;
        let first = self.position();
        let query = Box::new(self.parse_query()?);
        let query_span = self.span_from(first);
        let check_option = if self.dialect.is_mysql() && self.eat_kw(Kw::With) {
            let local = self.eat_kw(Kw::Local);
            let _ = !local && self.eat_kw(Kw::Cascaded);
            self.expect_kws(&[Kw::Check, Kw::Option])?;
            Some(if local {
                CheckOption::Local
            } else {
                CheckOption::Cascaded
            })
        } else {
            None
        };
        Ok(Statement::CreateView(Box::new(CreateView {
            or_replace,
            materialized,
            if_not_exists,
            name,
            columns,
            query,
            query_span,
            params,
            check_option,
        })))
    }

    // Tables.

    fn create_table(&mut self, temporary: Option<Temporary>) -> Result<Statement> {
        self.expect_kw(Kw::Table)?;
        let if_not_exists = self.if_not_exists();
        let mut create = CreateTable {
            name: self.parse_object_name()?,
            if_not_exists,
            temporary,
            columns: Vec::new(),
            constraints: Vec::new(),
            options: Vec::new(),
            query: None,
            like: None,
            row_movement: None,
        };
        if self.eat_kw(Kw::Like) {
            create.like = Some(self.parse_object_name()?);
        } else if self.kind() == Tk::LParen && self.nth(1).is(Kw::Like) {
            self.at += 2;
            create.like = Some(self.parse_object_name()?);
            self.expect(Tk::RParen)?;
        } else if self.kind() == Tk::LParen && !matches!(self.nth(1).kw, Kw::Select | Kw::With) {
            self.at += 1;
            loop {
                if let Some(constraint) = self.table_constraint()? {
                    create.constraints.push(constraint);
                } else {
                    let column = self.parse_column_def()?;
                    create.columns.push(column);
                }
                if !self.eat(Tk::Comma) {
                    break;
                }
            }
            self.expect(Tk::RParen)?;
        }
        self.create_table_tail(&mut create)?;
        Ok(Statement::CreateTable(Box::new(create)))
    }

    /// What follows the columns of a table. Stops before a `PARTITION`
    /// clause: whoever reads that one calls this again after it.
    pub fn create_table_tail(&mut self, create: &mut CreateTable) -> Result<()> {
        let mysql = self.dialect.is_mysql();
        loop {
            if self.is_kw(Kw::Partition) {
                return Ok(());
            }
            if mysql {
                if let Some(option) = self.table_option()? {
                    create.options.push(option);
                    let _ = self.eat(Tk::Comma);
                    continue;
                }
                let _ = self.eat_kw(Kw::Ignore) || self.eat_kw(Kw::Replace);
            } else if self.eat_kws(&[Kw::On, Kw::Commit]) {
                let action = if self.eat_kw(Kw::Delete) {
                    OnCommit::DeleteRows
                } else {
                    self.expect_kw(Kw::Preserve)?;
                    OnCommit::PreserveRows
                };
                self.expect_kw(Kw::Rows)?;
                if let Some(Temporary::Global(slot)) = &mut create.temporary {
                    *slot = action;
                }
                continue;
            } else if let kw @ (Kw::Enable | Kw::Disable) = self.kw() {
                self.at += 1;
                self.expect_kw(Kw::Row)?;
                self.expect_word("MOVEMENT")?;
                create.row_movement = Some(kw == Kw::Enable);
                continue;
            } else if self.storage_clause()? {
                continue;
            }
            break;
        }
        let query = self.eat_kw(Kw::As);
        if query
            || matches!(self.kw(), Kw::Select | Kw::With)
            || self.kind() == Tk::LParen && create.like.is_none()
        {
            create.query = Some(Box::new(self.parse_query()?));
        }
        Ok(())
    }

    /// Clauses about how Oracle lays a segment out, which mean nothing here.
    fn storage_clause(&mut self) -> Result<bool> {
        let token = self.peek();
        if token.kind != Tk::Word {
            return Ok(false);
        }
        if ["TABLESPACE", "PCTFREE", "PCTUSED", "INITRANS", "MAXTRANS"]
            .iter()
            .any(|word| self.is_word(word))
        {
            self.at += 1;
            if !matches!(self.kind(), Tk::Word | Tk::QuotedName | Tk::Number) {
                return Err(self.expected("a storage value"));
            }
            self.at += 1;
        } else if self.is_kw(Kw::Storage) && self.nth(1).kind == Tk::LParen {
            self.at += self.after_group(1);
        } else if self.is_word("SEGMENT") && self.nth(1).is_word(self.sql, "CREATION") {
            self.at += 2;
            if !self.eat_kw(Kw::Immediate) {
                self.expect_kw(Kw::Deferred)?;
            }
        } else if self.eat_word("PARALLEL") {
            let _ = self.eat(Tk::Number);
        } else if [
            "LOGGING",
            "NOLOGGING",
            "NOPARALLEL",
            "CACHE",
            "NOCACHE",
            "COMPRESS",
            "NOCOMPRESS",
            "ROWDEPENDENCIES",
            "NOROWDEPENDENCIES",
            "MONITORING",
            "NOMONITORING",
        ]
        .iter()
        .any(|word| self.is_word(word))
        {
            self.at += 1;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// One `name [=] value` of a MySQL table or database.
    pub fn table_option(&mut self) -> Result<Option<TableOption>> {
        let start = self.position();
        let _ = self.eat_kw(Kw::Default);
        let name = if self.eat_kw(Kw::Charset) || self.eat_kws(&[Kw::Character, Kw::Set]) {
            "CHARSET"
        } else if self.eat_kw(Kw::Collate) {
            "COLLATE"
        } else if self.position() != start {
            self.at = start;
            return Ok(None);
        } else if self.eat_kw(Kw::Comment) {
            "COMMENT"
        } else if self.is_kw(Kw::Data) && self.nth(1).is_word(self.sql, "DIRECTORY") {
            self.at += 2;
            "DATA DIRECTORY"
        } else if self.is_kw(Kw::Index) && self.nth(1).is_word(self.sql, "DIRECTORY") {
            self.at += 2;
            "INDEX DIRECTORY"
        } else if let Some(name) = TABLE_OPTIONS.iter().find(|name| self.is_word(name)) {
            self.at += 1;
            name
        } else {
            return Ok(None);
        };
        let _ = self.eat(Tk::Eq);
        let token = self.peek();
        let value = match token.kind {
            Tk::String => self.parse_string()?,
            Tk::Number | Tk::Word if name != "COMMENT" => {
                self.at += 1;
                SmolStr::new(self.text(token))
            }
            Tk::QuotedName if name != "COMMENT" => self.parse_ident()?.value,
            _ => return Err(self.expected("the value of a table option")),
        };
        Ok(Some(TableOption {
            name: SmolStr::new_static(name),
            value,
        }))
    }

    // Columns.

    pub fn parse_column_def(&mut self) -> Result<ColumnDef> {
        let name = self.parse_ident()?;
        let data_type = if self.starts_column_option() {
            None
        } else {
            Some(self.parse_data_type()?)
        };
        let mut options = Vec::new();
        while let Some(option) = self.column_option()? {
            options.push(option);
        }
        Ok(ColumnDef {
            name,
            data_type,
            options,
        })
    }

    /// Whether what follows a column's name is no type.
    fn starts_column_option(&self) -> bool {
        matches!(
            self.kind(),
            Tk::Comma | Tk::RParen | Tk::End | Tk::Semicolon
        ) || matches!(
            self.kw(),
            Kw::Not
                | Kw::Null
                | Kw::Default
                | Kw::Constraint
                | Kw::Primary
                | Kw::Unique
                | Kw::Check
                | Kw::References
                | Kw::Generated
                | Kw::As
                | Kw::Visible
                | Kw::Invisible
                | Kw::Collate
        )
    }

    fn column_option(&mut self) -> Result<Option<ColumnOptionDef>> {
        let name = if self.eat_kw(Kw::Constraint) {
            Some(self.parse_ident()?)
        } else {
            None
        };
        let mysql = self.dialect.is_mysql();
        let token = self.peek();
        self.advance();
        let option = match token.kw {
            Kw::Null => ColumnOption::Null,
            Kw::Not if self.eat_kw(Kw::Null) => ColumnOption::NotNull,
            Kw::Default => {
                let on_null = !mysql && self.eat_kws(&[Kw::On, Kw::Null]);
                ColumnOption::Default {
                    value: self.column_default()?,
                    on_null,
                }
            }
            Kw::Generated => self.generated()?,
            Kw::As => self.computed()?,
            Kw::Primary => {
                self.expect_kw(Kw::Key)?;
                ColumnOption::PrimaryKey
            }
            // `KEY` alone is short for `PRIMARY KEY`.
            Kw::Key if mysql => ColumnOption::PrimaryKey,
            Kw::Unique => {
                let _ = mysql && self.eat_kw(Kw::Key);
                ColumnOption::Unique
            }
            Kw::Check => ColumnOption::Check(self.check()?),
            Kw::References => ColumnOption::ForeignKey(Box::new(self.references()?)),
            Kw::Comment if mysql => ColumnOption::Comment(self.parse_string()?),
            Kw::Collate => ColumnOption::Collation(self.collation_name()?),
            Kw::Charset if mysql => ColumnOption::CharacterSet(self.collation_name()?),
            Kw::Character if mysql && self.eat_kw(Kw::Set) => {
                ColumnOption::CharacterSet(self.collation_name()?)
            }
            Kw::AutoIncrement if mysql => ColumnOption::AutoIncrement,
            Kw::On if mysql && self.eat_kw(Kw::Update) => {
                ColumnOption::OnUpdate(self.parse_expr()?)
            }
            Kw::Invisible => ColumnOption::Invisible,
            Kw::Visible => ColumnOption::Visible,
            _ => {
                self.rewind(self.at - usize::from(token.kind != Tk::End));
                if name.is_some() {
                    return Err(self.expected("constraint details after CONSTRAINT <name>"));
                }
                return Ok(None);
            }
        };
        let state = match option {
            ColumnOption::NotNull
            | ColumnOption::Null
            | ColumnOption::PrimaryKey
            | ColumnOption::Unique
            | ColumnOption::Check(_)
            | ColumnOption::ForeignKey(_) => self.constraint_attributes()?,
            _ => ConstraintAttributes::default(),
        };
        Ok(Some(ColumnOptionDef {
            name,
            option,
            state,
        }))
    }

    /// The name of a character set or collation.
    fn collation_name(&mut self) -> Result<Ident> {
        if self.kind() == Tk::String {
            return Ok(Ident::with_quote('\'', self.parse_string()?));
        }
        self.parse_ident()
    }

    /// An expression with its text.
    pub fn parse_stored(&mut self) -> Result<Stored> {
        let first = self.position();
        let expr = self.parse_expr()?;
        Ok(Stored {
            expr,
            span: self.span_from(first),
        })
    }

    fn column_default(&mut self) -> Result<Stored> {
        let first = self.position();
        // A MySQL default without parentheses is a literal or a time: what
        // `COLLATE` follows is the column.
        let expr = if self.dialect.is_mysql() {
            self.operand()?
        } else {
            self.parse_expr()?
        };
        Ok(Stored {
            expr,
            span: self.span_from(first),
        })
    }

    fn check(&mut self) -> Result<Stored> {
        self.expect(Tk::LParen)?;
        let check = self.parse_stored()?;
        self.expect(Tk::RParen)?;
        Ok(check)
    }

    /// What follows `GENERATED`.
    fn generated(&mut self) -> Result<ColumnOption> {
        let generated = if self.eat_kw(Kw::Always) {
            IdentityGenerated::Always
        } else {
            self.expect_kws(&[Kw::By, Kw::Default])?;
            if self.eat_kws(&[Kw::On, Kw::Null]) {
                IdentityGenerated::ByDefaultOnNull
            } else {
                IdentityGenerated::ByDefault
            }
        };
        self.expect_kw(Kw::As)?;
        if generated == IdentityGenerated::Always && self.kind() == Tk::LParen {
            return self.computed();
        }
        self.expect_kw(Kw::Identity)?;
        let mut options = Vec::new();
        if self.eat(Tk::LParen) {
            options = self.sequence_options()?;
            self.expect(Tk::RParen)?;
        }
        Ok(ColumnOption::Identity { generated, options })
    }

    /// `(expr) [VIRTUAL | STORED]`
    fn computed(&mut self) -> Result<ColumnOption> {
        let expr = self.check()?;
        let stored = self.eat_kw(Kw::Stored);
        let _ = !stored && self.eat_kw(Kw::Virtual);
        Ok(ColumnOption::Generated { expr, stored })
    }

    pub fn sequence_options(&mut self) -> Result<Vec<SequenceOption>> {
        let mut options = Vec::new();
        loop {
            let no = self.is_kw(Kw::No);
            let word = self.nth(usize::from(no)).kw;
            let option = match word {
                Kw::Increment if !no => {
                    self.at += 1;
                    let _ = self.eat_kw(Kw::By);
                    SequenceOption::IncrementBy(self.sequence_number()?)
                }
                Kw::Start if !no => {
                    self.at += 1;
                    let _ = self.eat_kw(Kw::With);
                    SequenceOption::StartWith(self.sequence_number()?)
                }
                Kw::Minvalue if !no => {
                    self.at += 1;
                    SequenceOption::MinValue(Some(self.sequence_number()?))
                }
                Kw::Maxvalue if !no => {
                    self.at += 1;
                    SequenceOption::MaxValue(Some(self.sequence_number()?))
                }
                Kw::Cache if !no => {
                    self.at += 1;
                    SequenceOption::Cache(Some(self.sequence_number()?))
                }
                Kw::Cycle | Kw::Nocycle => {
                    self.at += 1 + usize::from(no);
                    SequenceOption::Cycle(!no && word == Kw::Cycle)
                }
                Kw::Order | Kw::Noorder => {
                    self.at += 1 + usize::from(no);
                    SequenceOption::Order(!no && word == Kw::Order)
                }
                Kw::Minvalue | Kw::Nominvalue => {
                    self.at += 1 + usize::from(no);
                    SequenceOption::MinValue(None)
                }
                Kw::Maxvalue | Kw::Nomaxvalue => {
                    self.at += 1 + usize::from(no);
                    SequenceOption::MaxValue(None)
                }
                Kw::Cache | Kw::Nocache => {
                    self.at += 1 + usize::from(no);
                    SequenceOption::Cache(None)
                }
                _ => return Ok(options),
            };
            options.push(option);
        }
    }

    fn sequence_number(&mut self) -> Result<Expr> {
        let negative = self.eat(Tk::Minus);
        let _ = !negative && self.eat(Tk::Plus);
        let token = self.expect(Tk::Number)?;
        let number = Expr::Value(Value::Number(SmolStr::new(self.text(token))));
        Ok(if negative {
            Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr: Box::new(number),
            }
        } else {
            number
        })
    }

    // Constraints.

    fn constraint_attributes(&mut self) -> Result<ConstraintAttributes> {
        let mut state = ConstraintAttributes::default();
        let oracle = self.dialect.is_oracle();
        loop {
            match self.kw() {
                Kw::Deferrable => state.deferrable = Some(true),
                Kw::Not if self.nth(1).is(Kw::Deferrable) => {
                    self.at += 1;
                    state.deferrable = Some(false);
                }
                Kw::Initially => {
                    self.at += 1;
                    let deferred = self.is_kw(Kw::Deferred);
                    if !deferred && !self.is_kw(Kw::Immediate) {
                        return Err(self.expected("DEFERRED or IMMEDIATE after INITIALLY"));
                    }
                    state.initially_deferred = Some(deferred);
                }
                Kw::Enforced => state.enforced = Some(true),
                Kw::Not if self.nth(1).is(Kw::Enforced) => {
                    self.at += 1;
                    state.enforced = Some(false);
                }
                Kw::Enable if oracle => state.enabled = Some(true),
                Kw::Disable if oracle => state.enabled = Some(false),
                Kw::Validate if oracle => state.validated = Some(true),
                Kw::Novalidate if oracle => state.validated = Some(false),
                kw @ (Kw::Rely | Kw::Norely) if oracle => {
                    return Err(DbError::Unsupported(format!(
                        "Oracle constraint mode `{}` is not implemented",
                        kw.text()
                    )));
                }
                _ => return Ok(state),
            }
            self.at += 1;
        }
    }

    /// `REFERENCES parent [(columns)] ...`, after the first word.
    fn references(&mut self) -> Result<References> {
        let mut references = References {
            table: self.parse_object_name()?,
            columns: self.optional_names()?,
            on_delete: None,
            on_update: None,
            matching: false,
        };
        loop {
            if self.eat_kw(Kw::Match) {
                let known =
                    self.eat_kw(Kw::Full) || self.eat_word("PARTIAL") || self.eat_word("SIMPLE");
                if !known {
                    return Err(self.expected("FULL, PARTIAL or SIMPLE"));
                }
                references.matching = true;
            } else if references.on_delete.is_none() && self.eat_kws(&[Kw::On, Kw::Delete]) {
                references.on_delete = Some(self.referential_action()?);
            } else if references.on_update.is_none() && self.eat_kws(&[Kw::On, Kw::Update]) {
                references.on_update = Some(self.referential_action()?);
            } else {
                return Ok(references);
            }
        }
    }

    fn referential_action(&mut self) -> Result<ReferentialAction> {
        Ok(if self.eat_kw(Kw::Restrict) {
            ReferentialAction::Restrict
        } else if self.eat_kw(Kw::Cascade) {
            ReferentialAction::Cascade
        } else if self.eat_kws(&[Kw::Set, Kw::Null]) {
            ReferentialAction::SetNull
        } else if self.eat_kws(&[Kw::Set, Kw::Default]) {
            ReferentialAction::SetDefault
        } else if self.eat_kws(&[Kw::No, Kw::Action]) {
            ReferentialAction::NoAction
        } else {
            return Err(self.expected("RESTRICT, CASCADE, SET NULL, NO ACTION or SET DEFAULT"));
        })
    }

    /// A constraint or key of a table, if one starts here and not a column.
    fn table_constraint(&mut self) -> Result<Option<TableConstraint>> {
        let mysql = self.dialect.is_mysql();
        let named = self.eat_kw(Kw::Constraint);
        let name = if named
            && !(mysql
                && matches!(
                    self.kw(),
                    Kw::Primary | Kw::Unique | Kw::Foreign | Kw::Check
                )) {
            Some(self.parse_ident()?)
        } else {
            None
        };
        let token = self.peek();
        let keyed = self.nth(1).is(Kw::Key);
        let index = mysql && !named;
        let kind = match token.kw {
            Kw::Primary if keyed => {
                self.at += 2;
                ConstraintKind::PrimaryKey(self.key_parts()?)
            }
            Kw::Unique => {
                self.at += 1;
                let _ = mysql && (self.eat_kw(Kw::Key) || self.eat_kw(Kw::Index));
                ConstraintKind::Unique(self.key_parts()?)
            }
            Kw::Foreign if keyed => {
                self.at += 2;
                let index_name = if self.names() {
                    Some(self.parse_ident()?)
                } else {
                    None
                };
                let columns = self.parse_names()?;
                self.expect_kw(Kw::References)?;
                ConstraintKind::ForeignKey {
                    index_name,
                    columns,
                    references: Box::new(self.references()?),
                }
            }
            Kw::Check => {
                self.at += 1;
                ConstraintKind::Check(self.check()?)
            }
            Kw::Index | Kw::Key if index => {
                self.at += 1;
                ConstraintKind::Index(self.key_parts()?)
            }
            Kw::Fulltext | Kw::Spatial if index => {
                self.at += 1;
                let _ = self.eat_kw(Kw::Key) || self.eat_kw(Kw::Index);
                let parts = self.key_parts()?;
                if token.is(Kw::Fulltext) {
                    ConstraintKind::Fulltext(parts)
                } else {
                    ConstraintKind::Spatial(parts)
                }
            }
            _ if named => {
                return Err(self.expected("PRIMARY, UNIQUE, FOREIGN, or CHECK"));
            }
            _ => return Ok(None),
        };
        Ok(Some(TableConstraint {
            name,
            kind,
            state: self.constraint_attributes()?,
        }))
    }

    /// `[name] [USING method] (columns) [options]`
    fn key_parts(&mut self) -> Result<KeyParts> {
        let mut options = IndexOptions::default();
        let index_name = if self.names() && !self.is_kw(Kw::Using) {
            Some(self.parse_ident()?)
        } else {
            None
        };
        self.index_options(&mut options)?;
        let columns = self.parenthesized(Self::index_column)?;
        self.index_options(&mut options)?;
        Ok(KeyParts {
            index_name,
            columns,
            options,
        })
    }

    fn index_column(&mut self) -> Result<IndexColumn> {
        Ok(IndexColumn {
            key: self.parse_stored()?,
            options: self.order_by_options()?,
        })
    }

    fn index_options(&mut self, options: &mut IndexOptions) -> Result<()> {
        if self.dialect.is_oracle() {
            return Ok(());
        }
        loop {
            if self.eat_kw(Kw::Using) {
                options.hash = self.eat_kw(Kw::Hash);
                if !options.hash {
                    self.expect_kw(Kw::Btree)?;
                }
            } else if self.eat_kw(Kw::Comment) {
                options.comment = Some(self.parse_string()?);
            } else if self.eat_kw(Kw::Invisible) {
                options.invisible = true;
            } else if !self.eat_kw(Kw::Visible) {
                return Ok(());
            }
        }
    }

    fn create_index(&mut self, kind: CreateIndexKind) -> Result<Statement> {
        self.expect_kw(Kw::Index)?;
        let if_not_exists = self.if_not_exists();
        let mut options = IndexOptions::default();
        let name = if self.is_kw(Kw::On) {
            None
        } else {
            Some(self.parse_object_name()?)
        };
        self.index_options(&mut options)?;
        self.expect_kw(Kw::On)?;
        let table_name = self.parse_object_name()?;
        self.index_options(&mut options)?;
        let columns = self.parenthesized(Self::index_column)?;
        self.index_options(&mut options)?;
        Ok(Statement::CreateIndex(Box::new(CreateIndex {
            name,
            kind,
            if_not_exists,
            table_name,
            columns,
            options,
        })))
    }

    // Changes.

    pub(super) fn alter(&mut self) -> Result<Statement> {
        self.expect_kws(&[Kw::Alter, Kw::Table])?;
        let if_exists = self.if_exists();
        let name = self.parse_object_name()?;
        if self.eat_kws(&[Kw::Truncate, Kw::Partition]) {
            let partitions = self.partition_names()?;
            if self.eat_kw(Kw::Drop) || self.eat_kw(Kw::Reuse) {
                self.expect_kw(Kw::Storage)?;
            }
            let _ = self.eat_kws(&[Kw::Update, Kw::Indexes]);
            return Ok(Statement::Truncate {
                name,
                partitions: Some(partitions),
            });
        }
        let mut operations = Vec::with_capacity(1);
        loop {
            self.alter_operation(&mut operations)?;
            if !self.eat(Tk::Comma) {
                break;
            }
        }
        Ok(Statement::AlterTable(Box::new(AlterTable {
            name,
            if_exists,
            operations,
        })))
    }

    /// `p, ...` or `(p, ...)`
    fn partition_names(&mut self) -> Result<Vec<Ident>> {
        if self.kind() == Tk::LParen {
            self.parse_names()
        } else {
            self.comma_separated(Self::parse_ident)
        }
    }

    fn alter_operation(&mut self, operations: &mut Vec<AlterTableOperation>) -> Result<()> {
        let mysql = self.dialect.is_mysql();
        let refused = |what: &str| {
            Err(DbError::Unsupported(format!(
                "unsupported ALTER TABLE operation `{what}`"
            )))
        };
        if mysql && let Some(option) = self.table_option()? {
            operations.push(AlterTableOperation::Option(option));
            return Ok(());
        }
        let token = self.advance();
        operations.push(match token.kw {
            Kw::Add => return self.alter_add(operations),
            Kw::Modify => {
                if !mysql && self.eat(Tk::LParen) {
                    loop {
                        operations.push(AlterTableOperation::ModifyColumn {
                            column: self.parse_column_def()?,
                            position: None,
                        });
                        if !self.eat(Tk::Comma) {
                            break;
                        }
                    }
                    self.expect(Tk::RParen)?;
                    return Ok(());
                }
                let _ = self.eat_kw(Kw::Column);
                AlterTableOperation::ModifyColumn {
                    column: self.parse_column_def()?,
                    position: self.column_position()?,
                }
            }
            Kw::Change if mysql => {
                let _ = self.eat_kw(Kw::Column);
                AlterTableOperation::ChangeColumn {
                    old_name: self.parse_ident()?,
                    column: self.parse_column_def()?,
                    position: self.column_position()?,
                }
            }
            Kw::Drop => self.alter_drop()?,
            Kw::Rename => {
                if self.eat_kw(Kw::To) || self.eat_kw(Kw::As) {
                    AlterTableOperation::RenameTable(self.parse_object_name()?)
                } else if matches!(self.kw(), Kw::Index | Kw::Key | Kw::Constraint)
                    && !self.nth(1).is(Kw::To)
                {
                    return refused(&format!("RENAME {}", self.kw().text()));
                } else {
                    let _ = self.eat_kw(Kw::Column);
                    let from = self.parse_ident()?;
                    self.expect_kw(Kw::To)?;
                    AlterTableOperation::RenameColumn {
                        from,
                        to: self.parse_ident()?,
                    }
                }
            }
            Kw::Alter => {
                let _ = self.eat_kw(Kw::Column);
                let name = self.parse_ident()?;
                AlterTableOperation::AlterColumn {
                    name,
                    change: self.alter_column()?,
                }
            }
            Kw::Set if !mysql => {
                self.expect_word("UNUSED")?;
                let names = if self.kind() == Tk::LParen {
                    self.parse_names()?
                } else {
                    self.expect_kw(Kw::Column)?;
                    vec![self.parse_ident()?]
                };
                AlterTableOperation::DropColumns {
                    names,
                    if_exists: false,
                    cascade: self.cascade_constraints(),
                    unused: true,
                }
            }
            kw @ (Kw::Enable | Kw::Disable) if !mysql => {
                let enabled = kw == Kw::Enable;
                let validated = if self.eat_kw(Kw::Validate) {
                    true
                } else if self.eat_kw(Kw::Novalidate) {
                    false
                } else {
                    enabled
                };
                self.expect_kw(Kw::Constraint)?;
                let name = self.parse_ident()?;
                let _ = self.eat_kw(Kw::Cascade);
                AlterTableOperation::SetConstraintState {
                    name,
                    state: ConstraintState {
                        enabled,
                        validated,
                        ..ConstraintState::default()
                    },
                }
            }
            Kw::Validate if !mysql => {
                self.expect_kw(Kw::Constraint)?;
                AlterTableOperation::ValidateConstraint(self.parse_ident()?)
            }
            _ if token.kind == Tk::Word => return refused(&self.text(token).to_uppercase()),
            _ => return Err(self.expected_at("an ALTER TABLE operation", token)),
        });
        Ok(())
    }

    fn alter_add(&mut self, operations: &mut Vec<AlterTableOperation>) -> Result<()> {
        if self.is_kw(Kw::Partition) {
            return Err(DbError::Unsupported(
                "unsupported ALTER TABLE operation `ADD PARTITION`".into(),
            ));
        }
        if self.eat(Tk::LParen) {
            loop {
                let operation = self.added(false)?;
                operations.push(operation);
                if !self.eat(Tk::Comma) {
                    break;
                }
            }
            self.expect(Tk::RParen)?;
            return Ok(());
        }
        let operation = self.added(true)?;
        operations.push(operation);
        Ok(())
    }

    /// What one `ADD` adds. `COLUMN` and the place are only written outside
    /// parentheses.
    fn added(&mut self, alone: bool) -> Result<AlterTableOperation> {
        if let Some(constraint) = self.table_constraint()? {
            return Ok(AlterTableOperation::AddConstraint(constraint));
        }
        let _ = alone && self.eat_kw(Kw::Column);
        let if_not_exists = alone && self.if_not_exists();
        Ok(AlterTableOperation::AddColumn {
            column: self.parse_column_def()?,
            if_not_exists,
            position: self.column_position()?,
        })
    }

    fn column_position(&mut self) -> Result<Option<ColumnPosition>> {
        if !self.dialect.is_mysql() {
            return Ok(None);
        }
        if self.eat_kw(Kw::First) {
            return Ok(Some(ColumnPosition::First));
        }
        if self.eat_kw(Kw::After) {
            return Ok(Some(ColumnPosition::After(self.parse_ident()?)));
        }
        Ok(None)
    }

    /// `[CASCADE [CONSTRAINTS] | RESTRICT]`
    fn cascade_constraints(&mut self) -> bool {
        let cascade = self.eat_kw(Kw::Cascade);
        let _ = cascade && self.eat_kw(Kw::Constraints);
        let _ = !cascade && self.dialect.is_mysql() && self.eat_kw(Kw::Restrict);
        cascade
    }

    fn alter_drop(&mut self) -> Result<AlterTableOperation> {
        let mysql = self.dialect.is_mysql();
        if self.is_kw(Kw::Partition) {
            self.at += 1;
            let names = self.partition_names()?;
            let _ = self.eat_kws(&[Kw::Update, Kw::Indexes]);
            return Ok(AlterTableOperation::DropPartitions(names));
        }
        if self.eat_kw(Kw::Constraint) || mysql && self.eat_kw(Kw::Check) {
            let if_exists = self.if_exists();
            return Ok(AlterTableOperation::DropConstraint {
                if_exists,
                name: self.parse_ident()?,
                cascade: self.cascade_constraints(),
            });
        }
        if self.eat_kws(&[Kw::Primary, Kw::Key]) {
            return Ok(AlterTableOperation::DropPrimaryKey {
                cascade: self.cascade_constraints(),
            });
        }
        if self.eat_kws(&[Kw::Foreign, Kw::Key]) {
            return Ok(AlterTableOperation::DropForeignKey(self.parse_ident()?));
        }
        if self.eat_kw(Kw::Index) || mysql && self.eat_kw(Kw::Key) {
            return Ok(AlterTableOperation::DropIndex(self.parse_ident()?));
        }
        let _ = self.eat_kw(Kw::Column);
        let if_exists = self.if_exists();
        let names = if !mysql && self.kind() == Tk::LParen {
            self.parse_names()?
        } else {
            vec![self.parse_ident()?]
        };
        Ok(AlterTableOperation::DropColumns {
            names,
            if_exists,
            cascade: self.cascade_constraints(),
            unused: false,
        })
    }

    fn alter_column(&mut self) -> Result<AlterColumn> {
        Ok(if self.eat_kws(&[Kw::Set, Kw::Not, Kw::Null]) {
            AlterColumn::SetNotNull
        } else if self.eat_kws(&[Kw::Drop, Kw::Not, Kw::Null]) {
            AlterColumn::DropNotNull
        } else if self.eat_kws(&[Kw::Set, Kw::Default]) {
            AlterColumn::SetDefault(self.parse_stored()?)
        } else if self.eat_kws(&[Kw::Drop, Kw::Default]) {
            AlterColumn::DropDefault
        } else if self.is_kw(Kw::Set) && self.nth(1).is(Kw::Data) {
            self.at += 2;
            self.expect_word("TYPE")?;
            AlterColumn::SetDataType(self.parse_data_type()?)
        } else {
            return Err(self
                .expected("SET/DROP NOT NULL, SET DEFAULT, or SET DATA TYPE after ALTER COLUMN"));
        })
    }

    pub(super) fn drop(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Drop)?;
        let temporary = self.eat_kw(Kw::Temporary);
        let token = self.advance();
        let object_type = match token.kw {
            Kw::Table | Kw::Tables => ObjectType::Table,
            Kw::View => ObjectType::View,
            Kw::Materialized => {
                self.expect_kw(Kw::View)?;
                ObjectType::MaterializedView
            }
            Kw::Index => ObjectType::Index,
            Kw::Sequence => ObjectType::Sequence,
            Kw::Database | Kw::Schema => ObjectType::Database,
            Kw::User => ObjectType::User,
            _ if token.is_word(self.sql, "ROLE") => ObjectType::Role,
            _ => return Err(self.expected_at("an object type after DROP", token)),
        };
        let if_exists = self.if_exists();
        let names = self.comma_separated(Self::parse_object_name)?;
        let table = if object_type == ObjectType::Index && self.eat_kw(Kw::On) {
            Some(self.parse_object_name()?)
        } else {
            None
        };
        let cascade = self.eat_kw(Kw::Cascade);
        if self.dialect.is_oracle() {
            if cascade
                && matches!(object_type, ObjectType::Table | ObjectType::View)
                && !self.eat_kw(Kw::Constraints)
            {
                return Err(DbError::Syntax(
                    "missing keyword: CASCADE must be followed by CONSTRAINTS".into(),
                ));
            }
            if self.is_kw(Kw::Restrict) {
                return Err(DbError::Syntax("RESTRICT is not a DROP option".into()));
            }
            // Nothing is kept to restore a dropped table from.
            let _ = object_type == ObjectType::Table && self.eat_word("PURGE");
        } else {
            let _ = !cascade && self.eat_kw(Kw::Restrict);
        }
        Ok(Statement::Drop(Box::new(Drop {
            object_type,
            temporary,
            if_exists,
            names,
            cascade,
            table,
        })))
    }

    pub(super) fn rename(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Rename)?;
        if self.dialect.is_mysql() && !self.eat_kw(Kw::Tables) {
            self.expect_kw(Kw::Table)?;
        } else {
            let _ = self.eat_kw(Kw::Table);
        }
        self.comma_separated(|parser| {
            let old_name = parser.parse_object_name()?;
            parser.expect_kw(Kw::To)?;
            Ok(RenameTable {
                old_name,
                new_name: parser.parse_object_name()?,
            })
        })
        .map(Statement::RenameTable)
    }

    pub(super) fn truncate(&mut self) -> Result<Statement> {
        self.expect_kw(Kw::Truncate)?;
        let _ = self.eat_kw(Kw::Table);
        let name = self.parse_object_name()?;
        if self.kind() == Tk::Comma {
            return Err(DbError::Unsupported(
                "TRUNCATE supports exactly one plain table name".into(),
            ));
        }
        if self.dialect.is_oracle() {
            if self.eat_kw(Kw::Drop) || self.eat_kw(Kw::Reuse) {
                self.expect_kw(Kw::Storage)?;
            }
            let _ = self.eat_kw(Kw::Cascade);
        }
        Ok(Statement::Truncate {
            name,
            partitions: None,
        })
    }
}

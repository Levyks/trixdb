//! Trees as SQL text: for messages, and as the canonical spelling that stored
//! expressions are compared by. Reading the text back gives the same tree.

use std::fmt::{Display, Formatter, Result, Write};

use crate::ast::*;

/// `items` with `separator` between them.
struct Separated<'a, T>(&'a [T], &'static str);

impl<T: Display> Display for Separated<'_, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        for (index, item) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(self.1)?;
            }
            item.fmt(f)?;
        }
        Ok(())
    }
}

fn commas<T: Display>(items: &[T]) -> Separated<'_, T> {
    Separated(items, ", ")
}

/// `before`, then the node, if there is one.
struct Maybe<'a, T>(&'static str, &'a Option<T>);

impl<T: Display> Display for Maybe<'_, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self.1 {
            Some(node) => write!(f, "{}{node}", self.0),
            None => Ok(()),
        }
    }
}

/// `before`, then the items, if there are any.
struct List<'a, T>(&'static str, &'a [T]);

impl<T: Display> Display for List<'_, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        if self.1.is_empty() {
            return Ok(());
        }
        write!(f, "{}{}", self.0, commas(self.1))
    }
}

/// Text between quotes, with the quotes inside it doubled.
struct Quoted<'a>(&'a str, char);

impl Display for Quoted<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_char(self.1)?;
        for (index, part) in self.0.split(self.1).enumerate() {
            if index > 0 {
                f.write_char(self.1)?;
                f.write_char(self.1)?;
            }
            f.write_str(part)?;
        }
        f.write_char(self.1)
    }
}

fn not(negated: bool) -> &'static str {
    if negated { "NOT " } else { "" }
}

fn when(flag: bool, text: &'static str) -> &'static str {
    if flag { text } else { "" }
}

impl Display for Ident {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self.quote_style {
            Some(quote) => Quoted(&self.value, quote).fmt(f),
            None => f.write_str(&self.value),
        }
    }
}

impl Display for ObjectName {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        Separated(&self.0, ".").fmt(f)
    }
}

impl Display for Value {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Value::Number(digits) => f.write_str(digits),
            Value::String(text) => Quoted(text, '\'').fmt(f),
            Value::National(text) => write!(f, "N{}", Quoted(text, '\'')),
            Value::Hex(digits) => write!(f, "X'{digits}'"),
            Value::Bits(digits) => write!(f, "B'{digits}'"),
            Value::Boolean(value) => value.fmt(f),
            Value::Null => f.write_str("NULL"),
            Value::Bind(_) => f.write_str("?"),
        }
    }
}

impl Display for UnaryOperator {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            UnaryOperator::Plus => "+",
            UnaryOperator::Minus => "-",
            UnaryOperator::Not => "NOT",
            UnaryOperator::BitwiseNot => "~",
        })
    }
}

impl Display for BinaryOperator {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        use BinaryOperator::*;
        f.write_str(match self {
            Plus => "+",
            Minus => "-",
            Multiply => "*",
            Divide => "/",
            Modulo => "%",
            IntegerDivide => "DIV",
            StringConcat => "||",
            Gt => ">",
            Lt => "<",
            GtEq => ">=",
            LtEq => "<=",
            Spaceship => "<=>",
            Eq => "=",
            NotEq => "<>",
            And => "AND",
            Or => "OR",
            Xor => "XOR",
            BitwiseOr => "|",
            BitwiseAnd => "&",
            BitwiseXor => "^",
            ShiftLeft => "<<",
            ShiftRight => ">>",
            Arrow => "->",
            LongArrow => "->>",
            Assignment => ":=",
        })
    }
}

impl Display for DateTimeField {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            DateTimeField::Microsecond => "MICROSECOND",
            DateTimeField::Second => "SECOND",
            DateTimeField::Minute => "MINUTE",
            DateTimeField::Hour => "HOUR",
            DateTimeField::Day => "DAY",
            DateTimeField::Week => "WEEK",
            DateTimeField::Month => "MONTH",
            DateTimeField::Quarter => "QUARTER",
            DateTimeField::Year => "YEAR",
            DateTimeField::Named(name) => name,
        })
    }
}

impl Display for TemporalKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            TemporalKind::Date => "DATE",
            TemporalKind::Time => "TIME",
            TemporalKind::Timestamp => "TIMESTAMP",
        })
    }
}

/// The sets of `ROLLUP` and `CUBE`: one key needs no parentheses.
struct Sets<'a>(&'a [Vec<Expr>], bool);

impl Display for Sets<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        for (index, set) in self.0.iter().enumerate() {
            f.write_str(when(index > 0, ", "))?;
            match set.as_slice() {
                [key] if !self.1 => key.fmt(f)?,
                keys => write!(f, "({})", commas(keys))?,
            }
        }
        Ok(())
    }
}

impl Display for Expr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Expr::Identifier(name) => name.fmt(f),
            Expr::CompoundIdentifier(parts) => Separated(parts, ".").fmt(f),
            Expr::Value(value) => value.fmt(f),
            Expr::Nested(expr) => write!(f, "({expr})"),
            Expr::Tuple(items) => write!(f, "({})", commas(items)),
            Expr::UnaryOp { op, expr } => {
                let word = *op == UnaryOperator::Not;
                // Two signs in a row would start a comment.
                let sign = matches!(&**expr, Expr::UnaryOp { op: inner, .. } if inner == op)
                    || matches!(&**expr, Expr::Value(Value::Number(n)) if n.starts_with('-'));
                write!(f, "{op}{}{expr}", when(word || sign, " "))
            }
            Expr::BinaryOp { left, op, right } => write!(f, "{left} {op} {right}"),
            Expr::IsNull(expr) => write!(f, "{expr} IS NULL"),
            Expr::IsNotNull(expr) => write!(f, "{expr} IS NOT NULL"),
            Expr::IsTrue(expr) => write!(f, "{expr} IS TRUE"),
            Expr::IsNotTrue(expr) => write!(f, "{expr} IS NOT TRUE"),
            Expr::IsFalse(expr) => write!(f, "{expr} IS FALSE"),
            Expr::IsNotFalse(expr) => write!(f, "{expr} IS NOT FALSE"),
            Expr::IsUnknown(expr) => write!(f, "{expr} IS UNKNOWN"),
            Expr::IsNotUnknown(expr) => write!(f, "{expr} IS NOT UNKNOWN"),
            Expr::InList {
                expr,
                list,
                negated,
            } => write!(f, "{expr} {}IN ({})", not(*negated), commas(list)),
            Expr::InSubquery {
                expr,
                subquery,
                negated,
            } => write!(f, "{expr} {}IN ({subquery})", not(*negated)),
            Expr::Between {
                expr,
                negated,
                low,
                high,
            } => write!(f, "{expr} {}BETWEEN {low} AND {high}", not(*negated)),
            Expr::Like {
                negated,
                fold,
                expr,
                pattern,
                escape,
            } => write!(
                f,
                "{expr} {}{}LIKE {pattern}{}",
                not(*negated),
                when(*fold, "I"),
                Maybe(" ESCAPE ", escape)
            ),
            Expr::RLike {
                negated,
                expr,
                pattern,
            } => write!(f, "{expr} {}REGEXP {pattern}", not(*negated)),
            Expr::Quantified {
                left,
                op,
                all,
                right,
            } => {
                write!(f, "{left} {op} {}", if *all { "ALL" } else { "ANY" })?;
                match &**right {
                    list @ (Expr::Subquery(_) | Expr::Tuple(_)) => list.fmt(f),
                    other => write!(f, "({other})"),
                }
            }
            Expr::Exists { subquery, negated } => {
                write!(f, "{}EXISTS ({subquery})", not(*negated))
            }
            Expr::Subquery(query) => write!(f, "({query})"),
            Expr::Case {
                operand,
                conditions,
                else_result,
            } => {
                write!(f, "CASE{}", Maybe(" ", operand))?;
                for CaseWhen { condition, result } in conditions {
                    write!(f, " WHEN {condition} THEN {result}")?;
                }
                write!(f, "{} END", Maybe(" ELSE ", else_result))
            }
            Expr::Cast {
                expr,
                data_type,
                array,
            } => write!(f, "CAST({expr} AS {data_type}{})", when(*array, " ARRAY")),
            Expr::TypedString { kind, value } => write!(f, "{kind} {value}"),
            Expr::Interval(interval) => interval.fmt(f),
            Expr::AtTimeZone {
                timestamp,
                time_zone,
            } => match time_zone {
                Some(zone) => write!(f, "{timestamp} AT TIME ZONE {zone}"),
                None => write!(f, "{timestamp} AT LOCAL"),
            },
            Expr::Extract { field, expr } => write!(f, "EXTRACT({field} FROM {expr})"),
            Expr::Position { expr, r#in } => write!(f, "POSITION({expr} IN {in})"),
            Expr::Trim { side, what, expr } => {
                f.write_str("TRIM(")?;
                match side {
                    Some(TrimSide::Both) => f.write_str("BOTH ")?,
                    Some(TrimSide::Leading) => f.write_str("LEADING ")?,
                    Some(TrimSide::Trailing) => f.write_str("TRAILING ")?,
                    None => {}
                }
                if let Some(what) = what {
                    write!(f, "{what} ")?;
                }
                write!(
                    f,
                    "{}{expr})",
                    when(side.is_some() || what.is_some(), "FROM ")
                )
            }
            Expr::Collate { expr, collation } => write!(f, "{expr} COLLATE {collation}"),
            Expr::Function(call) => call.fmt(f),
            Expr::Rollup(sets) => write!(f, "ROLLUP ({})", Sets(sets, false)),
            Expr::Cube(sets) => write!(f, "CUBE ({})", Sets(sets, false)),
            Expr::GroupingSets(sets) => write!(f, "GROUPING SETS ({})", Sets(sets, true)),
            Expr::OuterJoin(expr) => write!(f, "{expr} (+)"),
            Expr::Prior(expr) => write!(f, "PRIOR {expr}"),
            Expr::ConnectByRoot(expr) => write!(f, "CONNECT_BY_ROOT {expr}"),
            Expr::MySql(expr) => expr.fmt(f),
        }
    }
}

impl Display for Interval {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "INTERVAL {}", self.value)?;
        if let (Some(DateTimeField::Second), Some(precision), Some(fraction)) = (
            &self.leading_field,
            self.leading_precision,
            self.fractional_seconds_precision,
        ) {
            return write!(f, " SECOND ({precision}, {fraction})");
        }
        write!(f, "{}", Maybe(" ", &self.leading_field))?;
        if let Some(precision) = self.leading_precision {
            write!(f, " ({precision})")?;
        }
        write!(f, "{}", Maybe(" TO ", &self.last_field))?;
        if let Some(precision) = self.fractional_seconds_precision {
            write!(f, " ({precision})")?;
        }
        Ok(())
    }
}

impl Display for JsonFallback {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            JsonFallback::Null => f.write_str("NULL"),
            JsonFallback::Error => f.write_str("ERROR"),
            JsonFallback::Default(expr) => write!(f, "DEFAULT {expr}"),
        }
    }
}

impl Display for MySqlExpr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            MySqlExpr::Truth(expr) => expr.fmt(f),
            MySqlExpr::IntervalIndex(args) => write!(f, "INTERVAL({})", commas(args)),
            MySqlExpr::TimestampAdd {
                unit,
                amount,
                instant,
            } => write!(f, "TIMESTAMPADD({unit}, {amount}, {instant})"),
            MySqlExpr::TimestampDiff { unit, from, to } => {
                write!(f, "TIMESTAMPDIFF({unit}, {from}, {to})")
            }
            MySqlExpr::GetFormat { kind, style } => write!(f, "GET_FORMAT({kind}, {style})"),
            MySqlExpr::Introduced { charset, value } => write!(f, "_{charset} {value}"),
            MySqlExpr::ConvertUsing { expr, charset } => {
                write!(f, "CONVERT({expr} USING {charset})")
            }
            MySqlExpr::Char { args, charset } => {
                write!(f, "CHAR({}{})", commas(args), Maybe(" USING ", charset))
            }
            MySqlExpr::WeightString { expr, cut } => {
                write!(f, "WEIGHT_STRING({expr}")?;
                if let Some((length, binary)) = cut {
                    let kind = if *binary { "BINARY" } else { "CHAR" };
                    write!(f, " AS {kind}({length})")?;
                }
                f.write_str(")")
            }
            MySqlExpr::JsonValue {
                document,
                path,
                on_empty,
                on_error,
            } => write!(
                f,
                "JSON_VALUE({document}, {path} {on_empty} ON EMPTY {on_error} ON ERROR)"
            ),
            MySqlExpr::Match {
                columns,
                query,
                mode,
            } => write!(
                f,
                "MATCH ({}) AGAINST ({query}{})",
                commas(columns),
                match mode {
                    MatchMode::Natural => "",
                    MatchMode::Boolean => " IN BOOLEAN MODE",
                    MatchMode::Expansion => " WITH QUERY EXPANSION",
                }
            ),
            MySqlExpr::MemberOf { value, array } => write!(f, "{value} MEMBER OF({array})"),
            MySqlExpr::SoundsLike { left, right } => write!(f, "{left} SOUNDS LIKE {right}"),
        }
    }
}

impl Display for Function {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}", self.name)?;
        match &self.args {
            FunctionArguments::None => {}
            FunctionArguments::Subquery(query) => write!(f, "({query})")?,
            FunctionArguments::List(list) => write!(f, "({list})")?,
        }
        if !self.within_group.is_empty() {
            let keys = commas(&self.within_group);
            write!(f, " WITHIN GROUP (ORDER BY {keys})")?;
        }
        if let Some(keep) = &self.keep {
            let end = if keep.last { "LAST" } else { "FIRST" };
            let keys = commas(&keep.order_by);
            write!(f, " KEEP (DENSE_RANK {end} ORDER BY {keys})")?;
        }
        match self.null_treatment {
            Some(NullTreatment::IgnoreNulls) => f.write_str(" IGNORE NULLS")?,
            Some(NullTreatment::RespectNulls) => f.write_str(" RESPECT NULLS")?,
            None => {}
        }
        Maybe(" OVER ", &self.over).fmt(f)
    }
}

impl Display for FunctionArgumentList {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self.duplicate_treatment {
            Some(DuplicateTreatment::Distinct) => f.write_str("DISTINCT ")?,
            Some(DuplicateTreatment::All) => f.write_str("ALL ")?,
            None => {}
        }
        commas(&self.args).fmt(f)?;
        for (index, clause) in self.clauses.iter().enumerate() {
            f.write_str(when(index > 0 || !self.args.is_empty(), " "))?;
            clause.fmt(f)?;
        }
        Ok(())
    }
}

impl Display for FunctionArg {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            FunctionArg::Unnamed(expr) => expr.fmt(f),
            FunctionArg::Wildcard => f.write_str("*"),
            FunctionArg::QualifiedWildcard(name) => write!(f, "{name}.*"),
            FunctionArg::Named {
                name,
                arg,
                operator,
            } => match operator {
                FunctionArgOperator::RightArrow => write!(f, "{name} => {arg}"),
                FunctionArgOperator::Colon => write!(f, "{name} : {arg}"),
                FunctionArgOperator::Value => write!(f, "{name} VALUE {arg}"),
            },
        }
    }
}

impl Display for FunctionArgumentClause {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            FunctionArgumentClause::OrderBy(keys) => write!(f, "ORDER BY {}", commas(keys)),
            FunctionArgumentClause::Separator(value) => write!(f, "SEPARATOR {value}"),
            FunctionArgumentClause::OnOverflow(ListAggOnOverflow::Error) => {
                f.write_str("ON OVERFLOW ERROR")
            }
            FunctionArgumentClause::OnOverflow(ListAggOnOverflow::Truncate {
                filler,
                with_count,
            }) => write!(
                f,
                "ON OVERFLOW TRUNCATE{} {} COUNT",
                Maybe(" ", filler),
                if *with_count { "WITH" } else { "WITHOUT" }
            ),
            FunctionArgumentClause::JsonNull { absent } => {
                write!(f, "{} ON NULL", if *absent { "ABSENT" } else { "NULL" })
            }
            FunctionArgumentClause::Json(clauses) => clauses.fmt(f),
        }
    }
}

impl Display for JsonClauses {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let mut space = "";
        if let Some(data_type) = &self.returning {
            write!(f, "RETURNING {data_type}")?;
            space = " ";
        }
        if let Some(wrapper) = self.wrapper {
            write!(
                f,
                "{space}{} WRAPPER",
                match wrapper {
                    JsonWrapper::Without => "WITHOUT",
                    JsonWrapper::Unconditional => "WITH UNCONDITIONAL",
                    JsonWrapper::Conditional => "WITH CONDITIONAL",
                }
            )?;
            space = " ";
        }
        if let Some(response) = &self.on_error {
            write!(f, "{space}{response} ON ERROR")?;
            space = " ";
        }
        if let Some(response) = &self.on_empty {
            write!(f, "{space}{response} ON EMPTY")?;
        }
        Ok(())
    }
}

impl Display for JsonResponse {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            JsonResponse::Error => f.write_str("ERROR"),
            JsonResponse::Null => f.write_str("NULL"),
            JsonResponse::True => f.write_str("TRUE"),
            JsonResponse::False => f.write_str("FALSE"),
            JsonResponse::EmptyArray => f.write_str("EMPTY ARRAY"),
            JsonResponse::EmptyObject => f.write_str("EMPTY OBJECT"),
            JsonResponse::Default(expr) => write!(f, "DEFAULT {expr}"),
        }
    }
}

impl Display for WindowType {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            WindowType::WindowSpec(spec) => write!(f, "({spec})"),
            WindowType::NamedWindow(name) => name.fmt(f),
        }
    }
}

impl Display for WindowSpec {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let mut space = "";
        if let Some(name) = &self.window_name {
            write!(f, "{name}")?;
            space = " ";
        }
        if !self.partition_by.is_empty() {
            write!(f, "{space}PARTITION BY {}", commas(&self.partition_by))?;
            space = " ";
        }
        if !self.order_by.is_empty() {
            write!(f, "{space}ORDER BY {}", commas(&self.order_by))?;
            space = " ";
        }
        if let Some(frame) = &self.window_frame {
            let units = match frame.units {
                WindowFrameUnits::Rows => "ROWS",
                WindowFrameUnits::Range => "RANGE",
                WindowFrameUnits::Groups => "GROUPS",
            };
            match &frame.end_bound {
                Some(end) => {
                    write!(f, "{space}{units} BETWEEN {} AND {end}", frame.start_bound)?;
                }
                None => write!(f, "{space}{units} {}", frame.start_bound)?,
            }
        }
        Ok(())
    }
}

impl Display for WindowFrameBound {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            WindowFrameBound::CurrentRow => f.write_str("CURRENT ROW"),
            WindowFrameBound::Preceding(None) => f.write_str("UNBOUNDED PRECEDING"),
            WindowFrameBound::Following(None) => f.write_str("UNBOUNDED FOLLOWING"),
            WindowFrameBound::Preceding(Some(rows)) => write!(f, "{rows} PRECEDING"),
            WindowFrameBound::Following(Some(rows)) => write!(f, "{rows} FOLLOWING"),
        }
    }
}

impl Display for Query {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        if let Some(with) = &self.with {
            f.write_str("WITH ")?;
            f.write_str(when(with.recursive, "RECURSIVE "))?;
            for (index, Cte { alias, query }) in with.cte_tables.iter().enumerate() {
                f.write_str(when(index > 0, ", "))?;
                write!(f, "{alias} AS ({query})")?;
            }
            f.write_str(" ")?;
        }
        write!(f, "{}", self.body)?;
        if let Some(order) = &self.order_by {
            write!(f, " ORDER {}BY ", when(order.siblings, "SIBLINGS "))?;
            match &order.kind {
                OrderByKind::All(options) => write!(f, "ALL{options}")?,
                OrderByKind::Expressions(keys) => commas(keys).fmt(f)?,
            }
        }
        match &self.limit_clause {
            Some(LimitClause::LimitOffset { limit, offset }) => {
                write!(
                    f,
                    "{}{}",
                    Maybe(" LIMIT ", limit),
                    Maybe(" OFFSET ", offset)
                )?;
                f.write_str(when(self.fetch.is_some() && offset.is_some(), " ROWS"))?;
            }
            Some(LimitClause::OffsetCommaLimit { offset, limit }) => {
                write!(f, " LIMIT {offset}, {limit}")?;
            }
            None => {}
        }
        if let Some(fetch) = &self.fetch {
            write!(
                f,
                " FETCH FIRST{}{} ROWS {}",
                Maybe(" ", &fetch.quantity),
                when(fetch.percent, " PERCENT"),
                if fetch.with_ties { "WITH TIES" } else { "ONLY" }
            )?;
        }
        for lock in &self.locks {
            write!(
                f,
                " FOR {}{}",
                if lock.share { "SHARE" } else { "UPDATE" },
                List(" OF ", &lock.of)
            )?;
            match lock.wait {
                LockWait::Default => {}
                LockWait::Nowait => f.write_str(" NOWAIT")?,
                LockWait::SkipLocked => f.write_str(" SKIP LOCKED")?,
                LockWait::Seconds(seconds) => write!(f, " WAIT {seconds}")?,
            }
        }
        Ok(())
    }
}

impl Display for SetExpr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            SetExpr::Select(select) => select.fmt(f),
            SetExpr::Query(query) => write!(f, "({query})"),
            SetExpr::SetOperation {
                left,
                op,
                all,
                right,
            } => write!(f, "{left} {op}{} {right}", when(*all, " ALL")),
            SetExpr::Values(values) => {
                f.write_str("VALUES ")?;
                for (index, row) in values.rows.iter().enumerate() {
                    f.write_str(when(index > 0, ", "))?;
                    write!(f, "{}({})", when(values.explicit_row, "ROW"), commas(row))?;
                }
                Ok(())
            }
            SetExpr::Table(name) => write!(f, "TABLE {name}"),
        }
    }
}

impl Display for SetOperator {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            SetOperator::Union => "UNION",
            SetOperator::Except => "EXCEPT",
            SetOperator::Intersect => "INTERSECT",
        })
    }
}

impl Display for Select {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(
            f,
            "SELECT {}{}{}{}{}",
            when(self.distinct, "DISTINCT "),
            commas(&self.projection),
            Maybe(" INTO ", &self.into),
            List(" FROM ", &self.from),
            Maybe(" WHERE ", &self.selection)
        )?;
        for kind in &self.connect_by {
            match kind {
                ConnectByKind::ConnectBy {
                    nocycle,
                    relationships,
                } => write!(
                    f,
                    " CONNECT BY {}{}",
                    when(*nocycle, "NOCYCLE "),
                    commas(relationships)
                )?,
                ConnectByKind::StartWith(expr) => write!(f, " START WITH {expr}")?,
            }
        }
        let modifiers = match &self.group_by {
            GroupByExpr::All(modifiers) => {
                f.write_str(" GROUP BY ALL")?;
                modifiers
            }
            GroupByExpr::Expressions(keys, modifiers) => {
                List(" GROUP BY ", keys).fmt(f)?;
                modifiers
            }
        };
        for modifier in modifiers {
            f.write_str(match modifier {
                GroupByWithModifier::Rollup => " WITH ROLLUP",
                GroupByWithModifier::Cube => " WITH CUBE",
            })?;
        }
        Maybe(" HAVING ", &self.having).fmt(f)?;
        for (index, window) in self.named_window.iter().enumerate() {
            f.write_str(if index == 0 { " WINDOW " } else { ", " })?;
            write!(f, "{} AS {}", window.name, window.window)?;
        }
        Maybe(" QUALIFY ", &self.qualify).fmt(f)
    }
}

impl Display for SelectItem {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            SelectItem::UnnamedExpr { expr, .. } => expr.fmt(f),
            SelectItem::ExprWithAlias { expr, alias } => write!(f, "{expr} AS {alias}"),
            SelectItem::Wildcard => f.write_str("*"),
            SelectItem::QualifiedWildcard(name) => write!(f, "{name}.*"),
        }
    }
}

impl Display for OrderByExpr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}{}", self.expr, self.options)
    }
}

impl Display for OrderByOptions {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self.asc {
            Some(true) => " ASC",
            Some(false) => " DESC",
            None => "",
        })?;
        f.write_str(match self.nulls_first {
            Some(true) => " NULLS FIRST",
            Some(false) => " NULLS LAST",
            None => "",
        })
    }
}

impl Display for TableWithJoins {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        self.relation.fmt(f)?;
        self.joins.iter().try_for_each(|join| join.fmt(f))
    }
}

impl Display for Join {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let (words, on) = match &self.join_operator {
            JoinOperator::Inner(on) => ("JOIN", on),
            JoinOperator::LeftOuter(on) => ("LEFT JOIN", on),
            JoinOperator::RightOuter(on) => ("RIGHT JOIN", on),
            JoinOperator::FullOuter(on) => ("FULL JOIN", on),
            JoinOperator::CrossJoin(on) => ("CROSS JOIN", on),
            JoinOperator::StraightJoin(on) => ("STRAIGHT_JOIN", on),
            JoinOperator::LeftAnti(on) => ("LEFT ANTI JOIN", on),
            JoinOperator::CrossApply => ("CROSS APPLY", &JoinConstraint::None),
            JoinOperator::OuterApply => ("OUTER APPLY", &JoinConstraint::None),
        };
        let natural = when(*on == JoinConstraint::Natural, "NATURAL ");
        write!(f, " {natural}{words} {}", self.relation)?;
        match on {
            JoinConstraint::On(expr) => write!(f, " ON {expr}"),
            JoinConstraint::Using(columns) => write!(f, " USING ({})", commas(columns)),
            JoinConstraint::Natural | JoinConstraint::None => Ok(()),
        }
    }
}

impl Display for TableAlias {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        self.name.fmt(f)?;
        if self.columns.is_empty() {
            return Ok(());
        }
        write!(f, " ({})", commas(&self.columns))
    }
}

impl Display for TableFactor {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let alias = match self {
            TableFactor::Table {
                name,
                alias,
                args,
                partitions,
                index_hints,
            } => {
                name.fmt(f)?;
                if let Some(args) = args {
                    write!(f, "({})", commas(args))?;
                }
                if !partitions.is_empty() {
                    write!(f, " PARTITION ({})", commas(partitions))?;
                }
                Maybe(" ", alias).fmt(f)?;
                for hint in index_hints {
                    let kind = match hint.kind {
                        IndexHintKind::Use => "USE",
                        IndexHintKind::Ignore => "IGNORE",
                        IndexHintKind::Force => "FORCE",
                    };
                    write!(f, " {kind} INDEX ({})", commas(&hint.indexes))?;
                }
                return Ok(());
            }
            TableFactor::Derived {
                lateral,
                subquery,
                alias,
            } => {
                write!(f, "{}({subquery})", when(*lateral, "LATERAL "))?;
                alias
            }
            TableFactor::TableFunction {
                lateral,
                expr,
                alias,
            } => {
                if *lateral {
                    write!(f, "LATERAL {expr}")?;
                } else {
                    write!(f, "TABLE({expr})")?;
                }
                alias
            }
            TableFactor::NestedJoin {
                table_with_joins,
                alias,
            } => {
                write!(f, "({table_with_joins})")?;
                alias
            }
            TableFactor::Pivot(pivot) => {
                write!(
                    f,
                    "{} PIVOT ({} FOR ",
                    pivot.table,
                    commas(&pivot.aggregate_functions)
                )?;
                match pivot.value_column.as_slice() {
                    [column] => column.fmt(f)?,
                    columns => write!(f, "({})", commas(columns))?,
                }
                write!(f, " IN ({}))", commas(&pivot.values))?;
                &pivot.alias
            }
            TableFactor::Unpivot(unpivot) => {
                write!(
                    f,
                    "{} UNPIVOT {}({} FOR {} IN ({}))",
                    unpivot.table,
                    match unpivot.include_nulls {
                        Some(true) => "INCLUDE NULLS ",
                        Some(false) => "EXCLUDE NULLS ",
                        None => "",
                    },
                    unpivot.value,
                    unpivot.name,
                    commas(&unpivot.columns)
                )?;
                &unpivot.alias
            }
            TableFactor::JsonTable(table) => {
                write!(
                    f,
                    "JSON_TABLE({}, {} COLUMNS({}))",
                    table.json_expr,
                    table.json_path,
                    commas(&table.columns)
                )?;
                &table.alias
            }
            TableFactor::XmlTable(table) => {
                write!(
                    f,
                    "XMLTABLE({}{}{})",
                    table.row_expression,
                    List(" PASSING ", &table.passing),
                    List(" COLUMNS ", &table.columns)
                )?;
                &table.alias
            }
        };
        Maybe(" ", alias).fmt(f)
    }
}

impl Display for ExprWithAlias {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}{}", self.expr, Maybe(" AS ", &self.alias))
    }
}

impl Display for JsonTableColumn {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            JsonTableColumn::Named(column) => {
                write!(
                    f,
                    "{} {}{} PATH {}",
                    column.name,
                    column.data_type,
                    when(column.exists, " EXISTS"),
                    column.path
                )?;
                if let Some(fallback) = &column.on_empty {
                    write!(f, " {fallback} ON EMPTY")?;
                }
                if let Some(fallback) = &column.on_error {
                    write!(f, " {fallback} ON ERROR")?;
                }
                Ok(())
            }
            JsonTableColumn::ForOrdinality(name) => write!(f, "{name} FOR ORDINALITY"),
            JsonTableColumn::Nested { path, columns } => {
                write!(f, "NESTED PATH {path} COLUMNS ({})", commas(columns))
            }
        }
    }
}

impl Display for XmlTableColumn {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match &self.data_type {
            Some(data_type) => write!(
                f,
                "{} {data_type}{}{}",
                self.name,
                Maybe(" PATH ", &self.path),
                Maybe(" DEFAULT ", &self.default)
            ),
            None => write!(f, "{} FOR ORDINALITY", self.name),
        }
    }
}

/// `(n)`, if there is an `n`.
struct Size(Option<u64>);

impl Display for Size {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        self.0.map_or(Ok(()), |size| write!(f, "({size})"))
    }
}

impl Display for Width {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(
            f,
            "{}{}",
            Size(self.digits),
            when(self.unsigned, " UNSIGNED")
        )
    }
}

impl Display for Precision {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        if let Some(precision) = self.precision {
            write!(f, "({precision}{})", Maybe(",", &self.scale))?;
        }
        f.write_str(when(self.unsigned, " UNSIGNED"))
    }
}

impl Display for Length {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self.length {
            Some(length) => write!(
                f,
                "({length}{})",
                match self.unit {
                    Some(LengthUnit::Char) => " CHAR",
                    Some(LengthUnit::Byte) => " BYTE",
                    None => "",
                }
            ),
            None => Ok(()),
        }
    }
}

impl Display for BlobSize {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            BlobSize::Tiny => "TINY",
            BlobSize::Regular => "",
            BlobSize::Medium => "MEDIUM",
            BlobSize::Long => "LONG",
        })
    }
}

fn members(f: &mut Formatter<'_>, members: &[smol_str::SmolStr]) -> Result {
    for (index, member) in members.iter().enumerate() {
        write!(f, "{}{}", when(index > 0, ", "), Quoted(member, '\''))?;
    }
    f.write_str(")")
}

impl Display for DataType {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            DataType::Boolean => f.write_str("BOOLEAN"),
            DataType::TinyInt(width) => write!(f, "TINYINT{width}"),
            DataType::SmallInt(width) => write!(f, "SMALLINT{width}"),
            DataType::MediumInt(width) => write!(f, "MEDIUMINT{width}"),
            DataType::Int(width) => write!(f, "INT{width}"),
            DataType::BigInt(width) => write!(f, "BIGINT{width}"),
            DataType::Whole { unsigned } => {
                f.write_str(if *unsigned { "UNSIGNED" } else { "SIGNED" })
            }
            DataType::Decimal(info) => write!(f, "DECIMAL{info}"),
            DataType::Float(info) => write!(f, "FLOAT{info}"),
            DataType::Real { unsigned } => write!(f, "REAL{}", when(*unsigned, " UNSIGNED")),
            DataType::Double(info) => write!(f, "DOUBLE{info}"),
            DataType::Number {
                star,
                precision,
                scale,
            } => {
                f.write_str("NUMBER")?;
                match (star, precision) {
                    (true, _) => write!(f, "(*{})", Maybe(",", scale)),
                    (false, Some(precision)) => {
                        write!(f, "({precision}{})", Maybe(",", scale))
                    }
                    (false, None) => Ok(()),
                }
            }
            DataType::BinaryFloat => f.write_str("BINARY_FLOAT"),
            DataType::BinaryDouble => f.write_str("BINARY_DOUBLE"),
            DataType::Char(length) => write!(f, "CHAR{length}"),
            DataType::Varchar(length) => write!(f, "VARCHAR{length}"),
            DataType::Nchar(length) => write!(f, "NCHAR{length}"),
            DataType::Nvarchar(length) => write!(f, "NVARCHAR{length}"),
            DataType::Clob => f.write_str("CLOB"),
            DataType::Nclob => f.write_str("NCLOB"),
            DataType::Long => f.write_str("LONG"),
            DataType::LongRaw => f.write_str("LONG RAW"),
            DataType::Raw(size) => write!(f, "RAW{}", Size(*size)),
            DataType::RowId { universal } => {
                f.write_str(if *universal { "UROWID" } else { "ROWID" })
            }
            DataType::Text(size) => write!(f, "{size}TEXT"),
            DataType::Blob(size) => write!(f, "{size}BLOB"),
            DataType::Binary(size) => write!(f, "BINARY{}", Size(*size)),
            DataType::Varbinary(size) => write!(f, "VARBINARY{}", Size(*size)),
            DataType::Bit(size) => write!(f, "BIT{}", Size(*size)),
            DataType::Date => f.write_str("DATE"),
            DataType::Datetime(precision) => write!(f, "DATETIME{}", Size(*precision)),
            DataType::Time(precision) => write!(f, "TIME{}", Size(*precision)),
            DataType::Timestamp { precision, zone } => write!(
                f,
                "TIMESTAMP{}{}",
                Size(*precision),
                match zone {
                    TimeZone::None => "",
                    TimeZone::With => " WITH TIME ZONE",
                    TimeZone::WithLocal => " WITH LOCAL TIME ZONE",
                }
            ),
            DataType::IntervalYearToMonth { precision } => {
                write!(f, "INTERVAL YEAR{} TO MONTH", Size(*precision))
            }
            DataType::IntervalDayToSecond { day, fraction } => {
                write!(f, "INTERVAL DAY{} TO SECOND{}", Size(*day), Size(*fraction))
            }
            DataType::Json => f.write_str("JSON"),
            DataType::Uuid => f.write_str("UUID"),
            DataType::Year(width) => write!(f, "YEAR{}", Size(*width)),
            DataType::Enum(names) => {
                f.write_str("ENUM(")?;
                members(f, names)
            }
            DataType::Set(names) => {
                f.write_str("SET(")?;
                members(f, names)
            }
            DataType::CharIn { length, charset } => {
                write!(f, "CHAR{} CHARACTER SET {charset}", Size(*length))
            }
            DataType::Custom(custom) => {
                let (name, modifiers) = &**custom;
                name.fmt(f)?;
                if modifiers.is_empty() {
                    return Ok(());
                }
                write!(f, "({})", Separated(modifiers, ","))
            }
        }
    }
}

impl Display for ObjectType {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            ObjectType::Table => "TABLE",
            ObjectType::View => "VIEW",
            ObjectType::MaterializedView => "MATERIALIZED VIEW",
            ObjectType::Index => "INDEX",
            ObjectType::Sequence => "SEQUENCE",
            ObjectType::Database => "DATABASE",
            ObjectType::User => "USER",
            ObjectType::Role => "ROLE",
        })
    }
}

impl Display for TransactionMode {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            TransactionMode::ReadOnly => "READ ONLY",
            TransactionMode::ReadWrite => "READ WRITE",
            TransactionMode::ReadUncommitted => "READ UNCOMMITTED",
            TransactionMode::ReadCommitted => "READ COMMITTED",
            TransactionMode::RepeatableRead => "REPEATABLE READ",
            TransactionMode::Serializable => "SERIALIZABLE",
        })
    }
}

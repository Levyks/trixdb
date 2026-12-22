//! Hash semi-join and anti-join for equality-correlated `EXISTS` / `IN`.

use trixdb_core::numeric::NumericDomain;
use trixdb_core::{ColumnMeta, DataType, DbError, Domain, Row, Value};

use super::{Executor, KeyDomain, KeyTable, OperatorLimits, RowBuf, VolcanoExpr};

/// The outer table of a semi-join, when an index finds its rows by the values
/// of one probe.
pub trait OuterIndex: Send {
    /// How many values are cheaper to look up than reading every outer row;
    /// `None` when none are.
    fn lookups_worth(&self) -> Result<Option<usize>, DbError>;

    /// Leave the outer input with the rows holding one of `values`, or as it
    /// is when those are too many. Called before its first row is read.
    fn narrow(self: Box<Self>, values: Vec<Value>) -> Result<(), DbError>;
}

/// Hash semi-join (or anti-join) for `EXISTS` / `IN` subqueries whose only
/// correlation is column equality: the inner side is read once into a set of
/// encoded keys instead of being re-queried for every outer row.
pub struct SemiJoinExec<E: VolcanoExpr> {
    input: Box<dyn Executor>,
    test: MatchTest<E>,
}

/// Which outer rows a semi-join keeps.
struct MatchTest<E: VolcanoExpr> {
    inner: Option<Box<dyn Executor>>,
    /// The values an outer row is looked up by: correlation columns in inner
    /// column order, then the `IN` needle if there is one.
    probes: Vec<E>,
    /// Inner column type and domain of each probe position; inner rows carry
    /// exactly these columns, and both sides are keyed in the column domain.
    types: Vec<(DataType, Domain)>,
    negated: bool,
    /// `IN`: the last probe position is the needle, where NULL means unknown
    /// rather than "no match".
    needle: bool,
    /// Per-row evaluation used for the first `eager` outer rows, so a short
    /// outer input never pays for reading the whole inner side, and if the set
    /// would exceed the memory budget.
    fallback: E,
    eager: u64,
    keys: KeyTable,
    built: bool,
    /// With the position of its probe.
    outer: Option<(usize, Box<dyn OuterIndex>)>,
    set_has_null: bool,
    limits: OperatorLimits,
    examined: u64,
}

/// The inner values of one probe, until there are more than `most`.
struct Wanted {
    position: usize,
    most: usize,
    values: Option<Vec<Value>>,
}

impl Wanted {
    fn add(&mut self, value: &Value) {
        if let Some(values) = &mut self.values {
            if values.len() < self.most {
                values.push(value.clone());
            } else {
                self.values = None;
            }
        }
    }
}

/// Whether values of the domain compare as exact numbers.
fn exact_number(domain: &Domain) -> bool {
    matches!(
        domain,
        Domain::Signed { .. } | Domain::Unsigned { .. } | Domain::Decimal { .. }
    )
}

fn is_exact_number(value: &Value) -> bool {
    matches!(value, Value::Int64(_) | Value::Decimal(_))
}

impl<E: VolcanoExpr> SemiJoinExec<E> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        input: Box<dyn Executor>,
        inner: Box<dyn Executor>,
        probes: Vec<E>,
        types: Vec<(DataType, Domain)>,
        negated: bool,
        needle: bool,
        fallback: E,
        eager: u64,
    ) -> Self {
        let domains = types
            .iter()
            .map(|(_, domain)| {
                if exact_number(domain) {
                    KeyDomain::Numeric(NumericDomain::Decimal)
                } else {
                    KeyDomain::Opaque
                }
            })
            .collect();
        Self {
            input,
            test: MatchTest {
                inner: Some(inner),
                probes,
                types,
                negated,
                needle,
                fallback,
                eager,
                keys: KeyTable::new(domains),
                built: false,
                outer: None,
                set_has_null: false,
                limits: OperatorLimits::default(),
                examined: 0,
            },
        }
    }

    pub fn with_limits(mut self, limits: OperatorLimits) -> Self {
        self.test.limits = limits;
        self
    }

    pub fn with_outer_index(mut self, outer: Option<(usize, Box<dyn OuterIndex>)>) -> Self {
        self.test.outer = outer;
        self
    }
}

impl<E: VolcanoExpr> MatchTest<E> {
    /// Before any outer row: read the inner side, and if its keys are few,
    /// only the outer rows they match.
    fn drive(&mut self) -> Result<(), DbError> {
        let Some((position, outer)) = self.outer.take() else {
            return Ok(());
        };
        let Some(most) = outer.lookups_worth()? else {
            return Ok(());
        };
        let mut wanted = Wanted {
            position,
            most,
            values: Some(Vec::new()),
        };
        self.build(Some(&mut wanted))?;
        match wanted.values {
            Some(values) if self.built => outer.narrow(values),
            _ => Ok(()),
        }
    }

    /// Read the inner side, keeping the values in `wanted` apart. Leaves
    /// `built` unset when it does not fit the budget.
    fn build(&mut self, mut wanted: Option<&mut Wanted>) -> Result<(), DbError> {
        let Some(mut inner) = self.inner.take() else {
            return Ok(());
        };
        let mut row = RowBuf::with_capacity(self.types.len());
        let mut charged = 0u64;
        let mut read = 0u64;
        while inner.next_into(&mut row)? {
            read += 1;
            self.limits.poll_cancel(read)?;
            self.keys.start();
            for (position, (value, (_, domain))) in row.values().iter().zip(&self.types).enumerate()
            {
                if value.is_null() {
                    self.keys.push(value)?;
                    if self.needle && position + 1 == self.types.len() {
                        self.set_has_null = true;
                    }
                    break;
                }
                if exact_number(domain) && is_exact_number(value) {
                    self.keys.push(value)?;
                } else {
                    self.keys.push(&domain.canonical_key(value)?)?;
                }
            }
            if self.keys.has_null() || !self.keys.insert()?.1 {
                continue;
            }
            if let Some(wanted) = &mut wanted {
                wanted.add(&row.values()[wanted.position]);
            }
            let bytes = self.keys.key_cost();
            if self.limits.charge_workspace(bytes, "semi-join").is_err() {
                self.limits.release_workspace(charged + bytes);
                self.keys.clear();
                return Ok(());
            }
            charged += bytes;
        }
        self.built = true;
        Ok(())
    }

    fn accepts(&mut self, row: &Row) -> Result<bool, DbError> {
        self.examined += 1;
        if self.examined.is_multiple_of(256) {
            self.limits.cancel.check()?;
        }
        if !self.built && self.inner.is_some() && self.examined > self.eager {
            self.build(None)?;
        }
        if self.built {
            self.probe(row)
        } else {
            Ok(self.fallback.eval_row(row)?.truthy() == Some(true))
        }
    }

    /// Whether the set lookup accepts `row`.
    fn probe(&mut self, row: &Row) -> Result<bool, DbError> {
        // `NOT IN` over an empty set is true even for a NULL needle.
        if self.keys.is_empty() && !self.set_has_null {
            return Ok(self.negated);
        }
        self.keys.start();
        let mut unknown = false;
        let mut matchable = true;
        for (position, (probe, (data_type, domain))) in
            self.probes.iter().zip(&self.types).enumerate()
        {
            let value = probe.eval_borrow(row)?;
            if value.is_null() {
                unknown = self.needle && position + 1 == self.types.len();
                matchable = false;
                break;
            }
            if exact_number(domain) && is_exact_number(&value) {
                self.keys.push(&value)?;
                continue;
            }
            match trixdb_core::probe_domain_key(data_type, domain, &value) {
                Some(value) => self.keys.push(&value)?,
                None => {
                    matchable = false;
                    break;
                }
            }
        }
        let found = matchable && self.keys.find().is_some();
        Ok(match (found, self.negated) {
            (true, negated) => !negated,
            (false, false) => false,
            // `NOT IN` is only true when no comparison is unknown.
            (false, true) => !unknown && !self.set_has_null,
        })
    }
}

impl<E: VolcanoExpr> Executor for SemiJoinExec<E> {
    fn schema(&self) -> &[ColumnMeta] {
        self.input.schema()
    }

    fn next_into(&mut self, out: &mut RowBuf) -> Result<bool, DbError> {
        self.test.drive()?;
        while self.input.next_into(out)? {
            if self.test.accepts(out.as_row())? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn drain(
        &mut self,
        sink: &mut dyn FnMut(&mut Row) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        let Self { input, test } = self;
        test.drive()?;
        input.drain(&mut |row| {
            if test.accepts(row)? {
                sink(row)?;
            }
            Ok(())
        })
    }
}

p = 'crates/trixdb-sql/src/expr.rs'
s = open(p, encoding='utf-8').read()

# 1. Binder gains allow_sequence_refs flag
old = '''pub struct Binder<'a> {
    binds: &'a [Value],
    config: &'a SessionConfig,
    /// Lexical slot assignment fixed at parse time. The binder never
    /// allocates positions: every placeholder already carries an internal
    /// occurrence id, and this map is the only way to resolve it.
    layout: &'a crate::params::BindLayout,
}'''
new = '''pub struct Binder<'a> {
    binds: &'a [Value],
    config: &'a SessionConfig,
    /// Lexical slot assignment fixed at parse time. The binder never
    /// allocates positions: every placeholder already carries an internal
    /// occurrence id, and this map is the only way to resolve it.
    layout: &'a crate::params::BindLayout,
    /// Sequence pseudocolumn references (`seq.NEXTVAL`/`seq.CURRVAL`) are
    /// legal only in a final projection or DML value position (Q2.2). Every
    /// other binding context — predicates, grouping, ordering, joins —
    /// leaves this false so references are rejected at bind time.
    pub allow_sequence_refs: bool,
}'''
assert old in s, "binder struct"
s = s.replace(old, new, 1)

# find Binder::new constructor body to initialize the field
import re
m = re.search(r'(impl<\'a> Binder<\'a> \{\n    pub fn new\([^)]*\) -> Self \{\n        Self \{)', s)
assert m, "ctor"
s = s[:m.end()] + '\n            allow_sequence_refs: false,' + s[m.end():]

# 2. bind_compound_identifier: sequence refs replace the internal error
old = '''        if normalized
            .last()
            .is_some_and(|part| part == "NEXTVAL" || part == "CURRVAL")
        {
            return Err(DbError::Internal(
                "sequence reference escaped statement preprocessing".into(),
            ));
        }'''
new = '''        if normalized
            .last()
            .is_some_and(|part| part == "NEXTVAL" || part == "CURRVAL")
        {
            return self.bind_sequence_reference(&normalized);
        }'''
assert old in s, "compound ident"
s = s.replace(old, new, 1)

# 3. bind_sequence_reference method — insert before bind_compound_identifier
old = '''    fn bind_compound_identifier(
        &mut self,
        parts: &[Ident],
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {'''
new = '''    /// Bind `seq.NEXTVAL`/`seq.CURRVAL` against the catalog. The reference
    /// captures the sequence identity (id + schema + name) at bind time;
    /// allocation happens per qualifying row at the final projection or DML
    /// point, never during binding (Q2.2).
    fn bind_sequence_reference(&mut self, normalized: &[String]) -> Result<BoundExpr, DbError> {
        if !self.allow_sequence_refs {
            return Err(DbError::Unsupported(
                "sequence references are only supported in a final projection or DML value position"
                    .into(),
            ));
        }
        let terminal = normalized.last().expect("terminal checked").as_str();
        let sequence_parts = &normalized[..normalized.len() - 1];
        let (schema, name) = match sequence_parts {
            [name] => (self.config.schema.clone(), name.clone()),
            [schema, name] => (schema.clone(), name.clone()),
            _ => {
                return Err(DbError::Unsupported(
                    "sequence references support at most schema.sequence".into(),
                ));
            }
        };
        // The catalog lookup requires planner context the binder does not
        // carry; resolution happens in a dedicated pass over the bound tree
        // (resolve_sequence_refs) before execution.
        Ok(BoundExpr::SequenceRef {
            sequence_id: None,
            schema,
            name,
            op: if terminal == "NEXTVAL" {
                SequenceOp::Next
            } else {
                SequenceOp::Current
            },
        })
    }

    fn bind_compound_identifier(
        &mut self,
        parts: &[Ident],
        scope: &Scope,
    ) -> Result<BoundExpr, DbError> {'''
assert old in s, "method insert"
s = s.replace(old, new, 1)

# 4. SequenceOp enum + BoundExpr variant — before enum BoundExpr
old = 'pub enum BoundExpr {'
new = '''/// Whether a sequence reference allocates (`NEXTVAL`) or reads the current
/// session value (`CURRVAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceOp {
    Next,
    Current,
}

pub enum BoundExpr {'''
assert old in s, "op enum"
s = s.replace(old, new, 1)

# variant inside the enum — insert after Literal variant line
old = '''pub enum BoundExpr {
    Literal(Value),'''
new = '''pub enum BoundExpr {
    Literal(Value),
    /// Unresolved-at-eval sequence pseudocolumn reference. Binding produces
    /// these only in legal positions; the execution pipeline resolves the
    /// catalog identity and materializes per-row values into literals before
    /// synchronous evaluation (Q2.2). Evaluating one directly is an internal
    /// error.
    SequenceRef {
        /// Catalog identity filled in by resolution; `None` until then.
        sequence_id: Option<u32>,
        schema: String,
        name: String,
        op: SequenceOp,
    },'''
assert old in s, "variant"
s = s.replace(old, new, 1)

open(p, 'w', encoding='utf-8').write(s)
print('expr.rs staged — compile to find exhaustive matches')

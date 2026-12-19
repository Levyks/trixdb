//! Parser-independent lexical bind layout types.

pub const MAX_BIND_SLOTS: u32 = 65_535;

const OCCURRENCE_PREFIX: char = '\u{1}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindLabel {
    Numbered(u32),
    Named { spelling: String, quoted: bool },
    Anonymous,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub id: u32,
    pub slot: u32,
    pub label: BindLabel,
    pub byte_start: usize,
    pub byte_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BindLayout {
    pub occurrences: Vec<Occurrence>,
    pub arity: usize,
    pub declared: Vec<Option<trixdb_core::DataType>>,
    /// A plan compiled for one set of MySQL bind types: an undeclared
    /// parameter becomes a slot typed as the compiling value would be as a
    /// literal, so the plan is reused for every execution whose values have
    /// those same types.
    pub value_typed: bool,
}

impl BindLayout {
    pub fn empty() -> &'static BindLayout {
        static EMPTY: BindLayout = BindLayout {
            occurrences: Vec::new(),
            arity: 0,
            declared: Vec::new(),
            value_typed: false,
        };
        &EMPTY
    }

    pub fn declared_type(&self, slot: usize) -> Option<&trixdb_core::DataType> {
        self.declared.get(slot).and_then(Option::as_ref)
    }

    pub fn occurrence(&self, id: u32) -> Option<&Occurrence> {
        self.occurrences
            .get(id as usize)
            .filter(|occ| occ.id == id)
            .or_else(|| self.occurrences.iter().find(|occ| occ.id == id))
    }

    pub fn decode_internal(text: &str) -> Option<u32> {
        let rest = text.strip_prefix(OCCURRENCE_PREFIX)?;
        rest.parse::<u32>().ok()
    }

    pub fn internal_spelling(id: u32) -> String {
        format!("{OCCURRENCE_PREFIX}{id}")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BindInputs<'a> {
    pub values: &'a [trixdb_core::Value],
    pub layout: &'a BindLayout,
}

impl<'a> BindInputs<'a> {
    pub fn new(values: &'a [trixdb_core::Value], layout: &'a BindLayout) -> Self {
        Self { values, layout }
    }
}
